//! Large files that stay on the server. Each has a mark here, and its record is one like any
//! other. **The mark comes before the record, and counts once the state file has the entry of its
//! file**, so a stop between the two deletes nothing.

use std::ops::Range;

use bellhop_protocol::file::{FileRecord, PART, Padded};
use bellhop_protocol::wire::{Call, Changes, FileCall, Refusal, Row};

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
/// But not while Bellhop takes the file out, because its row says where the file is.
const DELETE: &str = "DELETE FROM left_files WHERE collection = ?1 AND name = ?2
    AND known ->> 'file' = ?3 AND
    (SELECT known ->> 'Out' FROM files WHERE collection = ?1 AND name = ?2) IS NULL";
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
    /// Of the record. [`SyncedFolder::download`] takes it.
    pub name: String,
    /// The whole file, in bytes.
    pub size: u64,
    /// How many of its bytes are here already.
    pub done: u64,
    /// Whether your app has asked for it with [`SyncedFolder::download`].
    pub wanted: bool,
    /// Which version it is.
    pub(crate) file: FileId,
    pub(crate) hash: [u8; 32],
    /// Your user has removed the download, so only `download` brings it back.
    pub(crate) removed: bool,
}

impl<F: FolderStore> SyncedFolder<F> {
    /// The large files that [`FolderStore::auto_download`] has left on the server, or
    /// [`SyncedFolder::remove_download`]. It works offline.
    ///
    /// ```
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, photos) = example::video_on_the_server(&server, data.path());
    /// for file in photos.waiting_files()? {
    ///     println!("{} is on the server, with {} bytes", file.name, file.size);
    /// }
    /// # assert_eq!(photos.waiting_files()?[0].name, "beach.mov");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn waiting_files(&self) -> Result<Vec<WaitingFile>, Error> {
        Ok(match self.has_state()? {
            true => self.left()?,
            false => Vec::new(),
        })
    }

    /// Gets a file that waits on the server, whatever [`FolderStore::auto_download`] says. A sync
    /// does it, also after a restart of your app.
    ///
    /// ```
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, photos) = example::video_on_the_server(&server, data.path());
    /// photos.download("beach.mov")?; // the next sync gets it
    /// # bellhop.sync_if_on(&[&photos], &bellhop_sync::CancelToken::new())?;
    /// # assert!(data.path().join("photos/beach.mov").exists());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn download(&self, name: &str) -> Result<(), Error> {
        if self.has_state()? {
            let want = self.db()?.execute(WANT, [&*self.0.name, name]);
            want.map_err(StateError::from)?;
            self.0.name.edited();
        }
        Ok(())
    }

    /// Frees the room that a large file takes here. It is in [`SyncedFolder::waiting_files`] from
    /// then on, also each newer version, and [`SyncedFolder::download`] brings it back. In one
    /// rare case it comes by itself: your app stops just as a newer version arrives.
    ///
    /// Returns `false` and removes nothing when the file has changes that are not on the server
    /// yet, is in use, or has news that this device does not know. Then try again after the next
    /// sync. As with [`SyncedFolder::delete_waiting`], it is also the answer for a name without
    /// such a file. When the server does not answer or has lost a part, that is an error, and
    /// the file stays too.
    ///
    /// **It waits for the server and for a sync that runs**, so call it on a thread of its own.
    ///
    /// ```
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, photos) = example::video_on_the_server(&server, data.path());
    /// # photos.download("beach.mov")?;
    /// # let cancel = bellhop_sync::CancelToken::new();
    /// # bellhop.sync_if_on(&[&photos], &cancel)?;
    /// # bellhop.sync_if_on(&[&photos], &cancel)?; // sees the file that has come
    /// if photos.remove_download("beach.mov", &cancel)? {
    ///     println!("The video is only on the server now");
    /// } else {
    ///     println!("The video has to stay for now"); // try again after the next sync
    /// }
    /// # assert!(!data.path().join("photos/beach.mov").exists());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn remove_download(&self, name: &str, cancel: &CancelToken) -> Result<bool, Error> {
        let account = self.0.bellhop.on()?;
        let connection = &account.connection;
        let remove = |state: &State| {
            let keys = connection.access().bundle.keys.clone();
            let id = keys.collection_id(&self.0.name);
            let of = (id, keys.record_id(id, name));
            let is_large = self.is_large(name).map_err(Cause::Collection)?;
            let (held, entry) = (state.held(id, of.1)?, state.file_entry(of)?);
            let (true, Some(held), Some(entry)) = (is_large, held, entry) else {
                return Ok(false);
            };
            let file = open_file_record(&file_key(connection), &entry);
            let file = file.ok_or(StateError::Damaged)?;
            // What this device knows can be old, also when nobody noticed a restore. So the server
            // gives the record once more. A page has at least one.
            let after = held.row.map_or(0, |it| it.seq).saturating_sub(1);
            let rows = connection.ask::<Changes>(cancel, &Call::Changes { after, bytes: 0 })?;
            let this = Some(file.file.id);
            let names_it = |it: &Row| (it.collection, it.record) == of && it.file_id == this;
            if !rows.value.rows.first().is_some_and(names_it) {
                return Ok(false);
            }
            let (id, size) = (file.file.id, Padded::of(file.size));
            let whole = Call::File(FileCall::IsWhole { file: id, size });
            let answer = connection.ask::<bool>(cancel, &whole)?;
            if state.progress()?.generation != Some(answer.generation) {
                return Err(Refusal::GenerationChanged.into());
            }
            if !answer.value {
                return Err(Refusal::NoFile.into());
            }
            let mark = self.waiting(name, &file, false, true);
            let is_out = self.take_out(name, file.content, Some(&mark));
            is_out.map_err(Cause::Collection)
        };
        Ok(account.between_syncs(cancel, remove)?)
    }

    /// Your user deleted a file that waits on the server, so the next sync deletes it on all
    /// devices. Returns `false` and deletes nothing when it is not the version that your user
    /// saw, or when it no longer waits.
    pub fn delete_waiting(&self, file: &WaitingFile) -> Result<bool, Error> {
        // In one step, because a sync can bring a newer version at any time.
        let end = || {
            let mut db = self.db()?;
            let tx = db.transaction()?;
            let it = [&*self.0.name, &file.name, &file.file.to_text()];
            let is_there = tx.execute(DELETE, it)? > 0;
            if is_there {
                tx.execute(SET, [&*self.0.name, &file.name, DELETED])?;
            }
            tx.commit()?;
            Ok::<_, StateError>(is_there)
        };
        let is_there = self.has_state()? && end()?;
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
    ///
    /// ```
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, photos) = example::video_on_the_server(&server, data.path());
    /// # let cancel = bellhop_sync::CancelToken::new();
    /// # let play = |bytes: &[u8]| assert_eq!(bytes, b"sun, sand and sea");
    /// if let Some(video) = photos.waiting_files()?.iter().find(|it| it.name == "beach.mov")
    ///     && let Some(bytes) = photos.read_range(video, 0..1_000_000, &cancel)?
    /// {
    ///     play(&bytes);
    /// }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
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
        let (id, version) = (file.file.0, file.file.to_text());
        let of = params![
            collection.0,
            record.0,
            id,
            &*self.0.name,
            file.name,
            version
        ];
        let entry = (self.db()?).query_row(ENTRY, of, |row| row.get::<_, Vec<u8>>(0));
        let entry = entry.optional().map_err(StateError::from)?;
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

    pub(super) fn left(&self) -> Result<Vec<WaitingFile>, StateError> {
        let db = self.db()?;
        let mut all = db.prepare(LEFT)?;
        let all = all.query_map([&*self.0.name], |row| {
            let it: WaitingFile = json(row.get_ref(0)?.as_str()?)?;
            let done = self.done(it.file);
            Ok(WaitingFile { done, ..it })
        })?;
        Ok(all.collect::<Result<_, _>>()?)
    }

    fn done(&self, file: FileId) -> u64 {
        let part = whole(&self.0.state_file, file).with_extension("part");
        fs::metadata(part).map_or(0, |it| it.len())
    }

    pub(super) fn left_at(&self, name: &str) -> Result<Option<WaitingFile>, StateError> {
        let (db, one) = (self.db()?, format!("{LEFT} AND name = ?2"));
        let known = db.query_row(&one, [&*self.0.name, name], |row| {
            json(row.get_ref(0)?.as_str()?)
        });
        Ok(known.optional()?)
    }

    /// The file that a change expects here. One that waits on the server is none.
    pub(super) fn if_here(
        &self,
        name: &str,
        expected: Option<ContentHash>,
    ) -> Result<Option<ContentHash>, StateError> {
        let left = match expected {
            Some(_) => self.left_at(name)?,
            None => None,
        };
        Ok(expected.filter(|it| left.is_none_or(|left| left.hash != it.0)))
    }

    /// Whether a file that is not here comes now. Else it gets its mark. `left` is the mark from
    /// before. A file that is whole needs no download.
    pub(super) fn comes(
        &self,
        name: &str,
        record: &FileRecord,
        left: Option<&WaitingFile>,
        is_whole: bool,
    ) -> Result<bool, BoxError> {
        // It waits under another name, so this is its copy. The server hears of that first.
        let other = match left {
            Some(_) => None,
            None => (self.left()?.into_iter())
                .filter(|it| it.hash == record.content.0)
                .max_by_key(|it| (it.file == record.file.id, it.wanted)),
        };
        let before = left.or(other.as_ref());
        let is = |it: fn(&WaitingFile) -> bool| before.is_some_and(it);
        let file = self.waiting(name, record, is(|it| it.wanted), is(|it| it.removed));
        let comes = (is_whole && !file.removed)
            || other.is_none() && (file.wanted || self.comes_by_itself(&file));
        // Your user can have deleted this one since then.
        if !comes && left.is_none_or(|it| it.file != file.file) {
            self.leave(&file)?;
        }
        Ok(comes)
    }

    pub(super) fn comes_by_itself(&self, file: &WaitingFile) -> bool {
        !file.removed && self.0.files.auto_download(file)
    }

    fn waiting(&self, name: &str, of: &FileRecord, wanted: bool, removed: bool) -> WaitingFile {
        WaitingFile {
            name: name.to_owned(),
            size: of.size,
            done: self.done(of.file.id),
            wanted,
            file: of.file.id,
            hash: of.content.0,
            removed,
        }
    }

    pub(super) fn leave(&self, file: &WaitingFile) -> Result<(), BoxError> {
        (self.db()?).execute(LEAVE, [&*self.0.name, &file.name, &text(file)?])?;
        Ok(())
    }

    /// The mark ends. An older deletion under this name was none of the file on the server.
    /// Returns whether there was a mark.
    pub(super) fn end(&self, name: &str) -> Result<bool, StateError> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let is_there = tx.execute(END, [&*self.0.name, name])? > 0;
        if is_there {
            tx.execute(FORGET, [&*self.0.name, name, DELETED])?;
        }
        tx.commit()?;
        Ok(is_there)
    }
}
