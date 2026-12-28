//! The way of a file from the disk to the file store and back.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use bellhop_protocol::file::{FileKey, FileRecord, PART, Padded};
use bellhop_protocol::ids::PartHash;
use bellhop_protocol::keys::ContentHash;
use bellhop_sync::{Account, CallError, CancelToken, FileCall, Refusal};
use sha2::{Digest, Sha256};

/// The parts that one request asks links for. More would only save requests.
const AT_ONCE: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sync(#[from] bellhop_sync::Error),
    #[error("a file on this device: {0}")]
    Io(#[from] io::Error),
    /// The bytes on this device changed, or the upload took too many days.
    #[error("this upload cannot go on, the file has to be prepared again")]
    StartAgain,
    /// It may be on its way, or lost. The server can also only say so.
    #[error("the server does not have the file")]
    NotThere,
    #[error("the file store sent something else than part {0} of the file")]
    Damaged(u32),
    #[error("the file store: {0}")]
    FileStore(String),
}

/// Carries encrypted parts between this device and the file store.
///
/// A link comes from the server, which can name any address. So nothing goes
/// there but these headers and bytes, and never the device's token.
pub trait Carrier: Send + Sync {
    /// Sends one part. That the file store has it already is no error.
    fn put(&self, link: &str, headers: &[(&str, String)], part: &[u8]) -> Result<(), Error>;

    /// Gets one part, or nothing when the file store does not have it. Reads no more
    /// than one byte above `size`, which is enough to see that it is wrong.
    fn get(&self, link: &str, size: usize) -> Result<Option<Vec<u8>>, Error>;
}

/// The files of one account.
pub struct Files<'a> {
    pub account: &'a Account,
    pub carrier: &'a dyn Carrier,
    pub cancel: &'a CancelToken,
}

impl Files<'_> {
    /// Between two steps, the app or the user can end the transfer.
    fn step(&self) -> Result<(), Error> {
        self.account.look()?;
        Ok(self.cancel.step()?)
    }

    /// Copies a file to `copy`, which nobody else writes to, and makes its
    /// record. On Apple's file system the copy takes no room.
    ///
    /// The app must keep others from writing to `source` meanwhile, unless the
    /// file system copies at once, as Apple's does. A change during the copy is
    /// [`Error::StartAgain`], but not one that goes back and forth.
    ///
    /// Save the record with [`seal_file_record`](crate::seal_file_record) before the upload,
    /// or a crash means that all of it starts again. The copy can go after the
    /// upload. `about` is what the app wants to know about the file on every
    /// device, such as its name.
    pub fn prepare(&self, source: &Path, copy: &Path, about: Vec<u8>) -> Result<FileRecord, Error> {
        self.step()?;
        let original = fs::canonicalize(source)?;
        if copy.exists() {
            // Else a copy onto the file itself would empty it.
            if fs::canonicalize(copy)? == original {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
            }
            fs::remove_file(copy)?;
        }
        fs::copy(source, copy)?;
        if !is_same(source, copy)? {
            return Err(Error::StartAgain);
        }
        let (account, key_epoch) = self.account.place();
        let (file, size) = (FileKey::random(), fs::metadata(copy)?.len());
        let padded = Padded::of(size);
        let count = padded.parts().ok_or(io::ErrorKind::FileTooLarge);
        let (mut content, mut parts) = (Sha256::new(), Vec::new());
        for index in 0..count.map_err(io::Error::from)? {
            self.step()?;
            let plain = read_part(copy, index)?;
            content.update(&plain);
            let sealed = file.seal(account, padded, index, &plain);
            parts.push(PartHash::of(&sealed.ok_or(Error::StartAgain)?));
        }
        Ok(FileRecord {
            file,
            size,
            content: ContentHash(content.finalize().into()),
            parts,
            key_epoch,
            returned: 0,
            about,
        })
    }

    /// Sends the parts that the file store does not have, and tells the server that
    /// the file is whole. A record may name it from then on.
    ///
    /// Fails with [`Error::FileStore`] when the server takes no files. After an error,
    /// call it again. `copy` can also be the original, when the server does not
    /// know the file any more after a restore. A file that was whole and lost a
    /// part in the file store needs a new record: prepare it again.
    ///
    /// Fails with [`Error::StartAgain`] when the file changed, or the record is from
    /// another account. Then prepare the file again.
    pub fn upload(&self, record: &FileRecord, copy: &Path) -> Result<(), Error> {
        // Before the server keeps room for a file that never comes.
        self.part(record, copy, 0)?;
        let missing = self.missing(record)?;
        for parts in missing.chunks(AT_ONCE) {
            // No links mean that another try has finished the file.
            for (index, link) in parts.iter().zip(self.upload_links(record, parts)?) {
                self.step()?;
                let part = self.part(record, copy, *index)?;
                let headers = PartHash::of(&part).headers(part.len());
                // A slow disk leaves time to turn sync off.
                self.account.look()?;
                self.carrier.put(&link, &headers, &part)?;
            }
        }
        // The store can keep a wrong part and refuse the right one.
        match self.finish(record) {
            Err(Error::Sync(bellhop_sync::Error::Call(CallError::Refused(
                Refusal::Unfinished,
            )))) => Err(Error::StartAgain),
            result => result,
        }
    }

    /// Brings a file back that the server does not know any more, for a record that
    /// [`SyncReport::no_file`](bellhop_sync::SyncReport::no_file) names. Returns
    /// whether the server says that it has it now. The next sync then names it again.
    /// A part that somebody changed stays. Only a download notices that, with
    /// [`Error::Damaged`], and a device that has the bytes prepares the file anew.
    ///
    /// `original` has the bytes, when they are on this device. Without them it
    /// still works after a restore, as long as the file store has all parts.
    ///
    /// Fails with [`Error::StartAgain`] when somebody began to upload it and did
    /// not finish for some days. Then prepare the file anew, for a new record.
    pub fn give_back(&self, record: &FileRecord, original: Option<&Path>) -> Result<bool, Error> {
        if let Some(original) = original {
            self.upload(record, original)?;
            return Ok(true);
        }
        let is_whole = self.missing(record)?.is_empty();
        if is_whole {
            self.finish(record)?;
        }
        Ok(is_whole)
    }

    /// Asks which parts the file store does not have. An app that uploads in its own
    /// way sends each of them as [`Files::part`] returns it, to its link, with
    /// [`PartHash::headers`], and then calls [`Files::finish`].
    pub fn missing(&self, record: &FileRecord) -> Result<Vec<u32>, Error> {
        let (file, size) = (record.file.id, Padded::of(record.size));
        let missing: Vec<u32> = match self.uploading(FileCall::Reserve { file, size }) {
            // A file has one size for good, and it is a padded one, so it is the call
            // that the server does not know.
            Err(Error::Sync(bellhop_sync::Error::Call(CallError::Refused(
                Refusal::BadRequest,
            )))) => return Err(Error::FileStore("this server takes no files".into())),
            answer => answer?,
        };
        let known = |index: &u32| (*index as usize) < record.parts.len();
        if missing.iter().all(known) {
            Ok(missing)
        } else {
            Err(bellhop_sync::Error::BadAnswer.into())
        }
    }

    /// Whether the file store has all of a file, also after a restore of the
    /// database. Then a record can name it. The question alone takes no room.
    pub(crate) fn is_there(&self, record: &FileRecord) -> Result<bool, Error> {
        let (file, size) = (record.file.id, Padded::of(record.size));
        match self.ask(FileCall::IsWhole { file, size }, Error::NotThere) {
            Ok(true) => self.give_back(record, None),
            Err(Error::NotThere) => Ok(false),
            answer => answer,
        }
    }

    /// One link for each part, or none when the file is finished already.
    pub fn upload_links(&self, record: &FileRecord, parts: &[u32]) -> Result<Vec<String>, Error> {
        let hash = |index: &u32| Some((*index, *record.parts.get(*index as usize)?));
        let asked: Option<Vec<_>> = parts.iter().map(hash).collect();
        let links: Vec<String> = self.uploading(FileCall::Upload {
            file: record.file.id,
            parts: asked.ok_or(Error::StartAgain)?,
        })?;
        if links.is_empty() || links.len() == parts.len() {
            Ok(links)
        } else {
            Err(bellhop_sync::Error::BadAnswer.into())
        }
    }

    /// Encrypts one part of a file, as it was when the record was made. Bytes
    /// that changed since then never leave the device, because two contents
    /// under one key would give both away.
    pub fn part(&self, record: &FileRecord, copy: &Path, index: u32) -> Result<Vec<u8>, Error> {
        let (account, size) = (self.account.place().0, Padded::of(record.size));
        let sealed = (record.file).seal(account, size, index, &read_part(copy, index)?);
        let right = |part: &Vec<u8>| record.parts.get(index as usize) == Some(&PartHash::of(part));
        sealed.filter(right).ok_or(Error::StartAgain)
    }

    pub fn finish(&self, record: &FileRecord) -> Result<(), Error> {
        let file = record.file.id;
        self.uploading(FileCall::Finish { file })
    }

    fn uploading<T: serde::de::DeserializeOwned>(&self, call: FileCall) -> Result<T, Error> {
        self.ask(call, Error::StartAgain)
    }

    fn ask<T: serde::de::DeserializeOwned>(
        &self,
        call: FileCall,
        no_file: Error,
    ) -> Result<T, Error> {
        self.account
            .file_call(call, self.cancel)
            .map_err(|error| match error {
                bellhop_sync::Error::Call(CallError::Refused(Refusal::NoFile)) => no_file,
                error => error.into(),
            })
    }

    /// Writes the content of a file to `to`, and keeps what is right there from
    /// an earlier try. When it returns, all of it is right, and the app can move
    /// it to its place.
    pub fn download(&self, record: &FileRecord, to: &Path) -> Result<(), Error> {
        let mut options = OpenOptions::new();
        let mut out = options.create(true).write(true).truncate(false).open(to)?;
        let mut missing = Vec::new();
        for (index, _) in (0..).zip(&record.parts) {
            self.step()?;
            match self.part(record, to, index) {
                Ok(_) => {}
                Err(Error::StartAgain) => missing.push(index),
                Err(error) => return Err(error),
            }
        }
        self.read(record, &missing, &mut |index, content| {
            out.seek(SeekFrom::Start(u64::from(index) * PART as u64))?;
            out.write_all(&content)
        })?;
        out.set_len(record.size)?;
        Ok(out.sync_all()?)
    }

    /// Gets some parts of a file in any order, such as those that a player needs
    /// first, and hands on the content of each one that is right.
    pub fn read(
        &self,
        record: &FileRecord,
        parts: &[u32],
        each: &mut dyn FnMut(u32, Vec<u8>) -> io::Result<()>,
    ) -> Result<(), Error> {
        let account = self.account.place().0;
        for parts in parts.chunks(AT_ONCE) {
            // A call names each part once, from the first to the last.
            let asked = BTreeSet::from_iter(parts.iter().copied());
            let call = FileCall::Download {
                file: record.file.id,
                parts: asked.iter().copied().collect(),
            };
            let links: Vec<String> = self.ask(call, Error::NotThere)?;
            if links.len() != asked.len() {
                return Err(bellhop_sync::Error::BadAnswer.into());
            }
            let links: BTreeMap<_, _> = asked.into_iter().zip(links).collect();
            for index in parts {
                let link = &links[index];
                let size = Padded::of(record.size).sealed(*index).unwrap_or(0);
                let mut content = None;
                // Once more, because a fault on the way looks like a false part.
                for _ in 0..2 {
                    self.step()?;
                    let sealed = self.carrier.get(link, size)?.ok_or(Error::NotThere)?;
                    content = record.open_part(account, *index, &sealed);
                    if content.is_some() {
                        break;
                    }
                }
                let content = content.ok_or(Error::Damaged(*index))?;
                // The part took a while, and nobody wants it any more.
                self.account.look()?;
                each(*index, content)?;
            }
        }
        Ok(())
    }
}

/// Whether a copy is what the file holds now. If somebody wrote to the file
/// meanwhile, the copy could be half old and half new.
fn is_same(file: &Path, copy: &Path) -> io::Result<bool> {
    for index in 0.. {
        let part = read_part(file, index)?;
        if part != read_part(copy, index)? {
            return Ok(false);
        }
        if part.len() < PART {
            break;
        }
    }
    Ok(true)
}

/// Reads one part of a file. It is shorter at the end, and empty after it.
fn read_part(path: &Path, index: u32) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(u64::from(index) * PART as u64))?;
    let mut part = Vec::new();
    file.take(PART as u64).read_to_end(&mut part)?;
    Ok(part)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_of_a_file_that_changes_meanwhile_does_not_count() {
        let folder = tempfile::tempdir().unwrap();
        let (file, copy) = (folder.path().join("image"), folder.path().join("copy"));
        let old = vec![1; PART + 9];
        // The first part from before the change and the second from after it.
        let half = [&old[..PART], &[2; 9]].concat();
        for (now, is_right) in [(&old, true), (&vec![2; PART + 9], false)] {
            fs::write(&file, now).unwrap();
            fs::write(&copy, if is_right { &old } else { &half }).unwrap();
            assert_eq!(is_same(&file, &copy).unwrap(), is_right);
        }
        // Longer by a whole part, or shorter.
        for now in [vec![1; 2 * PART], vec![1; PART]] {
            fs::write(&file, now).unwrap();
            fs::write(&copy, vec![1; PART]).unwrap();
            let same = file.metadata().unwrap().len() == PART as u64;
            assert_eq!(is_same(&file, &copy).unwrap(), same);
        }
    }
}
