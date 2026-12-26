//! A collection whose records are files.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use bellhop_protocol::file::FileRecord;
use bellhop_sync::{
    Applied, Collection, CollectionError, Content, ContentHash, Direction, FileId, Merge,
    RecordName, RecordState, Remote,
};
use sha2::{Digest, Sha256};

use crate::transfer::{Error, Files};

/// Wraps an app's collection in which every content is an encoded [`FileRecord`].
///
/// The server deletes a file that no record names. This reads the name from the
/// content itself, so an app cannot forget it when it edits a record.
///
/// The app gets file records only, and what it makes of two of them is checked
/// before it replaces one. When two devices each made a file of the same image,
/// [`FileRecords::check`] decides, and the app is not asked.
pub struct FileRecords<C>(pub C, Mutex<BTreeMap<RecordName, Twins>>);

/// Two files of the same image, each with its record.
#[derive(Clone)]
struct Twins {
    local: Content,
    remote: Content,
    /// A device can send its file after its record, and repairs the record then.
    has_file: bool,
    /// The parts of the other file that were right so far, and their content.
    right: u32,
    content: Sha256,
    stays: Option<Content>,
}

impl Twins {
    fn is_like(&self, other: &Self) -> bool {
        let what = |it: &Self| (it.local.clone(), it.remote.clone(), it.has_file);
        what(self) == what(other)
    }

    /// Finds out which record stays. After an error, neither does yet.
    fn check(&mut self, files: &Files) -> Result<(), Error> {
        let decode = |it| FileRecord::decode(it).ok_or(bellhop_sync::Error::BadAnswer);
        let (ours, theirs) = (decode(&self.local)?, decode(&self.remote)?);
        // Both questions, because a record can only name a file that the server knows.
        let takes_theirs = match (files.is_there(&theirs)?, files.is_there(&ours)?) {
            (false, _) => false,
            (true, false) => true,
            (true, true) => self.is_right(files, &theirs)?,
        };
        let stays = if takes_theirs {
            &self.remote
        } else {
            &self.local
        };
        self.stays = Some(stays.clone());
        Ok(())
    }

    /// Downloads the other file and keeps nothing of it. The server does not notice
    /// when the file store lost a part.
    fn is_right(&mut self, files: &Files, theirs: &FileRecord) -> Result<bool, Error> {
        let rest: Vec<u32> = (0..).take(theirs.parts.len()).collect();
        let read = files.read(theirs, &rest[self.right as usize..], &mut |_, part| {
            self.content.update(part);
            self.right += 1;
            Ok(())
        });
        match read {
            Err(Error::NotThere | Error::Damaged(_)) => return Ok(false),
            result => result?,
        }
        Ok(self.content.clone().finalize()[..] == theirs.content.0)
    }
}

impl<C> FileRecords<C> {
    /// Keep it from one sync to the next, or [`FileRecords::check`] starts again.
    pub fn new(collection: C) -> Self {
        Self(collection, Mutex::default())
    }

    fn twins(&self) -> MutexGuard<'_, BTreeMap<RecordName, Twins>> {
        self.1.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Decides about the records that
    /// [`SyncReport::undecided`](bellhop_sync::SyncReport::undecided) names. Call it
    /// after a sync, and sync again when it returns true.
    ///
    /// The other device's file stays when it is whole, and else the one of this
    /// device. When the server has both, this downloads the other one to compare
    /// it, and stores nothing. After an error, neither record is dropped, and the
    /// next call goes on at the same part. A server up to 0.2.0 cannot answer, so
    /// there both files stay, and the record stays undecided.
    pub fn check(&self, files: &Files) -> Result<bool, Error>
    where
        C: Collection,
    {
        // The user can have changed or deleted it since the sync. When the app cannot
        // say so now, the next sync does.
        let is_here = |name: &str, twins: &Twins| {
            let content = self.0.read(name);
            content.map_or(true, |it| it.as_ref() == Some(&twins.local))
        };
        self.twins().retain(|name, twins| is_here(name, twins));
        let is_open = |(_, twins): &(&RecordName, &Twins)| twins.stays.is_none();
        let waiting: Vec<_> = (self.twins().iter().filter(is_open))
            .map(|(name, twins)| (name.clone(), twins.clone()))
            .collect();
        let (mut settled, mut failed) = (false, None);
        for (name, mut twins) in waiting {
            let result = twins.check(files);
            settled |= result.is_ok();
            let is_same = |it: &&mut Twins| it.is_like(&twins);
            if let Some(known) = self.twins().get_mut(&name).filter(is_same) {
                *known = twins;
            }
            match result {
                Err(Error::Sync(error)) if is_unknown_call(&error) => {}
                // Offline, or the app gave up. The others would wait for the same.
                Err(error @ Error::Sync(_)) => return Err(error),
                Err(error) => failed = failed.or(Some(error)),
                Ok(()) => {}
            }
        }
        failed.map_or(Ok(settled), Err)
    }
}

impl<C: Collection> Collection for FileRecords<C> {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn direction(&self) -> Direction {
        self.0.direction()
    }

    fn list(&self) -> Result<Vec<(RecordName, RecordState)>, CollectionError> {
        self.0.list()
    }

    fn read(&self, name: &str) -> Result<Option<Content>, CollectionError> {
        let content = self.0.read(name)?;
        content.as_ref().map_or(Ok(None), |it| self.file(it))?;
        Ok(content)
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        content.map_or(Ok(None), |it| self.file(it))?;
        let applied = self.0.apply(name, content, expected)?;
        if applied == Applied::Applied {
            self.twins().remove(name);
        }
        Ok(applied)
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Merge {
        let mut twins = self.twins();
        if !are_twins(local, remote.content) {
            twins.remove(name);
            drop(twins);
            // It can be from before the app used file records.
            let base = base.filter(|it| self.file(it).is_ok());
            return self.0.merge(name, base, local, remote);
        }
        let new = Twins {
            local: local.clone(),
            remote: remote.content.clone(),
            has_file: remote.has_file,
            right: 0,
            content: Sha256::new(),
            stays: None,
        };
        // A decision is good for one time, because the files can change after it.
        match twins.remove(name).filter(|it| it.is_like(&new)) {
            Some(Twins {
                stays: Some(stays), ..
            }) => return Merge::Merged(stays),
            known => twins.insert(name.to_owned(), known.unwrap_or(new)),
        };
        Merge::Later
    }

    fn file(&self, content: &Content) -> Result<Option<FileId>, CollectionError> {
        let record = FileRecord::decode(content).ok_or("this is not a file record")?;
        Ok(Some(record.file.id))
    }

    fn has_files(&self) -> bool {
        true
    }
}

fn is_unknown_call(error: &bellhop_sync::Error) -> bool {
    use bellhop_sync::{CallError, Error, Refusal};
    matches!(error, Error::Call(CallError::Refused(Refusal::BadRequest)))
}

/// Whether two records are about the same image with the same words of the app, and
/// only their files differ.
fn are_twins(local: &Content, remote: &Content) -> bool {
    let [Some(ours), Some(theirs)] = [local, remote].map(|it| FileRecord::decode(it)) else {
        return false;
    };
    let what = |it: &FileRecord| (it.content, it.size, it.app.clone());
    what(&ours) == what(&theirs) && ours.file.id != theirs.file.id
}
