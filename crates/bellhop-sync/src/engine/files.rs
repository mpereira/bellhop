//! The bytes of large files. A record from another device waits until its file is here whole, and
//! a new file goes up before its record. So everything else sees only files that are there.

use std::path::{Path, PathBuf};
use std::{fs, io, mem};

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::*;
use crate::door::lock;
use crate::files::entry::{open_file_record, seal_file_record};
use crate::files::transfer::{Error as FileError, Files, free, hash_of};

/// Bytes that a record waits for.
pub(super) enum Want {
    /// This file here is new, and nobody has read it yet.
    Read(PathBuf),
    /// Of the file with this content here.
    Up(ContentHash, PathBuf),
    Down(FileRecord),
    /// The bytes are not here, and the store can still have them after a restore of the server.
    Back(Body),
}

pub(super) type Wants = BTreeMap<(CollectionId, RecordId), (Named, Want)>;

/// How far a file has come.
enum Moved {
    Whole,
    /// Some parts of it, and then the time was over.
    InPart,
    /// It has to wait for something else.
    Not,
}

/// The folder for downloads, next to the state file.
fn parts(state_file: &Path) -> PathBuf {
    state_file.with_file_name("state.db-parts")
}

/// Where a file is once all of its bytes are here and right.
pub(crate) fn whole(state_file: &Path, file: FileId) -> PathBuf {
    parts(state_file).join(file.to_text())
}

/// Whether the rest of a download has room in a folder.
pub(crate) fn has_room(
    part: &Path,
    record: &FileRecord,
    to: &Path,
    spare: u64,
) -> io::Result<bool> {
    let there = fs::metadata(part).map_or(0, |it| it.len());
    let rest = record.size.saturating_sub(there);
    Ok(rest == 0 || free(to)? >= spare.saturating_add(rest))
}

/// For the file records in the state file. It comes from the keychain, and is never stored.
pub(crate) fn file_key(connection: &Connection) -> Zeroizing<[u8; 32]> {
    let key = Sha256::new_with_prefix(b"bellhop/file records here\0");
    Zeroizing::new(
        key.chain_update(connection.access().seed.0)
            .finalize()
            .into(),
    )
}

/// With the state file, the downloads go.
pub(crate) fn forget_all(state_file: &Path) {
    let _ = fs::remove_dir_all(parts(state_file));
}

impl Run<'_> {
    /// After the records, for as long as the config says. Returns whether a record can go on now.
    pub(super) fn move_files(
        &mut self,
        collections: &[&dyn RecordStore],
        until: Instant,
    ) -> Result<bool, Cause> {
        let files = Files {
            connection: self.connection.clone(),
            cancel: self.cancel,
        };
        let mut wants: Vec<_> = mem::take(&mut self.wants).into_iter().collect();
        // A small one does not wait for a large one.
        wants.sort_by_key(|(_, (_, want))| match want {
            Want::Read(path) | Want::Up(_, path) => fs::metadata(path).map_or(0, |it| it.len()),
            Want::Down(record) => record.size,
            Want::Back(_) => 0,
        });
        self.not_moved.clear();
        let (mut has_news, mut has_moved, mut is_late) = (false, false, false);
        let mut begun = HashSet::new();
        for (of, (record, want)) in wants {
            let way = mem::discriminant(&want);
            if self.moved.contains(&(of.0, of.1, way)) {
                continue;
            }
            // At least one of each kind, and one that fails does not count.
            if begun.contains(&way) && Instant::now() >= until {
                is_late = true;
                continue;
            }
            self.step()?;
            let moved = match &want {
                Want::Read(path) => (collections.iter())
                    .find(|it| it.collection_name() == record.collection)
                    .map_or(Ok(()), |it| it.read_file(&record.name, path, self.cancel))
                    .map(|()| Moved::Whole)
                    .map_err(|why| io::Error::other(why).into()),
                Want::Up(content, path) => self.send_file(&files, of, *content, path, until),
                Want::Down(file) => self.get_file(&files, file, until),
                Want::Back(body) => self.bring_back(&files, body),
            };
            if matches!(moved, Ok(Moved::Whole | Moved::InPart)) {
                begun.insert(way);
            }
            match moved {
                Ok(Moved::Whole) => {
                    has_news = true;
                    self.moved.insert((of.0, of.1, way));
                }
                Ok(Moved::InPart) => (has_moved, is_late) = (true, true),
                Ok(Moved::Not) => {}
                // The next request has to wait too, also one about notes.
                Err(FileError::Sync(error)) if error.retry_after().is_some() => {
                    return Err(error.0);
                }
                Err(error) if error.is_no_room() => once(&mut self.report.no_room, record),
                Err(error) => {
                    self.step()?;
                    let reason = error.to_string();
                    self.not_moved.push(FailedRecord { record, reason });
                    // The next one would not reach the server either.
                    if matches!(error, FileError::Sync(_)) {
                        break;
                    }
                }
            }
        }
        // Without progress, the next sync comes at its usual time.
        self.report.has_more = is_late && (has_news || has_moved);
        Ok(has_news)
    }

    fn send_file(
        &mut self,
        files: &Files<'_>,
        of: (CollectionId, RecordId),
        content: ContentHash,
        path: &Path,
        until: Instant,
    ) -> Result<Moved, FileError> {
        let mut known = self.file_here(of)?.filter(|it| it.content == content);
        // The server does not take an upload that took too many days, so it goes up as a new one.
        for _ in 0..2 {
            let record = match known.take() {
                Some(known) => known,
                None => {
                    let new = files.record_of(path, Vec::new())?;
                    // Before the upload, or a stop would begin it again. A name from before could
                    // even bring the old one back.
                    self.note_file(of, &new, false)?;
                    new
                }
            };
            // It changed, so the next look says more.
            if record.content != content {
                return Ok(Moved::Not);
            }
            match files.upload_until(&record, path, Some(until)) {
                Ok(false) => return Ok(Moved::InPart),
                Ok(true) => {
                    self.lost.remove(&record.file.id);
                    self.note_file(of, &record, true)?;
                    return Ok(Moved::Whole);
                }
                Err(FileError::StartAgain) => {}
                Err(error) => return Err(error),
            }
        }
        Err(FileError::StartAgain)
    }

    /// The next write names it again. Without that, a purge would take the only bytes.
    fn bring_back(&mut self, files: &Files<'_>, body: &Body) -> Result<Moved, FileError> {
        match body {
            Body::File(record) if self.is_whole(body)? => {
                files.missing(record)?;
                files.finish(record)?;
                self.lost.remove(&record.file.id);
                Ok(Moved::Whole)
            }
            _ => Ok(Moved::Not),
        }
    }

    fn get_file(
        &self,
        files: &Files<'_>,
        record: &FileRecord,
        until: Instant,
    ) -> Result<Moved, FileError> {
        // Nobody gets it again and again. A new version is another file.
        if let Some(why) = lock(&self.connection.damaged).get(&record.file.id) {
            return Err(FileError::FileStore((*why).into()));
        }
        let got = self.download_file(files, record, until);
        let why = match &got {
            Err(FileError::Damaged(_)) => "it has a damaged file",
            // Each part was right, so this disk has lost something.
            Err(FileError::StartAgain) => "the download was damaged here",
            _ => return got,
        };
        lock(&self.connection.damaged).insert(record.file.id, why);
        Err(FileError::FileStore(why.into()))
    }

    fn download_file(
        &self,
        files: &Files<'_>,
        record: &FileRecord,
        until: Instant,
    ) -> Result<Moved, FileError> {
        let whole = whole(&self.config.state_file(), record.file.id);
        let part = whole.with_extension("part");
        fs::create_dir_all(whole.with_file_name(""))?;
        if !has_room(
            &part,
            record,
            &whole.with_file_name(""),
            self.config.min_free_bytes,
        )? {
            return Err(FileError::NoDisk);
        }
        if !files.download_until(record, &part, until)? {
            return Ok(Moved::InPart);
        }
        if hash_of(&part, self.cancel)? != record.content {
            fs::remove_file(part)?;
            return Err(FileError::StartAgain);
        }
        fs::rename(part, whole)?;
        Ok(Moved::Whole)
    }

    /// The parts of older versions go.
    pub(super) fn forget_parts(&self) -> Result<(), Cause> {
        let Ok(parts) = fs::read_dir(parts(&self.config.state_file())) else {
            return Ok(());
        };
        let known: HashSet<_> = self
            .state
            .known_files()?
            .iter()
            .map(FileId::to_text)
            .collect();
        for part in parts.flatten() {
            let path = part.path();
            let file = path.file_stem().and_then(|it| it.to_str());
            // A stop can leave a copy.
            if path.extension() == Some("copy".as_ref())
                || file.is_none_or(|it| !known.contains(it))
            {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }

    /// What a record names that has this file here.
    pub(super) fn body_here(
        &self,
        collection: &dyn RecordStore,
        of: (CollectionId, RecordId),
        here: &Here,
    ) -> Result<Result<Option<Body>, BoxError>, Cause> {
        Ok(match collection.moves_files() && here.file.is_some() {
            true => Ok(self.file_here(of)?.map(Body::File)),
            false => collection.read_body(&here.name),
        })
    }

    pub(super) fn file_here(
        &self,
        of: (CollectionId, RecordId),
    ) -> Result<Option<FileRecord>, Cause> {
        let entry = self.state.file_entry(of)?;
        Ok(entry.and_then(|it| open_file_record(&file_key(self.connection), &it)))
    }

    /// A new file with a content that the server has, such as after a move, is the same file. So
    /// it does not go up again. When the server has let go of it by now, it does.
    pub(super) fn name_again(&self, id: CollectionId, local: &mut Local) -> Result<(), Cause> {
        // The file that waits under this name needs another name first, and an upload goes on.
        let mut new = Vec::new();
        for (record, here) in local.iter_mut().filter(|it| it.1.is_new()) {
            let begun = self.file_here((id, *record))?;
            if !self.apart.contains(record) && begun.is_none_or(|it| it.content != here.hash) {
                new.push((*record, here));
            }
        }
        if new.is_empty() {
            return Ok(());
        }
        // Last those that a record names, because the server can have let go of the others.
        let (named, mut known) = (self.state.known_files()?, BTreeMap::new());
        for (record, (_, file)) in self.state.files_here(id)? {
            if let Some(file) = file {
                known.insert(
                    (named.contains(&file), record),
                    self.file_here((id, record))?,
                );
            }
        }
        // All are read before the first is noted, because two can have changed their names with
        // each other.
        let known: HashMap<_, _> = (known.into_values().flatten())
            .map(|file| (file.content, file))
            .collect();
        for (record, here) in new {
            if let Some(file) = known.get(&here.hash) {
                here.file = Some(file.file.id);
                self.note_file((id, record), file, true)?;
            }
        }
        Ok(())
    }

    /// Takes the bytes of a file from another one here with its content, such as after a move.
    /// Without them, they come from the server.
    pub(super) fn copy_here(&self, file: &FileRecord, local: &Local) {
        let whole = whole(&self.config.state_file(), file.file.id);
        // The parts that came from the server stay.
        let (copy, to) = (whole.with_extension("copy"), whole.with_file_name(""));
        let same = local.values().filter(|it| it.hash == file.content);
        for path in same.filter_map(|it| it.path.as_ref()) {
            let is_done = || {
                fs::create_dir_all(&to)?;
                if whole.exists() || !has_room(&copy, file, &to, self.config.min_free_bytes)? {
                    return Ok(true);
                }
                fs::copy(path, &copy)?;
                // Somebody can have written to it since the last look.
                let is_same = hash_of(&copy, self.cancel)? == file.content;
                if is_same {
                    fs::rename(&copy, &whole)?;
                    let _ = fs::remove_file(whole.with_extension("part"));
                }
                Ok::<_, FileError>(is_same)
            };
            let is_done = is_done().unwrap_or(false);
            let _ = fs::remove_file(&copy);
            if is_done {
                break;
            }
        }
    }

    /// `is_whole` says that the server has all of it.
    pub(super) fn note_file(
        &self,
        of: (CollectionId, RecordId),
        record: &FileRecord,
        is_whole: bool,
    ) -> Result<(), Cause> {
        let entry = seal_file_record(&file_key(self.connection), record).ok_or(Cause::BadAnswer)?;
        let mark = self.keys.content_mark(of.1, record.content);
        let file = is_whole.then_some(record.file.id);
        Ok((self.state).change(|change| change.note_file(of, mark, file, &entry))?)
    }
}
