//! The images of the folder. Their bytes go to the store as encrypted files, and
//! a small record for each syncs like everything else.
//!
//! An app keeps what is in [`Image`] in its database, and the key of the entries
//! in the system's keychain.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use bellhop_files::{Error, FileRecord, Files, open_entry, seal_entry};
use bellhop_sync::{
    Applied, Collection, CollectionError, ContentHash, Direction, Merge, Plaintext, RecordName,
    Remote,
};
use serde::{Deserialize, Serialize};

use super::{OWN, Result, copy_name, file_in, names_in, read_file, write_file};

/// The files that are large enough for the store. The others are records.
pub fn is_image(name: &str) -> bool {
    let end = Path::new(name).extension().unwrap_or_default();
    let ends = ["gif", "heic", "jpeg", "jpg", "png", "webp"];
    ends.iter().any(|it| end.eq_ignore_ascii_case(it))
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
    /// The user deleted it, and a sync has said so.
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

    /// Writes what is known of one image, or forgets it.
    fn set(&self, name: &str, image: Option<Image>) -> Result<()> {
        let mut table = self.table.lock().map_err(|_| "a thread panicked")?;
        let mut new = table.clone();
        match image {
            Some(image) => new.insert(name.to_owned(), image),
            None => new.remove(name),
        };
        let text = serde_json::to_vec(&new)?;
        write_file(&self.path.join(OWN).join("images.json"), &text)?;
        *table = new;
        Ok(())
    }

    fn record(&self, entry: Option<&Vec<u8>>) -> Result<Option<FileRecord>> {
        let open = |entry: &Vec<u8>| open_entry(&self.key, entry);
        Ok(entry
            .map(|it| open(it).ok_or("an entry is damaged"))
            .transpose()?)
    }

    /// The content in the folder. An app looks at the size and the time first, and
    /// does not read each image each time.
    fn on_disk(&self, name: &str) -> Result<Option<[u8; 32]>> {
        let content = read_file(&file_in(&self.path, name)?)?;
        Ok(content.map(|content| ContentHash::of(&content).0))
    }

    /// Whether the user deleted it. One that still has to come is not deleted,
    /// and a newer version from another device wins over the deletion.
    fn is_deleted(&self, name: &str, image: &Image) -> Result<bool> {
        let record = self.record(image.entry.as_ref())?;
        let is_known = record.is_some_and(|it| Some(it.content.0) == image.here);
        Ok(is_known && !file_in(&self.path, name)?.try_exists()?)
    }

    /// A name that is free in the folder, and that no image still has to come to.
    fn copy_name(&self, name: &str, device: &str) -> String {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        copy_name(name, device, |copy| {
            table.contains_key(copy) || self.path.join(copy).exists()
        })
    }

    /// Uploads each new image and each edit. Call it before a sync, because a
    /// record may only name a file that the store has.
    pub fn upload(&self, files: &Files) -> Result<()> {
        let mut names = names_in(&self.path)?;
        names.retain(|name| is_image(name));
        // One that has begun goes first, because there is one copy at a time.
        let table = self.table.lock().map_err(|_| "a thread panicked")?.clone();
        names.sort_by_key(|name| table.get(name).is_none_or(|it| it.upload.is_none()));
        for mut name in names {
            let mut image = self.get(&name)?;
            let now = self.on_disk(&name)?;
            if image.gone {
                // A new image. With the old record, a device that missed the
                // deletion could delete it again.
                image = Image::default();
            }
            if now == image.here {
                continue;
            }
            let record = self.record(image.entry.as_ref())?;
            if let Some(record) = record.filter(|it| Some(it.content.0) != image.here) {
                if Some(record.content.0) == now {
                    // The last download ended before it was written down.
                    self.set(&name, Some(Image { here: now, ..image }))?;
                    continue;
                }
                // An edit here, and a newer version that has not come yet.
                let copy = self.copy_name(&name, "this device");
                fs::rename(self.path.join(&name), self.path.join(&copy))?;
                image.here = None;
                self.set(&name, Some(image))?;
                (name, image) = (copy, Image::default());
            }
            self.upload_one(files, &name, image)?;
        }
        Ok(())
    }

    fn upload_one(&self, files: &Files, name: &str, mut image: Image) -> Result<()> {
        let source = self.path.join(name);
        let copy = self.path.join(OWN).join("upload");
        let before = self.record(image.upload.as_ref())?;
        // The copy is of one image, and an upload that stopped can go on when it
        // is of this one.
        let is_copy = |record: &FileRecord| {
            let content = read_file(&copy).ok().flatten();
            content.is_some_and(|it| ContentHash::of(&it) == record.content)
        };
        let now = self.on_disk(name)?;
        let record = match before.filter(|it| Some(it.content.0) == now && is_copy(it)) {
            Some(record) => record,
            None => {
                let record = files.prepare(&source, &copy, Vec::new())?;
                // Before the upload, or a crash would start all of it again.
                image.upload = seal_entry(&self.key, &record);
                self.set(name, Some(image.clone()))?;
                record
            }
        };
        if let Err(error) = files.upload(&record, &copy) {
            if matches!(error, Error::StartAgain) {
                image.upload = None;
                self.set(name, Some(image))?;
            }
            return Err(error.into());
        }
        image.entry = image.upload.take();
        image.here = Some(record.content.0);
        self.set(name, Some(image))?;
        Ok(fs::remove_file(copy)?)
    }

    /// Downloads what is newer than the folder. Call it after a sync.
    pub fn download(&self, files: &Files) -> Result<()> {
        let table = self.table.lock().map_err(|_| "a thread panicked")?.clone();
        for (name, image) in table {
            if self.is_deleted(&name, &image)? {
                self.set(
                    &name,
                    Some(Image {
                        gone: true,
                        ..image
                    }),
                )?;
                continue;
            }
            let Some(record) = self.record(image.entry.as_ref())? else {
                continue;
            };
            let content = Some(record.content.0);
            if content == image.here {
                continue;
            }
            let new = self.path.join(OWN).join("download");
            files.download(&record, &new)?;
            // An edit since the upload waits for the next sync.
            let now = self.on_disk(&name)?;
            if now.is_none() || now == image.here {
                let file = file_in(&self.path, &name)?;
                fs::create_dir_all(file.parent().ok_or("the file has no folder")?)?;
                fs::rename(new, file)?;
                let here = content;
                self.set(&name, Some(Image { here, ..image }))?;
            }
        }
        Ok(())
    }
}

impl Collection for Images {
    fn name(&self) -> &str {
        "images"
    }

    fn direction(&self) -> Direction {
        Direction::Both
    }

    fn list(&self) -> Result<Vec<(RecordName, ContentHash)>, CollectionError> {
        let table = self.table.lock().map_err(|_| "a thread panicked")?;
        let mut images = Vec::new();
        for (name, image) in &*table {
            let record = self.record(image.entry.as_ref())?;
            if let Some(record) = record
                && !self.is_deleted(name, image)?
            {
                images.push((name.clone(), ContentHash::of(&record.encode())));
            }
        }
        Ok(images)
    }

    fn deleted(&self) -> Result<Vec<RecordName>, CollectionError> {
        // An unmounted folder is an error, and not a folder without images.
        fs::metadata(self.path.join(OWN))?;
        let table = self.table.lock().map_err(|_| "a thread panicked")?;
        let mut deleted = Vec::new();
        for (name, image) in &*table {
            if self.is_deleted(name, image)? {
                deleted.push(name.clone());
            }
        }
        Ok(deleted)
    }

    fn read(&self, name: &str) -> Result<Option<Plaintext>, CollectionError> {
        let image = self.get(name)?;
        if self.is_deleted(name, &image)? {
            return Ok(None);
        }
        let record = self.record(image.entry.as_ref())?;
        Ok(record.map(|record| record.encode()))
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Plaintext>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        let file = file_in(&self.path, name)?;
        let mut image = self.get(name)?;
        let now = self.read(name)?.map(|record| ContentHash::of(&record));
        let on_disk = self.on_disk(name)?;
        // An edit that is not uploaded yet: the next sync has it.
        let is_edited = on_disk.is_some() && on_disk != image.here;
        if now != expected || is_edited {
            return Ok(Applied::ChangedLocally);
        }
        if let Some(content) = content {
            let record = FileRecord::decode(content).ok_or("this is not a file record")?;
            image.entry = seal_entry(&self.key, &record);
            // It comes back after a deletion.
            (image.here, image.gone) = (on_disk, false);
            self.set(name, Some(image))?;
        } else {
            if on_disk.is_some() {
                fs::remove_file(file)?;
            }
            // Also one that has not come yet.
            self.set(name, None)?;
        }
        Ok(Applied::Applied)
    }

    fn merge(
        &self,
        name: &str,
        _base: Option<&Plaintext>,
        _local: &Plaintext,
        remote: Remote<'_>,
    ) -> Merge {
        Merge::KeepBoth {
            copy: self.copy_name(name, remote.device),
        }
    }
}
