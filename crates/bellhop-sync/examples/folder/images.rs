//! The images of the folder. Their bytes go to the store as encrypted files, and
//! a small record for each syncs like everything else.
//!
//! An app keeps what is in [`Image`] in its database, and the key of the entries
//! in the system's keychain.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use bellhop_files::{Error, FileRecord, Files, open_file_record, seal_file_record};
use bellhop_sync::{
    ApplyOutcome, BoxError, CallError, Conflict, ContentHash, Error as SyncError, MergeOutcome,
    RecordState, RecordStore, Refusal,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{OWN, Result, file_in, names_in, read_file, write_file};

/// The files that are large enough for the store. The others are records.
pub fn is_image(name: &str) -> bool {
    let end = Path::new(name).extension().unwrap_or_default();
    let ends = ["gif", "heic", "jpeg", "jpg", "png", "webp"];
    ends.iter().any(|it| end.eq_ignore_ascii_case(it))
}

/// Such as "photo (from this device).jpg".
fn copy_name(name: &str, from: &str) -> String {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let end = path.extension().unwrap_or_default().to_string_lossy();
    let copy = path.with_file_name(format!("{stem} (from {from}).{end}"));
    copy.to_string_lossy().into_owned()
}

/// The hash of a file, or nothing when it is not there.
fn hash(path: &Path) -> io::Result<Option<[u8; 32]>> {
    let mut file = match fs::File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let (mut hash, mut some) = (Sha256::new(), vec![0; 1 << 16]);
    loop {
        match file.read(&mut some)? {
            0 => return Ok(Some(hash.finalize().into())),
            size => hash.update(&some[..size]),
        }
    }
}

fn refusal(error: &Error) -> Option<&Refusal> {
    match error {
        Error::Sync(SyncError::Call(CallError::Refused(refusal))) => Some(refusal),
        _ => None,
    }
}

fn is_no_room(error: &Error) -> bool {
    let refusal = refusal(error);
    matches!(refusal, Some(Refusal::TooLarge | Refusal::AccountFull))
}

/// What the folder knows about an image. Both entries are encrypted records.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Image {
    /// The version that syncs. The store has all of it.
    entry: Option<Vec<u8>>,
    /// A newer version on its way to the store.
    upload: Option<Vec<u8>>,
    /// The content that this program last knew in the folder. Nothing, when the
    /// image still has to come.
    here: Option<[u8; 32]>,
    /// The user or another device deleted it.
    gone: bool,
}

pub struct Images {
    path: PathBuf,
    key: [u8; 32],
    table: Mutex<BTreeMap<String, Image>>,
}

impl Images {
    pub fn open(path: &Path) -> Result<Self> {
        let own = path.join(OWN);
        let key = match read_file(&own.join("images.key"))? {
            Some(key) => key.try_into().map_err(|_| "images.key is damaged")?,
            None => {
                let mut key = [0; 32];
                getrandom::fill(&mut key)?;
                write_file(&own.join("images.key"), &key)?;
                key
            }
        };
        let table = read_file(&own.join("images.json"))?;
        let table = table
            .map(|text| serde_json::from_slice(&text))
            .transpose()?;
        Ok(Self {
            path: path.to_owned(),
            key,
            table: Mutex::new(table.unwrap_or_default()),
        })
    }

    fn get(&self, name: &str) -> Result<Image> {
        let table = self.table.lock().map_err(|_| "a thread panicked")?;
        Ok(table.get(name).cloned().unwrap_or_default())
    }

    fn set(&self, name: &str, image: Image) -> Result<()> {
        let mut table = self.table.lock().map_err(|_| "a thread panicked")?;
        let mut new = table.clone();
        new.insert(name.to_owned(), image);
        let text = serde_json::to_vec(&new)?;
        write_file(&self.path.join(OWN).join("images.json"), &text)?;
        *table = new;
        Ok(())
    }

    fn record(&self, entry: Option<&Vec<u8>>) -> Result<Option<FileRecord>> {
        let open = |entry: &Vec<u8>| open_file_record(&self.key, entry);
        Ok(entry
            .map(|it| open(it).ok_or("an entry is damaged"))
            .transpose()?)
    }

    /// The content in the folder. An app looks at the size and the time first, and
    /// does not read each image each time.
    fn on_disk(&self, name: &str) -> Result<Option<[u8; 32]>> {
        Ok(hash(&file_in(&self.path, name)?)?)
    }

    /// Whether the user deleted it. One that still has to come is not deleted,
    /// and a newer version from another device wins over the deletion.
    fn is_deleted(&self, name: &str, image: &Image) -> Result<bool> {
        Ok(image.gone
            && match file_in(&self.path, name) {
                Ok(file) => !file.try_exists()?,
                // Something else has its place.
                Err(_) => true,
            })
    }

    /// Notes what the user deleted, before a sync says so. The same image is a
    /// new one from then on. With the old record, a device that missed the
    /// deletion could delete it again.
    fn note_deletions(&self) -> Result<()> {
        let table = self.table.lock().map_err(|_| "a thread panicked")?.clone();
        for (name, image) in table {
            let record = self.record(image.entry.as_ref())?;
            let is_known = record.is_some_and(|it| Some(it.content.0) == image.here);
            // One that cannot be looked at waits, and stops no other.
            let is_away = || self.on_disk(&name).is_ok_and(|it| it.is_none());
            if is_known && !image.gone && is_away() {
                let gone = true;
                self.set(&name, Image { gone, ..image })?;
            }
        }
        Ok(())
    }

    /// A name that is free in the folder, and that no image still has to come to.
    fn free_name(&self, name: &str) -> String {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let more = (2..).map(|number| format!("this device {number}"));
        let names = std::iter::once("this device".to_owned()).chain(more);
        let names = names.map(|from| copy_name(name, &from));
        let mut free =
            names.filter(|name| !table.contains_key(name) && !self.path.join(name).exists());
        free.next().expect("there is no last number")
    }

    /// Uploads each new image and each edit. Call it before a sync, because a
    /// record may only name a file that the store has. Returns the names of those
    /// that the server has no room for.
    pub fn upload(&self, files: &Files) -> Result<Vec<String>> {
        self.note_deletions()?;
        let mut no_room = Vec::new();
        let mut names = names_in(&self.path)?;
        names.retain(|name| is_image(name));
        // One that has begun goes first, because there is one copy at a time.
        let table = self.table.lock().map_err(|_| "a thread panicked")?.clone();
        names.sort_by_key(|name| table.get(name).is_none_or(|it| it.upload.is_none()));
        for mut name in names {
            let mut image = self.get(&name)?;
            let now = self.on_disk(&name)?;
            if image.gone {
                image = Image::default();
            }
            if now == image.here {
                continue;
            }
            let record = self.record(image.entry.as_ref())?;
            if let Some(record) = record.filter(|it| Some(it.content.0) != image.here) {
                if Some(record.content.0) == now {
                    // The last download ended before it was written down.
                    self.set(&name, Image { here: now, ..image })?;
                    continue;
                }
                // An edit here, and a newer version that has not come yet.
                let copy = self.free_name(&name);
                fs::rename(self.path.join(&name), self.path.join(&copy))?;
                image.here = None;
                self.set(&name, image)?;
                (name, image) = (copy, Image::default());
            }
            if !self.upload_one(files, &name, image)? {
                no_room.push(name);
            }
        }
        Ok(no_room)
    }

    /// Whether the image is new or edited here, and still has to go to the store.
    pub fn is_waiting(&self, name: &str) -> Result<bool> {
        Ok(self.on_disk(name)? != self.get(name)?.here)
    }

    fn upload_one(&self, files: &Files, name: &str, mut image: Image) -> Result<bool> {
        let source = self.path.join(name);
        let copy = self.path.join(OWN).join("upload");
        let before = self.record(image.upload.as_ref())?;
        // An upload that stopped can go on while the image is the same. The copy can
        // be of another one since.
        let is_copy = |record: &FileRecord| {
            hash(&copy).is_ok_and(|content| content == Some(record.content.0))
        };
        let now = self.on_disk(name)?;
        let record = match before.filter(|it| Some(it.content.0) == now) {
            Some(record) => {
                if !is_copy(&record) {
                    // The old copy can be read-only, like its image.
                    if copy.exists() {
                        fs::remove_file(&copy)?;
                    }
                    fs::copy(&source, &copy)?;
                }
                record
            }
            None => {
                let record = files.prepare(&source, &copy, Vec::new())?;
                // Before the upload, or a crash would start all of it again.
                image.upload = seal_file_record(&self.key, &record);
                self.set(name, image.clone())?;
                record
            }
        };
        if let Err(error) = files.upload(&record, &copy) {
            let no_room = is_no_room(&error);
            let is_too_large = refusal(&error) == Some(&Refusal::TooLarge);
            // The same upload goes on when the account has room again.
            if is_too_large || matches!(error, Error::StartAgain) {
                image.upload = None;
                self.set(name, image)?;
            }
            return if no_room {
                Ok(false)
            } else {
                Err(error.into())
            };
        }
        image.entry = image.upload.take();
        (image.here, image.gone) = (Some(record.content.0), false);
        self.set(name, image)?;
        fs::remove_file(copy)?;
        Ok(true)
    }

    /// Brings images back that the server lost in a restore. The next sync names
    /// them again. Returns the names of those that the server has no room for.
    pub fn give_back(&self, files: &Files, names: &[String]) -> Result<Vec<String>> {
        let mut no_room = Vec::new();
        for name in names {
            let image = self.get(name)?;
            if let Some(record) = self.record(image.entry.as_ref())? {
                let Ok(original) = file_in(&self.path, name) else {
                    continue;
                };
                let is_here = hash(&original).is_ok_and(|it| it == Some(record.content.0));
                match files.give_back(&record, is_here.then_some(&original)) {
                    // An older try took too many days. So the image gets a new file.
                    Err(Error::StartAgain) if is_here => {
                        if !self.upload_one(files, name, image)? {
                            no_room.push(name.clone());
                        }
                    }
                    Err(Error::StartAgain) => {}
                    // Without the bytes here, it is missing and nothing more.
                    Err(error) if is_no_room(&error) => {
                        no_room.extend(is_here.then(|| name.clone()));
                    }
                    result => {
                        result?;
                    }
                }
            }
        }
        Ok(no_room)
    }

    /// Downloads what is newer than the folder. Call it after a sync. Returns the
    /// names of those that the server does not have, or not as they were. Then a
    /// device that has the image must add it anew. The second names are of those whose
    /// place in the folder something else has.
    pub fn download(&self, files: &Files) -> Result<(Vec<String>, Vec<String>)> {
        let (mut missing, mut blocked) = (Vec::new(), Vec::new());
        let table = self.table.lock().map_err(|_| "a thread panicked")?.clone();
        for (name, image) in table {
            let Some(record) = self.record(image.entry.as_ref())? else {
                continue;
            };
            let content = Some(record.content.0);
            if content == image.here {
                continue;
            }
            let Ok(file) = file_in(&self.path, &name) else {
                blocked.push(name);
                continue;
            };
            let new = self.path.join(OWN).join("download");
            match files.download(&record, &new) {
                Err(Error::NotThere | Error::Damaged(_)) => {
                    missing.push(name);
                    continue;
                }
                result => result?,
            }
            // An edit since the upload waits for the next sync.
            let now = hash(&file)?;
            if now.is_none() || now == image.here {
                fs::create_dir_all(file.parent().ok_or("the file has no folder")?)?;
                fs::rename(new, file)?;
                let here = content;
                self.set(&name, Image { here, ..image })?;
            }
        }
        Ok((missing, blocked))
    }
}

impl RecordStore for Images {
    fn collection_name(&self) -> &str {
        "images"
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        // An unmounted folder is an error, and not a folder without images.
        fs::metadata(self.path.join(OWN))?;
        let table = self.table.lock().map_err(|_| "a thread panicked")?;
        let mut images = Vec::new();
        for (name, image) in &*table {
            if self.is_deleted(name, image)? {
                images.push((name.clone(), RecordState::Deleted));
            } else if let Some(record) = self.record(image.entry.as_ref())? {
                let hash = ContentHash::of(&record.encode());
                images.push((name.clone(), RecordState::There(hash)));
            }
        }
        Ok(images)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        let image = self.get(name)?;
        if self.is_deleted(name, &image)? {
            return Ok(None);
        }
        let record = self.record(image.entry.as_ref())?;
        Ok(record.map(|record| record.encode()))
    }

    fn has_files(&self) -> bool {
        true
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        let record = FileRecord::decode(content).ok_or("this is not a file record")?;
        self.apply(name, Some(record), expected)
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        self.apply(name, None, Some(expected))
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        let [ours, theirs] = [conflict.local, conflict.remote].map(FileRecord::decode);
        // Two devices added one image, and one file for it is enough.
        let is_same = ours
            .zip(theirs)
            .is_some_and(|(ours, theirs)| ours.content == theirs.content);
        Ok(if is_same {
            MergeOutcome::KeepRemote
        } else {
            conflict.keep_both_suffixed()
        })
    }
}

impl Images {
    fn apply(
        &self,
        name: &str,
        record: Option<FileRecord>,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        let file = file_in(&self.path, name)?;
        let mut image = self.get(name)?;
        let now = self.read(name)?.map(|record| ContentHash::of(&record));
        let on_disk = self.on_disk(name)?;
        // Another device can have added the same image, and there was no room for both.
        let is_same = record
            .as_ref()
            .is_some_and(|it| on_disk == Some(it.content.0));
        // An edit that is not uploaded yet: the next sync has it.
        let is_edited = on_disk.is_some() && on_disk != image.here && !is_same;
        if now != expected || is_edited {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        if let Some(record) = record {
            image.entry = seal_file_record(&self.key, &record);
            if is_same && image.upload.take().is_some() {
                // The copy for the upload. When it is of another image, it is made again.
                match fs::remove_file(self.path.join(OWN).join("upload")) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(error.into());
                    }
                    _ => {}
                }
            }
            // It comes back after a deletion.
            (image.here, image.gone) = (on_disk, false);
            self.set(name, image)?;
        } else {
            if on_disk.is_some() {
                fs::remove_file(file)?;
            }
            // Also one that has not come yet.
            let gone = true;
            let deleted = Image {
                gone,
                ..Image::default()
            };
            self.set(name, deleted)?;
        }
        Ok(ApplyOutcome::Applied)
    }
}
