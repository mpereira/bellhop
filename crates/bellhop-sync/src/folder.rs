//! Records that are files on the disk, which other programs change too.
//!
//! A file that is not there can be deleted, or away for a moment. This tells one from the
//! other, and reads only the files that have changed.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, ErrorKind, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use bellhop_protocol::keys::ContentHash;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::bellhop::Bellhop;
use crate::door::lock;
use crate::error::Error;
use crate::kv::OpenName;
use crate::state::{State, StateError, json, text};
use crate::store::{ApplyOutcome, BoxError, Conflict, MergeOutcome, RecordState, RecordStore};
// There a test can change the disk between any two calls.
#[cfg(feature = "testing")]
use crate::testing::fs;
#[cfg(not(feature = "testing"))]
use std::fs;

/// What is known of each file. It is in the state file, so it goes with the account: a file that
/// was deleted under one account deletes nothing in the next one.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (
    collection TEXT NOT NULL,
    name TEXT NOT NULL,
    -- Another number each time that something changes.
    change INTEGER NOT NULL,
    known TEXT NOT NULL,
    PRIMARY KEY (collection, name)
) STRICT, WITHOUT ROWID";
const ALL: &str = "SELECT name, change, known FROM files WHERE collection = ?1";
const ONE: &str = "SELECT name, change, known FROM files WHERE collection = ?1 AND name = ?2";
const SET: &str = "INSERT OR REPLACE INTO files VALUES (?1, ?2, random(), ?3)";
/// Unless something has changed since the look began: your user can delete a file while a sync
/// reads it, and that deletion has to stay.
const FOUND: &str = "
INSERT OR REPLACE INTO files SELECT ?1, ?2, random(), ?3
WHERE (SELECT change FROM files WHERE collection = ?1 AND name = ?2) IS ?4";
const AWAY: &str = "its file is not there now";

/// The app's own files. A record has one file, and its content depends on nothing but this file
/// and the place where it is.
pub trait FolderStore: Send + Sync {
    /// Every record that has a file now. Fails when the folder is not the right one, such as
    /// when a drive is not there.
    fn scan(&self) -> Result<Vec<FoundFile>, BoxError>;

    /// See [`RecordStore::read`]. An error lets the record wait, and each list tries it again.
    /// It does not read a file again that has not changed for a few seconds.
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError>;

    /// Writes `old` to another place, because a change from another device is about to replace
    /// or delete the file. Your user can get it back when that was wrong. After an error the
    /// file stays as it is.
    ///
    /// `old` is what [`read`](Self::read) gave. **Do not touch the file itself**, because
    /// the change still has to find it there. [`BackupDir`] does this.
    fn back_up(&self, name: &str, old: &[u8]) -> Result<(), BoxError>;

    /// See [`RecordStore::apply_write`]. **A name comes from another device**, so one that
    /// becomes a path needs a check that it stays in the folder.
    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError>;

    /// See [`RecordStore::apply_delete`].
    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError>;

    /// See [`RecordStore::merge`].
    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError>;

    /// How long no sync finds a file before it counts as deleted, on all devices. It is longer
    /// than a program needs to replace a file, and zero only when nobody but your app writes
    /// there. The time begins anew with each start of your app.
    fn delete_after(&self) -> Duration {
        Duration::from_hours(1)
    }
}

impl<T: FolderStore + ?Sized> FolderStore for Arc<T> {
    fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
        (**self).scan()
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        (**self).read(name)
    }

    fn back_up(&self, name: &str, old: &[u8]) -> Result<(), BoxError> {
        (**self).back_up(name, old)
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        (**self).apply_write(name, content, expected)
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        (**self).apply_delete(name, expected)
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        (**self).merge(conflict)
    }

    fn delete_after(&self) -> Duration {
        (**self).delete_after()
    }
}

/// A folder with backups of files. It holds nothing else, and is no part of what syncs.
#[derive(Clone, Debug)]
pub struct BackupDir {
    dir: PathBuf,
    keep_for: Duration,
}

impl BackupDir {
    /// Each backup goes at the first [`save`](Self::save) after `keep_for`.
    pub fn new(dir: impl Into<PathBuf>, keep_for: Duration) -> Self {
        let dir = dir.into();
        Self { dir, keep_for }
    }

    /// Writes `old` to `<number>/plan.md`, with the time of now. Only the name comes from `file`.
    /// The number comes from `old`, so a change that fails at each sync does not fill the disk.
    pub fn save(&self, file: &Path, old: &[u8]) -> Result<(), BoxError> {
        let name = file.file_name().ok_or("the file has no name")?;
        let number = u64::from_be_bytes(ContentHash::of(old).0[..8].try_into()?);
        let folder = self.dir.join(format!("{number:016x}"));
        fs::create_dir_all(&folder)?;
        // The same content can be there already, and stays whole when the disk is full.
        let mut how = fs::File::options();
        how.write(true).create(true).truncate(false);
        let mut copy = how.open(folder.join(name))?;
        copy.write_all(old)?;
        copy.set_modified(SystemTime::now())?;
        copy.sync_all()?;
        // The next one tries again.
        let _ = self.delete_old();
        Ok(())
    }

    fn delete_old(&self) -> io::Result<()> {
        for folder in fs::read_dir(&self.dir)?.flatten() {
            // Nothing else goes, also when your app names the wrong folder.
            let number = folder.file_name().into_string().unwrap_or_default();
            if number.len() != 16 || u64::from_str_radix(&number, 16).is_err() {
                continue;
            }
            for copy in fs::read_dir(folder.path())?.flatten() {
                let age = copy.metadata()?.modified()?.elapsed();
                if age.is_ok_and(|age| age > self.keep_for) {
                    fs::remove_file(copy.path())?;
                }
            }
            // Only an empty one goes.
            let _ = fs::remove_dir(folder.path());
        }
        Ok(())
    }
}

/// A record that has a file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FoundFile {
    pub name: String,
    pub path: PathBuf,
    /// Why the file is not right now, such as two files for one record. See
    /// [`RecordState::Blocked`].
    pub problem: Option<String>,
}

impl FoundFile {
    /// Without a problem.
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            problem: None,
        }
    }
}

/// From [`Bellhop::synced_folder`]. A clone is the same one.
pub struct SyncedFolder<F>(pub(crate) Arc<Opened<F>>);

pub(crate) struct Opened<F> {
    name: OpenName,
    files: F,
    state_file: PathBuf,
    /// Since when a file is not there. A restart begins anew, which only takes longer.
    pub missing: Mutex<HashMap<String, Instant>>,
}

impl<F> Clone for SyncedFolder<F> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<F> fmt::Debug for SyncedFolder<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SyncedFolder").field(&&*self.0.name).finish()
    }
}

/// What a look has read.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Seen {
    file: String,
    /// Which one the file was in, because another one can have its place.
    folder: String,
    stamp: String,
    hash: [u8; 32],
}

/// What is known of one file.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
enum Known {
    /// Nothing has happened to it since.
    Read(Seen),
    /// A sync writes it, or nobody could read it. So it counts neither as unchanged nor as
    /// deleted, until a look reads it.
    Uncertain,
    Deleted,
}

/// What a look sees of one record.
enum Now {
    Read(Seen),
    /// The scan found its file, but nobody could read it.
    Unread(String),
    /// Its file is not found, and something else than a deletion can be the reason.
    Waits(&'static str),
    /// Its file is not there, for this long.
    Away(Duration),
}

/// Deleted, or only missing? Each answer is given here, from what is known and from what this
/// look sees. With it comes the new row, if there is one.
fn decide(
    known: Option<&Known>,
    now: Now,
    missing_time: Duration,
) -> (Option<RecordState>, Option<Known>) {
    use RecordState::{Blocked, Deleted, There};
    match (known, now) {
        (_, Now::Read(seen)) => (Some(There(ContentHash(seen.hash))), Some(Known::Read(seen))),
        // This also ends an old deletion. When the file goes away, it waits like any other one.
        (_, Now::Unread(why)) => (Some(Blocked(why)), Some(Known::Uncertain)),
        (None, _) => (None, None),
        (Some(Known::Deleted), _) => (Some(Deleted), None),
        (_, Now::Waits(why)) => (Some(Blocked(why.into())), None),
        (Some(Known::Read(old)), Now::Away(time)) if time < missing_time => {
            (Some(There(ContentHash(old.hash))), None)
        }
        (Some(Known::Read(_)), Now::Away(_)) => (Some(Deleted), Some(Known::Deleted)),
        (_, Now::Away(time)) if time < missing_time => (Some(Blocked(AWAY.into())), None),
        // Nobody knows whether its folder is there, so it comes back.
        (Some(Known::Uncertain), Now::Away(_)) => (None, None),
    }
}

impl Bellhop {
    /// A collection of files that other programs change too. It is for a folder that is there
    /// already. **Never give it the file of a database that is open.** The name is taken until
    /// the last clone is dropped, as with [`Bellhop::kv`].
    ///
    /// Outside of Unix, an edit is not noticed that keeps the size and sets the time back.
    pub fn synced_folder<F: FolderStore>(
        &self,
        name: &str,
        store: F,
    ) -> Result<SyncedFolder<F>, Error> {
        Ok(SyncedFolder(Arc::new(Opened {
            name: self.open_name(name)?,
            files: store,
            state_file: self.config().state_file(),
            missing: Mutex::default(),
        })))
    }
}

impl<F: FolderStore> SyncedFolder<F> {
    /// Your user deleted the record in your app, so it counts without a wait. Call it once the
    /// file is gone. A file that comes back makes it a record again.
    pub fn mark_deleted(&self, name: &str) -> Result<(), Error> {
        // Without an account there is nobody to tell.
        let file = &self.0.state_file;
        if file.try_exists().map_err(StateError::File)? {
            let known = text(&Known::Deleted)?;
            let set = |db: Connection| db.execute(SET, [&*self.0.name, name, &known]);
            self.db().and_then(set).map_err(StateError::from)?;
            self.0.name.edited();
        }
        Ok(())
    }

    /// For each call, because the file goes with the account.
    fn db(&self) -> rusqlite::Result<Connection> {
        let db = State::there(&self.0.state_file)?;
        db.execute_batch(SCHEMA)?;
        Ok(db)
    }

    /// Returns whether the file still has the expected text. Else the backup could have another
    /// one than the one that goes.
    fn back_up(&self, name: &str, expected: ContentHash) -> Result<bool, BoxError> {
        let old = self.read(name)?.ok_or(AWAY)?;
        let is_same = ContentHash::of(&old) == expected;
        if is_same {
            self.0.files.back_up(name, &old)?;
        }
        Ok(is_same)
    }

    /// Before the app changes the file, because it can stop or fail after that.
    fn is_uncertain(&self, name: &str) -> Result<Connection, BoxError> {
        let db = self.db()?;
        db.execute(SET, [&*self.0.name, name, &text(&Known::Uncertain)?])?;
        lock(&self.0.missing).remove(name);
        Ok(db)
    }

    /// Reads a file that has changed.
    fn look(&self, found: &FoundFile, known: Option<&Known>) -> Result<Now, BoxError> {
        if let Some(problem) = &found.problem {
            return Err(problem.clone().into());
        }
        // The next start of the app can be in another folder.
        let path = std::path::absolute(&found.path)?;
        let file = path.to_str().ok_or("its path is not Unicode")?.to_owned();
        // From before the read, so that the next look finds an edit in between.
        let (folder, stamp) = (folder_of(&path)?, stamp(&path)?);
        let hash = match known {
            Some(Known::Read(old))
                if !stamp.is_empty() && (&old.file, &old.stamp) == (&file, &stamp) =>
            {
                old.hash
            }
            _ => ContentHash::of(&self.0.files.read(&found.name)?.ok_or(AWAY)?).0,
        };
        Ok(Now::Read(Seen {
            file,
            folder,
            stamp,
            hash,
        }))
    }
}

/// What is known of a file, after its name and the number of the last change.
fn row(row: &Row) -> rusqlite::Result<(String, (i64, Known))> {
    let known = json(&row.get::<_, String>(2)?)?;
    Ok((row.get(0)?, (row.get(1)?, known)))
}

/// Which folder the file is in. A new one in the same place, one behind a link and an empty one
/// without its drive are others.
fn folder_of(file: &Path) -> io::Result<String> {
    let it = fs::metadata(file.parent().ok_or(ErrorKind::NotFound)?)?;
    #[cfg(not(unix))]
    let (drive, id) = (0, 0);
    #[cfg(unix)]
    let (drive, id) = {
        use std::os::unix::fs::MetadataExt;
        (it.dev(), it.ino())
    };
    Ok(folder_id(drive, id, it.created().ok()))
}

/// Two drives can have a folder with the same number. The number of a drive can be another one
/// after a restart of the system, so it counts only when no time tells the two apart.
fn folder_id(drive: u64, id: u64, created: Option<SystemTime>) -> String {
    created.map_or_else(
        || format!("{id} on {drive}"),
        |time| format!("{id} {time:?}"),
    )
}

/// Changes with each edit. It is empty when the last one was just now, because another one could
/// have the same time.
fn stamp(file: &Path) -> io::Result<String> {
    let it = fs::metadata(file)?;
    #[cfg(not(unix))]
    let (id, changed) = (0, it.modified()?);
    // A program can set the other time back.
    #[cfg(unix)]
    let (id, changed) = {
        use std::os::unix::fs::MetadataExt;
        let since = Duration::new(it.ctime().try_into().unwrap_or(0), it.ctime_nsec() as u32);
        (it.ino(), SystemTime::UNIX_EPOCH + since)
    };
    let is_old = changed
        .elapsed()
        .is_ok_and(|ago| ago > Duration::from_secs(2));
    Ok(if is_old {
        format!("{id} {} {changed:?}", it.len())
    } else {
        String::new()
    })
}

/// Why a record without a file waits, and is not deleted.
fn waits(name: &str, known: &Known, found: &[FoundFile]) -> Option<&'static str> {
    let Known::Read(old) = known else {
        return None;
    };
    let file = Path::new(&old.file);
    let is_away = || folder_of(file).ok().as_ref() != Some(&old.folder);
    let away = "its folder is not there";
    if is_away() {
        return Some(away);
    }
    match fs::symlink_metadata(file) {
        // The folder can have gone since.
        Err(error) if error.kind() == ErrorKind::NotFound => is_away().then_some(away),
        Err(_) => Some("its file cannot be read"),
        // Not its target, which can be the file of another record.
        Ok(it) if it.is_symlink() => Some("its file is a link now"),
        Ok(_) => {
            // Another record can have it now, and "Plan.md" can be the file of "plan.md".
            let there = file.canonicalize().ok();
            let has_it = |it: &FoundFile| it.name != name && it.path.canonicalize().ok() == there;
            (there.is_none() || !found.iter().any(has_it))
                .then_some("its file is there, and is no record now")
        }
    }
}

impl<F: FolderStore> RecordStore for SyncedFolder<F> {
    fn collection_name(&self) -> &str {
        &self.0.name
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        let mut db = self.db()?;
        let mut rows: HashMap<_, _> =
            (db.prepare(ALL)?.query_map([&*self.0.name], row)?).collect::<Result<_, _>>()?;
        let found = self.0.files.scan()?;
        let missing_time = self.0.files.delete_after();
        // Only a file that is away now still waits.
        let before = mem::take(&mut *lock(&self.0.missing));
        let (mut list, mut new) = (Vec::new(), Vec::new());
        let mut add = |name: &str, known: Option<(i64, Known)>, now| {
            let (change, known) = known.unzip();
            let (state, row) = decide(known.as_ref(), now, missing_time);
            list.extend(state.map(|state| (name.to_owned(), state)));
            if row.is_some() && row != known {
                new.extend(row.map(|row| (name.to_owned(), row, change)));
            }
        };
        for it in &found {
            let known = rows.remove(&it.name);
            let now = self.look(it, known.as_ref().map(|it| &it.1));
            add(
                &it.name,
                known,
                now.unwrap_or_else(|why| Now::Unread(why.to_string())),
            );
        }
        for (name, known) in rows {
            let now = waits(&name, &known.1, &found).map_or_else(
                || {
                    let since = *before.get(&name).unwrap_or(&Instant::now());
                    lock(&self.0.missing).insert(name.clone(), since);
                    Now::Away(since.elapsed())
                },
                Now::Waits,
            );
            add(&name, Some(known), now);
        }
        let tx = db.transaction()?;
        for (name, known, before) in new {
            let known = text(&known)?;
            tx.execute(FOUND, params![&*self.0.name, name, known, before])?;
        }
        tx.commit()?;
        Ok(list)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        let content = self.0.files.read(name)?;
        let db = self.db()?;
        let known = db.query_row(ONE, [&*self.0.name, name], row).optional()?;
        match (&content, known) {
            // Another program can be about to put its edit there. A version from another device
            // that came first would go under with it.
            (None, Some((_, (_, Known::Read(_) | Known::Uncertain)))) => return Err(AWAY.into()),
            // It is not what the look has read, so that look says nothing about it.
            (Some(now), Some((_, (change, Known::Read(old)))))
                if old.hash != ContentHash::of(now).0 =>
            {
                let known = text(&Known::Uncertain)?;
                db.execute(FOUND, params![&*self.0.name, name, known, change])?;
            }
            _ => {}
        }
        if content.is_some() {
            lock(&self.0.missing).remove(name);
        }
        Ok(content)
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        // Without an expected file, the app replaces none.
        if let Some(expected) = expected
            && !self.back_up(name, expected)?
        {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        self.is_uncertain(name)?;
        self.0.files.apply_write(name, content, expected)
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        if !self.back_up(name, expected)? {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        let db = self.is_uncertain(name)?;
        let applied = self.0.files.apply_delete(name, expected)?;
        if applied == ApplyOutcome::Applied {
            let forget = "DELETE FROM files WHERE collection = ?1 AND name = ?2";
            db.execute(forget, [&*self.0.name, name])?;
        }
        Ok(applied)
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        self.0.files.merge(conflict)
    }

    fn opened_as(&self) -> Option<u64> {
        Some(self.0.name.number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One line for what the last look knew, and one column for what this one sees. After the
    /// state comes the new row, if there is one.
    #[test]
    fn each_file_is_there_or_waits_or_is_deleted() {
        let time = Duration::from_secs(30);
        let seen = |hash| Seen {
            file: String::new(),
            folder: String::new(),
            stamp: String::new(),
            hash,
        };
        let (old, new) = ([1; 32], [2; 32]);
        let known = [
            ("nothing", None),
            ("deleted", Some(Known::Deleted)),
            ("uncertain", Some(Known::Uncertain)),
            ("read", Some(Known::Read(seen(old)))),
        ];
        let name = |hash| if hash == old { "old" } else { "new" };
        let mut table = String::new();
        for (what, known) in known {
            let sees = [
                Now::Read(seen(new)),
                Now::Unread(String::new()),
                Now::Waits(""),
                Now::Away(time / 2),
                Now::Away(time),
            ];
            let answers = sees.map(|now| {
                let (state, row) = decide(known.as_ref(), now, time);
                let state = match state {
                    Some(RecordState::There(hash)) => name(hash.0),
                    Some(RecordState::Blocked(_)) => "waits",
                    Some(RecordState::Deleted) => "deleted",
                    None => "-",
                };
                state.to_owned()
                    + match row {
                        Some(Known::Read(seen)) if seen.hash == new => "+new",
                        Some(Known::Read(_)) => "+old",
                        Some(Known::Uncertain) => "+uncertain",
                        Some(Known::Deleted) => "+deleted",
                        None => "",
                    }
            });
            table += &format!("{what}: {}\n", answers.join(", "));
        }
        let expected = "\
            nothing: new+new, waits+uncertain, -, -, -\n\
            deleted: new+new, waits+uncertain, deleted, deleted, deleted\n\
            uncertain: new+new, waits+uncertain, waits, waits, -\n\
            read: new+new, waits+uncertain, waits, old, deleted+deleted\n";
        assert_eq!(table, expected);
    }

    #[test]
    fn a_folder_of_another_drive_is_another_one() {
        let time = SystemTime::UNIX_EPOCH;
        assert_ne!(folder_id(1, 2, None), folder_id(3, 2, None));
        assert_eq!(folder_id(1, 2, Some(time)), folder_id(3, 2, Some(time)));
        let later = time + Duration::from_secs(1);
        assert_ne!(folder_id(1, 2, Some(time)), folder_id(1, 2, Some(later)));
    }

    /// A user renames a file, and gives its old name to the file of another record.
    #[test]
    fn a_file_of_another_record_stops_no_deletion() {
        let home = tempfile::tempdir().unwrap();
        let file = |name: &str| home.path().join(name);
        fs::write(file("plan.md"), "a plan").unwrap();
        let found = |name: &str| FoundFile::new(name, file("plan.md"));
        let row = Known::Read(Seen {
            file: file("plan.md").to_str().unwrap().into(),
            folder: folder_of(&file("plan.md")).unwrap(),
            stamp: String::new(),
            hash: [0; 32],
        });
        let waits = |all: &[FoundFile]| waits("one", &row, all);
        assert_eq!(waits(&[found("two")]), None);
        assert!(waits(&[found("one")]).is_some());
        assert!(waits(&[]).is_some());
    }
}
