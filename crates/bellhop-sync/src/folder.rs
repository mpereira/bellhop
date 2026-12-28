//! Records that are files on the disk, which other programs change too.
//!
//! A file that is not there can be deleted, or away for a moment. This tells one from the
//! other, and reads only the files that have changed.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use std::{fs, mem};

use bellhop_protocol::keys::ContentHash;
use rusqlite::{Connection, params};

use crate::bellhop::Bellhop;
use crate::collection::{
    Applied, Collection, CollectionError, Content, Merge, RecordName, RecordState, Remote,
};
use crate::door::lock;
use crate::error::Error;
use crate::records::OpenName;
use crate::state::{State, StateError};

/// What the last look found. It is in the state file, so it goes with the account: a file that
/// was deleted under one account deletes nothing in the next one.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (
    collection TEXT NOT NULL,
    name TEXT NOT NULL,
    file TEXT NOT NULL,
    -- Which one the file was in, because another one can have its place.
    folder TEXT NOT NULL,
    stamp TEXT NOT NULL,
    -- Nothing once the record is deleted.
    hash BLOB,
    PRIMARY KEY (collection, name)
) STRICT, WITHOUT ROWID";
/// Unless the row has changed since the look began: your user can delete a file while a sync
/// reads it, and that deletion has to stay.
const FOUND: &str = "
INSERT INTO files VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO UPDATE
SET file = excluded.file, folder = excluded.folder, stamp = excluded.stamp, hash = excluded.hash
WHERE file = ?7 AND stamp = ?8 AND hash IS ?9";
/// The stamp is another one each time, so that no look takes it for an older deletion.
const DELETED: &str = "
INSERT OR REPLACE INTO files VALUES (?1, ?2, '', '', hex(randomblob(8)), NULL)";

/// A sync writes this file, and until a look finds it, nobody knows where it is.
const WRITTEN: &str = "
INSERT INTO files VALUES (?1, ?2, '', '', '', ?3) ON CONFLICT DO UPDATE
SET file = '', folder = '', stamp = '', hash = excluded.hash WHERE hash IS NULL";
/// In place of the hash of a file that is new or came back, and that nobody has read.
const UNREAD: ContentHash = ContentHash([0; 32]);
const AWAY: &str = "its file is not there now";

/// The app's own files. A record has one file, and its content depends on nothing but this file
/// and the place where it is.
pub trait Folder {
    /// Every record that has a file now. Fails when the folder is not the right one, such as
    /// when a drive is not there.
    fn scan(&self) -> Result<Vec<Found>, CollectionError>;

    /// See [`Collection::read`]. An error lets the record wait.
    fn read(&self, name: &str) -> Result<Option<Content>, CollectionError>;

    /// See [`Collection::apply`]. **A name comes from another device**, so one that becomes a
    /// path needs a check that it stays in the folder.
    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError>;

    /// See [`Collection::merge`].
    fn merge(
        &self,
        name: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Result<Merge, CollectionError>;
}

/// A record that has a file.
pub struct Found {
    pub name: RecordName,
    pub file: PathBuf,
    /// Why the file is not right now, such as two files for one record. See
    /// [`RecordState::Blocked`].
    pub problem: Option<String>,
}

/// From [`Bellhop::folder`].
pub struct FolderCollection<F> {
    name: OpenName,
    files: F,
    missing_time: Duration,
    state_file: PathBuf,
    /// Since when a file is not there. A restart begins anew, which only takes longer.
    pub(crate) missing: Mutex<HashMap<RecordName, Instant>>,
}

#[derive(Clone, PartialEq)]
struct Row {
    file: String,
    folder: String,
    stamp: String,
    hash: Option<ContentHash>,
}

/// What a look sees of one record.
enum Now {
    Read(Row),
    /// The scan found its file, but nobody could read it.
    Unread(Row, String),
    /// Its file is not found, and something else than a deletion can be the reason.
    Waits(&'static str),
    /// Its file is not there, for this long.
    Away(Duration),
}

/// Deleted, or only missing? Each answer is given here, from the row of the last look and from
/// what this one sees. With it comes the new row, if there is one.
fn decide(
    known: Option<&Row>,
    now: Now,
    missing_time: Duration,
) -> (Option<RecordState>, Option<Row>) {
    use RecordState::{Blocked, Deleted, There};
    let old = known.and_then(|row| Some((row, row.hash?)));
    match (old, now) {
        (_, Now::Read(row)) => (row.hash.map(There), Some(row)),
        // This ends an old deletion. When the file goes away, it waits like any other one.
        (None, Now::Unread(row, why)) => (Some(Blocked(why)), Some(row)),
        (Some(_), Now::Unread(_, why)) => (Some(Blocked(why)), None),
        (None, _) => (known.map(|_| Deleted), None),
        (Some(_), Now::Waits(why)) => (Some(Blocked(why.into())), None),
        (Some((_, UNREAD)), Now::Away(time)) if time < missing_time => {
            (Some(Blocked(AWAY.into())), None)
        }
        (Some((_, hash)), Now::Away(time)) if time < missing_time => (Some(There(hash)), None),
        // Its folder can be away, so this is no deletion, and it comes back.
        (Some((row, _)), Now::Away(_)) if row.file.is_empty() => (None, None),
        (Some((row, _)), Now::Away(_)) => {
            let row = Row {
                hash: None,
                ..row.clone()
            };
            (Some(Deleted), Some(row))
        }
    }
}

impl Bellhop {
    /// A collection of files that other programs change too. A file that no sync finds for
    /// `missing_time` counts as deleted. That is longer than a program needs to replace a file,
    /// and zero when only your app writes. The name is taken until this is dropped, as with
    /// [`Bellhop::collection`].
    ///
    /// Outside of Unix, an edit is not noticed that keeps the size and sets the time back.
    pub fn folder<F: Folder>(
        &self,
        name: &str,
        missing_time: Duration,
        files: F,
    ) -> Result<FolderCollection<F>, Error> {
        Ok(FolderCollection {
            name: self.open_name(name)?,
            files,
            missing_time,
            state_file: self.config().state_file(),
            missing: Mutex::default(),
        })
    }
}

impl<F: Folder> FolderCollection<F> {
    /// Your user deleted the record in your app, so it counts without a wait. Call it once the
    /// file is gone. A file that comes back makes it a record again.
    pub fn deleted(&self, name: &str) -> Result<(), Error> {
        // Without an account there is nobody to tell.
        if self.state_file.exists() {
            let set = |db: Connection| db.execute(DELETED, [&*self.name, name]);
            self.db().and_then(set).map_err(StateError::from)?;
        }
        Ok(())
    }

    /// For each call, because the file goes with the account.
    fn db(&self) -> rusqlite::Result<Connection> {
        let db = State::there(&self.state_file)?;
        db.execute_batch(SCHEMA)?;
        Ok(db)
    }

    /// Whether the last look found it, and nobody has deleted it since.
    fn is_known(&self, name: &str) -> rusqlite::Result<bool> {
        let known = "SELECT EXISTS (SELECT 1 FROM files
                     WHERE collection = ?1 AND name = ?2 AND hash IS NOT NULL)";
        (self.db()?).query_row(known, [&*self.name, name], |row| row.get(0))
    }

    fn rows(&self, db: &Connection) -> rusqlite::Result<HashMap<RecordName, Row>> {
        let mut rows =
            db.prepare("SELECT name, file, folder, stamp, hash FROM files WHERE collection = ?1")?;
        let rows = rows.query_map([&*self.name], |row| {
            let now = Row {
                file: row.get(1)?,
                folder: row.get(2)?,
                stamp: row.get(3)?,
                hash: row.get::<_, Option<_>>(4)?.map(ContentHash),
            };
            Ok((row.get(0)?, now))
        })?;
        rows.collect()
    }

    /// Reads a file that has changed.
    fn look(&self, found: &Found, known: Option<&Row>) -> Now {
        // The next start of the app can be in another folder.
        let path = std::path::absolute(&found.file).unwrap_or_default();
        // From before the read, so that the next look finds an edit in between.
        let seen = folder_of(&path).and_then(|folder| Ok((folder, stamp(&path)?)));
        let mut now = Row {
            file: String::new(),
            folder: String::new(),
            stamp: String::new(),
            hash: Some(UNREAD),
        };
        // Only a file that was seen has a place. Another folder can be there since the scan.
        if let (Ok((folder, _)), Some(file)) = (&seen, path.to_str()) {
            (now.file, now.folder) = (file.into(), folder.clone());
        }
        let read = || {
            if let Some(problem) = &found.problem {
                return Err(problem.clone().into());
            }
            let (_, stamp) = seen?;
            path.to_str().ok_or("its path is not Unicode")?;
            let same =
                |row: &&Row| !stamp.is_empty() && (&row.file, &row.stamp) == (&now.file, &stamp);
            let hash = match known.filter(same).and_then(|row| row.hash) {
                None => (self.files.read(&found.name)?).map(|content| ContentHash::of(&content)),
                hash => hash,
            };
            Ok::<_, CollectionError>((stamp, hash.ok_or(AWAY)?))
        };
        match read() {
            Ok((stamp, hash)) => Now::Read(Row {
                stamp,
                hash: Some(hash),
                ..now
            }),
            Err(why) => Now::Unread(now, why.to_string()),
        }
    }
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
fn waits(name: &str, row: &Row, found: &[Found]) -> Option<&'static str> {
    let file = Path::new(&row.file);
    if row.file.is_empty() {
        return None;
    }
    if folder_of(file).ok().as_ref() != Some(&row.folder) {
        return Some("its folder is not there");
    }
    match fs::symlink_metadata(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(_) => Some("its file cannot be read"),
        // Not its target, which can be the file of another record.
        Ok(it) if it.is_symlink() => Some("its file is a link now"),
        Ok(_) => {
            // Another record can have it now, and "Plan.md" can be the file of "plan.md".
            let there = file.canonicalize().ok();
            let has_it = |it: &Found| it.name != name && it.file.canonicalize().ok() == there;
            (there.is_none() || !found.iter().any(has_it))
                .then_some("its file is there, and is no record now")
        }
    }
}

impl<F: Folder> Collection for FolderCollection<F> {
    fn name(&self) -> &str {
        &self.name
    }

    fn list(&self) -> Result<Vec<(RecordName, RecordState)>, CollectionError> {
        let mut db = self.db()?;
        let mut rows = self.rows(&db)?;
        let found = self.files.scan()?;
        // Only a file that is away now still waits.
        let before = mem::take(&mut *lock(&self.missing));
        let (mut list, mut new) = (Vec::new(), Vec::new());
        let mut add = |name: &str, known: Option<Row>, now| {
            let (state, row) = decide(known.as_ref(), now, self.missing_time);
            list.extend(state.map(|state| (name.to_owned(), state)));
            if row.is_some() && row != known {
                new.extend(row.map(|row| (name.to_owned(), row, known)));
            }
        };
        for it in &found {
            let known = rows.remove(&it.name);
            let now = self.look(it, known.as_ref());
            add(&it.name, known, now);
        }
        for (name, row) in rows {
            let now = waits(&name, &row, &found).map_or_else(
                || {
                    let since = *before.get(&name).unwrap_or(&Instant::now());
                    lock(&self.missing).insert(name.clone(), since);
                    Now::Away(since.elapsed())
                },
                Now::Waits,
            );
            add(&name, Some(row), now);
        }
        let tx = db.transaction()?;
        for (name, now, before) in new {
            let hash = |row: &Row| row.hash.map(|it| it.0);
            let (file, stamp) = before.as_ref().map(|it| (&it.file, &it.stamp)).unzip();
            let old = before.as_ref().and_then(hash);
            tx.execute(
                FOUND,
                params![
                    &*self.name,
                    name,
                    now.file,
                    now.folder,
                    now.stamp,
                    hash(&now),
                    file,
                    stamp,
                    old
                ],
            )?;
        }
        tx.commit()?;
        Ok(list)
    }

    fn read(&self, name: &str) -> Result<Option<Content>, CollectionError> {
        let content = self.files.read(name)?;
        // Another program can be about to put its edit there. A version from another device
        // that came first would go under with it.
        if content.is_none() && self.is_known(name)? {
            return Err(AWAY.into());
        }
        if content.is_some() {
            lock(&self.missing).remove(name);
        }
        Ok(content)
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        let db = self.db()?;
        // First, or an app that stops in between has an old deletion for a file that is there,
        // or no wait for one that goes away.
        let is_new =
            content.is_some() && db.execute(WRITTEN, params![&*self.name, name, UNREAD.0])? > 0;
        let applied = self.files.apply(name, content, expected);
        // A deletion that did not happen leaves the row, because the file can be away.
        let is_gone = match &applied {
            Ok(Applied::Applied) => {
                lock(&self.missing).remove(name);
                content.is_none()
            }
            Ok(_) => false,
            Err(_) => is_new,
        };
        if is_gone {
            let forget = "DELETE FROM files WHERE collection = ?1 AND name = ?2";
            db.execute(forget, [&*self.name, name])?;
        }
        applied
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Result<Merge, CollectionError> {
        self.files.merge(name, base, local, remote)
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
        let row = |file: &str, hash| Row {
            file: file.into(),
            folder: String::new(),
            stamp: String::new(),
            hash,
        };
        let (old, new) = (ContentHash([1; 32]), ContentHash([2; 32]));
        let known = [
            ("nothing", None),
            ("deleted", Some(row("a", None))),
            ("written", Some(row("", Some(UNREAD)))),
            ("unread", Some(row("a", Some(UNREAD)))),
            ("read", Some(row("a", Some(old)))),
        ];
        let name = |hash| match hash {
            Some(it) if it == old => "old",
            Some(it) if it == new => "new",
            Some(_) => "unread",
            None => "deleted",
        };
        let mut table = String::new();
        for (what, known) in known {
            let sees = [
                Now::Read(row("a", Some(new))),
                Now::Unread(row("a", Some(UNREAD)), String::new()),
                Now::Waits(""),
                Now::Away(time / 2),
                Now::Away(time),
            ];
            let answers = sees.map(|now| {
                let (state, row) = decide(known.as_ref(), now, time);
                let state = match state {
                    Some(RecordState::There(hash)) => name(Some(hash)),
                    Some(RecordState::Blocked(_)) => "waits",
                    Some(RecordState::Deleted) => "deleted",
                    None => "-",
                };
                let row = row.map(|row| format!("+{}", name(row.hash)));
                state.to_owned() + &row.unwrap_or_default()
            });
            table += &format!("{what}: {}\n", answers.join(", "));
        }
        let expected = "\
            nothing: new+new, waits+unread, -, -, -\n\
            deleted: new+new, waits+unread, deleted, deleted, deleted\n\
            written: new+new, waits, waits, waits, -\n\
            unread: new+new, waits, waits, waits, deleted+deleted\n\
            read: new+new, waits, waits, old, deleted+deleted\n";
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
        let found = |name: &str| Found {
            name: name.into(),
            file: file("plan.md"),
            problem: None,
        };
        let row = Row {
            file: file("plan.md").to_str().unwrap().into(),
            folder: folder_of(&file("plan.md")).unwrap(),
            stamp: String::new(),
            hash: None,
        };
        let waits = |all: &[Found]| waits("one", &row, all);
        assert_eq!(waits(&[found("two")]), None);
        assert!(waits(&[found("one")]).is_some());
        assert!(waits(&[]).is_some());
    }
}
