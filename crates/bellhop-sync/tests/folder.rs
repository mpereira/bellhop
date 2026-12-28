//! Records that are files on the disk, with the files of the folder example.

mod common;
#[path = "../examples/folder.rs"]
#[allow(dead_code)]
mod example;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bellhop_sync::{
    Applied, CancelToken, Collection, CollectionError, Conflict, Content, ContentHash, Direction,
    Error, Folder, FolderCollection, Found, Merge, RecordState, Remote, SyncReport,
};
use common::{Device, Fault, Hook, Report, Rng, World};
use example::Texts;

const FILES: &str = "files";
const NEVER: Duration = Duration::from_hours(1);

/// The example's folder, where a test can step in.
struct Disk {
    texts: Texts,
    reads: AtomicUsize,
    /// How many more scans work.
    scans: AtomicUsize,
    /// What happens after the next one.
    after_scan: Mutex<Option<Hook>>,
    after_read: Mutex<Option<Hook>>,
    before_apply: Mutex<Option<Hook>>,
    after_apply: Mutex<Option<Hook>>,
    known: Mutex<Known>,
    /// Those that counted as deleted or got a version, and were only away.
    wrong: Mutex<Vec<String>>,
    /// The scan has this file with this problem, or does not name it.
    odd: Mutex<Option<(String, Option<String>)>>,
}

/// The files that Bellhop knows, and none of them may count as deleted.
type Known = BTreeMap<String, Since>;

#[derive(Clone, Copy, PartialEq)]
enum Since {
    /// Nothing may take its place while it is away.
    Read,
    /// The same, for as long as a file can be away. Nobody knows in which folder it has to be.
    Noted,
    /// It was not there in all that time, so it is written again.
    LongAgo,
}

fn note(known: &mut Known, name: &str) {
    let since = known.entry(name.into()).or_insert(Since::Noted);
    if *since == Since::LongAgo {
        *since = Since::Noted;
    }
}

fn time_passes(known: &mut Known) {
    let noted = known.values_mut().filter(|it| **it == Since::Noted);
    noted.for_each(|it| *it = Since::LongAgo);
}

struct Files(Arc<Disk>);

impl Folder for Files {
    fn scan(&self) -> Result<Vec<Found>, CollectionError> {
        if self.0.scans.fetch_sub(1, Ordering::Relaxed) == 0 {
            return Err("no".into());
        }
        let mut found = self.0.texts.scan()?;
        if let Some((name, problem)) = &*self.0.odd.lock().unwrap() {
            found.retain(|it| it.name != *name || problem.is_some());
            for it in found.iter_mut().filter(|it| it.name == *name) {
                it.problem.clone_from(problem);
            }
        }
        for it in &found {
            note(&mut self.0.known.lock().unwrap(), &it.name);
        }
        let happens = self.0.after_scan.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        Ok(found)
    }

    fn read(&self, name: &str) -> Result<Option<Content>, CollectionError> {
        let content = self.0.texts.read(name);
        // Nobody knows the place of a file that the scan leaves out.
        let is_found = !matches!(&*self.0.odd.lock().unwrap(), Some((it, None)) if it == name);
        if is_found && matches!(content, Ok(Some(_))) {
            self.0
                .known
                .lock()
                .unwrap()
                .insert(name.into(), Since::Read);
        }
        self.0.reads.fetch_add(1, Ordering::Relaxed);
        let happens = self.0.after_read.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        content
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        let happens = self.0.before_apply.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        let applied = self.0.texts.apply(name, content, expected)?;
        if applied == Applied::Applied {
            let mut known = self.0.known.lock().unwrap();
            match content {
                Some(_) => note(&mut known, name),
                None => drop(known.remove(name)),
            }
        }
        let happens = self.0.after_apply.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        Ok(applied)
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Result<Merge, CollectionError> {
        self.0.texts.merge(name, base, local, remote)
    }
}

/// Bellhop gets this in place of the folder, and each look is checked.
struct Watched<'a>(&'a Side);

impl Collection for Watched<'_> {
    fn name(&self) -> &str {
        self.0.files.name()
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, CollectionError> {
        let list = self.0.files.list()?;
        let known = self.0.disk.known.lock().unwrap();
        let is_wrong =
            |(name, state): &&_| *state == RecordState::Deleted && known.contains_key(name);
        let wrong = list
            .iter()
            .filter(is_wrong)
            .map(|it: &(String, _)| it.0.clone());
        self.0.disk.wrong.lock().unwrap().extend(wrong);
        Ok(list)
    }

    fn read(&self, name: &str) -> Result<Option<Content>, CollectionError> {
        self.0.files.read(name)
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        let known = self.0.disk.known.lock().unwrap().get(name).copied();
        let is_away = !self.0.at(name).exists() && known.is_some_and(|it| it != Since::LongAgo);
        let applied = self.0.files.apply(name, content, expected)?;
        if is_away && content.is_some() && applied == Applied::Applied {
            self.0.disk.wrong.lock().unwrap().push(name.into());
        }
        Ok(applied)
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Result<Merge, CollectionError> {
        self.0.files.merge(name, base, local, remote)
    }
}

struct Side {
    device: Device,
    home: tempfile::TempDir,
    disk: Arc<Disk>,
    missing_time: Duration,
    files: Arc<FolderCollection<Files>>,
}

fn side(world: &World, name: &str, missing_time: Duration) -> Side {
    let device = world.device(name);
    let home = tempfile::tempdir().unwrap();
    fs::create_dir(home.path().join(".bellhop")).unwrap();
    let disk = Arc::new(Disk {
        texts: Texts(home.path().into()),
        reads: AtomicUsize::default(),
        scans: usize::MAX.into(),
        after_scan: Mutex::default(),
        after_read: Mutex::default(),
        before_apply: Mutex::default(),
        after_apply: Mutex::default(),
        known: Mutex::default(),
        wrong: Mutex::default(),
        odd: Mutex::default(),
    });
    let files = (device.bellhop).folder(FILES, missing_time, Files(disk.clone()));
    let files = Arc::new(files.unwrap());
    Side {
        device,
        home,
        disk,
        missing_time,
        files,
    }
}

impl Side {
    fn try_sync(&self, cancel: &CancelToken) -> Result<SyncReport, Error> {
        self.device.account().sync(&[&Watched(self)], cancel)
    }

    fn sync(&self) -> Report {
        Report(self.try_sync(&CancelToken::default()).unwrap())
    }

    /// The app is stopped by force, right after it wrote a file or deleted one.
    fn dies_during_a_sync(&mut self) {
        let dies: Hook = Box::new(|| std::panic::resume_unwind(Box::new("stopped")));
        *self.disk.after_apply.lock().unwrap() = Some(dies);
        let sync = std::panic::AssertUnwindSafe(|| self.try_sync(&CancelToken::default()));
        let _ = std::panic::catch_unwind(sync);
        *self.disk.after_apply.lock().unwrap() = None;
        self.restart();
    }

    /// The app starts again, and nobody remembers since when a file is missing.
    fn restart(&mut self) {
        // The old one has the name until it is dropped.
        for name in ["none", FILES] {
            let disk = Files(self.disk.clone());
            let files = (self.device.bellhop).folder(name, self.missing_time, disk);
            self.files = Arc::new(files.unwrap());
        }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn put(&self, name: &str, text: &str) {
        let file = self.at(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_file(self.at(name)).unwrap();
    }

    fn get(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.at(name)).ok()
    }

    /// The file goes back to its place. An editor that saves does not look what is there now.
    /// When no look has seen the file, a version from another device can be there, and only a
    /// careful editor keeps it.
    fn comes_back(&self, name: &str, away: &Path, is_known: bool) {
        let to = self.at(name);
        if is_known {
            fs::rename(away, to).unwrap();
        } else {
            let texts = [self.get(name), fs::read_to_string(away).ok()];
            self.put(name, &texts.map(Option::unwrap_or_default).join(" "));
            fs::remove_file(away).unwrap();
        }
    }

    fn state(&self, name: &str) -> Option<RecordState> {
        let mut all = self.files.list().unwrap().into_iter();
        all.find(|it| it.0 == name).map(|it| it.1)
    }

    fn all(&self) -> Vec<(String, String)> {
        let found = self.disk.texts.scan().unwrap().into_iter();
        let mut all: Vec<_> = found
            .map(|it| (it.name.clone(), self.get(&it.name).unwrap()))
            .collect();
        all.sort();
        all
    }
}

fn there(text: &str) -> RecordState {
    RecordState::There(ContentHash::of(text.as_bytes()))
}

/// Two devices that have the file "n.md" with the text "milk", and one in a folder.
fn two(world: &World, missing_time: Duration) -> [Side; 2] {
    let sides = ["a", "b"].map(|name| side(world, name, missing_time));
    sides[0].put("n.md", "milk");
    sides[0].put("sub/m.md", "bread");
    for side in &sides {
        side.sync();
        side.sync();
        assert_eq!(side.get("n.md").unwrap(), "milk");
    }
    sides
}

#[test]
fn a_deletion_counts_after_its_time_or_when_the_app_says_it() {
    let world = World::new();
    let [a, mut b] = two(&world, NEVER);
    b.missing_time = Duration::ZERO;
    b.restart();
    a.remove("n.md");
    a.sync();
    b.sync();
    assert!(b.get("n.md").is_some());
    a.files.deleted("n.md").unwrap();
    a.sync();
    b.sync();
    assert_eq!(b.get("n.md"), None);
    b.remove("sub/m.md");
    b.sync();
    a.sync();
    assert_eq!(a.get("sub/m.md"), None);
    // Without an account there is nobody to tell.
    let stranger = world.stranger("c", FILES, Direction::Both);
    let files = Files(a.disk.clone());
    let files = stranger.bellhop.folder(FILES, NEVER, files).unwrap();
    files.deleted("n.md").unwrap();
    assert!(!stranger.bellhop.is_on());
}

/// An editor moves the old file away, and then puts the new one there. A version from another
/// device that came in between must not go under with that.
#[test]
fn a_file_that_is_missing_for_a_moment_is_not_deleted() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.put("n.md", "milk, eggs");
    a.sync();
    b.remove("n.md");
    let report = b.sync();
    let why = "its file is not there now";
    assert_eq!(report.failed, [("n.md".into(), why.into())]);
    assert_eq!(b.get("n.md"), None);
    b.put("n.md", "milk, bread");
    for side in [&b, &a, &b] {
        side.sync();
    }
    let texts: BTreeSet<_> = a.all().into_iter().map(|it| it.1).collect();
    let texts: Vec<_> = texts.iter().map(String::as_str).collect();
    assert_eq!(texts, ["bread", "milk, bread", "milk, eggs"]);
    assert_eq!(b.all(), a.all());
}

#[test]
fn a_folder_that_is_gone_deletes_nothing() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    let away = a.home.path().with_extension("away");
    fs::rename(a.home.path(), &away).unwrap();
    let error = a.try_sync(&CancelToken::default()).unwrap_err();
    assert!(matches!(error, Error::Collection(_)), "{error}");
    // Something else is there now.
    fs::create_dir(a.home.path()).unwrap();
    a.try_sync(&CancelToken::default()).unwrap_err();
    fs::remove_dir(a.home.path()).unwrap();
    fs::rename(&away, a.home.path()).unwrap();
    a.sync();
    b.sync();
    assert_eq!(b.all().len(), 2);
}

#[test]
fn a_subfolder_that_is_gone_waits() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    for _ in 0..2 {
        let why = "its folder is not there";
        assert_eq!(a.sync().failed, [("sub/m.md".into(), why.into())]);
    }
    b.sync();
    assert_eq!(b.get("sub/m.md").unwrap(), "bread");
    // It is there again, without its file.
    fs::rename(a.at(".away"), a.at("sub")).unwrap();
    a.remove("sub/m.md");
    a.sync();
    b.sync();
    assert_eq!(b.get("sub/m.md"), None);
}

/// Another folder has its place: from a sync that brings a file for it, or one behind a link.
#[test]
fn a_new_folder_in_the_place_of_the_old_one_deletes_nothing() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    let waits = [("sub/m.md".into(), "its folder is not there".into())];
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    b.put("sub/o.md", "eggs");
    b.sync();
    assert_eq!(a.sync().failed, waits);
    assert_eq!(a.get("sub/o.md").unwrap(), "eggs");
    assert_eq!(a.sync().failed, waits);
    #[cfg(unix)]
    {
        fs::remove_dir_all(a.at("sub")).unwrap();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), a.at("sub")).unwrap();
        assert_eq!(a.sync().failed.len(), 2);
    }
    b.sync();
    assert_eq!(b.all().len(), 3);
    // The user says that they are gone.
    a.files.deleted("sub/m.md").unwrap();
    a.sync();
    b.sync();
    assert_eq!(b.get("sub/m.md"), None);
}

/// The server has lost the record. What the last sync had goes back, and never the file that
/// nobody can read now. An edit of it goes out once somebody can.
#[test]
fn a_record_that_waits_survives_a_restore() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    let copy = world.server.backup();
    a.put("new.md", "eggs");
    a.sync();
    b.sync();
    world.server.restore(copy);
    *a.disk.odd.lock().unwrap() = Some(("new.md".into(), Some("no".into())));
    a.put("new.md", "beer");
    a.sync();
    let c = side(&world, "c", Duration::ZERO);
    c.sync();
    assert_eq!(c.get("new.md").unwrap(), "eggs");
    *a.disk.odd.lock().unwrap() = None;
    for side in [&a, &b, &c] {
        side.sync();
        assert_eq!(side.get("new.md").unwrap(), "beer");
        assert_eq!(side.all().len(), 3);
    }
}

/// No edit of it goes out, nobody replaces or deletes it, and the others go on.
#[test]
fn a_file_that_is_there_and_no_record_waits() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    b.put("n.md", "milk, eggs");
    b.sync();
    for (problem, why) in [
        (Some("two files have this id"), "two files have this id"),
        (None, "its file is there, and is no record now"),
    ] {
        *a.disk.odd.lock().unwrap() = Some(("n.md".into(), problem.map(str::to_owned)));
        a.put("o.md", why);
        let report = a.sync();
        assert_eq!(report.failed, [("n.md".into(), why.into())]);
        assert_eq!(report.uploaded, 1);
        assert_eq!(a.get("n.md").unwrap(), "milk");
    }
    *a.disk.odd.lock().unwrap() = None;
    // One that nobody can read.
    fs::write(a.at("n.md"), "milk").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let allow = |mode| fs::set_permissions(a.at("n.md"), fs::Permissions::from_mode(mode));
        allow(0).unwrap();
        // Root can read it all the same.
        if a.get("n.md").is_none() {
            assert_eq!(a.sync().failed.len(), 1);
        }
        allow(0o600).unwrap();
    }
    a.sync();
    b.sync();
    assert_eq!(a.get("n.md").unwrap(), "milk, eggs");
    assert_eq!(b.all(), a.all());
}

/// The table goes with the account. Else a file that was deleted while sync was off would be
/// deleted on all devices.
#[test]
fn another_account_or_a_lost_state_file_deletes_nothing() {
    for leaves in [true, false] {
        let world = World::new();
        let [a, mut b] = two(&world, Duration::ZERO);
        if leaves {
            b.device.leave();
            b.remove("n.md");
            b.device.join(&world.owner).unwrap();
        } else {
            b.remove("n.md");
            b.device.lose_state();
        }
        b.restart();
        for side in [&b, &a, &b] {
            side.sync();
        }
        assert_eq!(a.get("n.md").unwrap(), "milk");
        assert_eq!(b.all(), a.all());
    }
}

/// The app stops right after the write, and then loses the file.
#[test]
fn a_write_ends_an_old_deletion() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    a.remove("n.md");
    a.files.deleted("n.md").unwrap();
    assert_eq!(a.state("n.md"), Some(RecordState::Deleted));
    let bread = b"bread".to_vec();
    a.files.apply("n.md", Some(&bread), None).unwrap();
    a.remove("n.md");
    assert!(matches!(a.state("n.md"), Some(RecordState::Blocked(_))));
}

/// Else a record whose folder went with it would wait for ever.
#[test]
fn a_deletion_from_another_device_leaves_no_row() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    let old = ContentHash::of(b"bread");
    let applied = a.files.apply("sub/m.md", None, Some(old)).unwrap();
    assert_eq!(applied, Applied::Applied);
    fs::remove_dir(a.at("sub")).unwrap();
    assert_eq!(a.state("sub/m.md"), None);
}

/// The look has read the file, and writes that down after the deletion.
#[test]
fn a_deletion_during_a_look_stays() {
    let world = World::new();
    // The row is from a look before, from an older deletion, or there is none.
    for before in ["there", "deleted", "none"] {
        let a = side(&world, before, NEVER);
        if before != "none" {
            a.put("sub/m.md", "milk");
            a.sync();
        }
        if before == "deleted" {
            a.remove("sub/m.md");
            a.files.deleted("sub/m.md").unwrap();
        }
        a.put("sub/m.md", "bread");
        let (home, files) = (a.home.path().to_owned(), a.files.clone());
        *a.disk.after_read.lock().unwrap() = Some(Box::new(move || {
            fs::remove_dir_all(home.join("sub")).unwrap();
            files.deleted("sub/m.md").unwrap();
        }));
        assert_eq!(a.state("sub/m.md"), Some(there("bread")), "{before}");
        assert_eq!(a.state("sub/m.md"), Some(RecordState::Deleted), "{before}");
    }
}

#[test]
fn an_edit_during_a_look_is_found_later() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.put("n.md", "eggs");
    let file = a.at("n.md");
    let edit = move || fs::write(file, "beer").unwrap();
    *a.disk.after_read.lock().unwrap() = Some(Box::new(edit));
    assert_eq!(a.state("n.md"), Some(there("eggs")));
    assert_eq!(a.state("n.md"), Some(there("beer")));
    a.sync();
    b.sync();
    assert_eq!(b.get("n.md").unwrap(), "beer");
}

/// Two edits can have the same time.
#[test]
fn only_a_file_that_changed_just_now_is_read_again() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    let reads = || {
        a.disk.reads.store(0, Ordering::Relaxed);
        a.files.list().unwrap();
        a.disk.reads.load(Ordering::Relaxed)
    };
    a.put("n.md", "eggs");
    assert!(reads() > 0);
    assert!(reads() > 0);
    std::thread::sleep(Duration::from_millis(2100));
    assert_eq!(reads(), 2);
    assert_eq!(reads(), 0);
    // Another program can set the time of a file, and keep its size.
    let old = fs::metadata(a.at("n.md")).unwrap().modified().unwrap();
    let file = fs::File::options().write(true).open(a.at("n.md")).unwrap();
    std::io::Write::write_all(&mut &file, b"beer").unwrap();
    file.set_modified(old).unwrap();
    #[cfg(unix)]
    assert_eq!(a.state("n.md"), Some(there("beer")));
}

/// Its name came from another device, and leads to another file here.
#[test]
fn a_name_stays_in_the_folder() {
    let world = World::new();
    let sender = world.device_with("sender", FILES, Direction::Both, 1000);
    let a = side(&world, "a", Duration::ZERO);
    let outside = tempfile::tempdir().unwrap();
    let mut names = vec!["../out.md", "/etc/x", ".bellhop/x", "ok.md"];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.path(), a.at("sub")).unwrap();
        names.push("sub/in.md");
    }
    for name in &names {
        sender.notes.put(name, "x");
    }
    sender.sync();
    for _ in 0..2 {
        assert_eq!(a.sync().failed.len(), names.len() - 1);
    }
    assert_eq!(a.all(), [("ok.md".into(), "x".into())]);
    let nothing = |folder: &Path| fs::read_dir(folder).unwrap().count() == 0;
    assert!(nothing(outside.path()) && nothing(&a.at(".bellhop")));
    sender.sync();
    assert_eq!(sender.notes.all().len(), names.len());
}

/// Such as on a Mac, where "Read.me" and "read.me" are one file.
#[test]
fn two_names_for_one_file_are_not_mixed() {
    let world = World::new();
    let sender = world.device_with("sender", FILES, Direction::Both, 1000);
    let a = side(&world, "a", Duration::ZERO);
    a.put("Read.me", "upper");
    let is_one = a.at("read.me").exists();
    a.sync();
    sender.sync();
    sender.notes.put("read.me", "lower");
    sender.sync();
    for _ in 0..2 {
        assert_eq!(a.sync().failed.len(), usize::from(is_one));
    }
    assert_eq!(a.get("Read.me").unwrap(), "upper");
    sender.sync();
    assert_eq!(sender.notes.get("Read.me").unwrap(), "upper");
    assert_eq!(sender.notes.get("read.me").unwrap(), "lower");
    if is_one {
        // The user gives the file the other name.
        let b = side(&world, "b", Duration::ZERO);
        b.put("Plan.md", "text");
        b.sync();
        fs::rename(b.at("Plan.md"), b.at("plan.md")).unwrap();
        b.sync();
        sender.sync();
        assert_eq!(sender.notes.get("plan.md").unwrap(), "text");
        assert_eq!(sender.notes.get("Plan.md"), None);
    }
}

/// A photo between the notes, or a note that grew. The others go on, nobody deletes it, and
/// the report names it at each sync.
#[test]
fn a_file_that_is_too_large_stops_nothing() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    let large = "x".repeat(2 << 20);
    for name in ["photo.md", "n.md"] {
        a.put(name, &large);
    }
    a.put("sub/m.md", "eggs");
    for _ in 0..2 {
        let mut left_out = a.sync().0.no_room;
        left_out.sort();
        assert_eq!(left_out, ["n.md", "photo.md"]);
        b.sync();
        assert_eq!(b.get("sub/m.md").unwrap(), "eggs");
        assert_eq!(b.get("n.md").unwrap(), "milk");
        assert_eq!(b.get("photo.md"), None);
        assert!(a.get("n.md") == Some(large.clone()) && a.get("photo.md").is_some());
    }
    a.put("photo.md", "small");
    assert_eq!(a.sync().no_room, ["n.md"]);
    b.sync();
    assert_eq!(b.get("photo.md").unwrap(), "small");
}

/// It was deleted, and is there again with a problem. When it goes away for a moment after
/// that, nobody has deleted it, and an edit of another device waits for it.
#[test]
fn a_file_that_nobody_can_read_ends_an_old_deletion() {
    let world = World::new();
    let [mut a, b] = two(&world, NEVER);
    let waits = |a: &Side| matches!(a.state("n.md"), Some(RecordState::Blocked(_)));
    a.remove("n.md");
    a.files.deleted("n.md").unwrap();
    a.put("n.md", "bread");
    *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some("no".into())));
    assert!(waits(&a));
    fs::rename(a.at("n.md"), a.at(".away")).unwrap();
    assert!(waits(&a));
    b.put("n.md", "beer");
    b.sync();
    a.sync();
    assert_eq!(a.get("n.md"), None);
    fs::rename(a.at(".away"), a.at("n.md")).unwrap();
    *a.disk.odd.lock().unwrap() = None;
    for side in [&a, &b, &a] {
        side.sync();
    }
    for side in [&a, &b] {
        let all = side.all();
        let has = |text| all.iter().any(|it| it.1 == text);
        assert!(has("bread") && has("beer"), "{all:?}");
    }
    // It waits like any other file, and not for ever.
    a.remove("n.md");
    a.files.deleted("n.md").unwrap();
    a.put("n.md", "bread");
    *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some("no".into())));
    assert!(waits(&a));
    a.remove("n.md");
    a.missing_time = Duration::ZERO;
    a.restart();
    assert_eq!(a.state("n.md"), Some(RecordState::Deleted));
}

/// An editor puts a new version there at the moment of the look.
#[test]
fn a_file_that_goes_during_a_look_ends_an_old_deletion() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.remove("n.md");
    a.files.deleted("n.md").unwrap();
    a.put("n.md", "bread");
    let file = a.at("n.md");
    let goes = move || fs::remove_file(file).unwrap();
    *a.disk.after_scan.lock().unwrap() = Some(Box::new(goes));
    a.sync();
    a.sync();
    b.sync();
    assert_eq!(b.get("n.md").unwrap(), "milk");
}

/// Two devices make a file with one name. One of them goes away for a moment before anybody
/// has read it, and the other one must not take its place.
#[test]
fn a_new_file_that_goes_during_a_look_waits() {
    for has_problem in [false, true] {
        let world = World::new();
        let [mut a, b] = two(&world, NEVER);
        b.put("new.md", "beer");
        b.sync();
        a.put("new.md", "bread");
        let (from, to) = (a.at("new.md"), a.at(".away"));
        if has_problem {
            *a.disk.odd.lock().unwrap() = Some(("new.md".into(), Some("no".into())));
            a.state("new.md").unwrap();
            *a.disk.odd.lock().unwrap() = None;
            fs::rename(&from, &to).unwrap();
        } else {
            let (from, to) = (from.clone(), to.clone());
            let goes = move || fs::rename(from, to).unwrap();
            *a.disk.after_scan.lock().unwrap() = Some(Box::new(goes));
        }
        for _ in 0..2 {
            a.sync();
            assert_eq!(a.get("new.md"), None);
        }
        fs::rename(&to, &from).unwrap();
        for side in [&a, &b, &a] {
            side.sync();
        }
        for side in [&a, &b] {
            let all = side.all();
            let has = |text| all.iter().any(|it| it.1 == text);
            assert!(has("bread") && has("beer"), "{all:?}");
        }
        // When it is gone for good, the other device's file is no deletion of this one.
        a.put("other.md", "bread");
        *a.disk.odd.lock().unwrap() = Some(("other.md".into(), Some("no".into())));
        a.state("other.md").unwrap();
        a.remove("other.md");
        b.put("other.md", "beer");
        b.sync();
        a.missing_time = Duration::ZERO;
        a.restart();
        a.sync();
        b.sync();
        assert_eq!(b.get("other.md").unwrap(), "beer");
    }
}

/// The new folder has never had the file, so nothing is deleted when the time is over.
#[test]
fn a_folder_that_is_exchanged_during_a_look_deletes_nothing() {
    let world = World::new();
    let time = Duration::from_secs(300);
    let [a, _b] = two(&world, time);
    a.put("sub/new.md", "milk");
    let (sub, away) = (a.at("sub"), a.at(".away"));
    let goes = move || {
        fs::rename(&sub, away).unwrap();
        fs::create_dir(sub).unwrap();
    };
    *a.disk.after_scan.lock().unwrap() = Some(Box::new(goes));
    for _ in 0..2 {
        let state = a.state("sub/new.md");
        assert!(matches!(state, Some(RecordState::Blocked(_))), "{state:?}");
    }
    bellhop_sync::testing::time_passes(&a.files, time);
    assert_eq!(a.state("sub/new.md"), None);
}

/// The sync ends before it lists again. Then no look has found the file.
#[test]
fn a_file_that_a_sync_has_just_written_waits() {
    let world = World::new();
    let [mut a, b] = two(&world, NEVER);
    b.put("new.md", "milk");
    b.sync();
    a.disk.scans.store(1, Ordering::Relaxed);
    assert!(a.try_sync(&CancelToken::default()).is_err());
    a.disk.scans.store(usize::MAX, Ordering::Relaxed);
    assert_eq!(a.get("new.md").unwrap(), "milk");
    fs::rename(a.at("new.md"), a.at(".away")).unwrap();
    b.put("new.md", "beer");
    b.sync();
    a.sync();
    assert_eq!(a.get("new.md"), None);
    fs::write(a.at(".away"), "bread").unwrap();
    fs::rename(a.at(".away"), a.at("new.md")).unwrap();
    for side in [&a, &b, &a] {
        side.sync();
    }
    for side in [&a, &b] {
        let all = side.all();
        let has = |text| all.iter().any(|it| it.1 == text);
        assert!(has("bread") && has("beer"), "{all:?}");
    }

    // Nobody knows which folder has to be there, so it is no deletion when the time is over.
    b.put("next.md", "milk");
    b.sync();
    a.disk.scans.store(1, Ordering::Relaxed);
    assert!(a.try_sync(&CancelToken::default()).is_err());
    a.disk.scans.store(usize::MAX, Ordering::Relaxed);
    a.remove("next.md");
    a.missing_time = Duration::ZERO;
    a.restart();
    a.sync();
    b.sync();
    assert_eq!(b.get("next.md").unwrap(), "milk");
    assert_eq!(a.get("next.md").unwrap(), "milk");
}

#[test]
fn two_short_absences_are_not_a_long_one() {
    let world = World::new();
    let time = Duration::from_secs(1);
    let [a, _b] = two(&world, time);
    let (from, to) = (a.at("n.md"), a.at(".away"));
    let goes = move || fs::rename(from, to).unwrap();
    goes.clone()();
    assert_eq!(a.state("n.md"), Some(there("milk")));
    a.comes_back("n.md", &a.at(".away"), true);
    std::thread::sleep(time);
    *a.disk.after_scan.lock().unwrap() = Some(Box::new(goes));
    assert!(matches!(a.state("n.md"), Some(RecordState::Blocked(_))));
    assert_eq!(a.state("n.md"), Some(there("milk")));
}

/// It came back and went again between two looks, and only the sync has seen it.
#[test]
fn a_file_that_a_sync_reads_or_writes_begins_a_new_wait() {
    let world = World::new();
    let time = Duration::from_secs(300);
    let [a, _b] = two(&world, time);
    let (old, new) = (ContentHash::of(b"milk"), Content::from(b"beer".as_slice()));
    let read = || assert!(a.files.read("n.md").unwrap().is_some());
    let write = || {
        let applied = a.files.apply("n.md", Some(&new), Some(old)).unwrap();
        assert_eq!(applied, Applied::Applied);
    };
    for sees in [&read as &dyn Fn(), &write] {
        fs::rename(a.at("n.md"), a.at(".away")).unwrap();
        assert_eq!(a.state("n.md"), Some(there("milk")));
        fs::rename(a.at(".away"), a.at("n.md")).unwrap();
        sees();
        fs::rename(a.at("n.md"), a.at(".away")).unwrap();
        bellhop_sync::testing::time_passes(&a.files, time);
        assert_eq!(a.state("n.md"), Some(there("milk")));
        fs::rename(a.at(".away"), a.at("n.md")).unwrap();
        assert!(matches!(a.state("n.md"), Some(RecordState::There(_))));
    }
}

/// The deletion is for the file that is away, and does not end its wait.
#[test]
fn a_file_that_another_device_deletes_meanwhile_still_waits() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    fs::rename(a.at("n.md"), a.at(".away")).unwrap();
    b.remove("n.md");
    b.files.deleted("n.md").unwrap();
    b.sync();
    a.sync();
    b.put("n.md", "beer");
    b.sync();
    a.sync();
    assert_eq!(a.get("n.md"), None);
    fs::write(a.at(".away"), "bread").unwrap();
    fs::rename(a.at(".away"), a.at("n.md")).unwrap();
    for side in [&a, &b, &a] {
        side.sync();
    }
    for side in [&a, &b] {
        let all = side.all();
        let has = |text| all.iter().any(|it| it.1 == text);
        assert!(has("bread") && has("beer"), "{all:?}");
    }
}

/// The note is there before the file. Without a file it holds nothing up.
#[test]
fn an_app_that_stops_right_after_a_write_leaves_a_wait() {
    let world = World::new();
    let [mut a, b] = two(&world, NEVER);
    b.put("new.md", "milk");
    b.sync();
    a.dies_during_a_sync();
    assert_eq!(a.get("new.md").unwrap(), "milk");
    a.remove("new.md");
    assert!(matches!(a.state("new.md"), Some(RecordState::Blocked(_))));

    let milk = Content::from(b"milk".as_slice());
    a.files.apply("../out.md", Some(&milk), None).unwrap_err();
    assert_eq!(a.state("../out.md"), None);
}

/// Also between the two kinds, because both would send their records under one name.
#[test]
fn a_name_that_is_open_is_refused() {
    let world = World::new();
    let a = side(&world, "a", NEVER);
    let bellhop = &a.device.bellhop;
    let again = bellhop.folder(FILES, NEVER, Texts(a.at("")));
    assert!(matches!(again, Err(Error::CollectionOpen(name)) if name == FILES));
    let other = bellhop.collection(FILES, Conflict::KeepBoth);
    assert!(matches!(other, Err(Error::CollectionOpen(_))));
    let never = bellhop.folder("bellhop/x", NEVER, Texts(a.at("")));
    assert!(matches!(never, Err(Error::CollectionName)));
}

/// The next start of the app can be in another folder of the system.
#[test]
fn a_path_from_where_the_app_started_is_kept_whole() {
    let world = World::new();
    let device = world.device("a");
    let home = tempfile::tempdir_in(".").unwrap();
    fs::create_dir(home.path().join(".bellhop")).unwrap();
    fs::write(home.path().join("n.md"), "milk").unwrap();
    let here = PathBuf::from(home.path().file_name().unwrap());
    let files = device.bellhop.folder(FILES, NEVER, Texts(here)).unwrap();
    files.list().unwrap();
    let db = rusqlite::Connection::open(common::state_file(&device.config)).unwrap();
    let file = db.query_row("SELECT file FROM files", [], |row| row.get::<_, String>(0));
    assert!(Path::new(&file.unwrap()).is_absolute());
}

/// Also when it leads to the file of another record.
#[cfg(unix)]
#[test]
fn a_file_that_became_a_link_waits() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    for target in ["sub/m.md", "nowhere"] {
        a.remove("n.md");
        std::os::unix::fs::symlink(a.at(target), a.at("n.md")).unwrap();
        assert_eq!(a.sync().failed.len(), 1);
        b.sync();
        assert_eq!(b.get("n.md").unwrap(), "milk");
    }
}

/// What an editor or your user has moved away on one device. Such a move can be planned for the
/// middle of a sync, and then it is not there yet.
#[derive(Default)]
struct Away(Vec<Moved>);

struct Moved {
    what: &'static str,
    to: PathBuf,
    /// What was known when it went. Only these files are safe from another version.
    known: Arc<Mutex<Known>>,
}

impl Away {
    fn there(&self) -> impl Iterator<Item = &Moved> {
        self.0.iter().filter(|it| it.to.exists())
    }

    /// Where the file is now.
    fn place(&self, side: &Side, name: &str) -> PathBuf {
        let mut all = self.there().filter_map(|Moved { what, to: at, .. }| {
            let rest = name.strip_prefix(what)?;
            Some(if rest.is_empty() {
                at.clone()
            } else {
                at.join(&rest[1..])
            })
        });
        all.next().unwrap_or_else(|| side.at(name))
    }

    /// Everything that is away, or only the files that nothing says are not deleted.
    fn come_back(&mut self, side: &Side, is_all: bool) {
        let disk = &side.disk;
        for hook in [&disk.after_scan, &disk.after_read, &disk.before_apply] {
            *hook.lock().unwrap() = None;
        }
        self.0.retain(|it| it.to.exists());
        let stays = |it: &mut Moved| is_all || !(it.to.is_dir() || side.at(it.what).is_symlink());
        let back: Vec<_> = self.0.extract_if(.., stays).collect();
        for Moved {
            what,
            to: away,
            known,
        } in back
        {
            let known = known.lock().unwrap();
            let is_safe = |name: &str| known.get(name).is_some_and(|it| *it != Since::LongAgo);
            let to = side.at(what);
            if to.is_symlink() {
                fs::remove_file(&to).unwrap();
            }
            if !away.is_dir() {
                fs::create_dir_all(to.parent().unwrap()).unwrap();
                side.comes_back(what, &away, is_safe(what));
            } else if !to.exists() {
                fs::rename(away, to).unwrap();
            } else {
                for file in fs::read_dir(&away).unwrap() {
                    let file = file.unwrap();
                    let name = format!("{what}/{}", file.file_name().to_str().unwrap());
                    side.comes_back(&name, &file.path(), is_safe(&name));
                }
                fs::remove_dir(away).unwrap();
            }
        }
    }
}

fn words(text: &str) -> impl Iterator<Item = String> {
    text.split_whitespace().map(str::to_owned)
}

/// Each edit adds a word that is only once in the world. At the end every folder has every
/// word that nobody has deleted.
fn play(seed: u64) {
    const NAMES: [&str; 4] = ["x.md", "y.md", "sub/z.md", "sub/w.md"];
    // Longer than all the steps. Time passes only where the test says so.
    let time = Duration::from_secs(300);
    let mut rng = Rng::new(seed);
    let world = World::seeded(&mut rng);
    // Only the app itself writes on "c", so there a file that is gone is deleted.
    let mut sides = ["a", "b", "c"].map(|name| {
        let time = if name == "c" { Duration::ZERO } else { time };
        (side(&world, name, time), Away::default())
    });
    let (mut written, mut deleted) = (BTreeSet::new(), BTreeSet::new());
    for step in 0..80 {
        let (side, away) = &mut sides[rng.below(3)];
        let name = NAMES[rng.below(4)];
        let others_write = side.missing_time > Duration::ZERO;
        match rng.below(23) {
            // Also in the editor that has it away.
            0..=5 => {
                let word = format!("w{step}");
                let place = away.place(side, name);
                let text = fs::read_to_string(&place).unwrap_or_default();
                if place.starts_with(side.at("sub")) && !side.at("sub").is_symlink() {
                    fs::create_dir_all(side.at("sub")).unwrap();
                }
                if fs::write(place, format!("{text} {word}")).is_ok() {
                    written.insert(word);
                }
            }
            6 | 7 if away.place(side, name) == side.at(name) => {
                let Some(text) = side.get(name) else { continue };
                deleted.extend(words(&text));
                side.remove(name);
                side.disk.known.lock().unwrap().remove(name);
                if rng.below(2) == 0 {
                    side.files.deleted(name).unwrap();
                }
            }
            // A file or a folder goes away, now or in the middle of a sync.
            8..=10 if others_write => {
                let what = [name, name, "sub"][rng.below(3)];
                let is_free = |it: &Moved| !it.what.starts_with(what) && !what.starts_with(it.what);
                let (from, to) = (side.at(what), side.at(&format!(".away{step}")));
                if !away.0.iter().all(is_free) || (what == "sub" && from.is_symlink()) {
                    continue;
                }
                let (to_now, stays) = (to.clone(), rng.below(3));
                let empty = side.at(".empty");
                fs::create_dir_all(&empty).unwrap();
                let known = Arc::<Mutex<Known>>::default();
                let (known_then, disk) = (known.clone(), side.disk.clone());
                let goes = move || {
                    if fs::rename(&from, &to_now).is_err() {
                        return;
                    }
                    known_then
                        .lock()
                        .unwrap()
                        .clone_from(&disk.known.lock().unwrap());
                    // A new folder has its place, or a link.
                    match stays {
                        0 if what == "sub" => fs::create_dir(from).unwrap(),
                        #[cfg(unix)]
                        1 => std::os::unix::fs::symlink(empty, from).unwrap(),
                        _ => {}
                    }
                };
                let disk = &side.disk;
                match rng.below(5) {
                    0 => *disk.after_scan.lock().unwrap() = Some(Box::new(goes)),
                    1 => *disk.after_read.lock().unwrap() = Some(Box::new(goes)),
                    2 => *disk.before_apply.lock().unwrap() = Some(Box::new(goes)),
                    _ => goes(),
                }
                away.0.push(Moved { what, to, known });
            }
            11 | 12 => away.come_back(side, true),
            // No file is away that long, but a folder can be, or a link is in its place. What your user deleted counts now.
            13 => {
                away.come_back(side, rng.below(2) == 0);
                // Without a look in between, nobody can tell two absences from a long one.
                Watched(side).list().unwrap();
                bellhop_sync::testing::time_passes(&side.files, time);
                time_passes(&mut side.disk.known.lock().unwrap());
                (away.0.iter()).for_each(|it| time_passes(&mut it.known.lock().unwrap()));
            }
            // Two short absences, and only a sync has seen the file in between.
            22 if others_write => {
                away.come_back(side, false);
                Watched(side).list().unwrap();
                let (from, to) = (side.at(name), side.at(".short"));
                let is_read = side.disk.known.lock().unwrap().get(name) == Some(&Since::Read);
                if !is_read || from.is_symlink() || !from.exists() {
                    continue;
                }
                let is_write = rng.below(2) == 0;
                for is_first in [true, false] {
                    fs::rename(&from, &to).unwrap();
                    if is_first {
                        Watched(side).list().unwrap();
                    }
                    bellhop_sync::testing::time_passes(&side.files, time / 2);
                    if !is_first {
                        Watched(side).list().unwrap();
                    }
                    fs::rename(&to, &from).unwrap();
                    if is_write {
                        let same = Content::from(fs::read(&from).unwrap().as_slice());
                        let old = ContentHash::of(&same);
                        side.files.apply(name, Some(&same), Some(old)).unwrap();
                    } else {
                        side.files.read(name).unwrap();
                    }
                }
                time_passes(&mut side.disk.known.lock().unwrap());
                (away.0.iter()).for_each(|it| time_passes(&mut it.known.lock().unwrap()));
            }
            // Nobody can read it, or the scan leaves it out.
            14 => {
                let odd = [Some("no".to_owned()), Some("no".to_owned()), None];
                let odd = odd[rng.below(3)].clone();
                *side.disk.odd.lock().unwrap() = Some((name.into(), odd));
            }
            15 => *side.disk.odd.lock().unwrap() = None,
            16 => {
                let faults = [Fault::LostRequest, Fault::LostReply, Fault::Twice];
                let fault = faults[rng.below(3)];
                side.device.link.faults.lock().unwrap().push_back(fault);
            }
            17 => side.restart(),
            18 if rng.below(2) == 0 => {
                side.device.link.faults.lock().unwrap().clear();
                side.device.leave();
                side.device.join(&world.owner).unwrap();
                side.disk.known.lock().unwrap().clear();
                (away.0.iter()).for_each(|it| it.known.lock().unwrap().clear());
                side.restart();
            }
            // The sync ends in the middle, or because the whole folder is away.
            19 => {
                let cancel = CancelToken::after(rng.below(30).try_into().unwrap());
                let _ = side.try_sync(&cancel);
            }
            20 if rng.below(2) == 0 => side.dies_during_a_sync(),
            20 => {
                side.disk.scans.store(rng.below(2), Ordering::Relaxed);
                let _ = side.try_sync(&CancelToken::default());
                side.disk.scans.store(usize::MAX, Ordering::Relaxed);
            }
            _ => drop(side.try_sync(&CancelToken::default())),
        }
        let wrong = side.disk.wrong.lock().unwrap();
        assert!(wrong.is_empty(), "seed {seed}: {wrong:?} is only away");
    }
    for (side, away) in &mut sides {
        side.device.link.faults.lock().unwrap().clear();
        away.come_back(side, true);
        *side.disk.odd.lock().unwrap() = None;
        side.missing_time = Duration::ZERO;
        side.restart();
        fs::create_dir_all(side.at("sub")).unwrap();
        // A deletion after another folder came waits for this yes.
        for (name, state) in side.files.list().unwrap() {
            if matches!(state, RecordState::Blocked(_)) {
                side.files.deleted(&name).unwrap();
            }
        }
    }
    for _ in 0..4 {
        for (side, _) in &sides {
            side.sync();
        }
    }
    let all = sides[0].0.all();
    for (side, _) in &sides {
        assert_eq!(side.all(), all, "seed {seed}");
    }
    let there: BTreeSet<_> = all.iter().flat_map(|it| words(&it.1)).collect();
    let lost: Vec<_> = (written.difference(&there))
        .filter(|it| !deleted.contains(*it))
        .collect();
    assert!(lost.is_empty(), "seed {seed}: {lost:?} is lost");
}

/// `BELLHOP_DISK_SEEDS=1000` runs more seeds, `BELLHOP_FIRST_SEED=1000` begins with another
/// one, and `BELLHOP_SEED=17` runs one of them.
#[test]
fn no_word_is_lost_in_any_order() {
    let number = |name| {
        std::env::var(name)
            .ok()
            .map(|it| it.parse::<u64>().unwrap())
    };
    if let Some(seed) = number("BELLHOP_SEED") {
        return play(seed);
    }
    let seeds = number("BELLHOP_DISK_SEEDS").unwrap_or(40);
    let first = number("BELLHOP_FIRST_SEED").unwrap_or(0);
    let next = std::sync::atomic::AtomicU64::new(first);
    // The disk is slow, so several run at the same time.
    std::thread::scope(|scope| {
        for _ in 0..4 * std::thread::available_parallelism().unwrap().get() {
            scope.spawn(|| {
                loop {
                    match next.fetch_add(1, Ordering::Relaxed) {
                        seed if seed < first + seeds => play(seed),
                        _ => return,
                    }
                }
            });
        }
    });
}
