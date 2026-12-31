//! The one trait that an app implements.

use std::time::Duration;

use bellhop_protocol::ids::FileId;
use bellhop_protocol::keys::ContentHash;
use serde::{Deserialize, Serialize};

use crate::account::Account;
use crate::engine::CancelToken;
use crate::error::Error;

/// The name of a record, unique in its collection and the same on all devices.
pub type RecordName = String;
pub type Content = Vec<u8>;
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Which way records go on this device. It is a rule and not a hint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Both,
    /// This device is the only one that writes the collection, and what
    /// [`RecordStore::list`] says is there is all there is. What the server has never
    /// changes anything here.
    SendOnly,
    /// What the server has wins, except for a version that this device knows to be
    /// old. This device uploads no change of its own. It only stores the server's
    /// version again when the account has a new key, or when the server knows its
    /// file again. It needs a device that is `SendOnly` for the same collection, and
    /// applies nothing until that device has confirmed the collection since the
    /// server's last restore.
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
    /// the same step in which the record exists again: when [`RecordStore::apply`]
    /// writes it, and when the user makes it anew. Else a file that the app loses
    /// later looks like that old deletion, and the record is deleted everywhere. A
    /// name that is also there counts as there.
    Deleted,
    /// It is there and cannot be read now, for this reason. Nobody replaces or deletes it, and
    /// no edit of it goes out. The report has it in `failed`. When the server has lost
    /// it, its version from the last sync goes there again.
    Blocked(String),
}

/// Which of two versions stays, when only their files differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stays {
    Theirs,
    Ours,
    /// The server has no files, so the app's merge decides.
    Unknown,
}

/// A version that came from another device.
#[derive(Clone, Copy, Debug)]
pub struct Remote<'a> {
    pub content: &'a Content,
    /// The name of the device that wrote it.
    pub device: &'a str,
    /// For `FileRecords` in `bellhop-files`: which version stays, once Bellhop has
    /// checked this one's file.
    pub stays: Option<Stays>,
    /// For the name of a conflict copy. It is the same number when this version is in
    /// conflict again on this device, such as after a crash or a restore. Bellhop
    /// asks up to ten times, each time with another number, for a free name.
    pub copy_number: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    /// One content that holds both edits.
    Merged(Content),
    /// The local content keeps its name, and the remote one becomes a new record.
    ///
    /// Make its name from [`Remote::copy_number`], and its content only from `remote`.
    /// Then the same conflict finds its copy again, and makes no second one. You do
    /// not have to look whether the name is free.
    KeepBoth { copy: RecordName, content: Content },
    /// The app cannot say it yet. Neither version is dropped, and the next sync asks
    /// again: see [`SyncReport::undecided`](crate::SyncReport::undecided).
    Later,
}

impl MergeOutcome {
    /// Keeps both, for records with a UUID as their name. The copy gets the UUID that
    /// `Uuid::from_u128` makes from [`Remote::copy_number`].
    #[must_use]
    pub fn keep_both_uuid(remote: Remote<'_>) -> Self {
        let mut copy = format!("{:032x}", remote.copy_number);
        for at in [20, 16, 12, 8] {
            copy.insert(at, '-');
        }
        let content = remote.content.clone();
        Self::KeepBoth { copy, content }
    }

    /// Keeps both, for records with the name of a file. For `plans/trip.md`, the copy is
    /// such as `plans/trip (from Phone 3f9a1c).md`.
    #[must_use]
    pub fn keep_both_suffixed(name: &str, remote: Remote<'_>) -> Self {
        let file = name.rfind(['/', '\\']).map_or(0, |at| at + 1);
        let end = name[file..].rfind('.').filter(|at| *at > 0);
        let (stem, end) = name.split_at(end.map_or(name.len(), |at| file + at));
        Self::keep_both_between(stem, end, remote)
    }

    /// The copy's name says where it is from, between these two parts.
    pub(crate) fn keep_both_between(stem: &str, end: &str, remote: Remote<'_>) -> Self {
        // Another device can have any name, and this one becomes a part of a path, on
        // Windows too.
        let device = remote.device.chars().filter(|it| !it.is_control());
        let device = device.map(|it| if r#"/\<>:"|?*"#.contains(it) { '-' } else { it });
        let device: String = device.take(64).collect();
        Self::KeepBoth {
            copy: format!(
                "{stem} (from {device} {:06x}){end}",
                remote.copy_number >> 104
            ),
            content: remote.content.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    /// The content is not the expected one any more, and nothing was changed.
    ChangedLocally,
}

/// A set of records in the app's own storage.
pub trait RecordStore {
    /// The same on all devices. Names that start with `bellhop/` are taken.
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
    fn list(&self) -> Result<Vec<(RecordName, RecordState)>, BoxError>;

    /// The content, or nothing when the record is gone.
    fn read(&self, name: &str) -> Result<Option<Content>, BoxError>;

    /// Writes the content, or deletes the record when `content` is nothing.
    ///
    /// It must check in one step that the record still has the `expected`
    /// hash (nothing: that there is no such record), and must have stored the
    /// content for good when it returns. In the same step, a record that it
    /// writes must stop being [`RecordState::Deleted`].
    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError>;

    /// Decides about two edits of one record. `base` is the content that both
    /// started from, when this device still knows it. After an error both wait, and the
    /// report has it in `failed`.
    fn merge(
        &self,
        name: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Result<MergeOutcome, BoxError>;

    /// Whether each content is a file record, as with `FileRecords` in `bellhop-files`.
    /// The server keeps the bytes of a file only while a record names it, and Bellhop
    /// reads the name from the file record.
    ///
    /// When the server does not have the file, the record goes on without it: see
    /// [`SyncReport::no_file`](crate::SyncReport::no_file). Each sync asks again for it.
    ///
    /// Any other content is not sent, and one from another device goes neither to
    /// [`RecordStore::apply`] nor to [`RecordStore::merge`]. A collection for which this
    /// is false gets no file record from another device.
    fn has_files(&self) -> bool {
        false
    }

    /// How long a sync may check files at its end.
    #[doc(hidden)]
    fn check_time(&self) -> Duration {
        Duration::ZERO
    }

    /// Which version of a record stays, for one that said [`MergeOutcome::Later`], and this
    /// device's file at that time. Nothing when this cannot be told now. It begins at
    /// the part `next`, and gives `go_on` the number of the next one after each that
    /// is right.
    #[doc(hidden)]
    fn check(
        &self,
        _account: &Account,
        _name: &str,
        _remote: &Content,
        _next: u32,
        _go_on: &mut dyn FnMut(u32) -> bool,
        _cancel: &CancelToken,
    ) -> Result<Option<(Stays, FileId)>, Error> {
        Ok(None)
    }
}

pub fn is_collection_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with("bellhop/")
}
