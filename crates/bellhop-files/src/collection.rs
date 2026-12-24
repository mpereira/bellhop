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
///
/// The app gets file records only, and what it makes of two of them is checked
/// before it replaces one.
pub struct FileRecords<C>(pub C);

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

    fn read(&self, name: &str) -> Result<Option<Plaintext>, CollectionError> {
        let content = self.0.read(name)?;
        content.as_ref().map_or(Ok(None), |it| self.file(it))?;
        Ok(content)
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Plaintext>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        content.map_or(Ok(None), |it| self.file(it))?;
        self.0.apply(name, content, expected)
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Plaintext>,
        local: &Plaintext,
        remote: Remote<'_>,
    ) -> Merge {
        // It can be from before the app used file records.
        let base = base.filter(|it| self.file(it).is_ok());
        self.0.merge(name, base, local, remote)
    }

    fn file(&self, content: &Plaintext) -> Result<Option<FileId>, CollectionError> {
        let record = FileRecord::decode(content).ok_or("this is not a file record")?;
        Ok(Some(record.file.id))
    }

    fn has_files(&self) -> bool {
        true
    }
}
