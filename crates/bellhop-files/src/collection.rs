//! A collection whose records are files.

use bellhop_protocol::file::FileRecord;
use bellhop_sync::{
    Applied, Collection, CollectionError, ContentHash, Direction, FileId, Merge, Plaintext,
    RecordName, Remote,
};

/// Wraps an app's collection in which every content is an encoded [`FileRecord`].
///
/// The server deletes a file that no record names. This reads the name from the
/// content itself, so an app cannot forget it when it edits a record.
pub struct FileRecords<C>(pub C);

fn whole(content: &Plaintext) -> Result<(), CollectionError> {
    let record = FileRecord::decode(content);
    record.map(|_| ()).ok_or("this is not a file record".into())
}

impl<C: Collection> Collection for FileRecords<C> {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn direction(&self) -> Direction {
        self.0.direction()
    }

    fn list(&self) -> Result<Vec<(RecordName, ContentHash)>, CollectionError> {
        self.0.list()
    }

    fn deleted(&self) -> Result<Vec<RecordName>, CollectionError> {
        self.0.deleted()
    }

    /// Fails for anything else than a file record, or it would go up without a
    /// file, and the server would delete the bytes.
    fn read(&self, name: &str) -> Result<Option<Plaintext>, CollectionError> {
        let content = self.0.read(name)?;
        content.as_ref().map_or(Ok(()), whole)?;
        Ok(content)
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Plaintext>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        content.map_or(Ok(()), whole)?;
        self.0.apply(name, content, expected)
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Plaintext>,
        local: &Plaintext,
        remote: Remote<'_>,
    ) -> Merge {
        self.0.merge(name, base, local, remote)
    }

    fn file(&self, content: &Plaintext) -> Option<FileId> {
        FileRecord::decode(content).map(|record| record.file.id)
    }
}
