//! Large files that stay on the server. Each has a mark here, and its record is one like any
//! other. **The mark comes before the record, and counts once the state file has the entry of its
//! file**, so a stop between the two deletes nothing.

use std::ops::Range;

use bellhop_protocol::file::{FileRecord, PART};
use bellhop_protocol::wire::Refusal;

use super::*;
use crate::engine::{file_key, whole};
use crate::error::Cause;
use crate::files::entry::open_file_record;
use crate::files::transfer::{Error as FileError, Files};
use crate::transport::CallError;

const LEFT: &str = "SELECT known FROM left_files WHERE collection = ?1";
/// Your user can ask for the file at any time, and that stays.
const LEAVE: &str = "INSERT INTO left_files VALUES (?1, ?2, ?3) ON CONFLICT DO UPDATE
    SET known = json_set(excluded.known, '$.wanted', json(known -> 'wanted'))";
pub(super) const END: &str = "DELETE FROM left_files WHERE collection = ?1 AND name = ?2";
const WANT: &str = "UPDATE left_files SET known = json_set(known, '$.wanted', json('true'))
    WHERE collection = ?1 AND name = ?2";
const ENTRY: &str =
    "SELECT entry FROM files_here WHERE collection = ?1 AND record = ?2 AND file = ?3 AND EXISTS
    (SELECT * FROM left_files WHERE collection = ?4 AND name = ?5 AND known ->> 'file' = ?6)";
/// Of 4 MiB each. A player can need the end of a file first, and picture and sound in turns.
const KEPT: usize = 4;
/// As in the table of files.
const DELETED: &str = "\"Deleted\"";
const FORGET: &str = "DELETE FROM files WHERE collection = ?1 AND name = ?2 AND known = ?3";

/// A large file that is on the server and not on this device. It can go to a window as JSON, and
/// come back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WaitingFile {
    pub name: String,
    pub size: u64,
    /// How many of its bytes are here already.
    pub done: u64,
    /// Whether your app has asked for it with [`SyncedFolder::download`].
    pub wanted: bool,
    /// Which version it is.
    pub(crate) file: FileId,
    pub(crate) hash: [u8; 32],
}

impl<F: FolderStore> SyncedFolder<F> {
    /// The large files that [`FolderStore::auto_download`] has left on the server. It works
    /// offline.
    pub fn waiting_files(&self) -> Result<Vec<WaitingFile>, Error> {
        Ok(match self.has_state()? {
            true => self.left().map_err(StateError::from)?,
            false => Vec::new(),
        })
    }

    /// Gets a file that waits on the server, whatever [`FolderStore::auto_download`] says. A sync
    /// does it, also after a restart of your app.
    pub fn download(&self, name: &str) -> Result<(), Error> {
        if self.has_state()? {
            let want = |db: Connection| db.execute(WANT, [&*self.0.name, name]);
            self.db().and_then(want).map_err(StateError::from)?;
            self.0.name.edited();
        }
        Ok(())
    }

    /// Your user deleted a file that waits on the server, so the next sync deletes it on all
    /// devices. Returns `false` and deletes nothing when it is not the version that your user
    /// saw, or when it no longer waits.
    pub fn delete_waiting(&self, file: &WaitingFile) -> Result<bool, Error> {
        // In one step, because a sync can bring a newer version at any time.
        let end = |mut db: Connection| {
            let tx = db.transaction()?;
            let it = [&*self.0.name, &file.name, &file.file.to_text()];
            let is_there = tx.execute(&format!("{END} AND known ->> 'file' = ?3"), it)? > 0;
            if is_there {
                tx.execute(SET, [&*self.0.name, &file.name, DELETED])?;
            }
            tx.commit().map(|()| is_there)
        };
        let is_there = self.has_state()? && self.db().and_then(end).map_err(StateError::from)?;
        if is_there {
            self.0.name.edited();
        }
        Ok(is_there)
    }

    /// Bytes of a file that waits on the server, such as for a player. They are fewer at the end
    /// of the file, and none after it. Returns `None` when this version does not wait any more:
    /// it is here, or gone, or there is a newer one. Then ask
    /// [`SyncedFolder::waiting_files`] again.
    ///
    /// **It waits for the server**, so call it on a thread of its own, and for a few MB at once.
    /// It keeps the last parts in memory and none on the disk.
    pub fn read_range(
        &self,
        file: &WaitingFile,
        range: Range<u64>,
        cancel: &CancelToken,
    ) -> Result<Option<Vec<u8>>, Error> {
        let connection = self.0.bellhop.on()?.connection.clone();
        let files = Files { connection, cancel };
        let keys = &files.connection.access().bundle.keys;
        let collection = keys.collection_id(&self.0.name);
        let record = keys.record_id(collection, &file.name);
        let entry = |db: Connection| {
            let (id, version) = (file.file.0, file.file.to_text());
            let of = params![
                collection.0,
                record.0,
                id,
                &*self.0.name,
                file.name,
                version
            ];
            db.query_row(ENTRY, of, |row| row.get::<_, Vec<u8>>(0))
                .optional()
        };
        let entry = self.db().and_then(entry).map_err(StateError::from)?;
        let key = file_key(&files.connection);
        let Some(entry) = entry else {
            return Ok(None);
        };
        let record = open_file_record(&key, &entry).filter(|it| it.file.id == file.file);
        let record = record.ok_or(StateError::Damaged)?;
        let (mut at, end, mut bytes) = (range.start, range.end.min(record.size), Vec::new());
        while at < end {
            let part = self.part(&files, &record, (at / PART as u64) as u32)?;
            let part = &part[(at % PART as u64) as usize..];
            let part = &part[..(part.len() as u64).min(end - at) as usize];
            bytes.extend(part);
            at += part.len() as u64;
        }
        Ok(Some(bytes))
    }

    fn part(&self, files: &Files, of: &FileRecord, index: u32) -> Result<Arc<Vec<u8>>, Cause> {
        let which = (of.file.id, index);
        if let Some(it) = lock(&self.0.parts).iter().find(|it| it.0 == which) {
            return Ok(it.1.clone());
        }
        let mut got = Arc::default();
        let read = files.read(of, &[index], &mut |_, part| {
            got = Arc::new(part);
            Ok(())
        });
        read.map_err(|error| match error {
            FileError::Sync(error) => error.0,
            FileError::NotThere | FileError::Damaged(_) => Refusal::NoFile.into(),
            FileError::FileStore(error) => CallError::Network(error).into(),
            error => CallError::Network(error.into()).into(),
        })?;
        let mut parts = lock(&self.0.parts);
        parts.insert(0, (which, got.clone()));
        parts.truncate(KEPT);
        Ok(got)
    }

    pub(super) fn left(&self) -> rusqlite::Result<Vec<WaitingFile>> {
        let db = self.db()?;
        let mut all = db.prepare(LEFT)?;
        let all = all.query_map([&*self.0.name], |row| {
            let it: WaitingFile = json(row.get_ref(0)?.as_str()?)?;
            let done = self.done(it.file);
            Ok(WaitingFile { done, ..it })
        })?;
        all.collect()
    }

    fn done(&self, file: FileId) -> u64 {
        let part = whole(&self.0.state_file, file).with_extension("part");
        fs::metadata(part).map_or(0, |it| it.len())
    }

    pub(super) fn left_at(&self, name: &str) -> rusqlite::Result<Option<WaitingFile>> {
        let (db, one) = (self.db()?, format!("{LEFT} AND name = ?2"));
        let known = db.query_row(&one, [&*self.0.name, name], |row| {
            json(row.get_ref(0)?.as_str()?)
        });
        known.optional()
    }

    /// The file that a change expects here. One that waits on the server is none.
    pub(super) fn if_here(
        &self,
        name: &str,
        expected: Option<ContentHash>,
    ) -> rusqlite::Result<Option<ContentHash>> {
        let left = match expected {
            Some(_) => self.left_at(name)?,
            None => None,
        };
        Ok(expected.filter(|it| left.is_none_or(|left| left.hash != it.0)))
    }

    /// Whether a file that is not here comes now. Else it gets its mark. `left` is the mark from
    /// before.
    pub(super) fn comes(
        &self,
        name: &str,
        record: &FileRecord,
        left: Option<&WaitingFile>,
    ) -> Result<bool, BoxError> {
        // It waits under another name, so this is its copy. The server hears of that first.
        let other = match left {
            Some(_) => None,
            None => (self.left()?.into_iter())
                .filter(|it| it.hash == record.content.0)
                .max_by_key(|it| (it.file == record.file.id, it.wanted)),
        };
        let file = WaitingFile {
            name: name.to_owned(),
            size: record.size,
            done: self.done(record.file.id),
            wanted: (left.or(other.as_ref())).is_some_and(|it| it.wanted),
            file: record.file.id,
            hash: record.content.0,
        };
        let comes = other.is_none() && (file.wanted || self.0.files.auto_download(&file));
        // Your user can have deleted this one since then.
        if !comes && left.is_none_or(|it| it.file != file.file) {
            self.db()?
                .execute(LEAVE, [&*self.0.name, name, &text(&file)?])?;
        }
        Ok(comes)
    }

    /// The mark ends. An older deletion under this name was none of the file on the server.
    /// Returns whether there was a mark.
    pub(super) fn end(&self, name: &str) -> rusqlite::Result<bool> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let is_there = tx.execute(END, [&*self.0.name, name])? > 0;
        if is_there {
            tx.execute(FORGET, [&*self.0.name, name, DELETED])?;
        }
        tx.commit().map(|()| is_there)
    }
}
