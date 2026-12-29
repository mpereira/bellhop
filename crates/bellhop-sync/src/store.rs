//! What an app implements for records in its own storage.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bellhop_protocol::envelope::Body;
use bellhop_protocol::file::FileRecord;
use bellhop_protocol::ids::FileId;
use bellhop_protocol::keys::ContentHash;

use crate::engine::CancelToken;
use crate::folder::WaitingFile;

/// Any error of your app. `?` makes one of each error type.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Which way records go on this device. It is a rule and not a hint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Both,
    /// This device is the only one that writes the collection, and what
    /// [`RecordStore::list`] says is there is all there is. What the server has never
    /// changes anything here.
    SendOnly,
    /// What the server has wins, except for a version that this device knows to be
    /// old. This device uploads no change of its own. It only stores the server's
    /// version again when the account has a new key. It needs a device that is `SendOnly` for
    /// the same collection, and applies nothing until that device has confirmed the collection
    /// since the server's last restore.
    ReceiveOnly,
}

/// What the app knows about a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordState {
    /// With [`ContentHash::of`] its content.
    There(ContentHash),
    /// The user deleted it. With [`Direction::Both`], a record that is in no
    /// answer is lost: it is not deleted elsewhere, and comes back. So the app
    /// decides which one it is. With [`Direction::SendOnly`], every missing record
    /// is deleted elsewhere, also without this. With [`Direction::ReceiveOnly`],
    /// none is.
    ///
    /// The app may keep the name here for as long as it likes, but must drop it in
    /// the same step in which the record exists again: when [`RecordStore::apply_write`]
    /// writes it, and when the user makes it anew. Else a file that the app loses
    /// later looks like that old deletion, and the record is deleted everywhere. A
    /// name that is also there counts as there.
    Deleted,
    /// It is there and cannot be read now, for this reason. Nobody replaces or deletes it, and
    /// no edit of it goes out. The report has it in `failed`. When the server has lost
    /// it, its version from the last sync goes there again.
    Blocked(String),
}

/// Two edits of one record.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Conflict<'a> {
    /// The key, for a [`Kv`](crate::Kv).
    pub name: &'a str,
    /// What both edits started from, when this device still knows it.
    pub base: Option<&'a [u8]>,
    pub local: &'a [u8],
    pub remote: &'a [u8],
    /// The name of the device that wrote `remote`.
    pub device: &'a str,
    /// For the name of a conflict copy. It is the same number when this version is in
    /// conflict again on this device, such as after a crash or a restore. Bellhop
    /// asks up to ten times, each time with another number, for a free name.
    pub copy_number: u128,
}

impl<'a> Conflict<'a> {
    /// For a test of your own `merge`. Set `device` and `copy_number` after it.
    #[must_use]
    pub fn new(name: &'a str, base: Option<&'a [u8]>, local: &'a [u8], remote: &'a [u8]) -> Self {
        Self {
            name,
            base,
            local,
            remote,
            device: "",
            copy_number: 0,
        }
    }

    /// Keeps both, for records with a UUID as their name. The copy gets the UUID that
    /// `Uuid::from_u128` makes from [`Conflict::copy_number`].
    #[must_use]
    pub fn keep_both_uuid(&self) -> MergeOutcome {
        let mut copy = format!("{:032x}", self.copy_number);
        for at in [20, 16, 12, 8] {
            copy.insert(at, '-');
        }
        let content = self.remote.to_vec();
        MergeOutcome::KeepBoth { copy, content }
    }

    /// Keeps both, for records with the name of a file. For `plans/trip.md`, the copy is
    /// such as `plans/trip (from Phone 3f9a1c).md`.
    #[must_use]
    pub fn keep_both_suffixed(&self) -> MergeOutcome {
        let name = self.name;
        let file = name.rfind(['/', '\\']).map_or(0, |at| at + 1);
        let end = name[file..].rfind('.').filter(|at| *at > 0);
        let (stem, end) = name.split_at(end.map_or(name.len(), |at| file + at));
        self.keep_both_between(stem, end)
    }

    /// The copy's name says where it is from, between these two parts.
    pub(crate) fn keep_both_between(&self, stem: &str, end: &str) -> MergeOutcome {
        // Another device can have any name, and this one becomes a part of a path, on
        // Windows too.
        let device = self.device.chars().filter(|it| !it.is_control());
        let device = device.map(|it| if r#"/\<>:"|?*"#.contains(it) { '-' } else { it });
        let device: String = device.take(64).collect();
        let number = self.copy_number >> 104;
        MergeOutcome::KeepBoth {
            copy: format!("{stem} (from {device} {number:06x}){end}"),
            content: self.remote.to_vec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    /// One content that holds both edits.
    Merged(Vec<u8>),
    /// The local content keeps its name, and the remote one becomes a new record.
    ///
    /// Make its name from [`Conflict::copy_number`], and its content only from
    /// [`Conflict::remote`]. Then the same conflict finds its copy again, and makes no second
    /// one. You do not have to look whether the name is free.
    KeepBoth { copy: String, content: Vec<u8> },
    /// The remote content takes the place of the local one, which is gone. The report has the
    /// record in [`SyncReport::replaced`](crate::SyncReport::replaced).
    KeepRemote,
    /// The app cannot say it yet. Neither version is dropped, and the next sync asks
    /// again: see [`SyncReport::undecided`](crate::SyncReport::undecided). When your user
    /// should hear why, return an error, and both versions wait too.
    Later,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    /// The content is not the expected one any more, and nothing was changed.
    ChangedLocally,
}

/// A record in [`RecordStore::list_files`], with the file that it names. A large file has its
/// path here, and Bellhop itself knows what it names. One that is blocked with a path has to be
/// read first.
pub type Listed = (String, RecordState, Option<FileId>, Option<PathBuf>);

/// From [`RecordStore::apply_body`]. The record waits until Bellhop has all bytes of its file.
#[derive(Debug, thiserror::Error)]
#[error("its bytes are not here yet")]
pub(crate) struct NotHere;

/// The app's own storage for one collection of records.
pub trait RecordStore: Send + Sync {
    /// The same on all devices, and another one for each collection. It is not empty, and does
    /// not start with `bellhop/`.
    fn collection_name(&self) -> &str;

    fn direction(&self) -> Direction {
        Direction::Both
    }

    /// Every record that is there, and every one that the user deleted.
    ///
    /// Read both in one step, such as one transaction. A record that the user
    /// deletes between two steps can be missing from both, and comes back as lost.
    ///
    /// It must be fast, so keep the hashes. A sync calls it once or twice, and many
    /// times when other devices write at the same moment.
    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError>;

    /// The content, or nothing when the record is gone.
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError>;

    /// Writes the content of another device.
    ///
    /// It must check in one step that the record still has the `expected`
    /// hash (nothing: that there is no such record), and must have stored the
    /// content for good when it returns. In the same step, the record must stop being
    /// [`RecordState::Deleted`].
    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError>;

    /// Deletes the record here, because another device did. It must check in one step that the
    /// record still has the `expected` hash, and must have deleted it for good when it returns.
    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError>;

    /// Decides about two edits of one record. After an error both wait, and the
    /// report has it in `failed`.
    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError>;

    /// Whether each content is a file record. The server keeps the bytes of a file only while a
    /// record names it, and Bellhop reads the name from the file record. When the server does
    /// not have the file, the record goes on without it, and the report has it in `failed`.
    /// The hash of such a content is its [`FileRecord::content`].
    ///
    /// Any other content is not sent, and one from another device does not reach the store.
    #[doc(hidden)]
    fn has_files(&self) -> bool {
        false
    }

    /// Whether it can have files beside other contents.
    #[doc(hidden)]
    fn takes_files(&self) -> bool {
        self.has_files()
    }

    /// Whether Bellhop moves the bytes of its files, and keeps their file records.
    #[doc(hidden)]
    fn moves_files(&self) -> bool {
        false
    }

    /// Reads a new large file, for the next look.
    #[doc(hidden)]
    fn read_file(&self, _: &str, _: &Path, _: &CancelToken) -> Result<(), BoxError> {
        Ok(())
    }

    /// The files that wait on the server, and whether they are to come now.
    #[doc(hidden)]
    fn left_files(&self) -> Result<Vec<WaitingFile>, BoxError> {
        Ok(Vec::new())
    }

    /// The mark of this one goes.
    #[doc(hidden)]
    fn end_left(&self, _: &str) -> Result<(), BoxError> {
        Ok(())
    }

    /// [`Self::list`], with the file that each record names. A record keeps its hash when its
    /// content goes up as another file, so the hash alone does not say it.
    #[doc(hidden)]
    fn list_files(&self) -> Result<Vec<Listed>, BoxError> {
        let with_file = |(name, state): (String, RecordState)| {
            let body = match &state {
                RecordState::There(_) if self.takes_files() => self.read_body(&name),
                _ => Ok(None),
            };
            match body.map(|it| it.and_then(|it| Some((it.hash()?, it.file_id())))) {
                Ok(Some((hash, file))) => (name, RecordState::There(hash), file, None),
                Ok(None) => (name, state, None, None),
                Err(error) => (name, RecordState::Blocked(error.to_string()), None, None),
            }
        };
        Ok(self.list()?.into_iter().map(with_file).collect())
    }

    /// [`Self::read`], with the kind of the content.
    #[doc(hidden)]
    fn read_body(&self, name: &str) -> Result<Option<Body>, BoxError> {
        let content = self.read(name)?;
        content.map(|it| body(self.has_files(), it)).transpose()
    }

    /// [`Self::apply_write`], with the kind of the content.
    #[doc(hidden)]
    fn apply_body(
        &self,
        name: &str,
        body: &Body,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        self.apply_write(name, &bytes(body), expected)
    }

    /// Which opening of its name it is, for a store that Bellhop made.
    #[doc(hidden)]
    fn opened_as(&self) -> Option<u64> {
        None
    }
}

/// What a store without kinds has. `has_files` says what all of it is.
pub(crate) fn body(has_files: bool, content: Vec<u8>) -> Result<Body, BoxError> {
    Ok(match has_files {
        false => Body::Content(content),
        true => Body::File(FileRecord::decode(&content).ok_or(NO_FILE_RECORD)?),
    })
}

/// The other way.
pub(crate) fn bytes(body: &Body) -> Cow<'_, [u8]> {
    match body {
        Body::Content(content) => content.into(),
        Body::File(record) => record.encode().into(),
        Body::Deleted(_) | Body::Confirmation(_) => Cow::default(),
    }
}

pub(crate) const NO_FILE_RECORD: &str = "this is not a file record";

impl<T: RecordStore + ?Sized> RecordStore for Arc<T> {
    fn collection_name(&self) -> &str {
        (**self).collection_name()
    }

    fn direction(&self) -> Direction {
        (**self).direction()
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        (**self).list()
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        (**self).read(name)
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

    fn has_files(&self) -> bool {
        (**self).has_files()
    }

    fn takes_files(&self) -> bool {
        (**self).takes_files()
    }

    fn moves_files(&self) -> bool {
        (**self).moves_files()
    }

    fn read_file(&self, name: &str, file: &Path, cancel: &CancelToken) -> Result<(), BoxError> {
        (**self).read_file(name, file, cancel)
    }

    fn left_files(&self) -> Result<Vec<WaitingFile>, BoxError> {
        (**self).left_files()
    }

    fn end_left(&self, name: &str) -> Result<(), BoxError> {
        (**self).end_left(name)
    }

    fn list_files(&self) -> Result<Vec<Listed>, BoxError> {
        (**self).list_files()
    }

    fn read_body(&self, name: &str) -> Result<Option<Body>, BoxError> {
        (**self).read_body(name)
    }

    fn apply_body(
        &self,
        name: &str,
        body: &Body,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        (**self).apply_body(name, body, expected)
    }

    fn opened_as(&self) -> Option<u64> {
        (**self).opened_as()
    }
}

pub(crate) fn is_collection_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with("bellhop/")
}
