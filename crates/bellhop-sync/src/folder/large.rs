//! The large files of a folder. The engine moves their bytes, and here is what happens at their
//! places. An old file leaves its place first, so nobody can write to it any more by its name.
//! Then Bellhop looks whether it is still the expected one, and the app gets it as a backup.

use bellhop_protocol::file::FileRecord;
use bellhop_protocol::ids::FileId;

use super::*;
use crate::engine::{has_room, whole};
use crate::files::transfer::{Error, hash_of};
use crate::store::NotHere;

/// Beside the place of a file, so that it is on the same drive.
const MOVING: &str = ".bellhop-moving";
const TAKEN: &str = "something else has its place";

impl<F: FolderStore> SyncedFolder<F> {
    /// Reads a new file, for the next look.
    pub(super) fn read_large(
        &self,
        name: &str,
        file: &Path,
        cancel: &CancelToken,
    ) -> Result<(), BoxError> {
        // From before the read, so that the next look finds an edit in between.
        let (folder, stamp) = (folder_of(file)?, stamp(file)?);
        let seen = large(file, folder, stamp, hash_of(file, cancel)?)?;
        self.set(name, &Known::Read(seen))
    }

    pub(super) fn known(&self, name: &str) -> Result<Option<Known>, BoxError> {
        let known = (self.db()?.query_row(ONE, [&*self.0.name, name], row)).optional()?;
        Ok(known.map(|(_, (_, known))| known))
    }

    pub(super) fn is_large(&self, name: &str) -> Result<bool, BoxError> {
        Ok(matches!(self.known(name)?, Some(Known::Read(seen)) if seen.large))
    }

    /// Puts a new file in the place of the expected one.
    pub(super) fn place(
        &self,
        name: &str,
        record: &FileRecord,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        if expected == Some(record.content) {
            return Ok(ApplyOutcome::Applied);
        }
        // Also for a file that is here. An app without large files refuses each one.
        let new_place = self.0.files.path_of(name)?;
        let place = match self.known(name)? {
            Some(Known::Read(seen)) if expected.is_some() => PathBuf::from(seen.file),
            _ => std::path::absolute(new_place)?,
        };
        if expected.is_none() && is_there(&place) {
            // Such as one with the same name in capitals.
            return Err(TAKEN.into());
        }
        let folder = place.parent().ok_or(AWAY)?;
        let part = whole(&self.0.state_file, record.file.id);
        let new = folder.join(MOVING).join(record.file.id.to_text());
        // After a stop it can be on its way.
        if !is_there(&part) && !is_there(&new) {
            // It can be on another drive than the download.
            let to = folder.ancestors().find(|it| it.exists()).ok_or(AWAY)?;
            let download = part.with_extension("part");
            return Err(
                match has_room(&download, record, to, self.0.min_free_bytes)? {
                    true => NotHere.into(),
                    false => Error::NoDisk.into(),
                },
            );
        }
        if expected.is_none() {
            fs::create_dir_all(folder)?;
        }
        if is_there(&part) {
            // First to the same drive, so that the place is empty only for a moment.
            make(&folder.join(MOVING))?;
            move_file(&part, &new)?;
        }
        let placed = self.place_from(name, &new, &place, record.content, expected);
        if matches!(placed, Ok(ApplyOutcome::Applied)) {
            let _ = fs::remove_file(part);
        } else if !is_there(&part) {
            // The next try needs no download.
            move_file(&new, &part)?;
        }
        // Also those that an older stop has left.
        for old in fs::read_dir(folder.join(MOVING))
            .into_iter()
            .flatten()
            .flatten()
        {
            let old = old.path();
            let file = old.file_stem().and_then(|it| it.to_str());
            if file.is_some_and(|it| FileId::from_text(it).is_some()) {
                let _ = fs::remove_file(old);
            }
        }
        let _ = fs::remove_dir(folder.join(MOVING));
        placed
    }

    fn place_from(
        &self,
        name: &str,
        new: &Path,
        place: &Path,
        content: ContentHash,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        // Also the note that became a large file.
        if let Some(expected) = expected
            && self.apply_delete(name, expected)? != ApplyOutcome::Applied
        {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        // From before, because it can go away with its folder.
        let folder = folder_of(place)?;
        place_new(new, place)?;
        // Its content is known already. Later looks read it, because somebody can write to it now.
        let seen = large(place, folder, String::new(), content)?;
        self.set(name, &Known::Read(seen))?;
        lock(&self.0.missing).remove(name);
        Ok(ApplyOutcome::Applied)
    }

    /// Returns whether it was the expected file, and is gone.
    pub(super) fn take_out(&self, name: &str, expected: ContentHash) -> Result<bool, BoxError> {
        let Some(Known::Read(seen)) = self.known(name)? else {
            return Ok(false);
        };
        let place = Path::new(&seen.file);
        if seen.hash != expected.0 || stamp(place).ok().as_ref() != Some(&seen.stamp) {
            return Ok(false);
        }
        if fs::symlink_metadata(place)?.is_symlink() {
            return Err("its file is a link".into());
        }
        let old = hidden(place, name)?;
        // From a stop before the state file was lost.
        if is_there(&old) {
            self.back_up_old(name, &seen, &old)?;
        }
        make(old.parent().ok_or(AWAY)?)?;
        // Before the move, so that a stop leaves a trace.
        self.set(name, &Known::Out(seen.clone()))?;
        let is_out = match fs::rename(place, &old) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
            Ok(()) => self.back_up_old(name, &seen, &old),
        };
        clean(&old);
        match is_out {
            Ok(true) => self.forget(name)?,
            Err(_) if !is_there(place) => {}
            // Also when the file has just gone with its folder. The next look finds it.
            _ => self.set(name, &Known::Read(seen))?,
        }
        is_out
    }

    /// The app gets the file that was taken out. Another one than the expected goes back, and so
    /// does each one without a backup. Returns whether nothing went back.
    fn back_up_old(&self, name: &str, seen: &Seen, old: &Path) -> Result<bool, BoxError> {
        let back_up = |hash| {
            self.0.files.back_up(&OldFile {
                name,
                path: old,
                hash,
                large: true,
            })?;
            // The app can have made a copy.
            match fs::remove_file(old) {
                Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
                _ => Ok(true),
            }
        };
        let hash = hash_of(old, &CancelToken::new());
        let kept = match &hash {
            Ok(hash) if hash.0 == seen.hash => back_up(*hash),
            _ => Ok(false),
        };
        if matches!(kept, Ok(true)) {
            return kept;
        }
        match place_new(old, Path::new(&seen.file)) {
            // Somebody has put another file there, so this one is only a backup.
            Err(error) if error.kind() == ErrorKind::AlreadyExists && kept.is_ok() => {
                back_up(hash?)
            }
            Err(error) => Err(kept.err().unwrap_or_else(|| error.into())),
            Ok(()) => kept,
        }
    }

    /// A stop came while this file was out of its place.
    pub(super) fn finish_out(&self, name: &str, seen: &Seen) -> Result<(), BoxError> {
        let place = Path::new(&seen.file);
        let old = hidden(place, name)?;
        if is_there(&old) {
            self.back_up_old(name, seen, &old)?;
            clean(&old);
        } else if !is_there(place) && folder_of(place).ok().as_ref() != Some(&seen.folder) {
            // The old one can have gone with it, and is there again when the folder is.
            return Err("its folder is not there".into());
        }
        Ok(self.forget(name)?)
    }

    fn set(&self, name: &str, known: &Known) -> Result<(), BoxError> {
        self.db()?
            .execute(SET, [&*self.0.name, name, &text(known)?])?;
        Ok(())
    }

    pub(super) fn forget(&self, name: &str) -> rusqlite::Result<()> {
        let forget = "DELETE FROM files WHERE collection = ?1 AND name = ?2";
        self.db()?.execute(forget, [&*self.0.name, name]).map(drop)
    }
}

/// Before the state file goes, each file that a stop has left out of its place goes back.
pub(crate) fn put_back_all(state_file: &Path) {
    let all = || {
        let db = State::there(state_file)?;
        let mut all = db.prepare("SELECT name, known FROM files")?;
        let all = all.query_map([], |row| {
            Ok((row.get(0)?, json(row.get_ref(1)?.as_str()?)?))
        })?;
        all.collect::<rusqlite::Result<Vec<(String, Known)>>>()
    };
    for (name, known) in all().unwrap_or_default() {
        if let Known::Out(seen) = known
            && let Ok(old) = hidden(Path::new(&seen.file), &name)
        {
            let _ = place_new(&old, Path::new(&seen.file));
            clean(&old);
        }
    }
}

fn large(file: &Path, folder: String, stamp: String, hash: ContentHash) -> Result<Seen, BoxError> {
    let file = file.to_str().ok_or("its path is not Unicode")?.to_owned();
    Ok(Seen {
        file,
        folder,
        stamp,
        hash: hash.0,
        large: true,
    })
}

/// Whether a path is one of Bellhop's own.
pub(super) fn is_moving(path: &Path) -> bool {
    path.components().any(|it| it.as_os_str() == MOVING)
}

fn is_there(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Where the old file of a record is until the app has it. It keeps its name, for the backup.
fn hidden(place: &Path, name: &str) -> Result<PathBuf, BoxError> {
    let (folder, file) = (place.parent().ok_or(AWAY)?, place.file_name().ok_or(AWAY)?);
    let hash = ContentHash::of(name.as_bytes()).0;
    let number = u64::from_be_bytes(hash[..8].try_into()?);
    Ok(folder
        .join(MOVING)
        .join(format!("{number:016x}"))
        .join(file))
}

/// Not the folder of the file itself. One that has just gone does not come back empty.
fn make(moving: &Path) -> io::Result<()> {
    let above = moving.parent().filter(|it| is_moving(it));
    for folder in above.into_iter().chain([moving]) {
        match fs::create_dir(folder) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// Only empty folders go.
fn clean(old: &Path) {
    for folder in old.ancestors().skip(1).take(2) {
        let _ = fs::remove_dir(folder);
    }
}

/// Takes the place first, and fails when another file has it.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let (mut old, mut new) = (fs::File::open(from)?, fs::File::create_new(to)?);
    let copied = io::copy(&mut old, &mut new).and_then(|_| new.sync_all());
    // Half a file helps nobody.
    fs::remove_file(if copied.is_ok() { from } else { to })?;
    copied
}

/// Moves a file, and never over another one.
fn place_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        fs::symlink_metadata(from)?;
        match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from) {
            // Some drives cannot do that, such as an exFAT stick.
            Err(error) if is_unsupported(&error) => copy_new(from, to),
            placed => placed,
        }
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
    {
        fs::hard_link(from, to)?;
        fs::remove_file(from)
    }
}

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn is_unsupported(error: &io::Error) -> bool {
    use rustix::io::Errno;
    let all = [Errno::INVAL, Errno::NOTSUP, Errno::NOSYS];
    all.iter()
        .any(|it| error.raw_os_error() == Some(it.raw_os_error()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_goes_over_no_file() {
        let home = tempfile::tempdir().unwrap();
        let (from, to) = (home.path().join("new"), home.path().join("p.jpg"));
        fs::write(&from, "moon").unwrap();
        fs::write(&to, "sun").unwrap();
        let error = copy_new(&from, &to).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"sun");
        fs::remove_file(&to).unwrap();
        copy_new(&from, &to).unwrap();
        assert_eq!(
            (fs::read(&to).unwrap(), from.exists()),
            (b"moon".to_vec(), false)
        );
    }
}
