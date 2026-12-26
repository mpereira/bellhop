//! A collection whose records are files.

use std::io::ErrorKind;
use std::time::Duration;

use bellhop_protocol::file::FileRecord;
use bellhop_sync::{
    Account, Applied, CallError, CancelToken, Collection, CollectionError, Content, ContentHash,
    Direction, FileId, Merge, RecordName, RecordState, Refusal, Remote, Stays,
};

use crate::transfer::{Carrier, Error, Files};

const CHECK_TIME: Duration = Duration::from_secs(10);

/// Wraps an app's collection in which every content is an encoded [`FileRecord`].
///
/// The server deletes a file that no record names. This reads the name from the
/// content itself, so an app cannot forget it when it edits a record.
///
/// The app gets file records only, and what it makes of two of them is checked
/// before it replaces one. When two devices each made a file of the same image,
/// Bellhop decides, and the app is not asked: the other device's file stays when it
/// is whole, and else the one of this device. Only with a server without files the
/// app decides, because nobody else can.
///
/// When the server has both, a sync downloads the other one at its end to look at
/// it, and stores nothing. A large file takes several syncs, and goes on where the
/// last one stopped.
pub struct FileRecords<'a, C>(pub C, &'a dyn Carrier, Duration);

impl<'a, C> FileRecords<'a, C> {
    pub fn new(collection: C, carrier: &'a dyn Carrier) -> Self {
        Self(collection, carrier, CHECK_TIME)
    }

    /// How long each sync may check files at its end, in place of ten seconds. Such as
    /// zero without Wi-Fi: then the records wait for a later sync. Do not wait longer
    /// than the server's `file_keep_days`, because it deletes this device's file then.
    #[must_use]
    pub fn check_for(self, time: Duration) -> Self {
        Self(self.0, self.1, time)
    }
}

impl<C: Collection> Collection for FileRecords<'_, C> {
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
        self.0.apply(name, content, expected)
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Merge {
        // It can be from before the app used file records.
        let base = base.filter(|it| self.file(it).is_ok());
        if are_twins(local, remote.content) {
            return match remote.stays {
                Some(Stays::Theirs) => Merge::Merged(remote.content.clone()),
                Some(Stays::Ours) => Merge::Merged(local.clone()),
                Some(Stays::Unknown) => self.0.merge(name, base, local, remote),
                None => Merge::Later,
            };
        }
        self.0.merge(name, base, local, remote)
    }

    fn file(&self, content: &Content) -> Result<Option<FileId>, CollectionError> {
        let record = FileRecord::decode(content).ok_or("this is not a file record")?;
        Ok(Some(record.file.id))
    }

    fn has_files(&self) -> bool {
        true
    }

    fn check_time(&self) -> Duration {
        self.2
    }

    fn check(
        &self,
        account: &Account,
        name: &str,
        remote: &Content,
        next: u32,
        go_on: &mut dyn FnMut(u32) -> bool,
        cancel: &CancelToken,
    ) -> Result<Option<(Stays, FileId)>, bellhop_sync::Error> {
        // The user can have changed or deleted it since the sync.
        let local = self.0.read(name).ok().flatten();
        let Some(local) = local.filter(|it| are_twins(it, remote)) else {
            return Ok(None);
        };
        let decode = |it| FileRecord::decode(it).ok_or(bellhop_sync::Error::BadAnswer);
        let (ours, theirs) = (decode(&local)?, decode(remote)?);
        let files = Files {
            account,
            carrier: self.1,
            cancel,
        };
        match which_stays(&files, &ours, &theirs, next, go_on) {
            Ok(stays) => Ok(Some((stays, ours.file.id))),
            // The server has no files.
            Err(Error::Sync(bellhop_sync::Error::Call(CallError::Refused(
                Refusal::BadRequest,
            )))) => Ok(Some((Stays::Unknown, ours.file.id))),
            Err(Error::Sync(error)) => Err(error),
            // The time is over, or the file store does not answer.
            Err(_) => Ok(None),
        }
    }
}

fn which_stays(
    files: &Files,
    ours: &FileRecord,
    theirs: &FileRecord,
    next: u32,
    go_on: &mut dyn FnMut(u32) -> bool,
) -> Result<Stays, Error> {
    // Both questions, because a record can only name a file that the server knows. The
    // second one also keeps this device's file, which no record names, for some days.
    match (files.is_there(theirs)?, files.is_there(ours)?) {
        (false, _) => return Ok(Stays::Ours),
        (true, false) => return Ok(Stays::Theirs),
        (true, true) => {}
    }
    // The server does not notice when the file store lost a part.
    let rest: Vec<u32> = (0..).take(theirs.parts.len()).skip(next as usize).collect();
    let read = files.read(theirs, &rest, &mut |part, _| {
        let is_over = !go_on(part + 1) && rest.last() != Some(&part);
        (!is_over).then_some(()).ok_or(ErrorKind::TimedOut.into())
    });
    match read {
        Err(Error::NotThere | Error::Damaged(_)) => Ok(Stays::Ours),
        result => result.map(|()| Stays::Theirs),
    }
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
