//! The way of a file from the disk to the file store and back.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use crate::access::Connection;
use crate::error::Cause;
use crate::store::BoxError;
use crate::transport::CallError;
use crate::{Bellhop, CancelToken};
use bellhop_protocol::file::{FileKey, FileRecord, PART, Padded};
use bellhop_protocol::ids::PartHash;
use bellhop_protocol::keys::ContentHash;
use bellhop_protocol::wire::{Call, FileCall, Refusal};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

/// The parts that one request asks links for. More would only save requests.
const AT_ONCE: usize = 8;

/// Why a file did not move.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Bellhop itself failed, such as without a network.
    #[error(transparent)]
    Sync(crate::Error),
    /// The file on this device could not be read or written.
    #[error("a file on this device: {0}")]
    Io(#[from] io::Error),
    /// The bytes on this device changed, or the upload took too many days.
    #[error("this upload cannot go on, the file has to be prepared again")]
    StartAgain,
    /// It may be on its way, or lost. The server can also only say so.
    #[error("the server does not have this file")]
    NotThere,
    /// These bytes are not the ones that the record means.
    #[error("the file store sent something else than part {0} of the file")]
    Damaged(u32),
    /// The file store gave no answer, or an error.
    #[error("the file store: {0}")]
    FileStore(BoxError),
    /// A download would leave less room than
    /// [`Config::min_free_bytes`](crate::Config::min_free_bytes).
    #[error("there is no room on the disk")]
    NoDisk,
}

impl Error {
    /// Whether the server has no room for the file. The same upload can go on when it has.
    #[must_use]
    pub fn is_no_room(&self) -> bool {
        matches!(self, Self::Sync(error)
            if is(error, Refusal::TooLarge) || is(error, Refusal::AccountFull))
    }
}

impl From<Cause> for Error {
    fn from(cause: Cause) -> Self {
        Self::Sync(cause.into())
    }
}

fn is(error: &crate::Error, refusal: Refusal) -> bool {
    matches!(&error.0, Cause::Call(CallError::Refused(it)) if *it == refusal)
}

/// The files of the account of a [`Bellhop`]. With the next account, it does nothing.
pub struct Files<'a> {
    pub(crate) connection: Arc<Connection>,
    pub(crate) cancel: &'a CancelToken,
}

impl<'a> Files<'a> {
    /// The files of the account that this device has now.
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub fn new(bellhop: &Bellhop, cancel: &'a CancelToken) -> Result<Self, Error> {
        let connection = bellhop.on()?.connection.clone();
        Ok(Self { connection, cancel })
    }

    /// Between two steps, the app or the user can end the transfer.
    fn step(&self) -> Result<(), Error> {
        self.connection.door.look()?;
        Ok(self.cancel.step()?)
    }

    /// Reads all of a file, and makes a record for it as it is now.
    pub fn record_of(&self, path: &Path) -> Result<FileRecord, Error> {
        let (account, _) = self.connection.place();
        let (file, size) = (FileKey::random(), fs::metadata(path)?.len());
        let padded = Padded::of(size);
        let count = padded.parts().ok_or(io::ErrorKind::FileTooLarge);
        let (mut content, mut parts) = (Sha256::new(), Vec::new());
        for index in 0..count.map_err(io::Error::from)? {
            self.step()?;
            let plain = read_part(path, index)?;
            content.update(&plain);
            let sealed = file.seal(account, padded, index, &plain);
            parts.push(PartHash::of(&sealed.ok_or(Error::StartAgain)?));
        }
        Ok(FileRecord {
            file,
            size,
            content: ContentHash(content.finalize().into()),
            parts,
        })
    }

    /// Sends one part that the file store does not have, and more until this time. Returns whether
    /// the server has all of them. A record may name the file from then on.
    ///
    /// Fails with [`Error::StartAgain`] when the file changed, when the record is from another
    /// account, and when the store has a wrong part.
    pub fn upload_until(
        &self,
        record: &FileRecord,
        path: &Path,
        until: Instant,
    ) -> Result<bool, Error> {
        // Before the server keeps room for a file that never comes.
        self.part(record, path, 0)?;
        let missing = self.missing(record)?;
        let mut left = missing.len();
        for parts in missing.chunks(AT_ONCE) {
            // No links mean that another try has finished the file.
            for (index, link) in parts.iter().zip(self.upload_links(record, parts)?) {
                self.step()?;
                let part = self.part(record, path, *index)?;
                let headers = PartHash::of(&part).headers(part.len());
                // A slow disk leaves time to turn sync off.
                self.connection.door.look()?;
                let sent = self.connection.door.way.put_part(&link, &headers, part);
                let is_new = sent.map_err(Error::FileStore)?;
                left -= 1;
                // A wrong part that is there already is no progress. `finish` finds it.
                if is_new && left > 0 && Instant::now() >= until {
                    return Ok(false);
                }
            }
        }
        // The store can keep a wrong part and refuse the right one.
        match self.finish(record) {
            Err(Error::Sync(error)) if is(&error, Refusal::Unfinished) => Err(Error::StartAgain),
            result => result.map(|()| true),
        }
    }

    /// Asks which parts the file store does not have.
    pub fn missing(&self, record: &FileRecord) -> Result<Vec<u32>, Error> {
        let (file, size) = (record.file.id, Padded::of(record.size));
        let missing: Vec<u32> = match self.uploading(FileCall::Reserve { file, size }) {
            // A file has one size for good, and it is a padded one, so it is the call
            // that the server does not know.
            Err(Error::Sync(error)) if is(&error, Refusal::BadRequest) => {
                return Err(Error::FileStore("this server takes no files".into()));
            }
            answer => answer?,
        };
        let known = |index: &u32| (*index as usize) < record.parts.len();
        if missing.iter().all(known) {
            Ok(missing)
        } else {
            Err(Cause::BadAnswer.into())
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
            Err(Cause::BadAnswer.into())
        }
    }

    /// Encrypts one part of a file, as it was when the record was made. Bytes
    /// that changed since then never leave the device, because two contents
    /// under one key would give both away.
    fn part(&self, record: &FileRecord, path: &Path, index: u32) -> Result<Vec<u8>, Error> {
        let (account, size) = (self.connection.place().0, Padded::of(record.size));
        let sealed = (record.file).seal(account, size, index, &read_part(path, index)?);
        let right = |part: &Vec<u8>| record.parts.get(index as usize) == Some(&PartHash::of(part));
        sealed.filter(right).ok_or(Error::StartAgain)
    }

    /// Says that all parts are there, so that a record can name the file.
    pub fn finish(&self, record: &FileRecord) -> Result<(), Error> {
        let file = record.file.id;
        self.uploading(FileCall::Finish { file })
    }

    fn uploading<T: DeserializeOwned>(&self, call: FileCall) -> Result<T, Error> {
        self.ask(call, Error::StartAgain)
    }

    fn ask<T: DeserializeOwned>(&self, call: FileCall, no_file: Error) -> Result<T, Error> {
        let answer = self.connection.ask(self.cancel, &Call::File(call));
        answer.map(|it| it.value).map_err(|error| match error {
            Cause::Call(CallError::Refused(Refusal::NoFile)) => no_file,
            error => error.into(),
        })
    }

    /// Goes on with a file that nobody else writes to, by one part and more until this time.
    /// Returns whether all parts are there. Only the hash of the whole file says whether they are
    /// right, because the last ones can be damaged after a stop.
    pub fn download_until(
        &self,
        record: &FileRecord,
        to: &Path,
        until: Instant,
    ) -> Result<bool, Error> {
        let mut out = OpenOptions::new().create(true).append(true).open(to)?;
        let size = out.metadata()?.len();
        if size == record.size {
            return Ok(true);
        }
        let there = u32::try_from(size / PART as u64).unwrap_or(0);
        out.set_len(u64::from(there) * PART as u64)?;
        let missing: Vec<_> = (0..).zip(&record.parts).map(|it| it.0).collect();
        let missing = missing.get(there as usize..).unwrap_or_default();
        // Said apart from the error, because a drive can also answer that a time is over.
        let (mut left, mut is_over) = (missing.len(), false);
        let got = self.read(record, missing, &mut |_, content| {
            out.write_all(&content)?;
            left -= 1;
            is_over = left > 0 && Instant::now() >= until;
            match is_over {
                true => Err(io::ErrorKind::TimedOut.into()),
                false => Ok(()),
            }
        });
        out.sync_all()?;
        match got {
            Err(_) if is_over => Ok(false),
            got => got.map(|()| true),
        }
    }

    /// Gets some parts of a file in any order, and hands on the content of each one that is right.
    pub fn read(
        &self,
        record: &FileRecord,
        parts: &[u32],
        each: &mut dyn FnMut(u32, Vec<u8>) -> io::Result<()>,
    ) -> Result<(), Error> {
        let account = self.connection.place().0;
        for parts in parts.chunks(AT_ONCE) {
            // A call names each part once, from the first to the last.
            let asked = BTreeSet::from_iter(parts.iter().copied());
            let call = FileCall::Download {
                file: record.file.id,
                parts: asked.iter().copied().collect(),
            };
            let links: Vec<String> = self.ask(call, Error::NotThere)?;
            if links.len() != asked.len() {
                return Err(Cause::BadAnswer.into());
            }
            let links: BTreeMap<_, _> = asked.into_iter().zip(links).collect();
            for index in parts {
                let link = &links[index];
                let size = Padded::of(record.size).sealed(*index).unwrap_or(0);
                let (mut content, mut is_cut) = (None, false);
                // Once more, because a fault on the way looks like a false part.
                for _ in 0..2 {
                    self.step()?;
                    let sealed = self.connection.door.way.get_part(link, size);
                    let sealed = sealed.map_err(Error::FileStore)?;
                    let Some(sealed) = sealed else {
                        // The server looks into the store itself, and asks the devices for a file
                        // that has really lost a part.
                        self.missing(record)?;
                        return Err(Error::NotThere);
                    };
                    is_cut = sealed.len() != size;
                    content = record.open_part(account, *index, &sealed);
                    if content.is_some() {
                        break;
                    }
                }
                if is_cut && !self.missing(record)?.is_empty() {
                    return Err(Error::NotThere);
                }
                let content = content.ok_or(Error::Damaged(*index))?;
                // The part took a while, and nobody wants it any more.
                self.connection.door.look()?;
                each(*index, content)?;
            }
        }
        Ok(())
    }
}

/// Reads a file of any size, a part at a time.
pub(crate) fn hash_of(file: &Path, cancel: &CancelToken) -> io::Result<ContentHash> {
    let mut content = Sha256::new();
    for index in 0.. {
        cancel.step().map_err(io::Error::other)?;
        let part = read_part(file, index)?;
        content.update(&part);
        if part.len() < PART {
            break;
        }
    }
    Ok(ContentHash(content.finalize().into()))
}

/// How many bytes are free on the drive of a folder.
pub(crate) fn free(folder: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    return rustix::fs::statvfs(folder)
        .map(|it| it.f_bavail.saturating_mul(it.f_frsize))
        .map_err(Into::into);
    // There a full disk says it with an error.
    #[cfg(not(unix))]
    fs::metadata(folder).map(|_| u64::MAX)
}

/// Reads one part of a file. It is shorter at the end, and empty after it.
fn read_part(path: &Path, index: u32) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(u64::from(index) * PART as u64))?;
    let mut part = Vec::new();
    file.take(PART as u64).read_to_end(&mut part)?;
    Ok(part)
}
