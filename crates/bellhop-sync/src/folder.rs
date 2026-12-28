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

/// A sync wrote this file, and until a look finds it, nobody knows where it is.
const WRITTEN: &str = "INSERT OR IGNORE INTO files VALUES (?1, ?2, '', '', '', ?3)";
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
    missing: Mutex<HashMap<RecordName, Instant>>,
}

#[derive(Clone, PartialEq)]
struct Row {
    file: String,
    folder: String,
    stamp: String,
    hash: Option<ContentHash>,
}

impl Row {
    /// Ends an old deletion. When the file goes away, it waits like any other one.
    fn unread(found: &Found) -> Self {
        let file = std::path::absolute(&found.file).unwrap_or_default();
        Self {
            folder: folder_of(&file).unwrap_or_default(),
            file: file.to_str().unwrap_or_default().into(),
            stamp: String::new(),
            hash: Some(UNREAD),
        }
    }
}

impl Bellhop {
    /// A collection of files that other programs change too. A file that is missing for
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

    /// Reads a file that has changed. Nothing when it went away since the scan.
    fn look(&self, found: &Found, row: Option<&Row>) -> Result<Option<Row>, CollectionError> {
        if let Some(problem) = &found.problem {
            return Err(problem.clone().into());
        }
        // The next start of the app can be in another folder.
        let path = std::path::absolute(&found.file)?;
        let file = path.to_str().ok_or("its path is not Unicode")?.to_owned();
        // From before the read, so that the next look finds an edit in between.
        let (folder, stamp) = match folder_of(&path).and_then(|it| Ok((it, stamp(&path)?))) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            now => now?,
        };
        let same = |row: &&Row| !stamp.is_empty() && (&row.file, &row.stamp) == (&file, &stamp);
        let hash = match row.filter(same).and_then(|row| row.hash) {
            None => (self.files.read(&found.name)?).map(|content| ContentHash::of(&content)),
            hash => hash,
        };
        Ok(hash.map(|hash| Row {
            file,
            folder,
            stamp,
            hash: Some(hash),
        }))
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
        let mut before = mem::take(&mut *lock(&self.missing));
        let (mut list, mut new) = (Vec::new(), Vec::new());
        for it in &found {
            before.remove(&it.name);
            let row = rows.get(&it.name);
            let is_new = row.is_none_or(|row| row.hash.is_none());
            let state = match self.look(it, row) {
                Ok(None) if !is_new => continue,
                Ok(Some(now)) => {
                    let hash = now.hash.expect("it was read");
                    if row != Some(&now) {
                        new.push((it.name.clone(), now, row.cloned()));
                    }
                    RecordState::There(hash)
                }
                unread => {
                    if is_new {
                        new.push((it.name.clone(), Row::unread(it), row.cloned()));
                    }
                    RecordState::Blocked(match unread {
                        Err(why) => why.to_string(),
                        Ok(_) => AWAY.into(),
                    })
                }
            };
            rows.remove(&it.name);
            list.push((it.name.clone(), state));
        }
        let mut missing = lock(&self.missing);
        for (name, mut row) in rows {
            let state = if let Some(hash) = row.hash {
                let is_placed = !row.file.is_empty();
                if let Some(why) = waits(&name, &row, &found).filter(|_| is_placed) {
                    RecordState::Blocked(why.into())
                } else {
                    let since = *before.get(&name).unwrap_or(&Instant::now());
                    if since.elapsed() >= self.missing_time {
                        // Its folder can be away, so this is no deletion, and it comes back.
                        if !is_placed {
                            continue;
                        }
                        let before = row.clone();
                        row.hash = None;
                        new.push((name.clone(), row, Some(before)));
                        RecordState::Deleted
                    } else {
                        missing.insert(name.clone(), since);
                        match hash == UNREAD {
                            true => RecordState::Blocked(AWAY.into()),
                            false => RecordState::There(hash),
                        }
                    }
                }
            } else {
                RecordState::Deleted
            };
            list.push((name, state));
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
        // First, or an app that stops in between has an old deletion for a file that is there.
        let forget =
            "DELETE FROM files WHERE collection = ?1 AND name = ?2 AND (?3 OR hash IS NULL)";
        let db = self.db()?;
        db.execute(forget, params![&*self.name, name, content.is_none()])?;
        let applied = self.files.apply(name, content, expected)?;
        if applied == Applied::Applied && content.is_some() {
            lock(&self.missing).remove(name);
            let written = params![&*self.name, name, UNREAD.0];
            db.execute(WRITTEN, written)?;
        }
        Ok(applied)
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
