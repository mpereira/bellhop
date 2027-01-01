//! Records that are files on the disk, which other programs change too.
//!
//! A file that is not there can be deleted, or away for a moment. This tells one from the
//! other, and reads only the files that have changed.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::io::{self, ErrorKind, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use bellhop_protocol::envelope::Body;
use bellhop_protocol::ids::FileId;
use bellhop_protocol::keys::ContentHash;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::bellhop::Bellhop;
use crate::door::lock;
use crate::engine::CancelToken;
use crate::error::Error;
use crate::kv::OpenName;
use crate::state::{State, StateError, json, text};
#[cfg(doc)]
use crate::status::ProblemKind;
use crate::status::{FOLDER_GONE, NOT_A_RECORD};
use crate::store::{
    ApplyOutcome, BoxError, Conflict, Listed, MergeOutcome, RecordState, RecordStore,
    UNTIL_NEXT_LOOK, bytes,
};
// There a test can change the disk between any two calls.
#[cfg(feature = "testing")]
use crate::testing::fs;
#[cfg(not(feature = "testing"))]
use std::fs;

mod large;
mod left;

pub(crate) use large::put_back_all;
pub use left::WaitingFile;

const ALL: &str = "SELECT name, change, known FROM files WHERE collection = ?1";
const ONE: &str = "SELECT name, change, known FROM files WHERE collection = ?1 AND name = ?2";
/// Unless a look has found it since.
const FORGET: &str = "DELETE FROM files WHERE collection = ?1 AND name = ?2 AND change = ?3";
const SET: &str = "INSERT OR REPLACE INTO files VALUES (?1, ?2, random(), ?3)";
/// Unless something has changed since the look began: your user can delete a file while a sync
/// reads it, and that deletion has to stay.
const FOUND: &str = "
INSERT OR REPLACE INTO files SELECT ?1, ?2, random(), ?3
WHERE (SELECT change FROM files WHERE collection = ?1 AND name = ?2) IS ?4";
/// So long after a change, another one has another time.
const REST: Duration = Duration::from_secs(2);
const AWAY: &str = "its file is not there now";

/// The app's own files. A record has one file, and its content depends on nothing but this file
/// and the place where it is.
pub trait FolderStore: Send + Sync {
    /// Every record that has a file now. Fails when the folder is not the right one, such as
    /// when a drive is not there. One that has gone since is no error.
    fn scan(&self) -> Result<Vec<FoundFile>, BoxError>;

    /// See [`RecordStore::read`]. An error lets the record wait, and each list tries it again.
    /// It does not read a file again that has not changed for a few seconds.
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError>;

    /// Keeps a file that a change from another device is about to replace or delete. Your user
    /// can get it back when that was wrong. After an error the record stays as it is.
    ///
    /// Move [`OldFile::path`] to a safe place, and **return only once it is safely on the disk**.
    /// Call [`File::sync_all`](std::fs::File::sync_all) before the move, because Bellhop does not.
    /// An app that keeps old versions itself returns at once. A large file is then gone for good.
    /// **Do not touch the file of the record itself**, because the change still has to find it
    /// there. [`BackupDir`] does this.
    fn back_up(&self, old: &OldFile<'_>) -> Result<(), BoxError>;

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

    /// Where a file belongs that is [`FoundFile::large`]. **The name comes from another
    /// device**, so check that the path stays in the folder. Without this method, Bellhop
    /// downloads no large file, and the report names each one in `failed`.
    fn path_of(&self, _name: &str) -> Result<PathBuf, BoxError> {
        Err("this app takes no large files".into())
    }

    /// Whether a large file that is not here comes by itself, such as only on Wi-Fi or below a
    /// size. Else it stays on the server and is one of [`SyncedFolder::waiting_files`]. Each
    /// sync asks again, also more than once. A new version of a file that is here always comes,
    /// and none of one that [`SyncedFolder::remove_download`] has removed.
    ///
    /// ```
    /// # use bellhop_sync::testing::example::YourFiles as Files;
    /// # use bellhop_sync::*;
    /// # use std::path::PathBuf;
    /// # struct YourFiles { files: Files, is_on_wifi: bool }
    /// impl FolderStore for YourFiles {
    ///     fn auto_download(&self, file: &WaitingFile) -> bool {
    ///         self.is_on_wifi || file.size < 5_000_000
    ///     }
    ///     // and the other methods
    /// #     fn scan(&self) -> Result<Vec<FoundFile>, BoxError> { self.files.scan() }
    /// #     fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> { self.files.read(name) }
    /// #     fn back_up(&self, old: &OldFile<'_>) -> Result<(), BoxError> { self.files.back_up(old) }
    /// #     fn apply_write(&self, name: &str, new: &[u8], old: Option<ContentHash>) -> Result<ApplyOutcome, BoxError> {
    /// #         self.files.apply_write(name, new, old)
    /// #     }
    /// #     fn apply_delete(&self, name: &str, old: ContentHash) -> Result<ApplyOutcome, BoxError> {
    /// #         self.files.apply_delete(name, old)
    /// #     }
    /// #     fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> { self.files.merge(conflict) }
    /// #     fn path_of(&self, name: &str) -> Result<PathBuf, BoxError> { self.files.path_of(name) }
    /// }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    fn auto_download(&self, _file: &WaitingFile) -> bool {
        true
    }

    /// How long no sync finds the file of this record before it counts as deleted, on all devices.
    /// It is longer than a program needs to replace a file, and zero only when nobody but your app
    /// writes there. The time begins anew with each start of your app.
    ///
    /// The name is the one of the record, as in [`FolderStore::scan`]. **It can be new to your
    /// app**, when the record came from another device and its file could not be written. Each look
    /// asks for each file that it does not find, so answer fast. The newest answer counts for the
    /// whole time that the file is away.
    fn delete_after(&self, _name: &str) -> Duration {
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

    fn back_up(&self, old: &OldFile<'_>) -> Result<(), BoxError> {
        (**self).back_up(old)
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

    fn path_of(&self, name: &str) -> Result<PathBuf, BoxError> {
        (**self).path_of(name)
    }

    fn auto_download(&self, file: &WaitingFile) -> bool {
        (**self).auto_download(file)
    }

    fn delete_after(&self, name: &str) -> Duration {
        (**self).delete_after(name)
    }
}

/// A file that a change from another device is about to replace or delete.
#[derive(Debug)]
#[non_exhaustive]
pub struct OldFile<'a> {
    /// Of the record.
    pub name: &'a str,
    /// Your app can move or delete what is here. It has the name of the record's file.
    pub path: &'a Path,
    /// Of its content.
    pub hash: ContentHash,
    /// Whether it counts for the limit of a [`BackupDir`].
    pub large: bool,
}

/// A folder with backups of files. It holds nothing else, and is no part of what syncs.
#[derive(Clone, Debug)]
pub struct BackupDir {
    dir: PathBuf,
    keep_for: Duration,
    max_bytes: u64,
}

impl BackupDir {
    /// Each backup goes at the first [`save`](Self::save) after `keep_for`. When the large files
    /// have more than `max_bytes` together, the oldest of them go first. The newest one stays,
    /// and the others do not count.
    pub fn new(dir: impl Into<PathBuf>, keep_for: Duration, max_bytes: u64) -> Self {
        Self {
            dir: dir.into(),
            keep_for,
            max_bytes,
        }
    }

    /// Moves the file to `notes/2026-12-29_14-05-33_UTC-<number>/plan.md`, or to `files/…` when
    /// it is large. The number comes from the name and the content, so a change that fails at
    /// each sync does not fill the disk.
    pub fn save(&self, old: &OldFile<'_>) -> Result<(), BoxError> {
        let name = old.path.file_name().ok_or("the file has no name")?;
        // After a power cut, a backup is whole. A large file was on the disk long before.
        if !old.large {
            fs::File::options().write(true).open(old.path)?.sync_all()?;
        }
        let dir = self.dir.join(if old.large { "files" } else { "notes" });
        let what = [&old.hash.0, name.as_encoded_bytes()].concat();
        let number = u64::from_be_bytes(ContentHash::of(&what).0[..8].try_into()?);
        fs::create_dir_all(&dir)?;
        let folder = dir.join(backup_name(&time(0)?, number));
        // The same file is new again.
        let there = backups(&dir)?.into_iter().find(|it| it.number == number);
        match there {
            Some(there) => fs::rename(there.folder, &folder)?,
            None => fs::create_dir_all(&folder)?,
        }
        move_file(old.path, &folder.join(name))?;
        // The next one tries again.
        let _ = self.delete_old(&dir, &folder, old.large);
        Ok(())
    }

    fn delete_old(&self, dir: &Path, newest: &Path, large: bool) -> io::Result<()> {
        let mut all = backups(dir)?;
        // Another one can have the same second, or a later one from a clock that was wrong.
        all.sort_by_key(|it| (it.folder != newest, Reverse(it.time.clone())));
        let keep_for = i64::try_from(self.keep_for.as_secs()).unwrap_or(i64::MAX);
        // Without a time, such as one before the year 0, none is too old.
        let oldest = time(-keep_for).unwrap_or_default();
        let mut bytes = 0;
        for backup in all {
            for file in fs::read_dir(&backup.folder)? {
                bytes += file?.metadata()?.len();
            }
            let is_too_much = large && backup.folder != newest && bytes > self.max_bytes;
            if is_too_much || backup.time < oldest {
                fs::remove_dir_all(&backup.folder)?;
            }
        }
        Ok(())
    }
}

struct Backup {
    folder: PathBuf,
    time: String,
    number: u64,
}

/// Nothing else counts, also when your app names the wrong folder.
fn backups(dir: &Path) -> io::Result<Vec<Backup>> {
    let backup = |it: fs::DirEntry| {
        let name = it.file_name().into_string().ok()?;
        let (time, number) = name.rsplit_once('-').filter(|it| it.1.len() == 16)?;
        let number = u64::from_str_radix(number, 16).ok()?;
        let shape = time.replace(|it: char| it.is_ascii_digit(), "0");
        let is_ours = shape == "0000-00-00_00-00-00_UTC" && name == backup_name(time, number);
        is_ours.then_some(Backup {
            folder: it.path(),
            time: time.to_owned(),
            number,
        })
    };
    Ok(fs::read_dir(dir)?.flatten().filter_map(backup).collect())
}

fn backup_name(time: &str, number: u64) -> String {
    format!("{time}-{number:016x}")
}

/// So many seconds from now, for a person who looks for an old file. A later one is greater, also
/// in the night in which the clocks go back.
fn time(seconds: i64) -> rusqlite::Result<String> {
    let time = "SELECT strftime('%Y-%m-%d_%H-%M-%S_UTC', 'now', ?1 || ' seconds')";
    Connection::open_in_memory()?.query_row(time, [seconds], |row| row.get(0))
}

/// No folder in it goes, because the app can have its backups there.
fn remove_files(folder: &Path) -> io::Result<()> {
    for it in fs::read_dir(folder)?.flatten() {
        let _ = fs::remove_file(it.path());
    }
    fs::remove_dir(folder)
}

/// On another drive this is a copy, which is there whole or not at all.
fn move_file(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(error) if error.kind() == ErrorKind::CrossesDevices => copy_file(from, to),
        moved => moved,
    }
}

fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    let part = to.with_added_extension("part");
    let copy = || {
        let (mut old, mut new) = (fs::File::open(from)?, fs::File::create(&part)?);
        io::copy(&mut old, &mut new)?;
        new.set_modified(old.metadata()?.modified()?)?;
        new.sync_all()?;
        fs::rename(&part, to)
    };
    let copied = copy();
    if copied.is_err() {
        let _ = fs::remove_file(part);
    }
    copied
}

/// A record that has a file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FoundFile {
    /// Of the record, and the same on all devices, such as the path inside your folder.
    pub name: String,
    /// Where the file is on this device.
    pub path: PathBuf,
    /// Why the file is not right now, such as two files for one record. See
    /// [`RecordState::Blocked`].
    pub problem: Option<String>,
    /// Bellhop moves this file itself, in parts, such as a picture or a video. Then
    /// [`FolderStore::read`] and the methods that write, delete and merge never get it. The mark
    /// counts when the file is new or has another content.
    pub large: bool,
}

impl FoundFile {
    /// Without a problem.
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            problem: None,
            large: false,
        }
    }
}

/// From [`Bellhop::synced_folder`]. A clone is the same one.
pub struct SyncedFolder<F>(pub(crate) Arc<Opened<F>>);

pub(crate) struct Opened<F> {
    name: OpenName,
    files: F,
    state_file: PathBuf,
    min_free_bytes: u64,
    bellhop: Bellhop,
    /// The last parts that [`SyncedFolder::read_range`] got, because a player reads less at once.
    parts: Mutex<Vec<Part>>,
    /// Of each file that a look has found or knew, and of the one with a problem among several.
    paths: Mutex<HashMap<String, PathBuf>>,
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

type Part = ((FileId, u32), Arc<Vec<u8>>);

/// What a look has read.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Seen {
    file: String,
    /// Which one the file was in, because another one can have its place.
    folder: String,
    stamp: String,
    hash: [u8; 32],
    large: bool,
}

impl Seen {
    /// Another edit can have the same time, so the stamp says nothing yet.
    fn changed_just_now(&self) -> bool {
        self.stamp.is_empty()
    }
}

/// What is known of one file.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
enum Known {
    /// Nothing has happened to it since.
    Read(Seen),
    /// A sync writes it, or nobody has read it yet. So it counts neither as unchanged nor as
    /// deleted, until a look reads it.
    Uncertain,
    /// The same, for one that a look found here and could not read. While a file is there, none
    /// from another device comes beside it.
    Unread(String),
    Deleted,
    /// Bellhop takes this one out of its place, and the app gets it as a backup.
    Out(Seen),
}

/// What a look sees of one record.
enum Now {
    Read(Seen),
    /// The scan found this large file, and nobody has read it yet.
    New(PathBuf),
    /// The scan found its file, but nobody could read it, for this reason and at this place.
    Unread(String, String),
    /// Its file is not found, and something else than a deletion can be the reason.
    Waits(&'static str),
    /// Its file is not there, but not for the whole [`FolderStore::delete_after`] yet.
    Away,
    /// Its file is not there, for that time or longer.
    Gone,
}

/// Deleted, or only missing? Each answer is given here, from what is known and from what this
/// look sees. With it comes the new row, if there is one.
fn decide(known: Option<&Known>, now: Now) -> (Option<RecordState>, Option<Known>) {
    use RecordState::{Blocked, Deleted, There};
    match (known, now) {
        (_, Now::Read(seen)) => (Some(There(ContentHash(seen.hash))), Some(Known::Read(seen))),
        // This also ends an old deletion. When the file goes away, it waits like any other one.
        (_, Now::Unread(why, file)) => (Some(Blocked(why)), Some(Known::Unread(file))),
        (Some(Known::Read(_) | Known::Unread(_)), Now::Waits(why)) => {
            (Some(Blocked(why.into())), None)
        }
        // A new large file that nobody has read yet. It can go away before that.
        (_, Now::Waits(why)) => (Some(Blocked(why.into())), Some(Known::Uncertain)),
        (None, _) | (_, Now::New(_)) => (None, None),
        (Some(Known::Deleted), _) => (Some(Deleted), None),
        (Some(Known::Read(old)), Now::Away) => (Some(There(ContentHash(old.hash))), None),
        (Some(Known::Read(_)), Now::Gone) => (Some(Deleted), Some(Known::Deleted)),
        (_, Now::Away) => (Some(Blocked(AWAY.into())), None),
        // Nobody knows whether its folder is there, so it comes back.
        (Some(_), _) => (None, None),
    }
}

impl Bellhop {
    /// A collection of files that other programs change too. It is for a folder that is there
    /// already. **Never give it the file of a database that is open.** The name is taken until
    /// the last clone is dropped, as with [`Bellhop::kv`].
    ///
    /// Outside of Unix, an edit is not noticed that keeps the size and sets the time back.
    ///
    /// `YourFiles` is your [`FolderStore`]. [The folder
    /// example](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-sync/examples/folder.rs)
    /// has a whole one.
    ///
    /// ```
    /// # use bellhop_sync::testing::example::YourFiles;
    /// # use bellhop_sync::CancelToken;
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, _) = example::first_device(&server, &data.path().join("sync"));
    /// # let folder = data.path().join("notes");
    /// # YourFiles::new(&folder);
    /// use bellhop_sync::BackupDir;
    /// use std::time::Duration;
    ///
    /// // Outside of the folder that syncs. Large files get 1 GB of it.
    /// let backups = BackupDir::new(data.path().join("backups"), Duration::from_hours(30 * 24), 1 << 30);
    /// let notes = bellhop.synced_folder("notes", YourFiles { folder: folder.clone(), backups })?;
    /// # std::fs::write(folder.join("plan.md"), "one")?;
    /// # let report = bellhop.sync_if_on(&[&notes], &CancelToken::new())?;
    /// # assert_eq!(report.unwrap().uploaded, 1);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn synced_folder<F: FolderStore>(
        &self,
        name: &str,
        store: F,
    ) -> Result<SyncedFolder<F>, Error> {
        Ok(SyncedFolder(Arc::new(Opened {
            name: self.open_name(name)?,
            files: store,
            state_file: self.config().state_file(),
            min_free_bytes: self.config().min_free_bytes,
            bellhop: self.clone(),
            parts: Mutex::default(),
            paths: Mutex::default(),
            missing: Mutex::default(),
        })))
    }
}

impl<F: FolderStore> SyncedFolder<F> {
    /// Your user deleted the record in your app, so it counts without a wait. Call it once the
    /// file is gone. A file that comes back makes it a record again when the next sync begins, and
    /// [`SyncedFolder::bring_back`] takes the deletion back without the file.
    pub fn mark_deleted(&self, name: &str) -> Result<(), Error> {
        if self.has_state()? {
            let known = text(&Known::Deleted)?;
            let set = self.db()?.execute(SET, [&*self.0.name, name, &known]);
            set.map_err(StateError::from)?;
            self.0.name.edited();
        }
        Ok(())
    }

    /// Your user wants a record back, so the next sync writes the server's version again. It is for
    /// a record whose problem is [`ProblemKind::FolderGone`], and for one that was deleted here,
    /// also outside of your app, while no sync has tried to send that. So it also takes back a
    /// deletion that waits for [`Bellhop::approve_deletes`].
    ///
    /// [`FolderStore::apply_write`] makes the folder. A large file comes when
    /// [`FolderStore::auto_download`] says so, and else waits on the server.
    ///
    /// It changes nothing for any other record, when the old folder is back, or without an
    /// account. A deletion that a sync has tried to send still goes out, because the server can have
    /// it already. Then only its file makes it a record again. **An edit that no sync has sent does
    /// not come back.** It is only in the old folder, or went with the file that your user deleted.
    ///
    /// ```
    /// # use bellhop_sync::CancelToken;
    /// # use bellhop_sync::testing::example::YourFiles;
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, _) = example::first_device(&server, &data.path().join("sync"));
    /// # let folder = data.path().join("notes");
    /// # let notes = bellhop.synced_folder("notes", YourFiles::new(&folder))?;
    /// # std::fs::create_dir(folder.join("trips"))?;
    /// # std::fs::write(folder.join("trips/rome.md"), "by train")?;
    /// # let other = data.path().join("other");
    /// # let others = bellhop.synced_folder("other", YourFiles::new(&other))?;
    /// # std::fs::create_dir(other.join("trips"))?;
    /// # std::fs::write(other.join("trips/rome.md"), "by plane")?;
    /// # let cancel = CancelToken::new();
    /// # bellhop.sync_if_on(&[&notes, &others], &cancel)?;
    /// # std::fs::remove_dir_all(folder.join("trips"))?;
    /// # std::fs::remove_dir_all(other.join("trips"))?;
    /// # bellhop.sync_if_on(&[&notes, &others], &cancel)?;
    /// # assert_eq!(bellhop.status().problems().len(), 2);
    /// # let mut asked = 0;
    /// # enum Answer { BringBack, DeleteEverywhere, Later }
    /// # let mut ask_your_user = |_: &str, has| {
    /// #     asked += 1;
    /// #     match has {
    /// #         ServerHas::Latest => Answer::BringBack,
    /// #         ServerHas::Older => Answer::Later,
    /// #         ServerHas::Nothing => Answer::DeleteEverywhere,
    /// #     }
    /// # };
    /// use bellhop_sync::{ProblemKind, ServerHas};
    ///
    /// let problems = bellhop.status().problems().into_iter();
    /// // Another collection can have a record of the same name.
    /// for problem in problems.filter(|it| it.collection.as_deref() == Some("notes")) {
    ///     let (ProblemKind::FolderGone(has), Some(name)) = (problem.kind, problem.record) else {
    ///         continue;
    ///     };
    ///     match ask_your_user(&name, has) { // nothing comes back with `ServerHas::Nothing`
    ///         Answer::BringBack => notes.bring_back(&name)?,
    ///         Answer::DeleteEverywhere => notes.mark_deleted(&name)?,
    ///         Answer::Later => {} // the record waits
    ///     }
    /// }
    /// # assert_eq!(asked, 1);
    /// # bellhop.sync_if_on(&[&notes, &others], &cancel)?;
    /// # assert_eq!(std::fs::read(folder.join("trips/rome.md"))?, b"by train");
    /// # assert!(!other.join("trips").exists());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn bring_back(&self, name: &str) -> Result<(), Error> {
        if self.has_state()? {
            let db = self.db()?;
            let known = db.query_row(ONE, [&*self.0.name, name], row).optional();
            if let Some((_, (change, known))) = known.map_err(StateError::from)?
                && (known == Known::Deleted || waits(name, &known, &[]) == Some(FOLDER_GONE))
            {
                let it = params![&*self.0.name, name, change];
                db.execute(FORGET, it).map_err(StateError::from)?;
                self.0.name.edited();
            }
        }
        Ok(())
    }

    /// Without an account there is nobody to tell.
    fn has_state(&self) -> Result<bool, Error> {
        Ok((self.0.state_file.try_exists()).map_err(StateError::File)?)
    }

    /// For each call, because the file goes with the account.
    fn db(&self) -> Result<Connection, StateError> {
        State::there(&self.0.state_file)
    }

    /// Returns whether the file still has the expected text. Else the backup could have another
    /// one than the one that goes.
    fn back_up(&self, name: &str, expected: ContentHash) -> Result<bool, BoxError> {
        let old = self.read(name)?.ok_or(AWAY)?;
        let is_same = ContentHash::of(&old) == expected;
        if is_same {
            self.keep(name, &old, expected)?;
        }
        Ok(is_same)
    }

    /// Gives the app a file of its own to move, because the record's file has to stay.
    fn keep(&self, name: &str, old: &[u8], hash: ContentHash) -> Result<(), BoxError> {
        let place = match self.known(name)? {
            Some(Known::Read(seen)) => seen.file.into(),
            // It has just changed.
            _ => {
                let mut found = self.0.files.scan()?.into_iter();
                let found = found.find(|it| it.name == name).ok_or(AWAY)?;
                found.problem.map_or(Ok(found.path), Err)?
            }
        };
        let file_name = place.file_name().ok_or("the file has no name")?;
        let folder = self.0.state_file.with_file_name("state.db-old");
        let path = folder.join(file_name);
        fs::create_dir_all(&folder)?;
        // It stays open, so that the system forgets no error of this write before the app waits.
        let mut copy = fs::File::create(&path)?;
        copy.write_all(old)?;
        let kept = self.0.files.back_up(&OldFile {
            name,
            path: &path,
            hash,
            large: false,
        });
        // The app can have left it there. The next one tries again.
        let _ = remove_files(&folder);
        kept
    }

    /// Before the app changes the file, because it can stop or fail after that.
    fn mark_uncertain(&self, name: &str) -> Result<(), BoxError> {
        let uncertain = text(&Known::Uncertain)?;
        self.db()?.execute(SET, [&*self.0.name, name, &uncertain])?;
        lock(&self.0.missing).remove(name);
        Ok(())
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
        let mut seen = Seen {
            file,
            folder,
            stamp,
            hash: [0; 32],
            large: false,
        };
        match known {
            // A large one that Bellhop has just put there has no stamp yet, and is known too.
            Some(Known::Read(old))
                if (old.large || !seen.changed_just_now())
                    && (&old.file, &old.stamp) == (&seen.file, &seen.stamp) =>
            {
                (seen.hash, seen.large) = (old.hash, old.large);
            }
            // One that is still written has to rest first.
            _ if found.large && seen.changed_just_now() => return Ok(Now::Waits(UNTIL_NEXT_LOOK)),
            _ if found.large => return Ok(Now::New(path)),
            _ => seen.hash = ContentHash::of(&self.0.files.read(&found.name)?.ok_or(AWAY)?).0,
        }
        Ok(Now::Read(seen))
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
    #[cfg(not(feature = "testing"))]
    let rest = REST;
    #[cfg(feature = "testing")]
    let rest = fs::rest().unwrap_or(REST);
    let is_old = changed.elapsed().is_ok_and(|ago| ago > rest);
    Ok(if is_old {
        format!("{id} {} {changed:?}", it.len())
    } else {
        String::new()
    })
}

/// Why a record without a file waits, and is not deleted.
fn waits(name: &str, known: &Known, found: &[FoundFile]) -> Option<&'static str> {
    let (file, folder) = match known {
        Known::Read(old) => (Path::new(&old.file), Some(&old.folder)),
        Known::Unread(file) => (Path::new(file), None),
        _ => return None,
    };
    let is_away = || folder.is_some_and(|it| folder_of(file).ok().as_ref() != Some(it));
    if is_away() {
        return Some(FOLDER_GONE);
    }
    match fs::symlink_metadata(file) {
        // The folder can have gone since.
        Err(error) if error.kind() == ErrorKind::NotFound => is_away().then_some(FOLDER_GONE),
        Err(_) => Some("its file cannot be read"),
        // Not its target, which can be the file of another record.
        Ok(it) if it.is_symlink() => Some("its file is a link now"),
        Ok(_) => (!is_of_another_record(file, name, found)).then_some(NOT_A_RECORD),
    }
}

/// Your app lists a file that is not there any more. That is not a broken file, but only at the
/// place where a look has read it. Of another place, nobody knows whether its folder is there.
fn is_gone(found: &FoundFile, old: &Seen) -> bool {
    let path = std::path::absolute(&found.path).unwrap_or_default();
    found.problem.is_none()
        && Path::new(&old.file) == path
        && fs::symlink_metadata(path).is_err_and(|it| it.kind() == ErrorKind::NotFound)
}

/// Another record can have the file now, and "Plan.md" can be the file of "plan.md".
fn is_of_another_record(file: &Path, name: &str, found: &[FoundFile]) -> bool {
    let there = file.canonicalize().ok();
    let has_it = |it: &FoundFile| it.name != name && it.path.canonicalize().ok() == there;
    there.is_some() && found.iter().any(has_it)
}

impl<F: FolderStore> RecordStore for SyncedFolder<F> {
    fn collection_name(&self) -> &str {
        &self.0.name
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        let all = self.list_files()?.into_iter();
        Ok(all.map(|it| (it.0, it.1)).collect())
    }

    fn takes_files(&self) -> bool {
        true
    }

    fn moves_files(&self) -> bool {
        true
    }

    fn read_file(&self, name: &str, file: &Path, cancel: &CancelToken) -> Result<(), BoxError> {
        self.read_large(name, file, cancel)
    }

    fn left_files(&self) -> Result<Vec<WaitingFile>, BoxError> {
        let mut all = self.left()?;
        for it in &mut all {
            it.wanted |= self.comes_by_itself(it);
        }
        Ok(all)
    }

    fn last_path(&self, name: &str) -> Option<PathBuf> {
        lock(&self.0.paths).get(name).cloned()
    }

    fn gone_with_folder(&self, name: &str) -> Option<ContentHash> {
        let known = self.known(name).ok()??;
        let is_gone = waits(name, &known, &[]) == Some(FOLDER_GONE);
        match known {
            Known::Read(seen) if is_gone => Some(ContentHash(seen.hash)),
            _ => None,
        }
    }

    fn end_left(&self, name: &str) -> Result<bool, BoxError> {
        Ok(self.end(name)?)
    }

    fn list_files(&self) -> Result<Vec<Listed>, BoxError> {
        let mut db = self.db()?;
        let mut rows: HashMap<_, _> =
            (db.prepare(ALL)?.query_map([&*self.0.name], row)?).collect::<Result<_, _>>()?;
        let (mut list, mut new) = (Vec::new(), Vec::new());
        let out = rows.extract_if(|_, (_, known)| matches!(known, Known::Out(_)));
        for (name, (_, known)) in out.collect::<Vec<_>>() {
            if let Known::Out(seen) = known
                && let Err(why) = self.finish_out(&name, &seen)
            {
                list.push((name, RecordState::Blocked(why.to_string()), None, None));
            }
        }
        let mut found = self.0.files.scan()?;
        found.retain(|it| !large::is_moving(&it.path) && !list.iter().any(|out| out.0 == it.name));
        let odd = found.iter().filter(|it| it.problem.is_some());
        let paths = (found.iter().chain(odd)).map(|it| (it.name.clone(), it.path.clone()));
        lock(&self.0.paths).extend(paths);
        // Only a file that is away now still waits.
        let before = mem::take(&mut *lock(&self.0.missing));
        let mut add = |name: &str, known: Option<(i64, Known)>, now| {
            let (change, known) = known.unzip();
            let (now, unread) = match now {
                Now::New(path) => (Now::Waits(UNTIL_NEXT_LOOK), Some(path)),
                now => (now, None),
            };
            let (state, row) = decide(known.as_ref(), now);
            // One that is blocked is read at its new place, and never at its old one.
            let path = match (&state, row.as_ref().or(known.as_ref())) {
                (Some(RecordState::There(_)), Some(Known::Read(seen))) if seen.large => {
                    Some(PathBuf::from(&seen.file))
                }
                _ => unread,
            };
            list.extend(state.map(|state| (name.to_owned(), state, None, path)));
            if row.is_some() && row != known {
                new.extend(row.map(|row| (name.to_owned(), row, change)));
            }
        };
        for it in &found {
            let known = rows.remove(&it.name);
            let old = known.as_ref().map(|it| &it.1);
            let now = self.look(it, old).or_else(|why| match old {
                // Its wait begins once your app does not list it any more.
                Some(known @ Known::Read(seen)) if is_gone(it, seen) => {
                    let waits = waits(&it.name, known, &found);
                    Ok(waits.map_or_else(|| Now::Read(seen.clone()), Now::Waits))
                }
                _ => Err(why),
            });
            add(
                &it.name,
                known,
                now.unwrap_or_else(|why| {
                    let file = std::path::absolute(&it.path).unwrap_or_default();
                    Now::Unread(why.to_string(), file.to_string_lossy().into())
                }),
            );
        }
        for (name, known) in rows {
            if let Known::Read(Seen { file, .. }) | Known::Unread(file) = &known.1 {
                lock(&self.0.paths).insert(name.clone(), PathBuf::from(file));
            }
            let now = waits(&name, &known.1, &found).map_or_else(
                || {
                    let since = *before.get(&name).unwrap_or(&Instant::now());
                    lock(&self.0.missing).insert(name.clone(), since);
                    let is_marked = known.1 == Known::Deleted;
                    match is_marked || since.elapsed() >= self.0.files.delete_after(&name) {
                        true => Now::Gone,
                        false => Now::Away,
                    }
                },
                Now::Waits,
            );
            add(&name, Some(known), now);
        }
        if !new.is_empty() {
            self.0.name.edits.fetch_add(1, Ordering::Relaxed);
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
            (None, Some((_, (_, Known::Read(_) | Known::Uncertain | Known::Unread(_))))) => {
                return Err(AWAY.into());
            }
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
        let is_large = self.is_large(name)?;
        let expected = self.if_here(name, expected)?;
        // Without an expected file, the app replaces none.
        if let Some(expected) = expected
            && !(if is_large {
                self.take_out(name, expected, None)?
            } else {
                self.back_up(name, expected)?
            })
        {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        self.mark_uncertain(name)?;
        // A large file has left its place by now, so the app replaces none.
        let still_there = expected.filter(|_| !is_large);
        let applied = (self.0.files).apply_write(name, content, still_there)?;
        if applied == ApplyOutcome::Applied {
            self.end(name)?;
        }
        Ok(applied)
    }

    fn apply_body(
        &self,
        name: &str,
        body: &Body,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        match body {
            Body::File(record) => self.place(name, record, expected),
            body => self.apply_write(name, &bytes(body), expected),
        }
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        if self.if_here(name, Some(expected))?.is_none() {
            self.end(name)?;
            return Ok(ApplyOutcome::Applied);
        }
        if self.is_large(name)? {
            return Ok(match self.take_out(name, expected, None)? {
                true => ApplyOutcome::Applied,
                false => ApplyOutcome::ChangedLocally,
            });
        }
        if !self.back_up(name, expected)? {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        self.mark_uncertain(name)?;
        let applied = self.0.files.apply_delete(name, expected)?;
        if applied == ApplyOutcome::Applied {
            self.forget(name)?;
        }
        Ok(applied)
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        self.0.files.merge(conflict)
    }

    fn edits(&self) -> u64 {
        self.0.name.edits.load(Ordering::Relaxed)
    }

    fn opened_as(&self) -> Option<u64> {
        Some(self.0.name.number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(backups: &BackupDir, name: &str, text: &str, large: bool) {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(name);
        fs::write(&path, text).unwrap();
        let hash = ContentHash::of(text.as_bytes());
        let old = OldFile {
            name: "record",
            path: &path,
            hash,
            large,
        };
        backups.save(&old).unwrap();
    }

    /// All names and texts, with the oldest first.
    fn saved(dir: &Path) -> Vec<(String, String)> {
        let mut all = backups(dir).unwrap();
        all.sort_by_key(|it| it.time.clone());
        let files = all.iter().flat_map(|it| fs::read_dir(&it.folder).unwrap());
        let text = |it: io::Result<fs::DirEntry>| {
            let it = it.unwrap();
            let name = it.file_name().into_string().unwrap();
            (name, fs::read_to_string(it.path()).unwrap())
        };
        files.map(text).collect()
    }

    /// As if this time had gone by.
    fn wait(dir: &Path, seconds: u64) {
        for it in backups(dir).unwrap() {
            let (day, time) = it.time.trim_end_matches("_UTC").split_once('_').unwrap();
            let earlier = "SELECT strftime('%Y-%m-%d_%H-%M-%S_UTC', ?1, -?2 || ' seconds')";
            let old = params![format!("{day} {}", time.replace('-', ":")), seconds as i64];
            let db = Connection::open_in_memory().unwrap();
            let earlier: String = db.query_row(earlier, old, |row| row.get(0)).unwrap();
            let earlier = format!("{earlier}-{:016x}", it.number);
            fs::rename(&it.folder, dir.join(earlier)).unwrap();
        }
    }

    fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
        let pair = |it: &(&str, &str)| (it.0.to_owned(), it.1.to_owned());
        all.iter().map(pair).collect()
    }

    #[test]
    fn a_backup_stays_where_the_copy_for_the_app_goes() {
        let home = tempfile::tempdir().unwrap();
        let backups = BackupDir::new(home.path(), Duration::from_secs(60), 0);
        save(&backups, "n.md", "milk", false);
        fs::write(home.path().join("n.md"), "milk").unwrap();
        let _ = remove_files(home.path());
        assert!(!home.path().join("n.md").exists());
        assert_eq!(
            saved(&home.path().join("notes")),
            pairs(&[("n.md", "milk")])
        );
    }

    /// Each is a backup of its own, and a change that fails at each sync makes no more of them.
    #[test]
    fn backups_of_one_file_do_not_replace_each_other() {
        let home = tempfile::tempdir().unwrap();
        let backups = BackupDir::new(home.path(), Duration::from_secs(60), 0);
        let notes = home.path().join("notes");
        for text in ["milk", "beer", "beer", ""] {
            save(&backups, "n.md", text, false);
            wait(&notes, 10);
        }
        let all = [("n.md", "milk"), ("n.md", "beer"), ("n.md", "")];
        assert_eq!(saved(&notes), pairs(&all));
        // Another file with the same text has a time of its own.
        save(&backups, "m.md", "", false);
        assert_eq!(saved(&notes).len(), 4);
        wait(&notes, 45);
        save(&backups, "m.md", "", false);
        assert_eq!(saved(&notes), pairs(&[("n.md", ""), ("m.md", "")]));
    }

    /// The time is before the year 0, so there is none to compare with.
    #[test]
    fn backups_can_stay_for_good() {
        let home = tempfile::tempdir().unwrap();
        let backups = BackupDir::new(home.path(), Duration::MAX, u64::MAX);
        for text in ["milk", "beer"] {
            save(&backups, "n", text, false);
            wait(&home.path().join("notes"), 100_000_000);
        }
        save(&backups, "n", "bread", false);
        assert_eq!(saved(&home.path().join("notes")).len(), 3);
    }

    /// The old ones go after their time, and nothing else does. One that comes again is new.
    #[test]
    fn backups_go_after_their_time() {
        let home = tempfile::tempdir().unwrap();
        let backups = BackupDir::new(home.path(), Duration::from_secs(60), 1000);
        for (dir, large) in [("notes", false), ("files", true)] {
            let dir = home.path().join(dir);
            for text in ["milk", "beer"] {
                save(&backups, "n", text, large);
            }
            let others = [
                "mine",
                "2020-01-01_00-00-00_UTC-notes",
                "2020-01-01_00-00-00_UTC-00000000000000zz",
                "2020-01-01_00-00-00_UTC-+123456789abcdef",
                "2020_01_01-00_00_00_UTC-0123456789abcdef",
                "2020-01-01_00-00-00-0123456789abcdef",
            ];
            for other in others {
                fs::create_dir(dir.join(other)).unwrap();
            }
            wait(&dir, 61);
            for text in ["milk", "bread"] {
                save(&backups, "n", text, large);
            }
            let mut left = saved(&dir);
            left.sort();
            assert_eq!(left, pairs(&[("n", "bread"), ("n", "milk")]));
            assert_eq!(fs::read_dir(&dir).unwrap().count(), others.len() + 2);
        }
    }

    /// The oldest go first, and the newest stays also when it is too large alone. No note goes
    /// because of a video, also when it is larger.
    #[test]
    fn large_files_have_a_limit_of_their_own() {
        let home = tempfile::tempdir().unwrap();
        let backups = BackupDir::new(home.path(), Duration::from_secs(60), 10);
        let [notes, files] = ["notes", "files"].map(|it| home.path().join(it));
        save(&backups, "n.md", "a note with many words", false);
        for (name, text) in [("u.mov", "12345"), ("v.mov", "12345"), ("w.mov", "12345")] {
            save(&backups, name, text, true);
            wait(&files, 1);
        }
        assert_eq!(
            saved(&files),
            pairs(&[("v.mov", "12345"), ("w.mov", "12345")])
        );
        // Also when the clock was wrong, and another one seems to be newer.
        let other = &super::backups(&files).unwrap()[0].folder;
        let later = files.join(format!("{}-{:016x}", time(99).unwrap(), 7));
        fs::rename(other, later).unwrap();
        save(&backups, "v.mov", "more than ten bytes", true);
        assert_eq!(saved(&files), pairs(&[("v.mov", "more than ten bytes")]));
        assert_eq!(saved(&notes).len(), 1);
    }

    /// This is what happens between two drives.
    #[test]
    fn a_backup_on_another_drive_is_whole_or_not_there() {
        let home = tempfile::tempdir().unwrap();
        let [from, to] = ["from", "to"].map(|it| home.path().join(it));
        fs::write(&from, "milk").unwrap();
        let time = SystemTime::now() - Duration::from_secs(9999);
        let file = fs::File::options().write(true).open(&from).unwrap();
        file.set_modified(time).unwrap();
        // It can be locked.
        let mut rights = file.metadata().unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(&from, rights).unwrap();
        copy_file(&from, &to).unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "milk");
        let copied = fs::metadata(&to).unwrap().modified().unwrap();
        assert_eq!(copied, fs::metadata(&from).unwrap().modified().unwrap());
        // It fails after it has begun.
        fs::remove_file(&to).unwrap();
        fs::create_dir_all(to.join("something")).unwrap();
        copy_file(&from, &to).unwrap_err();
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 2);
        assert_eq!(fs::read_to_string(&from).unwrap(), "milk");
    }

    /// One line for what the last look knew, and one column for what this one sees. After the
    /// state comes the new row, if there is one.
    #[test]
    fn each_file_is_there_or_waits_or_is_deleted() {
        let seen = |hash| Seen {
            file: String::new(),
            folder: String::new(),
            stamp: String::new(),
            hash,
            large: false,
        };
        let (old, new) = ([1; 32], [2; 32]);
        let known = [
            ("nothing", None),
            ("deleted", Some(Known::Deleted)),
            ("uncertain", Some(Known::Uncertain)),
            ("read", Some(Known::Read(seen(old)))),
            ("unread", Some(Known::Unread(String::new()))),
        ];
        let name = |hash| if hash == old { "old" } else { "new" };
        let mut table = String::new();
        for (what, known) in known {
            let sees = [
                Now::Read(seen(new)),
                Now::Unread(String::new(), String::new()),
                Now::Waits(UNTIL_NEXT_LOOK),
                Now::Away,
                Now::Gone,
            ];
            let answers = sees.map(|now| {
                let (state, row) = decide(known.as_ref(), now);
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
                        Some(Known::Unread(_)) => "+unread",
                        Some(Known::Deleted) => "+deleted",
                        Some(Known::Out(_)) => "+out",
                        None => "",
                    }
            });
            table += &format!("{what}: {}\n", answers.join(", "));
        }
        let expected = "\
            nothing: new+new, waits+unread, waits+uncertain, -, -\n\
            deleted: new+new, waits+unread, waits+uncertain, deleted, deleted\n\
            uncertain: new+new, waits+unread, waits+uncertain, waits, -\n\
            read: new+new, waits+unread, waits, old, deleted+deleted\n\
            unread: new+new, waits+unread, waits, waits, -\n";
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
            large: false,
        });
        let waits = |all: &[FoundFile]| waits("one", &row, all);
        assert_eq!(waits(&[found("two")]), None);
        assert!(waits(&[found("one")]).is_some());
        assert!(waits(&[]).is_some());
    }
}
