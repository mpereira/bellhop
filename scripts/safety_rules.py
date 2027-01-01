#!/usr/bin/env python3
"""Take out one safety rule at a time and expect the tests to fail.

Usage: scripts/safety_rules.py [part of a rule's name ...]

A test that stays green without a rule does not test it. Each rule is a small
replacement in a copy of the workspace. The script fails when a replacement no
longer matches the code, or when no test notices that the rule is gone. The rules
of the server need the database and the store of its tests: see AGENTS.md.

--check only looks whether each replacement still matches, without a build.
BELLHOP_PART=0/4 checks the first of four parts of the rules.

BELLHOP_BATCH_COMMAND='nice -n 10' runs a few rules at a time, each batch behind that
command. It is for a computer where other work wants a turn between two batches.
"""

import contextlib
import json
import os
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORK = (ROOT / "target").resolve() / "safety-rules"
# Copies that are built and run at the same time, each with its own cargo target.
LANES = 3
SEEDS = os.environ.get("BELLHOP_SEEDS", "1500")
# Seconds. Without its rule, a test can also wait or loop without an end.
LONGEST_TEST = 300
ACCEPT = "crates/bellhop-protocol/src/accept.rs"
ENVELOPE = "crates/bellhop-protocol/src/envelope.rs"
HISTORY = "crates/bellhop-protocol/src/history.rs"
ENGINE = "crates/bellhop-sync/src/engine.rs"
STATE = "crates/bellhop-sync/src/state.rs"
ACCESS = "crates/bellhop-sync/src/access.rs"
ACCOUNT = "crates/bellhop-sync/src/account.rs"
DEVICES = "crates/bellhop-sync/src/devices.rs"
BUNDLE = "crates/bellhop-protocol/src/bundle.rs"
PAIRING = "crates/bellhop-protocol/src/pairing.rs"
JOINING = "crates/bellhop-sync/src/pairing.rs"
RECOVERY = "crates/bellhop-sync/src/recovery.rs"
BELLHOP = "crates/bellhop-sync/src/bellhop.rs"
CONFIG = "crates/bellhop-sync/src/config.rs"
CLIENT = "crates/bellhop-sync/src/client.rs"
TRANSPORT = "crates/bellhop-sync/src/transport.rs"
DOOR = "crates/bellhop-sync/src/door.rs"
FOLDER = "crates/bellhop-sync/src/folder.rs"
EXAMPLE = "crates/bellhop-sync/examples/folder.rs"
RECORDS = "crates/bellhop-sync/src/kv.rs"
KEEP = "crates/bellhop-sync/src/keep.rs"
ERROR = "crates/bellhop-sync/src/error.rs"
KEYS = "crates/bellhop-protocol/src/keys.rs"
FILE = "crates/bellhop-protocol/src/file.rs"
CHANGE = "crates/bellhop-protocol/src/devices.rs"
HTTP = "crates/bellhop-server/src/http.rs"
STORE = "crates/bellhop-server/src/store.rs"
MAIN = "crates/bellhop-server/src/main.rs"
SERVER_DEVICES = "crates/bellhop-server/src/devices.rs"
REMOVALS = "crates/bellhop-server/src/removals.rs"
WIRE = "crates/bellhop-protocol/src/wire.rs"
SERVER_FILES = "crates/bellhop-server/src/files.rs"
SERVER_CONFIG = "crates/bellhop-server/src/config.rs"
SERVER_PURGE = "crates/bellhop-server/src/purge.rs"
TRANSFER = "crates/bellhop-sync/src/files/transfer.rs"
MOVES = "crates/bellhop-sync/src/engine/files.rs"
LARGE = "crates/bellhop-sync/src/folder/large.rs"
LEFT = "crates/bellhop-sync/src/folder/left.rs"
# Where a test is, when it is not a test file of the client.
PLACES = {
    "lib": ("bellhop-protocol", ["--lib"]),
    "files": ("bellhop-server", ["--test", "files"]),
    "secrets": ("bellhop-server", ["--test", "secrets"]),
    "server lib": ("bellhop-server", ["--lib"]),
    "postgres": ("bellhop-server", ["--test", "postgres"]),
    "conformance": ("bellhop-server", ["--test", "conformance"]),
    "records": ("bellhop-sync", ["--test", "records"]),
    "transfers": ("bellhop-sync", ["--test", "transfers"]),
    "files lib": ("bellhop-sync", ["--lib"]),
    "sync lib": ("bellhop-sync", ["--lib"]),
}

# Name, file, code, replacement, and the test that must notice.
RULES = [
    ("version check", ACCEPT, "write.base != stored", "false", "interleavings"),
    (
        "write id in the version check",
        ACCEPT,
        "write.base != stored",
        "write.base.map(|v| v.seq) != stored.map(|v| v.seq)",
        "lib",
    ),
    ("batches in order", ACCEPT, "batch.previous == last.map(|last| last.id)", "true", "lib"),
    (
        "retry id",
        ENGINE,
        "Some(last)) if last.id == batch.id =>",
        "Some(last)) if last.id == batch.id && last.results.is_empty() =>",
        "cases",
    ),
    (
        "local hash check",
        ENGINE,
        "known.is_none_or(|held| ours.0 != held.mark);",
        "known.is_none();",
        "interleavings",
    ),
    (
        "expected hash when the app writes",
        "crates/bellhop-sync/tests/common/mod.rs",
        "self.hash(content)) != expected",
        "self.hash(content)) != expected && false",
        "interleavings",
    ),
    ("a version counts only among those of its author", HISTORY, "seen == author && newest", "newest", "cases"),
    ("each state file is an author of its own", STATE, "SET author = randomblob(16)", "SET author = zeroblob(16)", "cases"),
    ("a device whose state file went back is another author", STATE, "SET author = randomblob(16)", "SET author = CASE WHEN generation IS NULL THEN randomblob(16) ELSE author END", "cases"),
    ("an edit has seen what was sent before it", ENGINE, "history.joined(&sent).edited", "history.edited", "cases"),
    ("a repair does not replace what was sent", STATE, "AND write_id = ?4)", "AND write_id = ?4 AND false)", "cases"),
    ("a claim on what this device wrote makes it another author", ENGINE, "seen.0 == author && seen.1 >= revision", "false && seen.0 == author && seen.1 >= revision", "cases"),
    ("a history has a limit", ENVELOPE, "if !(1..=MOST_AUTHORS).contains(&count) {", "if count == 0 {", "cases"),
    ("nobody writes a history above the limit", ENGINE, "note.history.latest()", "note.history.clone()", "cases"),
    ("a device remembers what it leaves out", ENGINE, "joined(&sent).edited(self.state.progress()?.next)", "joined(&sent).edited(self.state.progress()?.next).latest()", "cases"),
    ("a long history forgets the oldest first", HISTORY, "seen.sort_by_key(|(_, (at, _))| *at);", "", "cases"),
    ("a row has the limit of the app", ENGINE, "|| row.ciphertext.0.len() > most;", ";", "cases"),
    ("a row is read before it takes up room", ENGINE, "if !is_too_large && Payload::open(&self.keys, &place, &row.ciphertext).is_ok() {", "if !is_too_large {", "devices"),
    ("a row that was left out is too large", ENGINE, "row.left_out.is_some() || row", "row", "cases"),
    ("a row that was left out keeps the hash of the server", ENGINE, "(row.left_out).unwrap_or_else(||", "None.unwrap_or_else(||", "devices"),
    ("a row is there or left out", ENGINE, "|| stuck || page.rows.iter().any(both)", "|| stuck || (false && page.rows.iter().any(both))", "cases"),
    ("a row that is too large is noted for the next sync", ENGINE, "change.too_large(of, unreadable)?;", "", "cases"),
    ("a listing keeps no old note of a row", STATE, "self.0.execute(\"DELETE FROM too_large\", [])?;", "", "cases"),
    ("an app that takes more asks again", ENGINE, "|| !follows || grew", "|| !follows || (false && grew)", "cases"),
    ("a device takes only what it can", ENGINE, "bytes: self.config.page_bytes(),", "bytes: u64::MAX,", "cases"),
    ("a page has room for the largest record", CONFIG, ".saturating_mul(2).saturating_add(1500)", ".saturating_add(0)", "sync lib"),
    ("a time to wait has an end", ERROR, "Some((*wait).clamp(Duration::from_secs(1), Duration::from_hours(24)))", "Some(*wait)", "sync lib"),
    ("rows that are too large have an end", ENGINE, "too_large.count() > MOST_TOO_LARGE", "false", "devices"),
    ("old notes of rows that are too large stop no sync", ENGINE, "                if self.listed_again {\n                    return Err", "                if true {\n                    return Err", "devices"),
    ("a row that is too large is no late one after a removal", ENGINE, "            .chain(unreadable)\n", "", "devices"),
    ("a new listing for larger rows keeps the last batch", ENGINE, "if restored || !follows {\n                    change.follow", "if true {\n                    change.follow", "cases"),
    ("the old device sleeps no longer than its account", JOINING, "self.connection.door.look().is_ok()\n", "true\n", "waits"),
    ("the new device sleeps no longer than its beginning", BELLHOP, "self.0.keychain.beginning() == beginning && self.known()", "self.known()", "waits"),
    ("the old device waits as long as a busy server says", JOINING, "busy.unwrap_or(PAUSE)", "PAUSE", "waits"),
    ("the new device waits as long as a busy server says", BELLHOP, "pause = error.retry_after().unwrap_or(PAUSE);", "let _ = &mut pause;", "waits"),
    ("a wait beyond the end of the code is an error", JOINING, "busy.unwrap_or_default()", "Duration::ZERO", "waits"),
    ("only the server says how long to wait", TRANSPORT, 'None => CallError::Network(format!("status {status}").into()),', "None => CallError::RateLimited(wait(&head.headers)),", "sync lib"),
    ("a page fits the device", STORE, " AND sends <= $5", "", "conformance"),
    ("a page reads only so much", STORE, "reads <= $4 AND ", "", "conformance"),
    ("a page always has a row", STORE, "number = 1 OR ", "false OR ", "conformance"),
    ("the server hashes what it leaves out", STORE, "substring(int8send(key_epoch) FROM 5)", "int8send(key_epoch)", "conformance"),
    ("an unreadable confirmation confirms nothing", ENGINE, "if self.unreadable.contains_key(&(collection, record)) {", "if false {", "devices"),
    ("a page starts after the cursor", ENGINE, "page.next != read || behind", "page.next != read || (false && behind)", "cases"),
    ("an unreadable row is read again", STATE, "row_seq = 0, row_write_id = write_id", "row_seq = row_seq", "cases"),
    ("an unreadable row still waits", ENGINE, ".chain((self.unreadable.keys()).filter_map(|of| (of.0 == id).then_some(of.1)))", "", "cases"),
    ("no batch gets the revision of another", STATE, ", revision = revision + 1", "", "cases"),
    ("a full listing checks the sum as well", ENGINE, "if !self.report.unfinished || self.listed_again {", "if !self.report.unfinished || self.listed_again || progress.listing {", "cases"),
    ("the encryption covers the file of a record", ENVELOPE, "data.extend(optional(place.file_id.map(|id| id.0)));", "", "lib"),
    ("a record names its own file", ENVELOPE, "place.file_id != payload.body.file_id()", "payload.body.file_id().is_none()", "lib"),
    ("a content names no file", ENVELOPE, "place.file_id != payload.body.file_id()", "payload.body.file_id().is_some_and(|it| Some(it) != place.file_id)", "lib"),
    ("a part of a file has the hash in its record", FILE, "PartHash::of(sealed) != *self.parts.get(at)?", "self.parts.get(at).is_none()", "lib"),
    ("a part of a file has the length that the record says", FILE, "sealed.len() != size", "false", "lib"),
    ("a size that is not padded is refused", FILE, "if padded.0 == size {", "if true {", "lib"),
    ("the last part of a file is marked", FILE, "size.parts()? == index + 1", "false", "lib"),
    ("a part of a file is bound to the file and the account", FILE, "&account.0, &self.id.0].concat()", "&[account.0[0] & 0], &[]].concat()", "lib"),
    ("the zeros after a file are zeros", FILE, "zeros.iter().all(|byte| *byte == 0)", "true", "lib"),
    ("nothing follows in a file record", FILE, "rest.0.is_empty().then_some(Self {", "Some(Self {", "lib"),
    ("no file is not a file of zeros", "crates/bellhop-protocol/src/ids.rs", "bytes[0] = 1;", "", "lib"),
    ("a server refuses a file that it does not have", ACCEPT, "!files.contains(&file)", "false && !files.contains(&file)", "cases"),
    ("a record names only a file that is all there", SERVER_FILES, "AND id = ANY($2) AND finished_at IS NOT NULL", "AND id = ANY($2)", "files"),
    ("a large request is read before its answer", HTTP, "if length >= self.refused_request_bytes {", "if true {", "postgres"),
    ("a large request is not read for ever", HTTP, "if length >= self.refused_request_bytes {", "if false {", "postgres"),
    ("a file is finished when the store has all parts", SERVER_FILES, "if !known.size.missing(&there.parts).is_empty() {", "if false {", "files"),
    ("a link for an upload has one length", SERVER_FILES, "in hash.headers(size)", "in hash.headers(size).into_iter().skip(1)", "files"),
    ("nobody gets a file that is not all there", SERVER_FILES, "FileCall::Download { parts, .. } if known.finished", "FileCall::Download { parts, .. } if true", "files"),
    ("nothing is written over a finished file", SERVER_FILES, "FileCall::Upload { .. } if known.finished", "FileCall::Upload { .. } if false", "files"),
    ("an upload has some days", SERVER_FILES, "FileCall::Upload { parts, .. } if known.open", "FileCall::Upload { parts, .. } if true", "files"),
    ("a file keeps its size", SERVER_FILES, "if known.size != size {", "if false {", "files"),
    ("a file has a largest size", SERVER_FILES, "if is_new && size.bytes() > self.files()?.config.file_bytes {", "if false {", "files"),
    ("a file that the server has taken before comes again", SERVER_FILES, "let is_new = known.is_none() && (few", "let is_new = (few", "files"),
    ("a large file is taken only when it is all there", SERVER_FILES, "(few || !size.missing(there).is_empty())", "few", "files"),
    ("the server knows how long its links work", SERVER_FILES, "clock_timestamp() + make", "now() + make", "files"),
    ("a file that a record holds is not free", SERVER_FILES, "WHEN EXISTS (SELECT FROM records WHERE account_id = $1 AND file_id = files.id)", "WHEN false", "files"),
    ("a file that no record holds is free", SERVER_FILES, "THEN NULL ELSE coalesce(free_since, now()) END", "THEN NULL ELSE NULL::timestamptz END", "files"),
    ("the days of a free file start once", SERVER_FILES, "coalesce(free_since, now())", "now()", "files"),
    ("a file belongs to one account", SERVER_FILES, "FROM files WHERE account_id = $1 AND id = $2", "FROM files WHERE $1 <> ''::bytea AND id = $2", "files"),
    ("a list of parts is read to its end", SERVER_FILES, "if next.is_none() {", "if true {", "files"),
    ("a free file has some days", SERVER_PURGE, "ELSE free_since < now() - make_interval(days => $2::int) END", "ELSE free_since IS NOT NULL END", "files"),
    ("an upload that nobody finished has some days", SERVER_PURGE, "THEN created_at < now() - make_interval(days => $1::int)", "THEN true", "files"),
    ("no file leaves before its last link has ended", SERVER_PURGE, "WHEN links_until > now() - interval '1 day' THEN false", "WHEN false THEN false", "files"),
    ("a file stays an hour after a purge that broke off", SERVER_PURGE, "THEN deleting_since < now() - interval '1 hour'", "THEN true", "files"),
    ("a restore keeps the mark of a purge that broke off", "crates/bellhop-server/src/store.rs", "WHERE deleting_since IS NULL AND (free_since IS NOT NULL OR", "WHERE (free_since IS NOT NULL OR", "files"),
    ("the id of an old mark is free again", SERVER_PURGE, "forget_marks_from_before_a_restore(&mut alone).await?;", "", "files"),
    ("a mark from before a restore deletes nothing", SERVER_PURGE, "AND deleting_since > (SELECT coalesce(restored_at, '-infinity') FROM server)", "", "files"),
    ("an upload that is all there counts as finished", SERVER_PURGE, "parts.is_some_and(|parts| size.missing(parts).is_empty())", "false", "files"),
    ("a purge without its lock deletes nothing", SERVER_PURGE, "let mut tx = alone.begin().await?;\n            lock(&mut tx, &account.0).await?;\n            // The device", "let mut other = self.pool.acquire().await?;\n            let mut tx = other.begin().await?;\n            lock(&mut tx, &account.0).await?;\n            // The device", "files"),
    ("a restore forgets files that a purge can have deleted", "crates/bellhop-server/src/store.rs", "free_since IS NOT NULL OR finished_at IS NULL\n", "false AND finished_at IS NULL\n", "files"),
    ("one purge runs at a time", SERVER_PURGE, "SELECT pg_try_advisory_lock('files'::regclass::oid::bigint)", "SELECT true", "files"),
    ("a restore does not end during a purge", "crates/bellhop-server/src/store.rs", "let alone = self.alone().await?;", "let alone = self.pool.acquire().await?.detach();", "files"),
    ("what the store had finishes only the upload from then", SERVER_FILES, "AND created_at <= $3::timestamptz", "AND $3::text IS NOT NULL", "files"),
    ("a file that the database does not know waits too", SERVER_PURGE, "let old = !waits && ", "let old = ", "files"),
    ("files of a deleted account leave at once", SERVER_PURGE, "old || gone.contains(&account)", "old", "files"),
    ("only files of deleted accounts leave at once", SERVER_PURGE, "old || gone.contains(&account)", "true", "files"),
    ("no record names a file that is being deleted", SERVER_FILES, " AND deleting_since IS NULL", "", "files"),
    ("no device uploads to a file that is being deleted", SERVER_FILES, "if row.try_get(\"deleting\")? {", "if false {", "files"),
    ("an account has room for so many files", SERVER_FILES, "(\"used\", config.account_file_bytes),", "", "files"),
    ("deleted files take room until they are gone", SERVER_FILES, "(\"stored\", config.account_stored_bytes),", "", "files"),
    ("a file that no record names yet takes room", SERVER_FILES, "(free_since > finished_at) IS NOT TRUE", "free_since IS NULL", "files"),
    ("a lost file takes no room", SERVER_FILES, "AND (finished_at IS NOT NULL OR links_until + interval '1 day' > created_at)", "", "files"),
    ("a file that lost a part keeps its room", SERVER_FILES, "CASE WHEN $5 THEN", "CASE WHEN $5 AND false THEN", "files"),
    ("a file that lost every part gives its room back", SERVER_FILES, "CASE WHEN $5 THEN", "CASE WHEN $5 OR true THEN", "files"),
    ("a loss does not make a link end earlier", SERVER_FILES, "greatest(links_until, clock_timestamp()) ELSE", "clock_timestamp() ELSE", "files"),
    ("a link from before the loss still counts", SERVER_FILES, "ELSE links_until END", "ELSE NULL END", "files"),
    ("a lost file has its days after its last record", SERVER_PURGE, "WHEN finished_at IS NULL AND free_since IS NULL THEN", "WHEN finished_at IS NULL THEN", "files"),
    ("a file takes room while a part can arrive", SERVER_FILES, "links_until + interval '1 day' > created_at", "links_until > created_at", "files"),
    ("the time of the look at the store counts", SERVER_FILES, "greatest(created_at, $3::timestamptz)", "greatest(now(), $3::timestamptz)", "files"),
    ("an upload needs room also after a purge", SERVER_FILES, "self.check_room(tx, session, (file, known.size)).await?;", "", "files"),
    ("a file that is all there needs no room", SERVER_FILES, "if !missing.is_empty() {\n                self", "if true {\n                self", "files"),
    ("a server without files does not know their calls", "crates/bellhop-server/src/store.rs", "self.files()?;\n            call.check()?;", "call.check()?;", "files"),
    ("nobody gets the id of a deleted account", "crates/bellhop-server/src/store.rs", " || self.is_deleted(&mut tx, new.account).await?", "", "files"),
    ("a record goes on without a lost file", ENGINE, ".filter(|file| !self.lost.contains(file));", ";", "cases"),
    ("a lost file is asked for again", ENGINE, "_ if (held.file_not_on_server()).is_some_and(", "_ if false && (held.file_not_on_server()).is_some_and(", "transfers"),
    ("an edit names the file of its content", ENGINE, "let file_id = (payload.body.file_id())", "let file_id = (payload.body.file_id()).filter(|_| !matches!(draft.job, Job::Edit(_)))", "records"),
    ("a file that was missing does not replace one that is there", ENGINE, "|| match known.filter(|_| is_missing) {", "|| match known.filter(|_| false) {", "cases"),
    ("two missing files do not go back and forth", ENGINE, "Some(held) => is_better(held) || self.is_back(id, held, remote)?,", "Some(_) => true,", "cases"),
    ("each report names a record without room", ENGINE, "            self.report.no_room.push(name.clone());\n", "            let _ = &name;\n", "cases"),
    ("each report names a record that cannot be read", ENGINE, "has => self.fails(collection, &name, why, has.flatten()),", "_ => drop(why),", "cases"),
    ("a deletion leaves the last name of a file", ENGINE, "Body::Deleted(_) if self.is_last_name(id, row, local)? =>", "Body::Deleted(_) if false && self.is_last_name(id, row, local)? =>", "cases"),
    ("a copy can go when the edit is there", ENGINE, "had_it && !is_elsewhere(local, row.record, Some(ours))", "had_it", "cases"),
    ("a config that cannot work is refused", "crates/bellhop-sync/src/bellhop.rs", "        config.check()?;\n", "", "config"),
    ("no file record comes into a collection without files", ENGINE, "if matches!(body, Body::File(_)) && !collection.takes_files() {", "if false && !collection.takes_files() {", "cases"),
    ("a note and a file are not merged", ENGINE, "is_large || is_file(&content) || is_file(remote);", "is_large;", "cases"),
    ("the same content in another file goes up", ENGINE, "if what != held.what() =>", "if what.0 != held.mark =>", "transfers"),
    ("the same content in another file comes in", ENGINE, "ours == theirs\n", "same\n", "cases"),
    ("a repair brings back no deleted file", ENGINE, "false => known.is_some_and(|held| held.mark == theirs.0),", "false => known.is_some_and(|held| held.what() == theirs),", "cases"),
    ("a file that both had stays when the new one is missing", ENGINE, " || held.file_id.is_some();", ";", "cases"),
    ("a note stays when a file with its bytes is missing", ENGINE, "|| ours.1.is_none() ||", "||", "cases"),
    ("a copy relies on no missing file", ENGINE, "(there.file == theirs || there.is_new())", "true", "cases"),
    ("a deletion from before the edit leaves the last name", ENGINE, "Some(ours) || is_later\n", "Some(ours)\n", "cases"),
    ("a write that comes back still knows the file that it let go of", ENGINE, "                next.let_go = held.let_go;\n", "", "cases"),
    ("a later deletion of a copy counts", ENGINE, "Some(ours) || is_later\n", "Some(ours) || is_later || true\n", "cases"),
    ("a new device takes the file that the server has", ENGINE, "None => is_missing,", "None => true,", "cases"),
    ("a deletion that waits leaves the last name", ENGINE, "if !self.keep_last_name(collection, record, body, local)? {", "if false {", "cases"),
    ("only the last name of a file comes back", ENGINE, "deleted.filter(|_| !is_elsewhere(local, record, file))", "deleted", "cases"),
    ("an edit waits until the last name is back", ENGINE, "        Ok(is_kept)\n", "        Ok(true)\n", "cases"),
    ("a deletion that has just gone out leaves the last name", ENGINE, "&& (it.file == file || is_later)", "&& it.file == file", "cases"),
    ("a file store that cannot answer decides nothing", ENGINE, "Err(Cause::Call(CallError::Refused(Refusal::BadRequest))) =>", "Err(Cause::Call(CallError::Refused(_))) =>", "transfers"),
    ("a file that is back stays", ENGINE, "is_better(held) || self.is_back(id, held, remote)?", "is_better(held)", "transfers"),
    ("two files that are back do not go back and forth", ENGINE, " && !self.is_whole(theirs)?)", ")", "transfers"),
    ("a file that only the store still has comes back", MOVES, "Body::File(record) if self.is_whole(body)? =>", "Body::File(record) if false && self.is_whole(body)? =>", "large"),
    ("a file has the hash of its content", "crates/bellhop-protocol/src/envelope.rs", "Self::File(record) => Some(record.content),", "Self::File(record) => Some(ContentHash::of(&record.encode())),", "cases"),
    ("an entry can be opened again", "crates/bellhop-sync/src/files/entry.rs", "    FileRecord::decode(&plain)?;\n    let nonce", "    let nonce", "records"),
    ("a part leaves only with the hash of its record", TRANSFER, "sealed.filter(right)", "sealed.filter(|part| right(part) || true)", "transfers"),
    ("a file of another account takes no room", TRANSFER, "        self.part(record, path, 0)?;\n", "", "transfers"),
    ("a check sees a part that is lost since the file was finished", "crates/bellhop-sync/src/testing.rs", "json(generation, epoch, size.is_whole(&there))", "json(generation, epoch, size.is_whole(&there) || account.files.get(file).is_some_and(|it| it.finished))", "transfers"),
    ("the server looks for the parts of a finished file", "crates/bellhop-server/src/files.rs", "Ok(size.is_whole(&there.parts))", "Ok(size.is_whole(&there.parts) || !there.parts.is_empty() || self.known(tx, session, file).await?.is_some_and(|it| it.finished))", "files"),
    ("a file has more days while a check needs it", SERVER_FILES, "again.execute(tx).await?;\n            return Ok(());", "drop(again);\n            return Ok(());", "files"),
    ("a file that nobody has keeps no other lost one from the list", SERVER_FILES, "ORDER BY random() LIMIT 100", "ORDER BY file_id LIMIT 100", "files"),
    ("a list from before the last part loses no file", SERVER_FILES, "AND finished_at < $3::timestamptz AND $4", "AND $3::text IS NOT NULL AND $4", "files"),
    ("a file is lost only when a part is gone", SERVER_FILES, ".bind(!missing.is_empty())", ".bind(true)", "files"),
    ("a redirect of the store is no empty list", SERVER_FILES, "ensure!(answer.status() == 200, \"status {}\", answer.status());", "", "files"),
    ("a lost file that comes again has no last day", SERVER_FILES, "note_holds(tx, session.account, &[file.0.to_vec()]).await\n", "Ok(())\n", "files"),
    ("a purge deletes no part of a lost file", SERVER_PURGE, "AND NOT EXISTS (SELECT FROM records WHERE account_id = $3 AND file_id = $4)", "", "files"),
    ("a purge that finds a lost file again keeps it", SERVER_PURGE, "                note_holds(&mut tx, account, &[file.0.to_vec()]).await?;\n", "", "files"),
    ("each device hears of a lost file", ENGINE, "        self.lost.extend(answer.value.lost_files);\n", "", "large"),
    ("a device without the file names a lost one again", ENGINE, "if held.file.is_some_and(|it| self.lost.contains(&it)) {", "if held.file_not_on_server().is_some_and(|it| self.lost.contains(&it)) {", "large"),
    ("a file that a record let go of gets no more days", SERVER_FILES, " AND free_since = finished_at\"", "\"", "files"),
    ("a wrong part that the store keeps ends the upload", TRANSFER, "Refusal::Unfinished", "Refusal::BadRequest", "transfers"),
    ("a server asks only for parts of the file", TRANSFER, "missing.iter().all(known)", "missing.iter().all(|part| known(part) || true)", "transfers"),
    ("a server gives a link for each part of an upload", TRANSFER, "links.is_empty() || links.len() == parts.len()", "true", "transfers"),
    ("a server gives a link for each part of a download", TRANSFER, "links.len() != asked.len()", "false", "transfers"),
    ("a link does not go over plain HTTP", TRANSPORT, 'if !link.starts_with("https://")', 'if !link.starts_with("http")', "sync lib"),
    ("a far server cannot name this computer", TRANSPORT, 'self.server.starts_with("http://") && link', 'link', "sync lib"),
    ("a store cannot send a device elsewhere", CLIENT, ".max_redirects(0)", ".max_redirects(5)", "sync lib"),
    ("an answer is read up to the size of a part", TRANSPORT, "body.take(most as u64)", "body.take(u64::MAX)", "sync lib"),
    ("a call names each part of a file once", WIRE, "a.0 < b.0", "a.0 <= b.0", "lib"),
    ("a repair keeps the file of a record", ENGINE, "let file_id = (payload.body.file_id())", "let file_id = (payload.body.file_id()).filter(|_| !matches!(draft.job, Job::Repair))", "cases"),
    ("a refused record waits for the next sync", ENGINE, "if self.refused.contains(&(draft.collection, draft.record)) {", "if false {", "cases"),
    ("to encrypt again is not an edit", ENGINE, "write_id = held.write_id;", "if !held.repair { payload.history = note.history.clone(); }\n                write_id = held.write_id;", "devices"),
    ("a device that knows other rows than the server lists all", ENGINE, "self.report.unfinished = sum != page.sum;", "self.report.unfinished = false && sum != page.sum;", "cases"),
    ("a row that got another number counts as another row", WIRE, "[&row.seq.to_be_bytes()[..], &row.write_id.0]", "[&[0; 8][..], &row.write_id.0]", "cases"),
    ("a write that never arrived makes no row a lie", ENGINE, "payload.repair || held.unanswered;", "payload.repair;", "cases"),
    ("a write that another device put back counts as done", ENGINE, "if row.write_id == write.write_id => {", "if false => {", "cases"),
    ("a write without an answer counts as done", ENGINE, "for (write, note) in &dropped {", "for (write, note) in dropped.iter().take(0) {", "cases"),
    ("a version without room holds up no edit", ENGINE, "(held.repair || old_key) && !unrepaired", "(held.repair || old_key)", "devices"),
    ("a sender without room for a repair confirms nothing", ENGINE, "let waits = stuck ||", "let waits =", "devices"),
    ("a new key hides no deletion from the question", ENGINE, "if gone && !receives {", "if matches!(job, Job::Delete(_)) {", "devices"),
    ("refused rows count with their own epoch", ENGINE, "epochs.extend((self.unreadable", "let _: () = drop((self.unreadable", "devices"),
    ("new generation starts a new listing", ENGINE, "progress.generation != Some(self.generation)", "progress.generation.is_none()", "interleavings"),
    (
        "missing rows are uploaded again",
        STATE,
        "row_write_id = NULL, repair = max(repair, 1) WHERE",
        "row_write_id = NULL WHERE",
        "interleavings",
    ),
    ("repairs go before waiting edits", ENGINE, "_ if (held.repair || old_key)", "_ if ((held.repair && what == held.what()) || old_key)", "cases"),
    ("a new key goes before waiting edits", ENGINE, "_ if (held.repair || old_key)", "_ if (held.repair || (old_key && what == held.what()))", "devices"),
    ("a receiver encrypts again what it has", ENGINE, "!receives || (!held.repair", "!receives || (false && !held.repair", "devices"),
    ("a receiver puts no version back", ENGINE, "(!held.repair && matches", "(matches", "devices"),
    ("one id has one content", ENGINE, "&& (next.what(), next.deleted) == (held.what(), held.deleted);", ";", "devices"),
    ("a late version of one id is the same in all", ENGINE, "if !(same && late) {", "if true {", "devices"),
    ("a large part of a collection waits for a yes", ENGINE, "&& count * 100 <= of * usize::from(self.config.delete_pause_percent))", ")", "cases"),
    ("nothing late replaces a version", ENGINE, "_ if late => {", "_ if false => {", "devices"),
    ("nothing late is new", ENGINE, "if late && held.is_none() {", "if false {", "devices"),
    ("a late row holds up no note of the user", ENGINE, ".filter(|record| !self.late.contains_key(&(id, *record)))", "", "devices"),
    ("a note goes over a late row", ENGINE, "None => self.late.get(&of).copied(),", "None => None,", "devices"),
    ("only another key makes a row late", ENGINE, "|| key(settled).is_none_or(|it| key(key_epoch) == Some(it))", "", "devices"),
    ("what waits since before a removal is not late", ENGINE, "self.state.left_over(id, of)? != hash", "true", "devices"),
    ("what waits is that very row", ENGINE, "self.state.left_over(id, of)? != hash", "self.state.left_over(id, of)?.is_none()", "devices"),
    ("a false epoch opens no door", WIRE, "Sha256::new().chain_update(key_epoch.to_be_bytes())", "Sha256::new()", "devices"),
    ("a refused row is none that waits", ENGINE, "if !self.is_late(id, record, key_epoch)?", "if true", "devices"),
    ("a late version with the same text is not taken", ENGINE, "if ended && !late && next.what()", "if ended && next.what()", "devices"),
    ("a row that is too large still waits", ENGINE, ".chain(unreadable)", "", "devices"),
    ("a late confirmation counts for nothing", ENGINE, "&& !self.is_late(collection, record, row.key_epoch)?", "", "devices"),
    ("an edit wins over a deletion", ENGINE, "if edited && (known.is_some() || ours.0", "if edited && (known.is_none() && ours.0", "interleavings"),
    ("the marker's hash", ENGINE, "|| ours.0 != Some(*mark))", ")", "interleavings"),
    ("receivers wait for the sender", ENGINE, "&& !self.confirmed(id)? {\n            self.report", "&& false {\n            self.report", "cases"),
    ("a conflict that this device ended before is one again", ENGINE, "if late || !(ended && both && ours.0.is_some() && ours == held.what()) {", "if true {", "cases"),
    ("equal versions are not put back in turns", ENGINE, "if ended && !late && next.what() == held.what() {", "if false {", "cases"),
    ("an older version is put back over an equal one", ENGINE, "if ended && !late && next.what() == held.what() {", "if next.what() == held.what() {", "cases"),
    ("a version that has seen the row is put back", ENGINE, "if late || !(ended && both", "if !(both", "cases"),
    ("a receiver never goes back to a version it knows", ENGINE, "if late || !(ended && both", "if !(ended", "cases"),
    ("a version that the app has not is put back", ENGINE, "&& ours.0.is_some() && ours == held.what())", "&& ours == held.what())", "cases"),
    ("a version with an edit on top is put back", ENGINE, "&& ours.0.is_some() && ours == held.what())", "&& ours.0.is_some())", "cases"),
    ("a conflict finds its copy again", ENGINE, "if there.hash == hash && (there.file", "if false && there.hash == hash && (there.file", "cases"),
    ("a copy whose name is taken gets another", ENGINE, "                    Copy::Here\n                } else {\n                    Copy::Taken", "                    Copy::Here\n                } else {\n                    Copy::Free", "cases"),
    ("a copy can take a deleted name", ENGINE, "self.state.held(id, copy_id)?.filter(|held| !held.deleted)", "self.state.held(id, copy_id)?", "cases"),
    ("a copy replaces no lost record", ENGINE, "Some(held) if held.what() != what => Copy::Taken,", "Some(held) if false && held.what() != what => Copy::Taken,", "cases"),
    ("a lost copy is not made twice", ENGINE, "Some(held) if held.what() != what => Copy::Taken,", "Some(_) => Copy::Taken,", "cases"),
    ("a waiting version of a name takes it", ENGINE, "Body::Content(_) | Body::File(_) => return Ok(Copy::Taken),", "Body::Content(_) | Body::File(_) => {}", "cases"),
    ("a copy leaves a name with the same bytes that are no file", ENGINE, "there if (there.hash(), there.file_id()) == (Some(hash), theirs) =>", "there if there.hash() == Some(hash) =>", "cases"),
    ("a waiting deletion of a copy goes first", ENGINE, "_ => return Ok(Copy::Waits),", "_ => {}", "cases"),
    ("a copy waits for its conflict", ENGINE, "self.unsettled.insert(copy_id, record);", "", "cases"),
    ("a copy with a later name is found again", ENGINE, "best = Some((found, copy, content));", "best = Some((found, copy, content)); break;", "cases"),
    ("a lost copy comes before a free name", ENGINE, "_ => Copy::Lost,", "_ => Copy::Free,", "cases"),
    ("a copy goes up once its conflict is settled", ENGINE, "self.unsettled.retain(|_, conflict| *conflict != record);", "", "cases"),
    ("the copy that is there comes before a lost one", ENGINE, "    Here,\n    /// The copy was there, and the app has lost it.\n    Lost,", "    Lost,\n    Here,", "cases"),
    ("each device makes a copy of its own", ENGINE, "let device = self.connection.access().id;", "let device = bellhop_protocol::ids::DeviceId([0; 16]);", "cases"),
    ("the number of a conflict is the same after a restore", ENGINE, "let version = row.write_id;\n", "let version = bellhop_protocol::ids::WriteId::random();\n", "cases"),
    ("a deletion that is taken back during a sync is not sent", ENGINE, "        if collection.edits() != edits {\n            batch.retain", "        if false {\n            batch.retain", "folder"),
    ("a yes counts once", ENGINE, "self.released.remove(&(id, outgoing, record));", "let _ = (id, outgoing, record);", "cases"),
    ("the encryption covers the number of the format", ENVELOPE, "let mut data = vec![layout];", "let mut data = Vec::new();\n    let _ = layout;", "lib"),
    ("what a server on the way says is no refusal", TRANSPORT, "status.is_client_error() && is_name(it)", "status.is_client_error()", "sync lib"),
    ("an error of the server is no refusal", TRANSPORT, "status.is_client_error() && is_name(it)", "is_name(it)", "sync lib"),
    ("a call of another protocol is refused", "crates/bellhop-protocol/src/wire.rs", "} else if protocol != PROTOCOL {", "} else if protocol.is_empty() {", "lib"),
    ("an account key makes no proof itself", KEYS, 'Some(account_key.derive(&self.account.0, label!("bundle-proof-key")))', "Some(account_key.clone())", "lib"),
    ("the digits have their own key", PAIRING, '(self.secret).derive(&self.pairing.0, label!("pairing-digits-key"))', "&self.secret", "lib"),
    ("a message has one way to write it", BUNDLE, "Ok(again) if again[..] == *plain =>", "Ok(_) =>", "lib"),
    ("a bundle needs a proof", BUNDLE, "if !proof.is_some_and(", "if false && !proof.is_some_and(", "devices"),
    ("whoever leaves does not know the new key", ACCESS, "Some(key) if all_stay && !new_words =>", "Some(key) if !new_words || all_stay =>", "devices"),
    ("a device that only the server knows gets nothing", ACCESS, ".filter(|id| !stays(id))", ".filter(|id| !stays(id) && change.remove.contains(id))", "devices"),
    ("the old words stay until the new ones are typed back", DEVICES, "if !shown.new.confirmed_by(typed) {", "if false && !shown.new.confirmed_by(typed) {", "devices"),
    ("no account begins after your user has stopped", BELLHOP, "        Ok(self.create_with(asked, server, invite, new.words(), Keys::random())?)", "        let asked = asked.max(self.asked());\n        Ok(self.create_with(asked, server, invite, new.words(), Keys::random())?)", "words"),
    ("the first paper is checked too", BELLHOP, "if !new.confirmed_by(typed) {", "if false && !new.confirmed_by(typed) {", "words"),
    ("the first words that were sent are shown to nobody again", BELLHOP, "Some(first) if stays || first.account.is_none() => first,", "Some(first) => first,", "words"),
    ("a page with first words ends the setup of before", BELLHOP, "(first.account).is_none_or(|account| account == access.bundle.keys.account)\n            }\n            _ => false,", "(first.account).is_none_or(|account| account == access.bundle.keys.account)\n            }\n            _ => true,", "words"),
    ("a creation that waits for the words can be cancelled", BELLHOP, "        let asked = self.asked();\n        let new = self.first_words().as_ref().map(|it| it.new.clone());\n", "        let new = self.first_words().as_ref().map(|it| it.new.clone());\n        let asked = self.asked();\n", "words"),
    ("the first words go when their account is on", BELLHOP, "        self.forget_sent_words();\n        now.setup", "        now.setup", "words"),
    ("the first words stay while their account is made", BELLHOP, "(first.account).is_none_or(|account| account == access.bundle.keys.account)", "false && access.bundle.keys.account == access.bundle.keys.account", "words"),
    ("the first words stay only for the account that sent them first", BELLHOP, "(first.account).is_none_or(|account| account == access.bundle.keys.account)", "true || first.account == Some(access.bundle.keys.account)", "words"),
    ("the page with the first words ends what waits for its turn", DOOR, "        self.ends.fetch_add(1, Ordering::Relaxed);\n        if item.is_some_and(|item| stays(&item)) {\n            return Ok(true);\n        }\n", "        if item.is_some_and(|item| stays(&item)) {\n            return Ok(true);\n        }\n        self.ends.fetch_add(1, Ordering::Relaxed);\n", "helpers"),
    ("first words that an account has are shown to nobody again", BELLHOP, "            self.forget_sent_words();\n", "", "words"),
    ("words that were only shown outlive another account", BELLHOP, "self.first_words().take_if(|first| first.account.is_some());", "*self.first_words() = None;", "words"),
    ("new words never have the code of a known paper", ACCESS, "&& taken.contains(&new.words().short_id())", "&& false && taken.contains(&new.words().short_id())", "words"),
    ("new words shut the old ones out", ACCESS, "(new_words && member.recovery.is_some())", "(false && member.recovery.is_some())", "devices"),
    ("new words always come with a new key", ACCESS, "Some(key) if all_stay && !new_words =>", "Some(key) if all_stay =>", "devices"),
    ("a change waits for the user when the devices are others now", ACCESS, "if change.fits.is_some_and(", "if false && change.fits.is_some_and(", "devices"),
    ("words that were changed in part are still exposed", BUNDLE, "new.id == old.id || new.recovery == old.recovery", "new == old", "devices"),
    ("a removal exposes the words", BUNDLE, "self.exposed |= old.exposed || gone;", "self.exposed |= old.exposed;", "devices"),
    ("each device looks for itself who is gone", ACCESS, "opened.follow(&self.bundle);", "", "devices"),
    ("a recovery starts again when the devices have changed", RECOVERY, "bundle.keys.epoch() == epoch", "true", "devices"),
    ("a recovery replaces no other account", RECOVERY, "if has_another_account {", "if false && has_another_account {", "devices"),
    ("a second try keeps the account that is open", BELLHOP, "let opened = self.opened(now, true).inspect_err(|_| now.setup = setup);", "drop(setup);\n        let opened = Ok::<Option<Arc<Account>>, Cause>(None);", "bellhop"),
    ("a recovery is over only when the server knows the device", RECOVERY, "Err(Cause::Call(CallError::Refused(Refusal::Unauthorized))) => {\n                return Err(Cause::Outdated(Seen::Recovery).into());\n            }", "Err(Cause::Call(CallError::Refused(Refusal::Unauthorized))) => {}", "devices"),
    ("a recovery removes every device that is not kept", RECOVERY, "others.filter(|id| !keep.contains(&DeviceId(*id)))", "others.filter(|_| false)", "devices"),
    ("a device that somebody else added is reported", ACCESS, "is_new: !access.known.contains(&member.id)", "is_new: false", "devices"),
    ("words that somebody else replaced are reported", DEVICES, "if !self.known.contains(&id)", "if false && !self.known.contains(&id)", "devices"),
    ("each try puts its id back", ACCESS, "                if access.known.insert(new.id) {", "                if false && access.known.insert(new.id) {", "devices"),
    ("an id that cannot arrive any more goes", ACCESS, "access.known.retain(|id| now.contains(id));", "", "words"),
    ("a second yes notes nothing", ACCESS, "        if used == Some(new) {", "        if false && used == Some(new) {", "words"),
    ("a try is noted before it is sent", ACCESS, "            access.note(new.id);\n", "", "words"),
    ("words that are too late are not noted", ACCESS, "            if is_late {", "            if false && is_late {", "words"),
    ("a new paper is noted while an older one is unsure", ACCESS, "        if is_unsure {", "        if false && is_unsure {", "words"),
    ("words that a removed device could know never count", DEVICES, "self.papers.last() == id.as_ref() && !self.bundle.exposed", "self.papers.last() == id.as_ref()", "words"),
    ("words that a removed device could know are no yes", DEVICES, "let work = shown.is_in_use(bundle) && !bundle.exposed;", "let work = shown.is_in_use(bundle);", "words"),
    ("only the newest paper counts", DEVICES, "self.papers.last() == id.as_ref()", "id.is_some()", "words"),
    ("words from another device make the paper void", DEVICES, "Some(id) if !self.papers.contains(&id) => Some(WrittenWords::DiscardAll)", "Some(id) if false && !self.papers.contains(&id) => Some(WrittenWords::DiscardAll)", "words"),
    ("words replace only those from before them", DEVICES, "self.papers.contains(&words.id)", "self.papers.contains(&words.id) || true", "words"),
    ("words that the list lost are not used again", DEVICES, "self.none_at == Some(bundle.keys.epoch())", "true", "words"),
    ("a late yes keeps the newer try", ACCESS, "!is_used || at + 1 < self.papers.len()", "!is_used", "words"),
    ("a late yes keeps a paper that is void by now", ACCESS, "!is_used || at + 1 < self.papers.len()", "at + 1 < self.papers.len()", "words"),
    ("a yes to other words settles nothing", ACCESS, "None if !is_used => {}", "None if false && !is_used => {}", "words"),
    ("a newer app's account gets no reset", ERROR, "            | Self::NewFormat => return Do::UpdateApp,\n            Self::OldFormat", "            => return Do::UpdateApp,\n            Self::NewFormat | Self::OldFormat", "actions"),
    ("a newer state file gets no reset", ERROR, "StateError::NewerVersion => ErrorAction::UpdateApp", "StateError::NewerVersion => ErrorAction::ResetSync", "actions"),
    ("a folder says what helps with its state file", ERROR, "            Self::Collection(error) if let Some(error) = error.downcast_ref() => {\n                return of_state(error);\n            }\n", "", "large"),
    ("an older state file is not used", STATE, "Ordering::Less => Err(StateError::OlderVersion)", "Ordering::Less => Ok(db)", "actions"),
    ("a newer state file is not used", STATE, "Ordering::Greater => Err(StateError::NewerVersion)", "Ordering::Greater => Ok(db)", "actions"),
    ("a file that was moved goes back from an older state file", "crates/bellhop-sync/src/folder/large.rs", "State::of_any_version(state_file)?", "State::there(state_file)?", "large"),
    ("a removed device is asked before anything", ERROR, "Refusal::Unauthorized => PromptReason::Removed,", "Refusal::Unauthorized => return ErrorAction::ResetSync,", "actions"),
    ("wrong answers bring the new words back", ERROR, "Self::OtherWords => PromptReason::Answers,", "Self::OtherWords => PromptReason::Words,", "actions"),
    ("a new refusal of a large body is an answer", TRANSPORT, "Some(new) => CallError::OtherRefusal(new),", "Some(new) if status != StatusCode::PAYLOAD_TOO_LARGE => CallError::OtherRefusal(new),\n            Some(_) => Refusal::TooLarge.into(),", "sync lib"),
    ("a locked keychain ends no pairing", ERROR, "Self::SecretStore(_) => PromptReason::Storage,", "Self::SecretStore(_) => PromptReason::NewCode,", "actions"),
    ("nobody is removed from an account that is not there", DOOR, "if token.is_none() =>", "if false && token.is_none() =>", "actions"),
    ("a page that is no answer ends no pairing", DOOR, "match error.is_data() {", "match error.is_data() || true {", "actions"),
    ("a changed answer needs a new code", JOINING, "Opening::check(&answer, &self.code).map_err(Cause::Pairing)?", "Opening::check(&answer, &self.code)?", "actions"),
    ("a full disk is no damage", STATE, "code.is_some_and(|code| of_the_disk.contains(&code))", "false", "actions"),
    ("an unsure paper asks the server first", DEVICES, "        if account.connection.words().written == Some(WrittenWords::KeepAll) {", "        if false {", "words"),
    ("your user reads what became of a paper before the next one", ACCESS, "if written.is_some_and(|written| written != WrittenWords::KeepAll) {", "if false && written.is_some_and(|written| written != WrittenWords::KeepAll) {", "words"),
    ("a late yes to void words ends nothing", ACCESS, " || self.words() != *seen {", " {", "words"),
    ("only void words end without the new ones", ACCESS, "seen.written != Some(WrittenWords::DiscardAll) || ", "", "words"),
    ("words are gone after the yes", ACCESS, "self.shown().take_if(|shown| !shown.waits(bundle));", "", "words"),
    ("a numbered list has each number in its place", "crates/bellhop-protocol/src/recovery.rs", "part.parse() == Ok(number)", "part.parse::<usize>().is_ok() || part.parse() == Ok(number)", "lib"),
    ("the new words survive a restore", "crates/bellhop-sync/src/testing.rs", "database.devices.extend(words.iter().cloned());", "let _ = words;", "devices"),
    ("a device with a new name is still the one that was added", ACCESS, "(member.id, member.public_key) == (new.id, new.public_key)", "member == new", "devices"),
    ("a note carries the name of the list", ENGINE, "device: self.connection.access().name(),", "device: self.config.device_name.clone(),", "devices"),
    ("a device never leaves itself out", ACCESS, "if !listed.value.contains(&access.id) {", "if false {", "devices"),
    ("a device without the newest keys makes none", ACCESS, "if own < answer.key_epoch {", "if false && own < answer.key_epoch {", "devices"),
    ("a server that lost the newest keys gets them again", ACCESS, "if forgot_our_keys(own, answer.key_epoch, sent.key_epoch) {", "if false && forgot_our_keys(own, answer.key_epoch, sent.key_epoch) {", "devices"),
    ("newer keys give every record the same id", ACCESS, " || opened.keys.id_key != keys.id_key", "", "devices"),
    ("newer keys give the same ids", ACCESS, "|| opened.keys.id_key != keys.id_key {", "{", "devices"),
    ("records are encrypted again after a removal", ENGINE, "key(held.key_epoch) != key(self.keys.epoch())", "false && key(held.key_epoch) != key(self.keys.epoch())", "devices"),
    ("the code holds the hash of the number", PAIRING, "if opening.commitment() == code.commitment {", "if true || opening.commitment() == code.commitment {", "lib"),
    ("an old handle saves nothing", DOOR, "let store = self.keychain.store();\n        self.look()?;", "let store = self.keychain.store();", "words"),
    ("an old handle sends nothing", DOOR, "self.look()?;\n        let answer = match self.way", "let answer = match self.way", "bellhop"),
    ("a sync ends when it is turned off", ENGINE, "self.connection.door.look()?;", "", "bellhop"),
    ("the recovery words are never stored", RECOVERY, "Connection::new(door.unsaved(),", "Connection::new(door,", "devices"),
    ("a recovery that was forgotten does not come back", RECOVERY, "        door.look()?;\n        if *first", "        let again = Door { beginning: door.keychain.begin(door.keychain.ends())?, ..door.clone() };\n        let door = &again;\n        if *first", "bellhop"),
    ("turning sync off waits for the sync", BELLHOP, "now.close();\n        deleted?;", "deleted?;", "bellhop"),
    ("turning sync off leaves a new account alone", BELLHOP, "if now.beginning >= ended {", "if false && now.beginning >= ended {", "bellhop"),
    ("a new account is saved before the server is asked", BELLHOP, "            self.save(now, door, &item)?;\n", "", "bellhop"),
    ("the same words go on with the same keys", BELLHOP, "if (&*at, words) == (server, hash) =>", "if false && (&*at, words) == (server, hash) =>", "bellhop"),
    ("another server gets other keys", BELLHOP, "if (&*at, words) == (server, hash) =>", "if (&*at, words) == (&*at, hash) =>", "bellhop"),
    ("another beginning ends the account that was begun", DOOR, "if let Some(Item::Creating { .. } | Item::Joining(_)) = item {", "if item.is_none() {", "bellhop"),
    ("a pairing is saved before the server is asked", BELLHOP, "        self.save(&mut now, &door, &Item::Joining(joining.clone()))?;\n", "", "bellhop"),
    ("a code that another device has read is over", JOINING, "if first != self.message {", "if false {", "bellhop"),
    ("a page of a proxy is no yes", BELLHOP, "door.ask::<()>(None, &Call::CreateAccount(new));", "match door.ask::<()>(None, &Call::CreateAccount(new)) {\n            Err(Cause::Call(CallError::Network(why))) if why.to_string().contains(\"no JSON\") => Ok(()),\n            answer => answer.map(drop),\n        };", "bellhop"),
    ("no account is saved without its state file", BELLHOP, "            let state = self.new_state(now, &door)?;\n            self.save(now, &door, &access.item(&door))?;", "            let saved = self.save(now, &door, &access.item(&door));\n            let state = self.new_state(now, &door)?;\n            saved?;", "devices"),
    ("a start after a crash looks by itself", BELLHOP, "if ask && let Err(error) = bellhop.account()", "if false && let Err(error) = bellhop.account()", "status"),
    ("the end is written down before the item goes", DOOR, "        note();\n        (ended,", "        drop(note);\n        (ended,", "helpers"),
    ("a late yes does not say that sync is on", DOOR, "if self.look().is_ok() {\n            note();", "if true {\n            note();", "sync lib"),
    ("a deletion ends only its own account here", DOOR, "if self.beginning() != beginning {", "if false && self.beginning() != beginning {", "helpers"),
    ("the account of another keychain is not deleted", BELLHOP, "if door.current() != *account {", "if false && door.current() != *account {", "helpers"),
    ("a yes to an older account deletes nothing", ACCOUNT, "if paused.account != self.connection.door.current() {", "if false && paused.account != self.connection.door.current() {", "cases"),
    ("a cancel also ends what has only just begun", DOOR, "if self.ends() != ends {", "if false && self.ends() != ends {", "helpers"),
    ("a cancelled recovery does not begin", RECOVERY, "if self.bellhop.cancels() != found.cancels {", "if false && self.bellhop.cancels() != found.cancels {", "helpers"),
    ("an account whose item is gone ends", DOOR, "item.is_none() && self.on.load(Ordering::Relaxed) == self.beginning()", "false", "helpers"),
    ("a late answer is not about the next account", ACCESS, "        self.door.look()?;\n        answer\n", "        answer\n", "actions"),
    ("a late look at an account takes no place", BELLHOP, "if last.0 != number {", "if false && last.0 != number {", "helpers"),
    ("a cancel ends no account", DOOR, "if let Some(Item::On { .. }) = item {\n            return Ok(false);", "if false {\n            return Ok(false);", "helpers"),
    ("a timer does not open a leftover account", BELLHOP, "if !is_leftover && !self.has_file() {", "if false && !is_leftover && !self.has_file() {", "bellhop"),
    ("a pairing asks without the lock", BELLHOP, "        drop(now);\n        let answer = joining.step(&door, cancel);\n        let mut now = self.turn();", "        let answer = joining.step(&door, cancel);", "waits"),
    ("a late answer of a pairing is looked at again", BELLHOP, "        door.look()?;\n        // Another thread was faster, and", "        // Another thread was faster, and", "waits"),
    ("a late look at a finished pairing finds the account", BELLHOP, "if now.account.is_some() {\n            return Ok(SetupProgress::Done);", "if false && now.account.is_some() {\n            return Ok(SetupProgress::Done);", "waits"),
    ("a wait ends with its beginning", BELLHOP, "beginning.is_some_and(|it| it != self.0.keychain.beginning())", "false", "waits"),
    ("a pairing goes on after a look for the account", BELLHOP, "if self.open_setup(now).is_some() {", "if false {", "waits"),
    ("a yes that came late is looked for", JOINING, "Err(Cause::Call(CallError::Refused(Refusal::PairingClosed))) => {", "Err(Cause::Call(CallError::Refused(Refusal::PairingClosed))) if false => {", "waits"),
    ("a page that opens again sees the digits", BELLHOP, "        if step.is_err() {\n            self.turn().shown = None;", "        if false {\n            self.turn().shown = None;", "waits"),
    ("a page that opens early sees the digits", BELLHOP, "            let last = now.shown.replace((beginning, kind, next, before));", "            now.shown = Some((beginning, kind, next, before));", "waits"),
    ("a cancelled yes saves nothing", ACCESS, "        cancel.step()?;\n        if let Some((new, _)) = &change.add\n", "        if let Some((new, _)) = &change.add\n", "words"),
    ("a cancel comes before the first message", JOINING, "            cancel.step()?;\n            door.ask::<()>(None, &join)?;", "            door.ask::<()>(None, &join)?;", "waits"),
    ("sync is on for one beginning", BELLHOP, "Standing::On(door.beginning)", "Standing::On(self.0.keychain.beginning())", "helpers"),
    ("the keychain decides after a refusal", BELLHOP, "*known = Known::new(Standing::Off, true);", "*known = Known::new(Standing::Off, false);", "helpers"),
    ("a setup of an earlier installation is over", BELLHOP, "item.filter(is_ours)", "item.filter(|it| is_ours(it) || true)", "bellhop"),
    ("an invite goes only to its own server", BELLHOP, "if at != server {", "if false && at != server {", "bellhop"),
    ("a list of another recovery removes nobody", RECOVERY, "if !keep.iter().all(is_here) {", "if false && !keep.iter().all(is_here) {", "devices"),
    ("a recovery takes the devices of now", RECOVERY, "*access = (*connection.access()).clone();", "", "devices"),
    ("a recovery that was saved takes the devices of now", RECOVERY, "account.connection.catch_up(cancel, &access.bundle)?;", "", "devices"),
    ("a disk that does not answer is no new installation", BELLHOP, "file.try_exists().map_err(StateError::File)?", "file.exists()", "bellhop"),
    ("a setup keeps its file to the end", BELLHOP, "let state = State::open(&self.0.config.state_file())?;\n        self.stand", "State::remove(&self.0.config.state_file())?;\n        let state = State::open(&self.0.config.state_file())?;\n        self.stand", "bellhop"),
    ("an invite for another server is none for the account that is on", BELLHOP, "match other.is_some_and(is_other) {", "match other.is_some_and(is_other) && false {", "bellhop"),
    ("a refusal has its own status", TRANSPORT, "if refusal.status() != status.as_u16() {", "if false && refusal.status() != status.as_u16() {", "sync lib"),
    ("a link goes only where the app wants", TRANSPORT, "if !self.transport.accepts(link) {", "if false && !self.transport.accepts(link) {", "sync lib"),
    ("a log of the app has no token", TRANSPORT, "token.set_sensitive(true);", "token.set_sensitive(false);", "sync lib"),
    ("an app says which addresses it uses", TRANSPORT, "|| !transport.accepts(server)", "", "sync lib"),
    ("a stopped sync hides no error", ACCOUNT, "Err(Cause::Cancelled | Cause::Left) => (status.state, status.error) = before,", "Err(Cause::Cancelled | Cause::Left) => status.state = SyncState::Idle,", "status"),
    ("a yes counts only for what the last report asks", ACCOUNT, ".filter(is_asked)", ".filter(|it| true || is_asked(it))", "cases"),
    ("a sync that did not finish moves no time", ACCOUNT, "is_ok_and(|report| !report.unfinished)", "is_ok()", "status"),
    ("the last sync is as old as its beginning", ACCOUNT, "status.last_sync = Some(start);", "status.last_sync = Some(SystemTime::now());", "status"),
    ("a time that is not saved stops no sync", ACCOUNT, "let _ = state.synced(start);", "state.synced(start)?;", "status"),
    ("a look at the settings hides no error", BELLHOP, "if known.ask || known.standing != standing {", "if true {", "status"),
    ("a setup under way is shown as one", BELLHOP, "=> Standing::SettingUp(beginning),", "=> Standing::Off,", "status"),
    ("a beginning that was not saved is looked for", BELLHOP, "Standing::SettingUp(door.beginning), true);\n        }\n        saved", "Standing::SettingUp(door.beginning), false);\n        }\n        saved", "status"),
    ("a locked keychain is shown", BELLHOP, "fails(&mut lock(&bellhop.known().status));", "drop(fails);", "status"),
    ("a time in the future is not shown", BELLHOP, "        status.last_sync.take_if(|at| *at > SystemTime::now());\n", "", "status"),
    ("a setup that your user has cancelled does not go on by itself", BELLHOP, "            && self.0.keychain.is_of(beginning)\n", "", "keep"),
    ("a refused invite is not sent again by itself", BELLHOP, "            _ => None,\n        };\n        known.is_refused", "            _ => Some(PAUSE),\n        };\n        known.is_refused", "keep"),
    ("a refusal of an older invite ends nothing", BELLHOP, "if made.is_err() && !self.has_invite(now, invite) {", "if false && made.is_err() && !self.has_invite(now, invite) {", "keep"),
    ("a new account under way ends no recovery", BELLHOP, "if is_alone && self.recovers() {", "if false {", "keep"),
    ("a late network error sends no refused invite again", BELLHOP, " || known.is_refused {", " {", "keep"),
    ("a page waits for nothing that is over", BELLHOP, "kind, next, before));", "kind, next, self.known().outcome()));", "keep"),
    ("an offline creation waits longer each time", BELLHOP, "(last * 2).max(PAUSE)", "PAUSE", "keep"),
    ("an offline creation leaves the keychain alone", BELLHOP, "        if !self.has_invite(now, invite) {", "        if true {", "keep"),
    ("nobody waits for the request of a creation", BELLHOP, "        drop(now);\n        let made = door.ask::<()>(None, &Call::CreateAccount(new));\n        let mut now = self.turn();", "        let made = door.ask::<()>(None, &Call::CreateAccount(new));", "keep"),
    ("a late error of a finished creation is none", BELLHOP, "if now.account.is_some() {\n            return Ok(());", "if false && now.account.is_some() {\n            return Ok(());", "keep"),
    ("no new account comes in the way of a recovery", BELLHOP, "(!self.recovers()).then_some(at)", "Some(at)", "keep"),
    ("a page hears of an account that the thread has made", BELLHOP, "self.0.keychain.beginning() == beginning && self.known().outcome() == before", "self.0.keychain.beginning() == beginning", "keep"),
    ("another invite does not take the place of what nobody can read", BELLHOP, "self.load()?; // An item that", "// An item that", "bellhop"),
    ("an edit during a sync gets another one", KEEP, "            }\n            last = Some(Last {", "            }\n            lock(wishes).edit = None;\n            last = Some(Last {", "keep"),
    ("a look that settles nothing waits before the next one", KEEP, "(known.status.clone(), false)", "(Arc::default(), false)", "keep"),
    ("another account has no last sync", KEEP, ".filter(|it| Arc::ptr_eq(&it.status, &known.status))", "", "keep"),
    # With time for the other account to come, which takes some milliseconds.
    ("a sync is that of its own account", KEEP, "let report = account.sync_if(is_click, collections, &cancel);", "let report = account.sync_if(is_click, collections, &cancel);\n                std::thread::sleep(Duration::from_millis(500));\n                synced = self.known().status;", "keep"),
    ("only a click comes before the server's time", KEEP, "status.busy_until.filter(|_| !is_click)", "None::<Instant>", "keep"),
    ("a sync that waited for another one hears of the server's time", ACCOUNT, "if !is_click && self.status()", "if false && !is_click && self.status()", "keep"),
    ("a callback that turns sync off ends all looks", KEEP, "if !Arc::ptr_eq(&self.known().status, &known.status) {", "if false && !Arc::ptr_eq(&self.known().status, &known.status) {", "keep"),
    ("a click without an answer takes no wait back", ACCOUNT, "until.or(status.busy_until)", "until", "keep"),
    ("a removed device asks only after a click or an edit", KEEP, "                | ErrorAction::PromptUser(PromptReason::Removed),\n", "", "keep"),
    ("the end of a beginning wakes the thread", KEEP, "cancel.cancel();\n        self.ring();", "cancel.cancel();", "keep"),
    ("the end of a beginning stops its sync", KEEP, "        lock(&self.wishes).cancel.cancel();\n", "", "keep"),
    ("an older handle stops nothing", KEEP, "if wishes.number == self.number {", "if true {", "keep"),
    ("the first edit counts", KEEP, "self.edit = self.edit.or(Some(after(Instant::now(), delay)));", "self.edit = Some(after(Instant::now(), delay));", "keep"),
    ("a sync that runs is told once", KEEP, "if status.state != SyncState::Syncing {", "if true {", "keep"),
    ("a file that is back ends its deletion without the server", ENGINE, "collections.iter().filter(|it| it.moves_files())", "collections.iter().filter(|it| false && it.moves_files())", "folder"),
    ("nothing goes out from the look before the answer", ENGINE, "if is_first && (waits || !drafts.is_empty())", "if false && is_first && (waits || !drafts.is_empty())", "folder"),
    ("nothing comes back from the look before the answer", ENGINE, "if is_first && (comes || goes_up.is_some())", "if is_first && goes_up.is_some()", "folder"),
    ("no edit of a large file goes up from the look before the answer", ENGINE, "if is_first && (comes || goes_up.is_some())", "if is_first && comes", "large"),
    ("no new file goes up from the look before the answer", ENGINE, "            if is_first {\n", "            if false && is_first {\n", "large"),
    ("a problem from before the answer is not reported", ENGINE, "&& !(all.iter()).any(|it| matches!(it.1, RecordState::Blocked(_)))", "", "folder"),
    ("a call of the app during a sync counts", ENGINE, "first.filter(|it| it.0 == collection.edits())", "first.filter(|_| true)", "folder"),
    ("what comes needs a look after the answer", ENGINE, "        self.first.remove(&id);\n        let (mut local, _)", "        let (mut local, _)", "folder"),
    ("a deletion from elsewhere leaves nothing behind", FOLDER, "        if applied == ApplyOutcome::Applied {\n            self.forget", "        if false && applied == ApplyOutcome::Applied {\n            self.forget", "folder"),
    ("a deletion that did not happen ends no wait", FOLDER, "        if applied == ApplyOutcome::Applied {\n            self.forget", "        if true || applied == ApplyOutcome::Applied {\n            self.forget", "folder"),
    ("a file is uncertain before a sync writes it", FOLDER, "        self.db()?.execute(SET, [&*self.0.name, name, &uncertain])?;\n", "        drop(uncertain);\n", "folder"),
    ("a file stays uncertain after an error", FOLDER, "apply_write(name, content, still_there)?;", "apply_write(name, content, still_there).inspect_err(|_| drop(self.db().map(|db| db.execute(\"DELETE FROM files WHERE name = ?1\", [name]))))?;", "folder"),
    ("a file that nobody can read is uncertain", FOLDER, "(_, Now::Unread(why, file)) => (Some(Blocked(why)), Some(Known::Unread(file))),", "(_, Now::Unread(why, _)) => (Some(Blocked(why)), None),", "folder"),
    ("a file with a problem keeps its place", FOLDER, "(_, Now::Unread(why, file)) => (Some(Blocked(why)), Some(Known::Unread(file))),", "(_, Now::Unread(why, _)) => (Some(Blocked(why)), Some(Known::Uncertain)),", "folder"),
    ("an edit that no look has read makes a file uncertain", FOLDER, "if old.hash != ContentHash::of(now).0 =>", "if false && old.hash != ContentHash::of(now).0 =>", "folder"),
    ("a file that is uncertain is no deletion", FOLDER, "        (Some(_), _) => (None, None),", "        (Some(_), _) => (Some(Deleted), None),", "folder"),
    ("a file that is uncertain waits while it is away", FOLDER, "(_, Now::Away) => (Some(Blocked(AWAY.into())), None),", "(_, Now::Away) => (None, None),", "folder"),
    ("a file that is listed and gone is not broken", FOLDER, "if is_gone(it, seen) =>", "if false && is_gone(it, seen) =>", "folder"),
    ("a file is not deleted while your app lists it", FOLDER, "|| Now::Read(seen.clone()), Now::Waits", "|| Now::Gone, Now::Waits", "folder"),
    ("a file that is gone from a new place is no deletion", FOLDER, "        && Path::new(&old.file) == path\n", "", "folder"),
    ("a file that is gone with a problem is no deletion", FOLDER, "    found.problem.is_none()\n        && Path", "    Path", "folder"),
    ("a file waits for its time", FOLDER, "is_marked || since.elapsed() >= self.0.files.delete_after(&name)", "true", "folder"),
    ("a file that is there ends the wait", FOLDER, "mem::take(&mut *lock(&self.0.missing))", "lock(&self.0.missing).clone()", "folder"),
    ("a file that a sync writes ends the wait", FOLDER, "&uncertain])?;\n        lock(&self.0.missing).remove(name);", "&uncertain])?;", "folder"),
    ("a file that a sync reads ends the wait", FOLDER, "            lock(&self.0.missing).remove(name);\n        }\n        Ok(content)", "        }\n        Ok(content)", "folder"),
    ("a folder of another drive is another one", FOLDER, 'format!("{id} on {drive}")', '{ let _ = drive; format!("{id}") }', "sync lib"),
    ("a deletion during a look stays", FOLDER, "AND name = ?2) IS ?4", "AND name = ?2) IS ?4 OR 1", "folder"),
    ("a file that is away for a moment takes no version", FOLDER, "                return Err(AWAY.into());\n", "", "folder"),
    ("a folder that is gone is no deletion", FOLDER, "folder_of(file).ok().as_ref() != Some(it)", "it.is_empty() || folder_of(file).is_err()", "folder"),
    ("a folder that goes during the look is no deletion", FOLDER, "=> is_away().then_some(FOLDER_GONE),", "=> None,", "folder"),
    ("a file that became a link is no deletion", FOLDER, "Ok(it) if it.is_symlink() =>", "Ok(it) if false && it.is_symlink() =>", "folder"),
    ("a file in a folder that nobody may open is no deletion", FOLDER, "Err(_) => Some(\"its file cannot be read\"),", "Err(_) => None,", "large"),
    ("a file that is there is no deletion", FOLDER, "there.is_some() && found.iter().any(has_it)", "true || there.is_some() && found.iter().any(has_it)", "folder"),
    ("a file gets a backup first", FOLDER, "            self.keep(name, &old, expected)?;", "", "folder"),
    ("without a backup nothing replaces a file", FOLDER, "            self.keep(name, &old, expected)?;", "            drop(self.keep(name, &old, expected));", "folder"),
    ("a backup has the text that goes", FOLDER, "let is_same = ContentHash::of(&old) == expected;", "let is_same = true || ContentHash::of(&old) == expected;", "folder"),
    ("two backups of one file are two", FOLDER, "let what = [&old.hash.0, name", "let what = [&[0; 32], name", "sync lib"),
    ("each file with the same text has a backup of its own", FOLDER, "&old.hash.0, name.as_encoded_bytes()]", "&old.hash.0, &[][..]]", "sync lib"),
    ("a backup has the name of the file", FOLDER, "found.problem.map_or(Ok(found.path), Err)?", "found.problem.map_or(Ok(PathBuf::from(name)), Err)?", "folder"),
    ("no backup of a file with a problem", FOLDER, "found.problem.map_or(Ok(found.path), Err)?", "found.path", "folder"),
    ("no folder goes with the copy for the app", FOLDER, "let _ = fs::remove_file(it.path());", "let _ = fs::remove_file(it.path()).or_else(|_| fs::remove_dir_all(it.path()));", "sync lib"),
    ("only backups go after their time", FOLDER, " && name == backup_name(time, number);", ";", "sync lib"),
    ("only a folder with a time is a backup", FOLDER, "shape == \"0000-00-00_00-00-00_UTC\" && ", "", "sync lib"),
    ("no note goes because of a video", FOLDER, "let is_too_much = large && ", "let is_too_much = ", "sync lib"),
    ("the newest backup stays", FOLDER, "(it.folder != newest, Reverse(it.time.clone()))", "Reverse(it.time.clone())", "sync lib"),
    ("a large backup stays when it is alone", FOLDER, "&& backup.folder != newest && bytes", "&& bytes", "sync lib"),
    ("a copy that failed leaves no part", FOLDER, "        let _ = fs::remove_file(part);\n", "", "sync lib"),
    ("a file that changed just now is read again", FOLDER, "ago > rest", "ago >= Duration::ZERO", "folder"),
    ("a blocked record gets no version", ENGINE, "if self.blocked.contains_key(&row.record) {", "if false && self.blocked.contains_key(&row.record) {", "folder"),
    ("only a record whose folder is gone or that is deleted comes back", FOLDER, "&& (known == Known::Deleted || waits(name, &known, &[]) == Some(FOLDER_GONE))", "", "folder"),
    ("a folder that is gone is said while others have its records", ENGINE, "if row.deleted && has_ours {", "if has_ours {", "folder"),
    ("an edit that was not sent is said when others deleted its record", ENGINE, "if row.deleted && has_ours {", "if row.deleted {", "folder"),
    ("an edit that was not sent does not come back", ENGINE, "Some(false) => ServerHas::Older,", "Some(false) => ServerHas::Latest,", "folder"),
    ("an old deletion hides no folder that is gone", ENGINE, "let wins = !is_older && ", "let wins = ", "folder"),
    ("an edit that a restore took is not promised", ENGINE, "is_sent && held.as_ref().map(relation) == Some(Relation::Newer);", "is_sent;", "folder"),
    ("a file that no row names is not promised", ENGINE, "is_some_and(|row| row.file_id != Some(file))", "is_some_and(|_| false)", "folder"),
    ("a version without its file is not promised", ENGINE, "in_row == Some(it) && !self.lost.contains(&it)", "!self.lost.contains(&it)", "folder"),
    ("a lost file that a newer version replaces is no problem", ENGINE, "if !is_replaced && self.wants", "if self.wants", "folder"),
    ("a blocked record is not lost", ENGINE, "&& !self.blocked.contains_key(&held.record)", "", "folder"),
    ("a name leads through no link", EXAMPLE, "if folder.join(there).canonicalize()? != folder.canonicalize()?.join(there) {", "if false && folder.join(there).canonicalize()? != folder.canonicalize()?.join(there) {", "folder"),
    ("a write of the app in between is not overwritten", RECORDS, "if hash.optional()?.flatten() != expected.map(|it| it.0) {", "if false && hash.optional()?.flatten() != expected.map(|it| it.0) {", "collections"),
    ("a deletion from another device is not one of this user", RECORDS, "const FORGET: &str = \"DELETE FROM records WHERE", "const FORGET: &str = \"UPDATE records SET hash = NULL WHERE", "collections"),
    ("a move that begins again replaces nothing", RECORDS, "INSERT OR IGNORE INTO", "INSERT OR REPLACE INTO", "collections"),
    ("a file of a newer version is refused", RECORDS, "if version.map_err(StateError::from)? != 0 {", "if version.map_err(StateError::from)? < 0 {", "collections"),
    ("the copy of a UUID is a UUID", RECORDS, "Ok(match is_uuid {", "Ok(match is_uuid && false {", "collections"),
    ("a value that goes is named", ENGINE, "let is_new = self.state.note_replaced(row)?;", "let is_new = false;", "collections"),
    ("a sync that failed leaves the names to the next one", ENGINE, "            match self.round(collections) {", "            for of in self.state.replaced()? {\n                self.state.change(|change| change.finish_replaced(of))?;\n            }\n            match self.round(collections) {", "collections"),
    ("a write that failed takes back only its own name", ENGINE, "if is_new && !is_written", "if !is_written", "cases"),
    ("a sync that stops before a write names nothing", ENGINE, "                                Err(_) => false,\n                            };\n                            if is_new", "                                Err(_) => true,\n                            };\n                            if is_new", "cases"),
    ("a report takes all replaced names or none", ENGINE, "        self.state\n            .change(|change| (named.iter()).try_for_each(|of| change.finish_replaced(*of)))?;", "        for of in named {\n            self.state.change(|change| change.finish_replaced(of))?;\n        }", "cases"),
    ("a write with an error can have happened", ENGINE, "|| local.get(&record).map(|it| it.hash) != hash", "", "cases"),
    ("an own store takes no open name", KEEP, "|| store.opened_as() != opened_as", "", "collections"),
    ("one sync takes a name once", KEEP, "stores[..index].iter().any(twice) || ", "", "collections"),
    ("a sync that writes is no edit", RECORDS, "        Ok(self.write_if(SET, key, Some(value), expected)?)", "        self.0.name.edited();\n        Ok(self.write_if(SET, key, Some(value), expected)?)", "keep"),
    ("a save of the same value is no edit", RECORDS, "\n                   WHERE hash IS NOT excluded.hash", "", "keep"),
    ("a name is open only once", RECORDS, "if open.contains_key(name) {", "if false && open.contains_key(name) {", "collections"),
    ("the copy keeps a name with a dot whole", RECORDS, "conflict.keep_both_between(key, \"\")", "conflict.keep_both_suffixed()", "collections"),
    ("nothing asks the app after the look for the copy", ENGINE, "if matches!(best, Some((Copy::Here, ..))) {", "if false && matches!(best, Some((Copy::Here, ..))) {", "cases"),
    ("a copy that is gone is written again", ENGINE, "local.get(&copy_id).is_some_and(|there| there.hash == hash)\n", "false\n", "cases"),
    ("a merge that fails drops nothing", ENGINE, "let Some(merge) = self.app(collection, name, merge) else {\n                                    return Ok(false);", "let Some(merge) = self.app(collection, name, merge) else {\n                                    return Ok(true);", "cases"),
    ("the status has the words of now", ACCESS, "        lock(&self.status).recovery_words = Some(words);\n", "", "status"),
    ("a recovery keeps the list of its first try", RECOVERY, "if *first != leave {", "if false && *first != leave {", "helpers"),
    ("an account of a newer app is not opened", ACCESS, "=> return Err(Cause::NewFormat)", "=> {}", "bellhop"),
    ("a transfer ends when sync is turned off", TRANSFER, "self.connection.door.look()?;\n        Ok(self.cancel", "Ok(self.cancel", "transfers"),
    ("a late part does not reach the app", TRANSFER, "self.connection.door.look()?;\n                each(", "each(", "transfers"),
    ("the digits depend on the first message", PAIRING, "let parts = [&opening.0[..], &Sha256::digest(&join.0)];", "let parts = [&opening.0[..], &Sha256::digest(b\"\" as &[u8])];\n        let _ = join;", "devices"),
    ("the last message comes from the device with the code", PAIRING, "if voucher_hash(voucher) != opening.0[32..] {", "if false && voucher_hash(voucher) != opening.0[32..] {", "lib"),
    ("both parts of the key exchange count", BUNDLE, "type Hybrid = XWingRejectNonContrib;", "type Hybrid = hpke::kem::XWing;", "lib"),
    ("no keys go to a public key without a real X25519 part", BUNDLE, ".and_then(|x25519| X25519HkdfSha256::encap(&x25519, None))", ".map(|_: <X25519HkdfSha256 as Kem>::PublicKey| ())", "lib"),
    ("a record that nobody deleted comes back", ENGINE, "let comes = comes || (missing && !gone);", "", "cases"),
    ("a receiver puts back only what the server has", ENGINE, "Direction::ReceiveOnly => held.repair,", "Direction::ReceiveOnly => false,", "cases"),
    ("deletions wait for a yes", ENGINE, "let paused = !self.may_delete(", "let paused = false && !self.may_delete(", "cases"),
    ("a yes is only for the records that your user saw", ENGINE, "if (self.approved.remove(&yes)).is_some_and(|seen| seen == hash_of(deletes)) {", "if self.approved.remove(&yes).is_some() {", "cases"),
    ("a yes ends when a sync finds other records", ENGINE, "if (self.approved.remove(&yes)).is_some_and(|seen| seen == hash_of(deletes)) {", "if deletes.len() > 1 && (self.approved.remove(&yes)).is_some_and(|seen| seen == hash_of(deletes)) {", "cases"),
    (
        "the server never gets the name of a record",
        KEYS,
        """RecordId(
            self.id_key
                .mac(label!("record-id\\0"), &[&collection.0, name.as_bytes()]),
        )""",
        """let mut id = collection.0;
        id.iter_mut().zip(name.bytes()).for_each(|(to, byte)| *to = byte);
        RecordId(id)""",
        "devices",
    ),
    ("the words have room in a full account", SERVER_DEVICES, "* (1 + usize::from(session.recovery))", "", "conformance"),
    ("the words have no room without an end", SERVER_DEVICES, "(1 + usize::from(session", "(1 + 9 * usize::from(session", "conformance"),
    ("a full account can change its words", CHANGE, "most_devices.max(there.len())", "most_devices", "conformance"),
    ("one address does not use up the requests of all", HTTP, "(Client::Stranger(address), self.address_limit)", "(Client::Stranger(address), self.anonymous_limit)", "postgres"),
    ("many addresses have a limit together", HTTP, "(Client::AllStrangers, self.anonymous_limit)", "(Client::AllStrangers, u32::MAX)", "postgres"),
    ("a client does not choose its address", HTTP, "last.rsplit(',').next()", "last.split(',').next()", "postgres"),
    ("a home with IPv6 has one address", HTTP, "Ipv6Addr::from_bits(it.to_bits() >> 72 << 72)", "Ipv6Addr::from_bits(it.to_bits())", "postgres"),
    ("an account changes its devices only so often", SERVER_DEVICES, "(who, self.account_changes_per_day)", "(who, u32::MAX)", "postgres"),
    ("a stolen device leaves the words their changes", SERVER_DEVICES, "(session.account, session.recovery)", "(session.account, false)", "postgres"),
    ("an account has one unfinished pairing", SERVER_DEVICES, "(finish_message IS NULL OR expires_at <= now())", "expires_at <= now()", "conformance"),
    ("a finished pairing has no time limit", SERVER_DEVICES, ", device_id = $4, expires_at = NULL", ", device_id = $4", "conformance"),
    ("a pairing ends when its device signs in", STORE, "if row.try_get(\"waits\")? {", "if false && row.try_get(\"waits\")? {", "conformance"),
    ("nobody hears that a pairing is over during a yes", SERVER_DEVICES, "if row.is_none() {", "if false && row.is_none() {", "postgres"),
    ("the log gets shorter while the file store is down", STORE, "if self.removal_log.exists() {", "if false && self.removal_log.exists() {", "files"),
    ("nobody writes into a log that was replaced", REMOVALS, "if file.metadata()?.ino() == fs::metadata(path)?.ino() {", "if true || file.metadata()?.ino() == fs::metadata(path)?.ino() {", "postgres"),
    ("one address has less than all strangers", SERVER_CONFIG, "config.address_requests_per_minute < config.anonymous_requests_per_minute", "true", "server lib"),
    ("an old mark tells of a restore", STORE, "number < $1 OR EXISTS", "EXISTS", "postgres"),
    ("an old key tells of a restore", STORE, "a.key_epoch < log.key_epoch", "a.key_epoch < log.key_epoch AND log.key_epoch = 9223372036854775807", "postgres"),
    ("a deleted account that is back tells of a restore", STORE, "(account, i64::MAX)", "(account, 0)", "postgres"),
    ("a restore is noticed once", STORE, "SET number = greatest(number, $1)", "SET number = greatest(number, 0 * $1)", "postgres"),
    ("a mark is on the disk", STORE, "removals::set_mark(&self.removal_log, next)?;", "let _: i64 = next;", "postgres"),
    ("one program at a time writes the mark", REMOVALS, "let alone = lock(log)?;", "let alone = File::open(log)?;", "server lib"),
    ("a restore reads the log when nothing changes any more", STORE, "self.move_lines(&mut tx).await.with_context(what)?;", "", "postgres"),
    ("the log names no account unless it is asked to", STORE, "account.filter(|_| self.log_clients)?", "account?", "postgres"),
    ("the log names no address unless it is asked to", HTTP, ".filter(|_| app.log_clients)", "", "postgres"),
    ("the log has only words that the server knows", HTTP, "call = known.map(|(name, _)| name)", "call = kind", "postgres"),
    ("a start looks for a restore", MAIN, "store.open_removal_log().await?;\n            store.notice_restore().await?;", "store.open_removal_log().await?;", "postgres"),
    ("a stop leaves a mark", MAIN, "last hour.\n            store.notice_restore().await?;", "last hour.", "postgres"),
    ("a purge looks for a restore first", STORE, "self.notice_restore().await?;\n            removals::compact", "removals::compact", "files"),
    ("a restore keeps out who was about to go", STORE, "(account, &0, gone)", "continue", "postgres"),
    ("a retry after a restore does not bring a device back", STORE, "self.note(&mut tx, &stays).await?;", "let _ = stays;", "postgres"),
    ("a device that stayed after all is not shut out", REMOVALS, "newest.get(account).is_none_or(", "true || newest.get(account).is_none_or(", "postgres"),
    ("an account has room for its words", SERVER_CONFIG, "config.account_devices > 1,", "config.account_devices > 0,", "server lib"),
    ("a config has room for the keys", SERVER_CONFIG, ">= keys.saturating_mul(devices.saturating_add(1)),", ">= keys,", "server lib"),
    ("a wrong config is not quoted", SERVER_CONFIG, "_ => anyhow!(\"line {line} is not `name = value`, or has a value of the wrong kind\"),", "_ => anyhow!(\"line {line} is not `name = value`, or has a value of the wrong kind: {error}\"),", "secrets"),
    ("the address has only known parameters", SERVER_CONFIG, "names.all(|name| PARAMETERS.contains(&name))", "names.all(|name| PARAMETERS.contains(&name) || true)", "secrets"),
    ("the address has no fragment", SERVER_CONFIG, "!url.contains('#') && ", "", "secrets"),
    ("the address is one of Postgres", SERVER_CONFIG, "url.parse::<PgConnectOptions>().is_ok()", "url.parse::<PgConnectOptions>().is_ok() | true", "secrets"),
    ("a secret's marker is not a part of a value", SERVER_CONFIG, "if !value.contains(\"${secret:\") {", "if !value.starts_with(\"${secret:\") {", "secrets"),
    ("a value has one secret's marker", SERVER_CONFIG, ".filter(|name| !name.contains('}'))", "", "secrets"),
    ("a marker without its secret is an error", SERVER_CONFIG, "let secret = secrets.get(name).with_context(|| {\n                format!(\"{place}: there is no `secrets_file` with a line `{name} = \\\"…\\\"`\")\n            })?;", "let Some(secret) = secrets.get(name) else {\n                continue;\n            };", "secrets"),
    ("a secret that nothing uses is an error", SERVER_CONFIG, "match unused.first() {", "match unused.first().filter(|_| false) {", "secrets"),
    ("a record names a large file only once its bytes are up", ENGINE, "what != held.what() && ours.is_new() => continue,", "what != held.what() && ours.is_new() && false => continue,", "large"),
    ("a new large file waits for its bytes", ENGINE, "            if here.is_new() {\n", "            if false && here.is_new() {\n", "large"),
    ("a large file is known by its content", ENGINE, "known.filter(|it| it.0 == self.keys.content_mark(record, hash))", "known.filter(|it| it.0 == it.0)", "large"),
    ("a file that is not read yet is no other copy", ENGINE, "if *is_short { Copy::Waits } else { Copy::Taken }", "if *is_short { Copy::Taken } else { Copy::Taken }", "large"),
    ("a file moves only once in a sync", MOVES, "if self.moved.contains(&(of.0, of.1, way)) {", "if false && self.moved.contains(&(of.0, of.1, way)) {", "large"),
    ("at least one part goes each way", MOVES, "if begun.contains(&way) && Instant::now() >= until {", "if Instant::now() >= until {", "large"),
    ("a file that fails takes no time from another", MOVES, "if matches!(moved, Ok(Moved::Whole | Moved::InPart)) {", "if true {", "large"),
    ("a busy server ends the moves of files", MOVES, "if error.retry_after().is_some() =>", "if false =>", "large"),
    ("an app without large files keeps its note", LARGE, "let new_place = self.0.files.path_of(name)?;", "let new_place = self.0.files.path_of(name).unwrap_or_default();", "large"),
    ("a blocked file is not read at its old place", FOLDER, "(Some(RecordState::There(_)), Some(Known::Read(seen))) if seen.large => {", "(_, Some(Known::Read(seen))) if seen.large => {", "large"),
    ("a large file that a sync has just written is no note", ENGINE, "here.is_large = file.is_some();", "here.is_large = false;", "large"),
    ("a conflict relies on no copy that is away", ENGINE, "let is_there = here.path.as_ref().is_none_or(|it| it.exists());", "let is_there = true;", "large"),
    ("a note goes as the app gives it", LARGE, "&& self.apply_delete(name, expected)? != ApplyOutcome::Applied", "&& !self.take_out(name, expected, None)?", "large"),
    ("an error of the disk does not say that nothing is there", LARGE, "        found => found.map(|_| true),", "        found => Ok(found.is_ok()),", "large"),
    ("a taken place says so on any drive", LARGE, "true => Err(ErrorKind::AlreadyExists.into()),", "true => Err(error),", "large"),
    ("a file with a new name has the bytes of its record", MOVES, "let is_same = hash_of(&copy, self.cancel)? == file.content;", "let is_same = true;", "large"),
    ("a file with a new name replaces no waiting one", MOVES, "if !self.apart.contains(record) && begun", "if begun", "large"),
    ("an upload under a new name begins again as a new file", MOVES, "&& begun.is_none_or(|it| it.content != here.hash) {", "&& begun.is_none_or(|_| true) {", "large"),
    ("an upload that took too long begins again at once", MOVES, "for _ in 0..2 {", "for _ in 0..1 {", "large"),
    ("a copy leaves the parts of a download", MOVES, 'whole.with_extension("copy"), whole', 'whole.with_extension("part"), whole', "large"),
    ("a copy comes from any file that has the content", MOVES, "for path in same.filter_map(", "for path in same.take(1).filter_map(", "large"),
    ("a mark counts only for a record that came", ENGINE, "!is_noted || here == Some(", "here == Some(", "large"),
    ("a mark stays also when no record names its file", ENGINE, "if mark_is_over(&it, is_noted, here) {", "if mark_is_over(&it, is_noted && self.state.known_files()?.contains(&it.file), here) {", "large"),
    ("a file that is to come here counts as a deletion", ENGINE, "} else if !self.blocked.contains_key(&record) {\n                let here", "} else if !it.wanted && !self.blocked.contains_key(&record) {\n                let here", "large"),
    ("a deletion during a question counts", ENGINE, "let here = here.map(|it| (held.record, it.clone()));", "let here = here.filter(|_| false).map(|it| (held.record, it.clone()));", "large"),
    ("a file on the server is there for the engine", ENGINE, "} else if !self.blocked.contains_key(&record) {\n                let here", "} else if it.wanted && !self.blocked.contains_key(&record) {\n                let here", "large"),
    ("a file on the server keeps its own version", ENGINE, "let file_id = Some(file.file.id);\n        payload.body = Body::File(file);", "let file_id = self.state.held(id, record)?.and_then(|it| it.file_id);\n        let _ = (file, &mut payload);", "large"),
    ("another file at the name of one on the server is a conflict", ENGINE, "                self.apart.insert(record);", "", "large"),
    ("the server knows the name of a file before it comes", ENGINE, "(left.get(&held.record)).is_some_and(|it| held.said() == Some(it.file))", "left.contains_key(&held.record)", "large"),
    ("a file is safe also when its new name is taken", ENGINE, "            self.left.insert(record, it);", "            if !self.apart.contains(&record) {\n                self.left.insert(record, it);\n            }", "large"),
    ("after a restore the server knows no new name", STATE, "self.file.filter(|_| self.row.is_some() && !self.repair)", "self.file", "large"),
    ("a deletion during a download counts", LEFT, "if !comes && left.is_none_or(|it| it.file != file.file) {", "if !comes {", "large"),
    ("a server hears of a lost file before anybody gets it", ENGINE, "matches!(it, Want::Down(it) if Some(it.file.id) == held.file)", "false && matches!(it, Want::Down(it) if Some(it.file.id) == held.file)", "large"),
    ("a newer file does not wait for a lost one", ENGINE, "if !is_replaced && self.wants.get(&of).is_none_or(|it| is_old(&it.1)) {", "if self.wants.get(&of).is_none_or(|it| matches!(it.1, Want::Down(_))) {", "large"),
    ("a server that cannot look says nothing about a part", TRANSFER, "if is_cut && !self.missing(record)?.is_empty() {", "if is_cut && self.missing(record).is_ok_and(|it| !it.is_empty()) {", "large"),
    ("a restore forgets no lost file that a record names", "crates/bellhop-server/src/store.rs", "\n                 AND NOT EXISTS (SELECT FROM records WHERE account_id = files.account_id AND file_id = files.id)", "", "files"),
    ("a busy server ends the sync also when a part is missing", TRANSFER, "self.missing(record)?;\n                        return Err(Error::NotThere);", "let _ = self.missing(record);\n                        return Err(Error::NotThere);", "large"),
    ("a part that the store keeps is no progress", TRANSFER, "if is_new && left > 0", "if (is_new || true) && left > 0", "large"),
    ("a deletion during a look at the folder counts", ENGINE, "        for it in left {", "        for it in collection.left_files().map_err(Cause::Collection)? {", "large"),
    ("a wish during a sync stays", LEFT, "json(known -> 'wanted')", "json(excluded.known -> 'wanted')", "large"),
    ("a file on the server gets its new name first", ENGINE, "held.file.is_some() && unsaid.contains(&held.file)", "false", "large"),
    ("the wish for a file holds for its next version", LEFT, "is(|it| it.wanted)", "left.is_none() && is(|it| it.wanted)", "large"),
    ("the wish for a file holds for its copy", LEFT, "is(|it| it.wanted)", "left.is_some_and(|it| it.wanted)", "large"),
    ("the server hears of a copy before its download", LEFT, "|| other.is_none() && (", "|| (", "large"),
    ("a newer record hides no file on the server", ENGINE, "} else if !self.rename_waiting_file(\n", "} else if false && !self.rename_waiting_file(\n", "large"),
    ("a mark whose record never counted holds up no file", ENGINE, "Some((&row, &payload)),", "None,", "large"),
    ("only the author who knew a file replaces it", ENGINE, "let is_known = (known.as_ref()).is_some_and(|it| it.file == Some(waits.file));", "let is_known = known.is_some();", "large"),
    ("a file that is only put back replaces nothing", ENGINE, "if is_known && is_other {", "if is_known {", "large"),
    ("a new name is for the file that the server has", ENGINE, "&& new.content == file.content\n", "&& new.content == file.content && false\n", "large"),
    ("a new name is for no file that the store has lost", ENGINE, "&& self.is_whole(body)?\n        {\n            file", "{\n            file", "large"),
    ("the wish for a file holds when it comes as another one", LEFT, ".filter(|it| it.hash == record.content.0)\n", ".filter(|it| it.file == record.file.id)\n", "large"),
    ("the wish is for one file and not for its twin", LEFT, "(it.file == record.file.id, it.wanted)", "(it.file != record.file.id, it.wanted)", "large"),
    ("the wish counts when both names have one file", LEFT, "(it.file == record.file.id, it.wanted)", "it.file == record.file.id", "large"),
    ("a download goes only when the server has all of it", LEFT, "if !answer.value {", "if false {", "large"),
    ("a server that went back confirms no file", LEFT, "if state.progress()?.generation != Some(answer.generation) {", "if false && state.progress()?.generation != Some(answer.generation) {", "large"),
    ("a download goes only when a record on the server names it", LEFT, "if !rows.value.rows.first().is_some_and(names_it) {", "if false && !rows.value.rows.first().is_some_and(names_it) {", "large"),
    ("a download goes only when the record names this file", LEFT, " && it.file_id == this;", ";", "large"),
    ("a removed download leaves a mark", LARGE, "            self.leave(mark)?;\n", "            let _ = mark;\n", "large"),
    ("a deletion comes after the mark of a removed download", LARGE, "        self.set(name, &Known::Out(seen.clone()))?;\n        if let Some(mark) = mark {\n            self.leave(mark)?;\n        }\n", "        if let Some(mark) = mark {\n            self.leave(mark)?;\n        }\n        self.set(name, &Known::Out(seen.clone()))?;\n", "large"),
    ("a download that stays leaves no mark", LARGE, "                if mark.is_some() {\n", "                if false {\n", "large"),
    ("a removed download does not come by itself", LEFT, "!file.removed && ", "", "large"),
    ("a removed download is not copied from another file here", ENGINE, "*at == record || it.hash", "(false && *at == record) || it.hash", "large"),
    ("a removed download with a new name is not copied either", ENGINE, "*at == record || it.hash == file.content.0", "*at == record || (false && it.hash == file.content.0)", "large"),
    ("the next version of a removed download does not come", LEFT, "is(|it| it.removed)", "false", "large"),
    ("a removed download that has just changed stays", LARGE, "if seen.changed_just_now() || ", "if ", "large"),
    ("nobody deletes a file while it is taken out", LEFT, "known ->> 'Out' FROM", "known ->> 'Nothing' FROM", "large"),
    ("a download goes only from the folder that the app has", LARGE, "path.is_ok_and(|it| it == place))", "(path.is_ok_and(|it| it == place) || true))", "large"),
    ("a file with a problem stays when its download is removed", LARGE, "it.problem.is_none() && ", "", "large"),
    ("one of two files for a record stays", LARGE, "its.collect::<Vec<_>>() != [true]", "!its.collect::<Vec<_>>().contains(&true)", "large"),
    ("a removed download does not come because it is whole", LEFT, "(is_whole && !file.removed)", "is_whole", "large"),
    ("a deletion while a file gets another name counts", ENGINE, "for copy in self.report.conflict_copies.split_off(copies) {", "for copy in self.report.conflict_copies.split_off(copies).into_iter().take(0) {", "large"),
    ("a file that was replaced on purpose gets no copy", ENGINE, "let is_known = (known.as_ref()).is_some_and(|it| it.file == Some(waits.file));", "let is_known = false;", "large"),
    ("a deletion counts until the file is at its place", LARGE, "if self.left_at(name)?.map(|it| it.file) != left.map(|it| it.file) {", "if false {", "large"),
    ("a deletion before the question counts", LEFT, "if !comes && left.is_none_or(|it| it.file != file.file) {", "if !comes && self.left_at(name)?.is_none_or(|it| it.file != file.file) {", "large"),
    ("only the version that the user saw is deleted", LEFT, "AND known ->> 'file' = ?3 AND", "AND ?3 IS NOT NULL AND", "large"),
    ("only a file that waits is read", LEFT, "AND file = ?3 AND EXISTS\n    (SELECT * FROM left_files WHERE", "AND file = ?3 AND ?3 IS NOT EXISTS\n    (SELECT * FROM left_files WHERE", "large"),
    ("without progress there is no sync at once", MOVES, "is_late && (has_news || has_moved)", "true", "large"),
    ("a large file has the content of its record", MOVES, "if hash_of(&part, self.cancel)? != record.content {", "if false && hash_of(&part, self.cancel)? != record.content {", "large"),
    ("a damaged file is not downloaded again and again", MOVES, "        lock(&self.connection.damaged).insert(record.file.id, why);\n", "", "large"),
    ("a download leaves room on the disk", MOVES, "Ok(rest == 0 || free(to)? >= spare.saturating_add(rest))", "Ok(rest == 0 || free(to)? >= rest)", "large"),
    ("the parts of a download stay for the next sync", MOVES, "|| file.is_none_or(|it| !known.contains(it))", "|| true", "large"),
    ("a large file that comes is not here before its bytes", LARGE, "true => NotHere.into(),", "true => return Ok(ApplyOutcome::Applied),", "large"),
    ("nothing is downloaded for a place that is taken", LARGE, "if expected.is_none() && is_there(&place)? {", "if false && expected.is_none() && is_there(&place)? {", "large"),
    ("nothing goes over a file at the place of a large one", LARGE, "RenameFlags::NOREPLACE", "RenameFlags::empty()", "large"),
    ("the old file is read again after it was taken out", LARGE, "Ok(hash) if hash.0 == seen.hash && !is_on_server => back_up(*hash),", "Ok(hash) if !is_on_server => back_up(*hash),", "large"),
    ("a removed download is read again after it was taken out", LARGE, "Ok(hash) if hash.0 == seen.hash => match fs", "Ok(_) => match fs", "large"),
    ("a large file goes only with a backup", LARGE, "                large: true,\n            })?;", "                large: true,\n            })\n            .or_else(|_| Ok::<_, BoxError>(()))?;", "large"),
    ("a stop in the middle of a move leaves a trace", LARGE, "        self.set(name, &Known::Out(seen.clone()))?;\n", "", "large"),
    ("a large file that went with its folder is not gone", LARGE, "                self.set(name, &Known::Read(seen))?;\n", "                self.forget(name)?;\n", "large"),
    ("an old file that is out waits for its folder", LARGE, "return Err(\"its folder is not there\".into());", "", "large"),
    ("a copy that has just come is known at once", LARGE, "let read = text(&Known::Read(seen))?;", "let _ = seen;\n        let read = text(&Known::Uncertain)?;", "large"),
    ("a large file that Bellhop has put there is read later", FOLDER, "&& (&old.file, &old.stamp) == (&seen.file, &seen.stamp) =>", "&& (&old.file == &seen.file && (old.large || old.stamp == seen.stamp)) =>", "large"),
    ("a file that changes while it is read is read again", LARGE, "        let (folder, stamp) = (folder_of(file)?, stamp(file)?);\n        let seen = large(file, folder, stamp, hash_of(file, cancel)?)?;", "        let hash = hash_of(file, cancel)?;\n        let (folder, stamp) = (folder_of(file)?, stamp(file)?);\n        let seen = large(file, folder, stamp, hash)?;", "large"),
    ("a new large file that goes away before it is read is remembered", FOLDER, "(_, Now::Waits(why)) => (Some(Blocked(why.into())), Some(Known::Uncertain)),", "(_, Now::Waits(why)) => (Some(Blocked(why.into())), None),", "large"),
    ("a large file has to rest", FOLDER, "_ if found.large && seen.changed_just_now() => return Ok(Now::Waits(UNTIL_NEXT_LOOK)),", "", "large"),
    ("a file that was moving goes back when sync is off", LARGE, "let _ = place_new(&old, Path::new(&seen.file));", "let _ = &old;", "large"),
    ("a scan finds no file that is moving", FOLDER, "!large::is_moving(&it.path)", "true", "large"),
    ("a variable of Postgres stops the server", SERVER_CONFIG, "names.filter(|name| name.starts_with(\"PG\"))", "names.filter(|_| false)", "secrets"),
]


def build(rule: tuple[str, str, str, str, str], lane: int) -> Path:
    name, file, old, new, test = rule
    copy = WORK / name.replace(" ", "-").replace("'", "")
    shutil.rmtree(copy, ignore_errors=True)
    ignore = shutil.ignore_patterns("target", ".*")
    # New modification times, or cargo takes another copy's build for this one.
    shutil.copytree(
        ROOT / "crates", copy / "crates", ignore=ignore, copy_function=shutil.copyfile
    )
    for extra in ("Cargo.toml", "Cargo.lock"):
        shutil.copy(ROOT / extra, copy)
    source = (copy / file).read_text()
    (copy / file).write_text(source.replace(old, new))
    package, which = PLACES.get(test, ("bellhop-sync", ["--test", test]))
    done = subprocess.run(
        ["cargo", "test", "-j2", "--no-run", "-p", package, *which]
        + ["--target-dir", str(WORK / f"target-{lane}"), "--message-format=json"],
        cwd=copy,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if done.returncode:
        raise SystemExit(f"{name}: does not compile\n{done.stdout[-3000:]}{done.stderr[-3000:]}")
    for line in done.stdout.splitlines():
        message = json.loads(line)
        # Cargo also builds the server itself for the tests of its package.
        target = message.get("target", {})
        right = target.get("kind") == ["test"] and target["name"] == test
        if message.get("executable") and (right or which == ["--lib"]):
            # The next copy's build overwrites cargo's own file. Another process copies it, or a
            # program that the other lane starts can hold it open, and Linux runs no such file.
            subprocess.run(["cp", message["executable"], copy / "test"], check=True)
            return copy / "test"
    raise SystemExit(f"{name}: cargo built no test")


def stop(run: subprocess.Popen) -> None:
    """Also the servers that a test has started, which hold the output open."""
    with contextlib.suppress(ProcessLookupError, PermissionError):
        os.killpg(run.pid, signal.SIGKILL)


def noticed(binary: Path) -> tuple[bool, str]:
    """Whether a test failed, and which one was first."""
    # With one of these the server's config is refused, whatever the rule.
    env = {name: value for name, value in os.environ.items() if not name.startswith("PG")}
    with tempfile.TemporaryDirectory() as home:
        # A test that is stopped leaves its files.
        env |= {"BELLHOP_SEEDS": SEEDS, "TMPDIR": home}
        out = {"stdout": subprocess.PIPE, "stderr": subprocess.STDOUT, "text": True}
        start, lines = time.monotonic(), []
        with subprocess.Popen([binary], env=env, start_new_session=True, **out) as run:
            late = threading.Timer(LONGEST_TEST, stop, [run])
            late.start()
            try:
                for line in run.stdout:
                    lines.append(line.rstrip())
                    # The others can take minutes, and say nothing new.
                    if lines[-1].startswith("test ") and lines[-1].endswith(" ... FAILED"):
                        return True, lines[-1].split()[1]
                run.wait()
            finally:
                late.cancel()
                stop(run)
    if time.monotonic() - start >= LONGEST_TEST:
        slow = [line.split()[1] for line in lines if "has been running for" in line]
        return False, f"no end after {LONGEST_TEST} seconds: {', '.join(slow)}"
    if run.returncode == 0:
        return False, "no test noticed"
    raise SystemExit(f"{binary}: ended without a failed test\n" + "\n".join(lines[-40:]))


def check(rule: tuple[str, str, str, str, str], lane: int) -> bool:
    start = time.monotonic()
    try:
        binary = build(rule, lane)
        built = time.monotonic()
        good, said = noticed(binary)
    except SystemExit as error:
        # The other rules of this run still count.
        print(f"FAIL {rule[0]}: {error}", flush=True)
        return False
    times = f"{built - start:.0f} s to build, {time.monotonic() - built:.0f} s to test"
    print(f"{'ok  ' if good else 'FAIL'} {rule[0]} ({rule[4]}; {times}): {said}", flush=True)
    return good


def check_all(rules: list[tuple[str, str, str, str, str]]) -> bool:
    with ThreadPoolExecutor(LANES) as pool:
        checked = pool.map(
            lambda lane: [check(rule, lane) for rule in rules[lane::LANES]], range(LANES)
        )
        return all([good for lane in checked for good in lane])


def in_batches(rules: list[tuple[str, str, str, str, str]], command: list[str]) -> bool:
    good = True
    for first in range(0, len(rules), LANES):
        names = [rule[0] for rule in rules[first : first + LANES]]
        batch = [*command, "scripts/safety_rules.py", "--only", *names]
        good = subprocess.run(batch, cwd=ROOT).returncode == 0 and good
    return good


def main() -> None:
    stale = [name for name, file, old, _, _ in RULES if (ROOT / file).read_text().count(old) != 1]
    if stale:
        raise SystemExit("the code to replace is not there once:\n" + "\n".join(stale))
    if sys.argv[1:] == ["--check"]:
        return
    if sys.argv[1:2] == ["--only"]:
        named = [r for r in RULES if r[0] in sys.argv[2:]]
        # A batch may have waited while a rule got another name.
        if not named or len(named) != len(sys.argv[2:]):
            raise SystemExit("--only: not each of these is a rule: " + ", ".join(sys.argv[2:]))
        if not check_all(named):
            sys.exit(1)
        return
    wanted = sys.argv[1:]
    rules = [r for r in RULES if not wanted or any(part in r[0] for part in wanted)]
    part, parts = map(int, os.environ.get("BELLHOP_PART", "0/1").split("/"))
    if not 0 <= part < parts:
        raise SystemExit(f"BELLHOP_PART: the {parts} parts are 0 to {parts - 1}")
    rules = rules[part::parts]
    command = shlex.split(os.environ.get("BELLHOP_BATCH_COMMAND", ""))
    if command:
        # The batches run in the folder of the repository, wherever this one runs.
        program = shutil.which(command[0])
        if program:
            command[0] = str(Path(program).absolute())
        else:
            print(f"BELLHOP_BATCH_COMMAND: there is no {command[0]}, so the rules run without it")
            command = []
    if not (in_batches(rules, command) if command else check_all(rules)):
        sys.exit(1)


if __name__ == "__main__":
    main()
