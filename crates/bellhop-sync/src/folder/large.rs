//! The large files of a folder. The engine moves their bytes, and here is what happens at their
//! places. An old file leaves its place first, so nobody can write to it any more by its name.
//! Then Bellhop looks whether it is still the expected one, and the app gets it as a backup.

use bellhop_protocol::file::FileRecord;
use bellhop_protocol::ids::FileId;

use super::left::END;
use super::*;
use crate::engine::{has_room, whole};
use crate::files::transfer::{Error, hash_of};
use crate::status::TAKEN;
use crate::store::NotHere;

/// Beside the place of a file, so that it is on the same drive.
const MOVING: &str = ".bellhop-moving";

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
        let left = self.left_at(name)?;
        let expected = self.if_here(name, expected)?;
        if expected == Some(record.content) {
            return Ok(ApplyOutcome::Applied);
        }
        // Also for a file that is here. An app without large files refuses each one.
        let new_place = self.0.files.path_of(name)?;
        let place = match self.known(name)? {
            Some(Known::Read(seen)) if expected.is_some() => PathBuf::from(seen.file),
            _ => std::path::absolute(new_place)?,
        };
        let folder = place.parent().ok_or(AWAY)?;
        let part = whole(&self.0.state_file, record.file.id);
        let new = folder.join(MOVING).join(record.file.id.to_text());
        // After a stop it can be on its way.
        let is_whole = is_there(&part)? || is_there(&new)?;
        if expected.is_none() && !self.comes(name, record, left.as_ref(), is_whole)? {
            return Ok(ApplyOutcome::Applied);
        }
        if expected.is_none() && is_there(&place)? {
            // Such as one with the same name in capitals.
            return Err(TAKEN.into());
        }
        if !is_whole {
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
        if is_there(&part)? {
            // First to the same drive, so that the place is empty only for a moment.
            make(&folder.join(MOVING))?;
            move_file(&part, &new)?;
        }
        let placed = self.place_from(name, &new, &place, record, expected, left.as_ref());
        if matches!(placed, Ok(ApplyOutcome::Applied)) {
            let _ = fs::remove_file(part);
        } else if !is_there(&part)? {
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
        record: &FileRecord,
        expected: Option<ContentHash>,
        left: Option<&WaitingFile>,
    ) -> Result<ApplyOutcome, BoxError> {
        // Also the note that became a large file.
        if let Some(expected) = expected
            && self.apply_delete(name, expected)? != ApplyOutcome::Applied
        {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        // Until the file is at its place, nobody else can write. So a deletion of the file that
        // waits comes before this and counts, or it finds nothing that waits.
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if self.left_at(name)?.map(|it| it.file) != left.map(|it| it.file) {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        // From before, because it can go away with its folder.
        let folder = folder_of(place)?;
        place_new(new, place)?;
        // Its content is known already. Later looks read it, because somebody can write to it now.
        let seen = large(place, folder, String::new(), record.content)?;
        let read = text(&Known::Read(seen))?;
        tx.execute(SET, [&*self.0.name, name, &read])?;
        tx.execute(END, [&*self.0.name, name])?;
        tx.commit()?;
        lock(&self.0.missing).remove(name);
        Ok(ApplyOutcome::Applied)
    }

    /// Returns whether it was the expected file, and is gone. With a mark it stays on
    /// the server. So it goes without a backup, and not when it is in use or has just changed.
    pub(super) fn take_out(
        &self,
        name: &str,
        expected: ContentHash,
        mark: Option<&WaitingFile>,
    ) -> Result<bool, BoxError> {
        let Some(Known::Read(seen)) = self.known(name)? else {
            return Ok(false);
        };
        let place = Path::new(&seen.file);
        if seen.hash != expected.0 || stamp(place).ok().as_ref() != Some(&seen.stamp) {
            return Ok(false);
        }
        if mark.is_some() {
            // The app can have another folder now.
            let is_it = |it: FoundFile| {
                let path = std::path::absolute(it.path);
                (it.name == name).then(|| it.problem.is_none() && path.is_ok_and(|it| it == place))
            };
            let its = self.0.files.scan()?.into_iter().filter_map(is_it);
            if seen.changed_just_now() || its.collect::<Vec<_>>() != [true] {
                return Ok(false);
            }
        }
        if fs::symlink_metadata(place)?.is_symlink() {
            return Err("its file is a link".into());
        }
        let old = hidden(place, name)?;
        // From a stop before the state file was lost.
        if is_there(&old)? {
            self.let_go(name, &seen, &old, false)?;
        }
        make(old.parent().ok_or(AWAY)?)?;
        // Before the move, so that a stop leaves a trace.
        self.set(name, &Known::Out(seen.clone()))?;
        if let Some(mark) = mark {
            self.leave(mark)?;
        }
        let is_out = match fs::rename(place, &old) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) if mark.is_some() && is_in_use(&error) => Ok(false),
            Err(error) => Err(error.into()),
            Ok(()) => self.let_go(name, &seen, &old, mark.is_some()),
        };
        clean(&old);
        match is_out {
            Ok(true) => self.forget(name)?,
            Err(_) if !matches!(is_there(place), Ok(true)) => {}
            // Also when the file has just gone with its folder. The next look finds it.
            _ => {
                self.set(name, &Known::Read(seen))?;
                if mark.is_some() {
                    self.end(name)?;
                }
            }
        }
        is_out
    }

    /// The app gets the file that was taken out, or it is on the server. Another one than the
    /// expected goes back, and so does each one without a backup. Returns whether nothing went
    /// back.
    fn let_go(
        &self,
        name: &str,
        seen: &Seen,
        old: &Path,
        is_on_server: bool,
    ) -> Result<bool, BoxError> {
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
            Ok(hash) if hash.0 == seen.hash && !is_on_server => back_up(*hash),
            Ok(hash) if hash.0 == seen.hash => match fs::remove_file(old) {
                Err(error) if is_in_use(&error) => Ok(false),
                gone => gone.map(|()| true).map_err(BoxError::from),
            },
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
        if is_there(&old)? {
            self.let_go(name, seen, &old, false)?;
            clean(&old);
        } else if !is_there(place)? && folder_of(place).ok().as_ref() != Some(&seen.folder) {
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

    pub(super) fn forget(&self, name: &str) -> Result<(), StateError> {
        let forget = "DELETE FROM files WHERE collection = ?1 AND name = ?2";
        self.db()?.execute(forget, [&*self.0.name, name])?;
        Ok(())
    }
}

/// Before the state file goes, each file that a stop has left out of its place goes back. An
/// update of the app can come in between, so this also reads a state file of another version.
pub(crate) fn put_back_all(state_file: &Path) {
    let all = || {
        let db = State::of_any_version(state_file)?;
        let mut all = db.prepare("SELECT name, known FROM files")?;
        let all = all.query_map([], |row| {
            Ok((row.get(0)?, json(row.get_ref(1)?.as_str()?)?))
        })?;
        Ok::<_, StateError>(all.flatten().collect::<Vec<(String, Known)>>())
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

/// An error of the disk does not say that nothing is there, and a move could go over a file.
fn is_there(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        found => found.map(|_| true),
    }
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

/// Windows moves and deletes no file that a program has open.
fn is_in_use(error: &io::Error) -> bool {
    error.kind() == ErrorKind::ResourceBusy || (cfg!(windows) && error.raw_os_error() == Some(32))
}

/// Only empty folders go.
fn clean(old: &Path) {
    for folder in old.ancestors().skip(1).take(2) {
        let _ = fs::remove_dir(folder);
    }
}

/// Moves a file, and never over another one.
fn place_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        fs::symlink_metadata(from)?;
        let rename_new = || {
            #[cfg(feature = "testing")]
            fs::exclusive()?;
            Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
        };
        match rename_new() {
            // Some drives cannot do that, such as an exFAT stick. A copy into a new file would
            // leave its place open for longer.
            Err(error) if is_unsupported(&error) => match is_there(to)? {
                true => Err(ErrorKind::AlreadyExists.into()),
                false => fs::rename(from, to),
            },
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
