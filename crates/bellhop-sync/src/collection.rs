//! The one trait that an app implements.

use bellhop_protocol::ids::FileId;
use bellhop_protocol::keys::ContentHash;

/// The name of a record, unique in its collection and the same on all devices.
pub type RecordName = String;
pub type Plaintext = Vec<u8>;
pub type CollectionError = Box<dyn std::error::Error + Send + Sync>;

/// Which way records go on this device. It is a rule and not a hint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Both,
    /// This device is the only one that writes the collection, and what
    /// [`Collection::list`] returns is all there is. The server's copy never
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

/// A version that came from another device.
#[derive(Clone, Copy, Debug)]
pub struct Remote<'a> {
    pub content: &'a Plaintext,
    /// The name of the device that wrote it.
    pub device: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Merge {
    /// One content that holds both edits.
    Merged(Plaintext),
    /// The local content keeps its name, and the remote one becomes a new
    /// record under `copy`, a name that no record has. The name of a deleted
    /// record is free.
    KeepBoth { copy: RecordName },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Applied,
    /// The content is not the expected one any more, and nothing was changed.
    ChangedLocally,
}

/// A set of records in the app's own storage.
pub trait Collection {
    /// The same on all devices. Names that start with `bellhop/` are taken.
    fn name(&self) -> &str;

    fn direction(&self) -> Direction;

    /// Every record with [`ContentHash::of`] its content.
    ///
    /// It must be fast, so keep the hashes. A sync calls it once or twice, and many
    /// times when other devices write at the same moment.
    fn list(&self) -> Result<Vec<(RecordName, ContentHash)>, CollectionError>;

    /// The records that the user deleted. With [`Direction::Both`], one that is
    /// only missing is lost: it is not deleted elsewhere, and comes back. So the
    /// app decides which one it is. With [`Direction::SendOnly`], every missing
    /// record is deleted elsewhere, also when it is not in here. With
    /// [`Direction::ReceiveOnly`], none is.
    ///
    /// A deletion must be in the answer from the moment that
    /// [`Collection::list`] leaves the record out.
    ///
    /// A name must leave the answer as soon as the record exists again, in the
    /// same step: when [`Collection::apply`] writes it, and when the user makes
    /// it anew. Else a file that the app loses later looks like that old
    /// deletion, and the record is deleted everywhere. Other names may stay. A
    /// name that [`Collection::list`] also returns counts as existing.
    fn deleted(&self) -> Result<Vec<RecordName>, CollectionError>;

    /// The content, or nothing when the record is gone.
    fn read(&self, name: &str) -> Result<Option<Plaintext>, CollectionError>;

    /// Writes the content, or deletes the record when `content` is nothing.
    ///
    /// It must check in one step that the record still has the `expected`
    /// hash (nothing: that there is no such record), and must have stored the
    /// content for good when it returns. In the same step, the name of a record
    /// that it writes must leave [`Collection::deleted`].
    fn apply(
        &self,
        name: &str,
        content: Option<&Plaintext>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError>;

    /// Decides about two edits of one record. `base` is the content that both
    /// started from, when this device still knows it.
    fn merge(
        &self,
        name: &str,
        base: Option<&Plaintext>,
        local: &Plaintext,
        remote: Remote<'_>,
    ) -> Merge;

    /// The file that a content belongs to, for a collection of file records:
    /// `FileRecords` in `bellhop-files` reads it from the content. The server
    /// keeps the bytes of a file only while a record names it.
    ///
    /// When the server does not have the file, the record goes on without it: see
    /// [`SyncReport::no_file`](crate::SyncReport::no_file).
    ///
    /// A content for which this fails is not sent, and one from another device
    /// goes neither to [`Collection::apply`] nor to [`Collection::merge`].
    fn file(&self, _content: &Plaintext) -> Result<Option<FileId>, CollectionError> {
        Ok(None)
    }

    /// Whether [`Collection::file`] can return one. Each sync then asks again for
    /// the files that records went on without.
    fn has_files(&self) -> bool {
        false
    }
}
