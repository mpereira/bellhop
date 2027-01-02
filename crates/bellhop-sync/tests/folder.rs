//! Records that are files on the disk, with the files of the folder example.

mod common;
#[path = "../examples/folder.rs"]
#[allow(dead_code)]
mod example;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bellhop_protocol::envelope::Body;
use bellhop_protocol::file::PART;
use bellhop_protocol::wire::Limits;
use bellhop_sync::internal::{Cause, Listed};
use bellhop_sync::testing::MemoryLimits;
use bellhop_sync::{
    ApplyOutcome, BackupDir, BoxError, CancelToken, Conflict, ConflictPolicy, ContentHash,
    Direction, Error, FolderStore, FoundFile, MergeOutcome, OldFile, ProblemKind, RecordState,
    RecordStore, ServerHas, SyncReport, SyncedFolder, WaitingFile,
};
use common::{Device, Fault, Hook, Report, Rng, Why, World, failed, names, state_file};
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
    /// The app fails after its next write.
    fails: AtomicBool,
    /// Another text is in the file during the next backup, and only then.
    swaps: AtomicBool,
    /// The files that a look has found or a sync has written, and that nobody has deleted.
    known: Mutex<Known>,
    /// Those of them that counted as deleted, or that got another version while they were away.
    wrong: Mutex<Vec<String>>,
    /// Where the file of a record is, when it is not at its name.
    places: Mutex<BTreeMap<String, String>>,
    /// Your app has them from an old index.
    old_list: Mutex<Vec<FoundFile>>,
    /// Large files stay on the server.
    leaves: AtomicBool,
    /// The scan has this file with this problem, or does not name it.
    odd: Mutex<Option<(String, Option<String>)>>,
    /// These have a time of their own before they count as deleted.
    held: Mutex<BTreeMap<String, Duration>>,
    /// For which files Bellhop has asked for that time.
    asked: Mutex<Vec<String>>,
}

impl Disk {
    fn place(&self, name: &str) -> String {
        let places = self.places.lock().unwrap();
        places.get(name).map_or(name, |it| it).to_owned()
    }
}

/// With each file, whether the last thing that Bellhop did with it was to read it. Only then it
/// is safe for longer than a file can be away.
type Known = BTreeMap<String, bool>;

fn time_passes(side: &Side, time: Duration) {
    bellhop_sync::testing::time_passes(&side.files, time);
    side.disk
        .known
        .lock()
        .unwrap()
        .retain(|_, is_read| *is_read);
}

/// So many records of a folder that was gone came back from the server.
static BROUGHT: AtomicUsize = AtomicUsize::new(0);

/// So many files were only on the server at the end of an order, for one device.
static LEFT: AtomicUsize = AtomicUsize::new(0);

/// So many texts are only in the backups, and no user has deleted them.
static ONLY_BACKUPS: AtomicUsize = AtomicUsize::new(0);

/// How many pictures and videos were on all devices in the end: empty ones, small ones, and
/// those with one byte more than a part.
static ARRIVED: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// Which one of [`ARRIVED`] it is.
fn size(content: &str) -> usize {
    match content.len() {
        0 => 0,
        it if it <= PART => 1,
        _ => 2,
    }
}

fn is_large(name: &str) -> bool {
    name.ends_with(".jpg") || name.ends_with(".mov")
}

struct Files(Arc<Disk>, Duration);

impl FolderStore for Files {
    fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
        if self.0.scans.fetch_sub(1, Ordering::Relaxed) == 0 {
            return Err("no".into());
        }
        let mut found = self.0.texts.scan()?;
        found.extend(self.0.old_list.lock().unwrap().clone());
        for (name, place) in &*self.0.places.lock().unwrap() {
            let its = found.iter_mut().filter(|it| it.name == *place);
            its.for_each(|it| it.name.clone_from(name));
        }
        (found.iter_mut()).for_each(|it| it.large = is_large(&it.name));
        if let Some((name, problem)) = &*self.0.odd.lock().unwrap() {
            found.retain(|it| it.name != *name || problem.is_some());
            // One of two files with one name is meant by its path.
            let is_it = |it: &&mut FoundFile| it.name == *name || it.path.ends_with(name);
            for it in found.iter_mut().filter(is_it) {
                it.problem.clone_from(problem);
            }
        }
        for it in &found {
            // Until it is read.
            let mut known = self.0.known.lock().unwrap();
            known.insert(it.name.clone(), false);
        }
        let happens = self.0.after_scan.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        Ok(found)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        let content = self.0.texts.read(&self.0.place(name));
        // Nobody knows the place of a file that the scan leaves out.
        let is_found = !matches!(&*self.0.odd.lock().unwrap(), Some((it, None)) if it == name);
        if is_found && matches!(content, Ok(Some(_))) {
            self.0.known.lock().unwrap().insert(name.into(), true);
        }
        self.0.reads.fetch_add(1, Ordering::Relaxed);
        let happens = self.0.after_read.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        content
    }

    fn path_of(&self, name: &str) -> Result<PathBuf, BoxError> {
        Ok(self.0.texts.0.join(self.0.place(name)))
    }

    fn auto_download(&self, _: &WaitingFile) -> bool {
        !self.0.leaves.load(Ordering::Relaxed)
    }

    fn delete_after(&self, name: &str) -> Duration {
        self.0.asked.lock().unwrap().push(name.into());
        let held = self.0.held.lock().unwrap();
        held.get(name).copied().unwrap_or(self.1)
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        let write = |place: &str| self.0.texts.apply_write(place, content, expected);
        self.apply(name, true, write)
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        let delete = |place: &str| self.0.texts.apply_delete(place, expected);
        self.apply(name, false, delete)
    }

    fn back_up(&self, old: &OldFile<'_>) -> Result<(), BoxError> {
        if old.large {
            // The example has room for only one of them.
            let backups = self.0.texts.0.join(".bellhop/backups");
            return BackupDir::new(backups, NEVER, u64::MAX).save(old);
        }
        if !self.0.swaps.swap(false, Ordering::Relaxed) {
            return self.0.texts.back_up(old);
        }
        let file = self.0.texts.0.join(self.0.place(old.name));
        let text = fs::read(&file)?;
        fs::write(&file, "for a moment")?;
        let result = self.0.texts.back_up(old);
        fs::write(&file, text)?;
        result
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        self.0.texts.merge(conflict)
    }
}

impl Files {
    fn apply(
        &self,
        name: &str,
        stays: bool,
        change: impl Fn(&str) -> Result<ApplyOutcome, BoxError>,
    ) -> Result<ApplyOutcome, BoxError> {
        let happens = self.0.before_apply.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        let place = self.0.place(name);
        let old = fs::read_to_string(self.0.texts.0.join(&place)).ok();
        let applied = change(&place)?;
        if applied == ApplyOutcome::Applied {
            let is_safe = old.is_none_or(|old| backups(&self.0.texts.0).contains(&old));
            assert!(is_safe, "{name} went without a backup");
            let mut known = self.0.known.lock().unwrap();
            if stays {
                known.insert(name.into(), false);
            } else {
                known.remove(name);
            }
        } else if let Some(is_read) = self.0.known.lock().unwrap().get_mut(name) {
            // The app can die now, and then nobody knows whether it was written.
            *is_read = false;
        }
        let happens = self.0.after_apply.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        if applied == ApplyOutcome::Applied && self.0.fails.swap(false, Ordering::Relaxed) {
            return Err("the disk is slow".into());
        }
        Ok(applied)
    }
}

/// Bellhop gets this in place of the folder, and each look is checked.
struct Watched<'a>(&'a Side);

impl RecordStore for Watched<'_> {
    fn collection_name(&self) -> &str {
        self.0.files.collection_name()
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        let all = self.list_files()?.into_iter();
        Ok(all.map(|it| (it.0, it.1)).collect())
    }

    fn takes_files(&self) -> bool {
        self.0.files.takes_files()
    }

    fn moves_files(&self) -> bool {
        self.0.files.moves_files()
    }

    fn read_file(&self, name: &str, file: &Path, cancel: &CancelToken) -> Result<(), BoxError> {
        self.0.files.read_file(name, file, cancel)
    }

    fn left_files(&self) -> Result<Vec<WaitingFile>, BoxError> {
        self.0.files.left_files()
    }

    fn end_left(&self, name: &str) -> Result<bool, BoxError> {
        self.0.files.end_left(name)
    }

    fn last_path(&self, name: &str) -> Option<PathBuf> {
        self.0.files.last_path(name)
    }

    fn gone_with_folder(&self, name: &str) -> Option<ContentHash> {
        self.0.files.gone_with_folder(name)
    }

    fn list_files(&self) -> Result<Vec<Listed>, BoxError> {
        let list = self.0.files.list_files()?;
        let known = self.0.disk.known.lock().unwrap();
        let is_wrong = |it: &&Listed| it.1 == RecordState::Deleted && known.contains_key(&it.0);
        let wrong = list.iter().filter(is_wrong).map(|it| it.0.clone());
        self.0.disk.wrong.lock().unwrap().extend(wrong);
        Ok(list)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        let content = self.0.files.read(name)?;
        // Only a look says where a file is.
        if content.is_some() {
            (self.0.disk.known.lock().unwrap()).insert(name.into(), false);
        }
        Ok(content)
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        self.apply_body(name, &Body::Content(content.into()), expected)
    }

    fn apply_body(
        &self,
        name: &str,
        body: &Body,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        // Bellhop does not watch a new file at the name of a waiting one, so it can take its place.
        let waits = self.0.files.waiting_files().unwrap();
        let waits = waits.iter().any(|it| it.name == name);
        let (is_new, applied) =
            self.apply(name, || self.0.files.apply_body(name, body, expected))?;
        // With the same content, only its file has another number, and nothing is written.
        if is_new && !waits && applied == ApplyOutcome::Applied && expected != body.hash() {
            self.0.disk.wrong.lock().unwrap().push(name.into());
        }
        Ok(applied)
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        Ok(self
            .apply(name, || self.0.files.apply_delete(name, expected))?
            .1)
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        self.0.files.merge(conflict)
    }

    fn edits(&self) -> u64 {
        self.0.files.edits()
    }

    fn opened_as(&self) -> Option<u64> {
        self.0.files.opened_as()
    }
}

impl Watched<'_> {
    /// Returns also whether a file is away that a look has read.
    fn apply(
        &self,
        name: &str,
        change: impl Fn() -> Result<ApplyOutcome, BoxError>,
    ) -> Result<(bool, ApplyOutcome), BoxError> {
        let known = self.0.disk.known.lock().unwrap().get(name).copied();
        let is_safe = known.is_some_and(|is_read| is_read || self.0.missing_time > Duration::ZERO);
        let is_away = is_safe && !self.0.at(name).exists();
        let applied = change();
        // Also after an error, or when the app has refused it.
        let mut all = self.0.disk.known.lock().unwrap();
        all.entry(name.into())
            .and_modify(|is_read| *is_read = false);
        let applied = applied?;
        // Bellhop itself takes a large one away.
        if is_large(name) && applied == ApplyOutcome::Applied {
            if !self.0.at(name).exists() {
                all.remove(name);
            }
            // Here the app can stop between the mark of a file on the server and its record.
            drop(all);
            let happens = self.0.disk.after_apply.lock().unwrap().take();
            happens.into_iter().for_each(|happens| happens());
        }
        Ok((is_away, applied))
    }
}

struct Side {
    device: Device,
    home: tempfile::TempDir,
    disk: Arc<Disk>,
    missing_time: Duration,
    files: SyncedFolder<Files>,
}

fn backups(home: &Path) -> Vec<String> {
    let folders = ["notes", "files"].map(|it| home.join(".bellhop/backups").join(it));
    let folders = folders.into_iter().flat_map(fs::read_dir).flatten();
    let files = folders.flat_map(|it| fs::read_dir(it.unwrap().path()).unwrap());
    let text = |it: std::io::Result<fs::DirEntry>| fs::read_to_string(it.unwrap().path());
    files.map(|it| text(it).unwrap()).collect()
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
        fails: AtomicBool::default(),
        swaps: AtomicBool::default(),
        known: Mutex::default(),
        wrong: Mutex::default(),
        places: Mutex::default(),
        old_list: Mutex::default(),
        leaves: AtomicBool::default(),
        odd: Mutex::default(),
        held: Mutex::default(),
        asked: Mutex::default(),
    });
    let files = (device.bellhop).synced_folder(FILES, Files(disk.clone(), missing_time));
    let files = files.unwrap();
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
        let report = self.device.bellhop.sync_if_on(&[&Watched(self)], cancel)?;
        Ok(report.expect("the device has an account"))
    }

    fn sync(&self) -> Report {
        Report(self.try_sync(&CancelToken::new()).unwrap())
    }

    /// The app is stopped by force, right after it wrote a file or deleted one.
    fn dies_during_a_sync(&mut self) {
        let dies: Hook = Box::new(|| std::panic::resume_unwind(Box::new("stopped")));
        *self.disk.after_apply.lock().unwrap() = Some(dies);
        let sync = std::panic::AssertUnwindSafe(|| self.try_sync(&CancelToken::new()));
        let _ = std::panic::catch_unwind(sync);
        *self.disk.after_apply.lock().unwrap() = None;
        self.restart();
    }

    /// The app starts again, and nobody remembers since when a file is missing.
    fn restart(&mut self) {
        // The old one has the name until it is dropped.
        for name in ["none", FILES] {
            let disk = Files(self.disk.clone(), self.missing_time);
            let files = (self.device.bellhop).synced_folder(name, disk);
            self.files = files.unwrap();
        }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.home.path().join(self.disk.place(name))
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

    /// The texts of the backups.
    fn backups(&self) -> Vec<String> {
        backups(self.home.path())
    }

    fn state(&self, name: &str) -> Option<RecordState> {
        let mut all = self.files.list().unwrap().into_iter();
        all.find(|it| it.0 == name).map(|it| it.1)
    }

    fn all(&self) -> Vec<(String, String)> {
        let found = Files(self.disk.clone(), NEVER).scan().unwrap().into_iter();
        let read = |it: FoundFile| (it.name, fs::read_to_string(it.path).unwrap());
        let mut all: Vec<_> = found.map(read).collect();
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
    a.files.mark_deleted("n.md").unwrap();
    a.sync();
    b.sync();
    assert_eq!(b.get("n.md"), None);
    b.remove("sub/m.md");
    b.sync();
    a.sync();
    assert_eq!(a.get("sub/m.md"), None);
    // Without an account there is nobody to tell.
    let stranger = world.stranger("c", FILES, Direction::Both);
    let files = Files(a.disk.clone(), NEVER);
    let files = stranger.bellhop.synced_folder(FILES, files).unwrap();
    files.mark_deleted("n.md").unwrap();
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
    assert_eq!(failed(&report), [("n.md", why)]);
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
    let error = a.try_sync(&CancelToken::new()).unwrap_err();
    assert!(matches!(error.cause(), Cause::Collection(_)), "{error}");
    // Something else is there now.
    fs::create_dir(a.home.path()).unwrap();
    a.try_sync(&CancelToken::new()).unwrap_err();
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
        assert_eq!(failed(&a.sync()), [("sub/m.md", why)]);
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

/// Both devices have lost the file, so your user has nothing to decide. The folder can still come
/// back with an edit, and that one stays.
#[test]
fn a_record_that_is_deleted_everywhere_is_no_problem_without_its_folder() {
    for is_edited in [false, true] {
        let world = World::new();
        let [a, b] = two(&world, NEVER);
        fs::rename(a.at("sub"), a.at(".away")).unwrap();
        assert_eq!(a.sync().failed.len(), 1);
        b.remove("sub/m.md");
        b.files.mark_deleted("sub/m.md").unwrap();
        b.sync();
        for _ in 0..2 {
            assert_eq!(failed(&a.sync()), []);
        }
        if is_edited {
            fs::write(a.at(".away/m.md"), "bread, eggs").unwrap();
        }
        fs::rename(a.at(".away"), a.at("sub")).unwrap();
        for side in [&a, &b] {
            side.sync();
        }
        let text = is_edited.then(|| "bread, eggs".to_owned());
        assert_eq!((a.get("sub/m.md"), b.get("sub/m.md")), (text.clone(), text));
        assert_eq!(a.backups().contains(&"bread".into()), !is_edited);
    }
}

/// A restore brings the deletion back that came before the record was made again. This device has
/// the newer one, so your user hears about its folder.
#[test]
fn a_folder_that_is_gone_is_a_problem_when_a_restore_brings_an_old_deletion() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.remove("sub/m.md");
    a.files.mark_deleted("sub/m.md").unwrap();
    a.sync();
    let copy = world.server.backup();
    a.put("sub/m.md", "bread, eggs");
    a.sync();
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    world.server.restore(copy);
    for _ in 0..2 {
        let why = "its folder is not there";
        assert_eq!(failed(&a.sync()), [("sub/m.md", why)]);
        // This device sends it again, so it comes back.
        let latest = ProblemKind::FolderGone(ServerHas::Latest);
        assert_eq!(kinds(&a), [(latest, "sub/m.md".into())]);
    }
    fs::rename(a.at(".away"), a.at("sub")).unwrap();
    for side in [&a, &b] {
        side.sync();
        assert_eq!(side.get("sub/m.md").unwrap(), "bread, eggs");
    }
}

/// Bellhop reads what is new, without a sync.
fn looks(side: &Side) {
    let all = side.files.list_files().unwrap();
    for (name, _, _, path) in all {
        if let Some(path) = path {
            side.files
                .read_file(&name, &path, &CancelToken::new())
                .unwrap();
        }
    }
}

fn kinds(side: &Side) -> Vec<(ProblemKind, String)> {
    let problems = side.device.bellhop.status().problems();
    let named = problems.into_iter().map(|it| (it.kind, it.record.unwrap()));
    let mut all: Vec<_> = named.collect();
    all.sort_by(|a, b| a.1.cmp(&b.1));
    all
}

/// The folder `sub` goes away on the first device, with a note and a picture that both have.
fn sub_goes(world: &World) -> [Side; 2] {
    bellhop_sync::testing::fs::set_rest(Duration::ZERO);
    let [a, b] = two(world, NEVER);
    a.put("sub/p.jpg", "sun");
    for side in [&a, &a, &b, &b, &a] {
        side.sync();
    }
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    a.sync();
    let gone = |name: &str| (ProblemKind::FolderGone(ServerHas::Latest), name.to_owned());
    assert_eq!(kinds(&a), [gone("sub/m.md"), gone("sub/p.jpg")]);
    [a, b]
}

/// Also into a new folder that has the place of the old one. What the old folder has is not lost
/// when your user puts it back over the new one.
#[test]
fn your_user_brings_the_records_of_a_folder_back() {
    for (is_new, waits) in [(false, false), (true, false), (false, true)] {
        let world = World::new();
        let [a, b] = sub_goes(&world);
        a.disk.leaves.store(waits, Ordering::Relaxed);
        if is_new {
            fs::create_dir(a.at("sub")).unwrap();
        }
        b.put("sub/m.md", "bread, eggs");
        b.sync();
        a.sync();
        for (_, name) in kinds(&a) {
            a.files.bring_back(&name).unwrap();
        }
        assert_eq!(failed(&a.sync()), []);
        assert_eq!(a.get("sub/m.md").unwrap(), "bread, eggs");
        assert_eq!(a.files.waiting_files().unwrap().len(), usize::from(waits));
        assert_eq!(a.get("sub/p.jpg"), (!waits).then(|| "sun".into()));
        a.sync();
        fs::write(a.at(".away/m.md"), "bread, milk").unwrap();
        fs::rename(a.at(".away/m.md"), a.at("sub/m.md")).unwrap();
        for side in [&a, &b] {
            side.sync();
            assert_eq!(side.get("sub/m.md").unwrap(), "bread, milk");
            assert_eq!(
                side.get("sub/p.jpg").is_some(),
                !waits || side.home.path() != a.home.path()
            );
        }
    }
}

/// Then it is as if nobody had asked: an edit in it goes out, and a newer version comes.
#[test]
fn a_folder_that_is_back_before_the_sync_loses_no_edit() {
    for (is_edited, is_newer) in [(false, false), (false, true), (true, false), (true, true)] {
        for is_first in [false, true] {
            let world = World::new();
            let [a, b] = sub_goes(&world);
            if is_newer {
                b.put("sub/m.md", "bread, eggs");
                b.sync();
            }
            let asks = || a.files.bring_back("sub/m.md").unwrap();
            if is_first {
                asks();
            }
            if is_edited {
                fs::write(a.at(".away/m.md"), "bread, milk").unwrap();
            }
            fs::rename(a.at(".away"), a.at("sub")).unwrap();
            if !is_first {
                asks();
            }
            for side in [&a, &b, &a] {
                assert_eq!(failed(&side.sync()), []);
            }
            let texts: Vec<_> = a.all().into_iter().map(|it| it.1).collect();
            let has = |text: &str| texts.iter().any(|it| it == text);
            assert_eq!(
                (has("bread, milk"), has("bread, eggs")),
                (is_edited, is_newer)
            );
            assert_eq!(b.all(), a.all());
        }
    }
}

/// An editor can be about to write a file that is only away, and a deletion that was sent stays one.
#[test]
fn nothing_comes_back_for_a_record_whose_folder_is_there() {
    let world = World::new();
    let [a, b] = sub_goes(&world);
    a.files.mark_deleted("sub/m.md").unwrap();
    a.remove("n.md");
    a.sync();
    for name in ["sub/m.md", "n.md", "nothing.md"] {
        a.files.bring_back(name).unwrap();
    }
    a.sync();
    b.sync();
    assert_eq!((a.get("n.md"), a.get("sub/m.md")), (None, None));
    assert_eq!(b.get("n.md").unwrap(), "milk");
    assert_eq!(b.get("sub/m.md"), None);
    let stranger = world.stranger("c", FILES, Direction::Both);
    let files = Files(a.disk.clone(), NEVER);
    let files = stranger.bellhop.synced_folder(FILES, files).unwrap();
    files.bring_back("sub/p.jpg").unwrap();
    assert!(!stranger.bellhop.is_on());
}

/// Your user wants it back, and your app has no bytes of it any more.
#[test]
fn a_deletion_that_no_sync_has_sent_is_taken_back() {
    for name in ["n.md", "sub/p.jpg"] {
        // It waits for a yes, had no network, is from another program, or came just now.
        for why in ["paused", "offline", "outside", "now"] {
            for is_newer in [false, true] {
                let world = World::new();
                bellhop_sync::testing::fs::set_rest(Duration::ZERO);
                let [mut a, b] = two(&world, NEVER);
                a.put("sub/p.jpg", "sun");
                for side in [&a, &a, &b, &b, &a] {
                    side.sync();
                }
                if why == "paused" {
                    a.device.config.delete_pause_count = 1;
                    a.device.restart();
                    a.restart();
                }
                let all = match why {
                    "paused" => vec!["n.md", "sub/m.md", "sub/p.jpg"],
                    _ => vec![name],
                };
                for name in &all {
                    a.remove(name);
                }
                if why == "outside" {
                    a.sync();
                    time_passes(&a, NEVER);
                    a.files.list().unwrap();
                } else {
                    for name in &all {
                        a.files.mark_deleted(name).unwrap();
                    }
                }
                match why {
                    "paused" => assert_eq!(a.sync().paused[0].count, 3),
                    "offline" => a
                        .device
                        .link
                        .faults
                        .lock()
                        .unwrap()
                        .push_back(Fault::LostRequest),
                    _ => {}
                }
                if why == "offline" {
                    a.try_sync(&CancelToken::new()).unwrap_err();
                }
                if is_newer {
                    b.put(name, "newer");
                    b.sync();
                    b.sync();
                }
                for name in &all {
                    a.files.bring_back(name).unwrap();
                }
                for side in [&a, &a, &b, &b] {
                    let report = side.sync();
                    assert_eq!((failed(&report), &report.paused[..]), (vec![], &[][..]));
                }
                let old = if is_large(name) { "sun" } else { "milk" };
                let text = if is_newer { "newer" } else { old };
                assert_eq!(a.get(name).as_deref(), Some(text), "{name} {why}");
                assert_eq!((a.all(), a.all().len()), (b.all(), 3));
            }
        }
    }
}

/// What the server never got was only in the file.
#[test]
fn a_deletion_that_is_taken_back_brings_no_edit_that_was_not_sent() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.put("n.md", "milk, eggs");
    a.put("new.md", "beer");
    a.files.list().unwrap();
    for name in ["n.md", "new.md"] {
        a.remove(name);
        a.files.mark_deleted(name).unwrap();
        a.files.bring_back(name).unwrap();
    }
    for side in [&a, &b, &a] {
        assert_eq!(failed(&side.sync()), []);
        assert_eq!(side.get("n.md").unwrap(), "milk");
        assert_eq!(side.get("new.md"), None);
    }
}

/// The sync has sent another deletion, and not this one yet.
#[test]
fn a_deletion_is_taken_back_in_the_middle_of_a_sync() {
    let mut limits = MemoryLimits::default();
    limits.request.batch_writes = 1;
    let world = World::seeded_with(&mut Rng::new(1), limits);
    let [a, b] = two(&world, NEVER);
    let names = ["n.md", "sub/m.md"];
    for name in names {
        a.remove(name);
        a.files.mark_deleted(name).unwrap();
    }
    let files = a.files.clone();
    *a.device.link.before_write.lock().unwrap() = Some(Box::new(move || {
        (names.iter()).for_each(|name| files.bring_back(name).unwrap());
    }));
    for side in [&a, &a, &b, &a] {
        side.sync();
    }
    // The first one was on its way.
    let there = |side: &Side| names.map(|name| side.get(name).is_some());
    assert_eq!(there(&a).iter().filter(|it| **it).count(), 1);
    assert_eq!(there(&a), there(&b));
}

/// The deletion waits for its batch to be full, while the sync reads a new file for it.
#[test]
fn a_deletion_is_taken_back_while_its_batch_is_made() {
    for skip in 0.. {
        let world = World::new();
        let [a, b] = two(&world, NEVER);
        a.remove("n.md");
        a.files.mark_deleted("n.md").unwrap();
        a.put("new.md", "eggs");
        let (files, back) = (a.files.clone(), Arc::new(AtomicBool::default()));
        let is_back = back.clone();
        let undo = move || {
            files.bring_back("n.md").unwrap();
            is_back.store(true, Ordering::Relaxed);
        };
        at_read(&a.disk, skip, Box::new(undo));
        a.sync();
        if !back.load(Ordering::Relaxed) {
            assert!(skip > 1, "the file is read for the look and for the batch");
            break;
        }
        for side in [&a, &b, &a] {
            side.sync();
            assert_eq!(side.get("n.md").unwrap(), "milk", "{skip}");
            assert_eq!(side.get("new.md").unwrap(), "eggs");
        }
    }
}

/// Lets something happen after so many other reads of a file.
fn at_read(disk: &Arc<Disk>, skip: usize, happens: Hook) {
    let again = disk.clone();
    let hook = move || match skip {
        0 => happens(),
        _ => at_read(&again, skip - 1, happens),
    };
    *disk.after_read.lock().unwrap() = Some(Box::new(hook));
}

/// The server can have it already, and the other devices too.
#[test]
fn a_deletion_that_a_sync_has_tried_to_send_goes_out() {
    for fault in [Fault::LostRequest, Fault::LostReply] {
        let world = World::new();
        let [a, b] = two(&world, NEVER);
        a.remove("n.md");
        a.files.mark_deleted("n.md").unwrap();
        // The third request carries it.
        let faults = [Fault::None, Fault::None, fault];
        a.device.link.faults.lock().unwrap().extend(faults);
        a.try_sync(&CancelToken::new()).unwrap_err();
        a.files.bring_back("n.md").unwrap();
        for side in [&a, &b, &a] {
            side.sync();
            assert_eq!(side.get("n.md"), None);
        }
        // Only its file makes it a record again.
        a.put("n.md", "milk");
        for side in [&a, &b] {
            side.sync();
            assert_eq!(side.get("n.md").unwrap(), "milk");
        }
    }
}

/// Whatever your user answers, it stays deleted, and the question ends.
#[test]
fn a_record_that_others_deleted_does_not_come_back_with_its_folder() {
    let world = World::new();
    let [a, b] = sub_goes(&world);
    b.remove("sub/m.md");
    b.files.mark_deleted("sub/m.md").unwrap();
    b.sync();
    a.files.bring_back("sub/m.md").unwrap();
    a.files.bring_back("sub/p.jpg").unwrap();
    for side in [&a, &b, &a] {
        assert_eq!(failed(&side.sync()), []);
        assert_eq!(side.get("sub/m.md"), None);
        assert_eq!(side.get("sub/p.jpg").unwrap(), "sun");
    }
}

/// The app has made its folder again, so each record says that its folder is gone. One that no
/// sync has sent is only in the old folder, and nothing comes for it.
#[test]
fn the_whole_folder_comes_back_from_the_server() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    a.put("new.md", "eggs");
    looks(&a);
    let away = a.home.path().with_extension("away");
    fs::rename(a.home.path(), &away).unwrap();
    a.try_sync(&CancelToken::new()).unwrap_err();
    fs::create_dir_all(a.home.path().join(".bellhop")).unwrap();
    a.sync();
    let has = [ServerHas::Latest, ServerHas::Nothing, ServerHas::Latest];
    let names = ["n.md", "new.md", "sub/m.md"].map(str::to_owned);
    let all: Vec<_> = has
        .map(ProblemKind::FolderGone)
        .into_iter()
        .zip(names)
        .collect();
    assert_eq!(kinds(&a), all);
    for (_, name) in all {
        a.files.bring_back(&name).unwrap();
    }
    for side in [&a, &b, &a] {
        assert_eq!(failed(&side.sync()), []);
        assert_eq!(side.all().len(), 2);
    }
    fs::remove_dir_all(away).unwrap();
}

/// So your app says which notes come back, which come without an edit, and which do not come.
#[test]
fn a_folder_that_is_gone_says_what_the_server_has() {
    use ServerHas::{Latest, Older};
    for name in ["sub/m.md", "sub/p.jpg"] {
        for (is_edited, is_newer, has) in [
            (false, None, Latest),
            (false, Some("there"), Latest),
            (true, None, Older),
            (true, Some("there"), Older),
            // Both devices made the same edit.
            (true, Some("here"), Latest),
        ] {
            let world = World::new();
            bellhop_sync::testing::fs::set_rest(Duration::ZERO);
            let [a, b] = two(&world, NEVER);
            a.put("sub/p.jpg", "sun");
            for side in [&a, &a, &b, &b, &a] {
                side.sync();
            }
            if is_edited {
                a.put(name, "here");
                // The look reads it, and nothing goes out.
                let _ = a.try_sync(&CancelToken::after(1));
                looks(&a);
            }
            if let Some(text) = is_newer {
                b.put(name, text);
                b.sync();
            }
            fs::rename(a.at("sub"), a.at(".away")).unwrap();
            a.sync();
            let kind = (ProblemKind::FolderGone(has), name.to_owned());
            assert!(kinds(&a).contains(&kind), "{kind:?} in {:?}", kinds(&a));
            a.files.bring_back(name).unwrap();
            a.sync();
            a.sync();
            let old = if is_large(name) { "sun" } else { "bread" };
            assert_eq!(a.get(name).unwrap(), is_newer.unwrap_or(old));
        }
    }
}

/// Nobody looked after it, so nobody can count it. It is still in the old folder.
#[test]
fn an_edit_that_no_look_read_is_not_counted_when_its_folder_goes() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    a.put("sub/m.md", "bread, eggs");
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    a.sync();
    let latest = ProblemKind::FolderGone(ServerHas::Latest);
    assert_eq!(kinds(&a), [(latest, "sub/m.md".into())]);
    a.files.bring_back("sub/m.md").unwrap();
    a.sync();
    assert_eq!(a.get("sub/m.md").unwrap(), "bread");
    assert_eq!(a.get(".away/m.md").unwrap(), "bread, eggs");
}

/// The edit is only in the old folder. When that one comes back, the edit wins as always.
#[test]
fn an_edit_that_was_not_sent_is_named_when_others_deleted_its_record() {
    let world = World::new();
    bellhop_sync::testing::fs::set_rest(Duration::ZERO);
    let [a, b] = two(&world, NEVER);
    a.put("sub/m.md", "bread, eggs");
    looks(&a);
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    b.remove("sub/m.md");
    b.files.mark_deleted("sub/m.md").unwrap();
    b.sync();
    a.sync();
    let nothing = ProblemKind::FolderGone(ServerHas::Nothing);
    assert_eq!(kinds(&a), [(nothing, "sub/m.md".into())]);
    fs::rename(a.at(".away"), a.at("sub")).unwrap();
    for side in [&a, &b] {
        assert_eq!(failed(&side.sync()), []);
        assert_eq!(side.get("sub/m.md").unwrap(), "bread, eggs");
    }
}

/// Another device has made a record of the same name, and that one is on the server.
#[test]
fn a_name_that_another_device_used_too_is_on_the_server() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    for (side, text) in [(&a, "eggs"), (&b, "beer")] {
        side.put("sub/new.md", text);
    }
    looks(&a);
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    a.sync();
    let has = |has| (ProblemKind::FolderGone(has), "sub/new.md".to_owned());
    assert!(kinds(&a).contains(&has(ServerHas::Nothing)));
    b.sync();
    a.sync();
    assert!(kinds(&a).contains(&has(ServerHas::Older)));
    // Both wrote the same.
    b.put("sub/new.md", "eggs");
    b.sync();
    a.sync();
    assert!(kinds(&a).contains(&has(ServerHas::Latest)));
    // This device has never seen the other one, so a deletion here does not count for it.
    a.files.mark_deleted("sub/new.md").unwrap();
    a.files.bring_back("sub/m.md").unwrap();
    assert_eq!(failed(&a.sync()), []);
    assert_eq!(a.get("sub/new.md").unwrap(), "eggs");
}

/// The other device goes on from the older version, and what this one held goes. So the kind says
/// it before your user answers.
#[test]
fn an_edit_that_a_restore_took_does_not_come_back_with_its_folder() {
    for is_deleted in [true, false] {
        let world = World::new();
        bellhop_sync::testing::fs::set_rest(Duration::ZERO);
        let [a, b] = two(&world, NEVER);
        let copy = world.server.backup();
        a.put("sub/m.md", "bread, eggs");
        a.sync();
        world.server.restore(copy);
        if is_deleted {
            b.remove("sub/m.md");
            b.files.mark_deleted("sub/m.md").unwrap();
        } else {
            b.put("sub/m.md", "bread, milk");
        }
        b.sync();
        fs::rename(a.at("sub"), a.at(".away")).unwrap();
        a.sync();
        let (has, text) = match is_deleted {
            true => (ServerHas::Nothing, None),
            false => (ServerHas::Older, Some("bread, milk".to_owned())),
        };
        assert_eq!(
            kinds(&a),
            [(ProblemKind::FolderGone(has), "sub/m.md".into())]
        );
        a.files.bring_back("sub/m.md").unwrap();
        for side in [&a, &b, &a] {
            side.sync();
        }
        assert_eq!((a.get("sub/m.md"), b.get("sub/m.md")), (text.clone(), text));
    }
}

/// The server has lost a part of the picture, so only this folder had it.
#[test]
fn a_file_that_the_server_lost_does_not_come_back_with_its_folder() {
    let world = World::new();
    let [a, _b] = sub_goes(&world);
    world.server.store(BTreeMap::clear);
    side(&world, "c", NEVER).sync();
    a.sync();
    let nothing = ProblemKind::FolderGone(ServerHas::Nothing);
    let all = kinds(&a);
    let of_picture: Vec<_> = all.iter().filter(|it| it.1 == "sub/p.jpg").collect();
    assert!(
        of_picture.contains(&&(nothing, "sub/p.jpg".into())),
        "{all:?}"
    );
    assert!(
        !of_picture
            .iter()
            .any(|it| it.0 == ProblemKind::FolderGone(ServerHas::Latest))
    );
}

/// The sync learns it only when it sends the record again, and then the report says one thing.
#[test]
fn a_file_that_a_restore_took_is_named_once_when_its_folder_is_gone() {
    let world = World::new();
    bellhop_sync::testing::fs::set_rest(Duration::ZERO);
    let [a, _b] = two(&world, NEVER);
    let copy = world.server.backup();
    a.put("sub/p.jpg", "sun");
    a.sync();
    a.sync();
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    world.server.restore(copy);
    world.server.store(BTreeMap::clear);
    for _ in 0..2 {
        a.sync();
        let all = kinds(&a);
        let is_it = |it: &&(ProblemKind, String)| {
            matches!(it.0, ProblemKind::FolderGone(_)) && it.1 == "sub/p.jpg"
        };
        let of_picture: Vec<_> = all.iter().filter(is_it).map(|it| it.0.clone()).collect();
        assert_eq!(
            of_picture,
            [ProblemKind::FolderGone(ServerHas::Nothing)],
            "{all:?}"
        );
    }
}

/// The other device had to send the record without its file, because its folder is gone too.
#[test]
fn a_record_that_is_on_the_server_without_its_file_does_not_come_back() {
    let world = World::new();
    bellhop_sync::testing::fs::set_rest(Duration::ZERO);
    let [a, b] = two(&world, NEVER);
    let copy = world.server.backup();
    a.put("sub/p.jpg", "sun");
    for side in [&a, &a, &b, &b, &a] {
        side.sync();
    }
    for side in [&a, &b] {
        fs::rename(side.at("sub"), side.at(".away")).unwrap();
    }
    world.server.restore(copy);
    world.server.store(BTreeMap::clear);
    for side in [&b, &a] {
        side.sync();
        let nothing = ProblemKind::FolderGone(ServerHas::Nothing);
        let all = kinds(side);
        assert!(all.contains(&(nothing, "sub/p.jpg".into())), "{all:?}");
    }
}

/// The restored rows say nothing about the newer picture, and the file store can have kept it or not.
/// So the kind promises nothing, and the answer to `bring_back` says it.
#[test]
fn a_file_that_no_restored_row_names_is_not_promised() {
    for is_kept in [true, false] {
        let world = World::new();
        bellhop_sync::testing::fs::set_rest(Duration::ZERO);
        let [a, _b] = two(&world, NEVER);
        a.put("sub/p.jpg", "sun");
        a.sync();
        a.sync();
        let copy = world.server.backup();
        let mut old = Vec::new();
        world
            .server
            .store(|parts| old.extend(parts.keys().cloned()));
        a.put("sub/p.jpg", "moon");
        a.sync();
        a.sync();
        fs::rename(a.at("sub"), a.at(".away")).unwrap();
        world.server.restore(copy);
        if !is_kept {
            world
                .server
                .store(|parts| parts.retain(|key, _| old.contains(key)));
        }
        let of_picture = || -> BTreeSet<String> {
            let all = kinds(&a).into_iter().filter(|it| it.1 == "sub/p.jpg");
            all.map(|it| format!("{:?}", it.0)).collect()
        };
        let lost = "Failed(\"the server does not have this file\")".to_owned();
        a.sync();
        let unknown = "Failed(\"its folder is not there\")".to_owned();
        assert_eq!(of_picture(), [unknown].into());
        a.files.bring_back("sub/p.jpg").unwrap();
        a.sync();
        a.sync();
        let moon = is_kept.then(|| "moon".to_owned());
        assert_eq!(a.get("sub/p.jpg"), moon);
        assert_eq!(
            of_picture(),
            if is_kept {
                BTreeSet::new()
            } else {
                [lost].into()
            }
        );
    }
}

/// Two pictures changed places, so the older rows name each file under the other name. The file
/// counts as lost, and this device finds its part when it is there again.
#[test]
fn a_part_that_came_back_is_found_while_its_folder_is_gone() {
    let world = World::new();
    bellhop_sync::testing::fs::set_rest(Duration::ZERO);
    let [a, _b] = two(&world, NEVER);
    let put = |p, q| {
        a.put("sub/p.jpg", p);
        a.put("sub/q.jpg", q);
        for _ in 0..3 {
            a.sync();
        }
    };
    put("sun", "moon");
    let copy = world.server.backup();
    put("moon", "sun");
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    world.server.restore(copy);
    let mut parts = BTreeMap::new();
    world.server.store(|it| parts = std::mem::take(it));
    side(&world, "c", NEVER).sync();
    let is_lost = || {
        let report = a.sync();
        report.failed.iter().filter(|it| it.is_lost_file()).count()
    };
    assert_eq!(is_lost(), 2);
    world.server.store(|it| *it = parts);
    a.sync();
    assert_eq!(is_lost(), 0);
}

/// Two names had one file. Only the new one of the first name is still on the server, or the
/// first name is deleted.
#[test]
fn a_newer_version_comes_back_when_only_its_old_file_is_lost() {
    for is_deleted in [false, true] {
        let world = World::new();
        bellhop_sync::testing::fs::set_rest(Duration::ZERO);
        let [a, b] = two(&world, NEVER);
        for name in ["sub/p.jpg", "sub/q.jpg"] {
            a.put(name, "sun");
            for side in [&a, &a, &b, &b, &a] {
                side.sync();
            }
        }
        let named: BTreeSet<_> = world.server.named().into_iter().collect();
        assert_eq!(named.len(), 1);
        let mut old = Vec::new();
        world
            .server
            .store(|parts| old.extend(parts.keys().cloned()));
        if is_deleted {
            b.remove("sub/p.jpg");
            b.files.mark_deleted("sub/p.jpg").unwrap();
        } else {
            b.put("sub/p.jpg", "moon");
        }
        b.sync();
        b.sync();
        world
            .server
            .store(|parts| parts.retain(|key, _| !old.contains(key)));
        fs::rename(a.at("sub"), a.at(".away")).unwrap();
        side(&world, "c", NEVER).sync();
        a.sync();
        let all: BTreeMap<_, _> = kinds(&a)
            .into_iter()
            .map(|(kind, name)| (name, kind))
            .collect();
        let latest = (!is_deleted).then_some(ProblemKind::FolderGone(ServerHas::Latest));
        assert_eq!(all.get("sub/p.jpg"), latest.as_ref(), "{all:?}");
    }
}

/// Nobody here can say what the server has, so there is nothing to offer yet.
#[test]
fn a_newer_version_that_is_too_large_is_not_offered() {
    let world = World::new();
    let [mut a, b] = two(&world, NEVER);
    a.device.config.max_record_bytes = 10_000;
    a.device.restart();
    a.restart();
    b.put("sub/m.md", &"x".repeat(20_000));
    b.sync();
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    let why = "its folder is not there";
    assert_eq!(a.sync().too_large, 1);
    assert_eq!(failed(&a.sync()), [("sub/m.md", why)]);
    let kinds: Vec<_> = (a.device.bellhop.status().problems().into_iter())
        .map(|it| it.kind)
        .collect();
    assert_eq!(
        kinds,
        [ProblemKind::Failed(why.into()), ProblemKind::TooLarge(1)]
    );
}

/// An app can have the same words for something else, and then its reason always reaches it.
#[test]
fn only_bellhop_says_that_a_folder_is_gone() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    let why = "its folder is not there";
    *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some(why.into())));
    a.sync();
    b.remove("n.md");
    b.files.mark_deleted("n.md").unwrap();
    b.sync();
    a.files.bring_back("n.md").unwrap();
    a.sync();
    assert_eq!(
        kinds(&a),
        [(ProblemKind::Failed(why.into()), "n.md".into())]
    );
    assert_eq!(a.get("n.md").unwrap(), "milk");
}

/// Another folder has its place: from a sync that brings a file for it, or one behind a link.
#[test]
fn a_new_folder_in_the_place_of_the_old_one_deletes_nothing() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    let waits = [("sub/m.md", "its folder is not there")];
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    b.put("sub/o.md", "eggs");
    b.sync();
    assert_eq!(failed(&a.sync()), waits);
    assert_eq!(a.get("sub/o.md").unwrap(), "eggs");
    assert_eq!(failed(&a.sync()), waits);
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
    a.files.mark_deleted("sub/m.md").unwrap();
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
        (None, "its file is there, and is no record now"),
        (Some("two files have this id"), "two files have this id"),
        (Some(""), ""),
        // Your app cannot tell any more which record it is.
        (None, "its file is there, and is no record now"),
    ] {
        *a.disk.odd.lock().unwrap() = Some(("n.md".into(), problem.map(str::to_owned)));
        a.put("o.md", why);
        let report = a.sync();
        assert_eq!(failed(&report), [("n.md", why)]);
        let kind = match problem {
            None => ProblemKind::NotARecord,
            Some(_) => ProblemKind::Failed(why.into()),
        };
        let shown = report.problems().remove(0);
        assert_eq!(shown.kind, kind);
        assert_eq!(shown.sentence, format!("This does not sync now: {why}."));
        assert_eq!(shown.path, Some(a.at("n.md")));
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

/// A file that nobody can parse has no title, so an app shows where it is.
#[test]
fn a_problem_says_where_its_file_is() {
    let world = World::new();
    let [mut a, _b] = two(&world, NEVER);
    let paths = |a: &Side| {
        a.sync();
        let problems = a.device.bellhop.status().problems();
        let failed = a.device.bellhop.status().report.unwrap().failed.clone();
        let paths: Vec<_> = failed.into_iter().map(|it| it.path.unwrap()).collect();
        let shown: Vec<_> = problems.into_iter().map(|it| it.path.unwrap()).collect();
        assert_eq!(paths, shown);
        paths
    };
    *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some("no".into())));
    assert_eq!(paths(&a), [a.at("n.md")]);
    // It is nowhere, and the app has just started.
    *a.disk.odd.lock().unwrap() = None;
    a.sync();
    let place = a.at("sub/m.md");
    fs::rename(a.at("sub"), a.at(".away")).unwrap();
    a.restart();
    assert_eq!(paths(&a), [place]);
}

/// Such as after a copy in a file manager, when the name of a record stands in its file.
#[test]
fn of_two_files_with_one_name_the_one_with_the_problem_is_named() {
    for (name, odd) in [("n.md", "sub/m.md"), ("sub/m.md", "n.md")] {
        let world = World::new();
        let [a, _b] = two(&world, NEVER);
        (a.disk.places.lock().unwrap()).insert(name.into(), odd.into());
        *a.disk.odd.lock().unwrap() = Some((odd.into(), Some("a copy".into())));
        let report = a.sync();
        let failed = report.failed.iter().find(|it| it.reason == "a copy");
        assert_eq!(failed.unwrap().path, Some(a.at(odd)));
    }
}

/// The next sync finds the right text and writes nothing, so it does not say it either.
#[test]
fn a_write_that_fails_after_it_changed_the_file_counts_as_changed() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    b.put("n.md", "beer");
    b.sync();
    a.disk.fails.store(true, Ordering::Relaxed);
    a.sync();
    assert_eq!(a.get("n.md").as_deref(), Some("beer"));
    let changed = a.device.bellhop.status().changed;
    let names: Vec<_> = changed.iter().map(|it| &*it.name).collect();
    assert_eq!(names, ["n.md"]);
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

/// The app finds an edit when it is about to delete the file.
#[test]
fn a_file_waits_after_a_deletion_that_the_app_refused() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    let file = a.at("n.md");
    let edit = move || fs::write(file, "beer").unwrap();
    *a.disk.before_apply.lock().unwrap() = Some(Box::new(edit));
    let milk = ContentHash::of(b"milk");
    let applied = a.files.apply_delete("n.md", milk).unwrap();
    assert_eq!(applied, ApplyOutcome::ChangedLocally);
    a.remove("n.md");
    assert!(matches!(a.state("n.md"), Some(RecordState::Blocked(_))));
}

#[test]
fn a_write_ends_an_old_deletion() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    a.remove("n.md");
    a.files.mark_deleted("n.md").unwrap();
    assert_eq!(a.state("n.md"), Some(RecordState::Deleted));
    a.files.apply_write("n.md", b"bread", None).unwrap();
    a.remove("n.md");
    assert!(matches!(a.state("n.md"), Some(RecordState::Blocked(_))));
}

/// Else a record whose folder went with it would wait for ever.
#[test]
fn a_deletion_from_another_device_leaves_no_row() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    let old = ContentHash::of(b"bread");
    let applied = a.files.apply_delete("sub/m.md", old).unwrap();
    assert_eq!(applied, ApplyOutcome::Applied);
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
            a.files.mark_deleted("sub/m.md").unwrap();
        }
        a.put("sub/m.md", "bread");
        let (home, files) = (a.home.path().to_owned(), a.files.clone());
        *a.disk.after_read.lock().unwrap() = Some(Box::new(move || {
            fs::remove_dir_all(home.join("sub")).unwrap();
            files.mark_deleted("sub/m.md").unwrap();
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
    let since = std::time::Instant::now();
    a.put("n.md", "eggs");
    assert!(reads() > 0);
    // On a busy computer, the second look can come too late for that.
    assert!(reads() > 0 || since.elapsed() > Duration::from_secs(2));
    std::thread::sleep(Duration::from_millis(2100));
    reads();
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
        let report = a.sync();
        let left_out: BTreeSet<_> = names(&report.no_room).into_iter().collect();
        assert_eq!(
            left_out.into_iter().collect::<Vec<_>>(),
            ["n.md", "photo.md"]
        );
        b.sync();
        assert_eq!(b.get("sub/m.md").unwrap(), "eggs");
        assert_eq!(b.get("n.md").unwrap(), "milk");
        assert_eq!(b.get("photo.md"), None);
        assert!(a.get("n.md") == Some(large.clone()) && a.get("photo.md").is_some());
    }
    a.put("photo.md", "small");
    assert_eq!(names(&a.sync().no_room), ["n.md"]);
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
    a.files.mark_deleted("n.md").unwrap();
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
    a.files.mark_deleted("n.md").unwrap();
    a.put("n.md", "bread");
    *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some("no".into())));
    assert!(waits(&a));
    a.remove("n.md");
    a.missing_time = Duration::ZERO;
    a.restart();
    assert_eq!(a.state("n.md"), None);
}

/// An editor puts a new version there at the moment of the look.
#[test]
fn a_file_that_goes_during_a_look_ends_an_old_deletion() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.remove("n.md");
    a.files.mark_deleted("n.md").unwrap();
    a.put("n.md", "bread");
    let file = a.at("n.md");
    let goes = move || fs::remove_file(file).unwrap();
    *a.disk.after_scan.lock().unwrap() = Some(Box::new(goes));
    a.sync();
    a.sync();
    b.sync();
    assert_eq!(b.get("n.md").unwrap(), "milk");
}

/// Your user takes a deletion back while the server does not answer. Later, another program takes
/// the file away for a moment. Nobody has deleted it then.
#[test]
fn a_file_that_is_back_ends_an_old_deletion_without_the_server() {
    for text in ["milk", "milk, eggs"] {
        let world = World::new();
        let [a, b] = two(&world, NEVER);
        a.remove("n.md");
        a.files.mark_deleted("n.md").unwrap();
        a.put("n.md", text);
        (a.device.link.faults.lock().unwrap()).push_back(Fault::LostRequest);
        a.try_sync(&CancelToken::new()).unwrap_err();
        fs::rename(a.at("n.md"), a.at(".away")).unwrap();
        a.sync();
        b.sync();
        assert_eq!(b.get("n.md").unwrap(), "milk");
        fs::rename(a.at(".away"), a.at("n.md")).unwrap();
        a.sync();
        b.sync();
        assert_eq!(b.get("n.md").unwrap(), text);
    }
}

/// The deletion is on its way already, so the other device gets it. The file is there again as
/// soon as it is back here.
#[test]
fn a_deletion_that_is_on_its_way_does_not_stop_for_a_file_that_is_back() {
    for fault in [Fault::LostRequest, Fault::LostReply] {
        let world = World::new();
        let [a, b] = two(&world, NEVER);
        a.remove("n.md");
        a.files.mark_deleted("n.md").unwrap();
        let fails = |faults: &[Fault]| {
            *a.device.link.faults.lock().unwrap() = faults.iter().copied().collect();
            a.try_sync(&CancelToken::new()).unwrap_err();
            a.device.link.faults.lock().unwrap().clear();
        };
        // The third request has the deletion.
        fails(&[Fault::None, Fault::None, fault]);
        a.put("n.md", "milk");
        fails(&[Fault::LostRequest]);
        fs::rename(a.at("n.md"), a.at(".away")).unwrap();
        a.sync();
        b.sync();
        assert_eq!((b.get("n.md"), b.backups()), (None, vec!["milk".into()]));
        fs::rename(a.at(".away"), a.at("n.md")).unwrap();
        a.sync();
        b.sync();
        assert_eq!(a.get("n.md").unwrap(), "milk");
        assert_eq!(b.get("n.md").unwrap(), "milk");
    }
}

/// Nobody waits for a look at a large folder.
#[test]
fn a_sync_that_is_cancelled_looks_at_no_folder() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    let cancel = CancelToken::new();
    cancel.cancel();
    a.disk.scans.store(0, Ordering::Relaxed);
    a.try_sync(&cancel).unwrap_err();
    assert_eq!(a.disk.scans.load(Ordering::Relaxed), 0);
}

/// Then one look at the folder is enough, also when a record was deleted long ago. What comes and
/// what goes out needs a look after the answer.
#[test]
fn a_sync_looks_once_when_there_is_nothing_to_do() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    let looks = || {
        // It counts down.
        a.disk.scans.store(100, Ordering::Relaxed);
        assert_eq!(failed(&a.sync()), []);
        100 - a.disk.scans.load(Ordering::Relaxed)
    };
    assert_eq!((looks(), looks()), (1, 1));
    a.put("n.md", "beer");
    assert_eq!((looks(), looks()), (2, 1));
    b.sync();
    b.put("n.md", "milk");
    b.sync();
    assert_eq!((looks(), looks()), (3, 1));
    a.remove("n.md");
    a.files.mark_deleted("n.md").unwrap();
    assert_eq!((looks(), looks()), (2, 1));
    let (m, files) = (a.at("sub/m.md"), a.files.clone());
    *a.device.link.before_state.lock().unwrap() = Some(Box::new(move || {
        fs::remove_file(m).unwrap();
        files.mark_deleted("sub/m.md").unwrap();
    }));
    assert_eq!((looks(), looks()), (2, 1));
}

/// While the server is asked, your user changes something. An edit in the file is for the next
/// sync, unless this one looks again. A call of your app counts at once.
#[test]
fn a_change_after_the_first_look_is_not_lost() {
    for (is_busy, change) in (0..8).map(|it| (it > 3, it % 4)) {
        let case = format!("{is_busy} {change}");
        let world = World::new();
        let [a, b] = two(&world, NEVER);
        a.put("other.md", "tea");
        a.put("p.md", "bread");
        a.sync();
        b.sync();
        assert_eq!(failed(&a.sync()), []);
        if is_busy {
            a.put("other.md", "coffee");
        }
        let (n, away, files) = (a.at("n.md"), a.at(".away"), a.files.clone());
        *a.device.link.before_state.lock().unwrap() = Some(Box::new(move || match change {
            0 => fs::write(n, "beer").unwrap(),
            1 => fs::write(n.with_file_name("new.md"), "beer").unwrap(),
            2 => fs::rename(n, away).unwrap(),
            _ => {
                fs::remove_file(n).unwrap();
                files.mark_deleted("n.md").unwrap();
            }
        }));
        let old = b.get("n.md");
        a.sync();
        b.sync();
        let now = || (b.get("n.md"), b.get("new.md"));
        let beer = || Some("beer".to_owned());
        let expected = match change {
            0 => (beer(), None),
            1 => (old.clone(), beer()),
            // It is only away.
            2 => (old.clone(), None),
            _ => (None, None),
        };
        let at_once = is_busy || change > 1;
        assert_eq!(
            now(),
            if at_once {
                expected.clone()
            } else {
                (old, None)
            },
            "{case}"
        );
        a.sync();
        b.sync();
        assert_eq!(now(), expected, "{case}");
        assert_eq!(
            b.get("other.md").unwrap(),
            if is_busy { "coffee" } else { "tea" }
        );
    }
}

/// Bellhop has to know the text that went out, or the deletion would count as an accident.
#[test]
fn a_file_that_changes_during_its_sync_can_be_deleted_afterwards() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.put("n.md", "beer");
    let n = a.at("n.md");
    let edit = move || fs::write(n, "coffee").unwrap();
    *a.device.link.before_state.lock().unwrap() = Some(Box::new(edit));
    a.sync();
    b.sync();
    assert_eq!(b.get("n.md").unwrap(), "coffee");
    a.remove("n.md");
    a.state("n.md");
    time_passes(&a, NEVER);
    a.sync();
    b.sync();
    assert_eq!((a.get("n.md"), b.get("n.md")), (None, None));
}

/// The drive goes away while the server is asked, and another folder has its place. Only your
/// app's `scan` can tell.
#[test]
fn an_exchanged_folder_sends_nothing_and_gets_nothing() {
    for is_edit in [true, false] {
        let world = World::new();
        let [a, b] = two(&world, NEVER);
        if is_edit {
            a.put("n.md", "beer");
        } else {
            // Nobody could read it, so it is no deletion, and comes back when its time is over.
            *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some("no".into())));
            a.state("n.md");
            *a.disk.odd.lock().unwrap() = None;
            a.remove("n.md");
            a.state("n.md");
            time_passes(&a, NEVER);
        }
        let folder = a.at("");
        let elsewhere = tempfile::tempdir().unwrap();
        let away = elsewhere.path().join("away");
        *a.device.link.before_state.lock().unwrap() = Some(Box::new(move || {
            fs::rename(&folder, away).unwrap();
            fs::create_dir(&folder).unwrap();
            fs::write(
                folder.join(if is_edit { "n.md" } else { "x.md" }),
                "strange",
            )
            .unwrap();
        }));
        let old = b.get("n.md");
        assert!(a.try_sync(&CancelToken::new()).is_err());
        assert_eq!(a.get("n.md").is_some(), is_edit);
        b.sync();
        assert_eq!(b.get("n.md"), old);
    }
}

/// The first look still sees the deletion, and the file is back before anything goes out.
#[test]
fn a_file_that_is_back_after_the_first_look_is_deleted_nowhere() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    let text = a.get("n.md");
    fs::rename(a.at("n.md"), a.at(".away")).unwrap();
    a.files.mark_deleted("n.md").unwrap();
    let (from, to) = (a.at(".away"), a.at("n.md"));
    let comes = move || fs::rename(from, to).unwrap();
    *a.device.link.before_state.lock().unwrap() = Some(Box::new(comes));
    a.sync();
    b.sync();
    assert_eq!((a.get("n.md"), b.get("n.md")), (text.clone(), text));
    assert_eq!(b.backups(), Vec::<String>::new());
}

/// The first look sees too many deletions, or a file with a problem. After the answer all is well.
#[test]
fn the_report_says_nothing_from_a_look_before_the_answer() {
    for is_gone in [true, false] {
        let world = World::new();
        let [mut a, _b] = two(&world, NEVER);
        a.device.config.delete_pause_percent = 50;
        a.device.restart();
        a.restart();
        let happens: Hook = if is_gone {
            let all = ["n.md", "sub/m.md"].map(|name| (a.at(name), fs::read(a.at(name)).unwrap()));
            for name in ["n.md", "sub/m.md"] {
                fs::remove_file(a.at(name)).unwrap();
                a.files.mark_deleted(name).unwrap();
            }
            Box::new(move || all.iter().for_each(|it| fs::write(&it.0, &it.1).unwrap()))
        } else {
            *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some("no".into())));
            // Else the first look would find something new, and count for nothing.
            a.state("n.md");
            let disk = a.disk.clone();
            Box::new(move || *disk.odd.lock().unwrap() = None)
        };
        *a.device.link.before_state.lock().unwrap() = Some(happens);
        let report = a.sync().0;
        assert_eq!(
            (report.paused.len(), report.failed.len()),
            (0, 0),
            "{is_gone}"
        );
    }
}

/// The limit of that: no sync begins while the file is back.
#[test]
fn a_file_that_no_sync_saw_come_back_is_deleted_when_it_goes_again() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.remove("n.md");
    a.files.mark_deleted("n.md").unwrap();
    a.put("n.md", "milk");
    a.remove("n.md");
    a.sync();
    b.sync();
    assert_eq!(b.get("n.md"), None);
    assert!(b.backups().iter().any(|it| it.contains("milk")));
}

/// The other limit: a disk that is full just then lets the first look note nothing.
#[test]
fn a_first_look_that_fails_does_not_end_an_old_deletion() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.remove("n.md");
    a.files.mark_deleted("n.md").unwrap();
    a.put("n.md", "milk");
    a.disk.scans.store(0, Ordering::Relaxed);
    let (from, to) = (a.at("n.md"), a.at(".away"));
    let goes = move || fs::rename(from, to).unwrap();
    *a.device.link.before_state.lock().unwrap() = Some(Box::new(goes));
    a.sync();
    assert!(a.at(".away").exists());
    b.sync();
    assert_eq!(b.get("n.md"), None);
    assert!(b.backups().iter().any(|it| it.contains("milk")));
    // It is a record again as soon as it is back.
    fs::rename(a.at(".away"), a.at("n.md")).unwrap();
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

/// The sync ends before its third look. Then no look has found the file.
#[test]
fn a_file_that_a_sync_has_just_written_waits() {
    let world = World::new();
    let [mut a, b] = two(&world, NEVER);
    b.put("new.md", "milk");
    b.sync();
    a.disk.scans.store(2, Ordering::Relaxed);
    assert!(a.try_sync(&CancelToken::new()).is_err());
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
    a.disk.scans.store(2, Ordering::Relaxed);
    assert!(a.try_sync(&CancelToken::new()).is_err());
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
    fs::rename(a.at(".away"), a.at("n.md")).unwrap();
    std::thread::sleep(time);
    *a.disk.after_scan.lock().unwrap() = Some(Box::new(goes));
    for _ in 0..2 {
        assert_eq!(a.state("n.md"), Some(there("milk")));
    }
}

/// Your app holds one of them, such as while your user decides about it.
#[test]
fn each_file_has_its_own_time_to_be_away() {
    let world = World::new();
    let time = Duration::from_secs(300);
    let [a, _b] = two(&world, time);
    a.put("sub/m.md", "bread");
    a.put("here.md", "tea");
    a.sync();
    let hold = |time| (a.disk.held.lock().unwrap()).insert("sub/m.md".into(), time);
    hold(time * 10);
    a.remove("n.md");
    fs::remove_file(a.at("sub/m.md")).unwrap();
    a.disk.asked.lock().unwrap().clear();
    let state = |name| a.state(name).unwrap();
    assert_eq!(
        (state("n.md"), state("sub/m.md")),
        (there("milk"), there("bread"))
    );
    // It asks only for those that it does not find.
    let asked: BTreeSet<_> = a.disk.asked.lock().unwrap().iter().cloned().collect();
    assert_eq!(asked, ["n.md", "sub/m.md"].map(Into::into).into());
    time_passes(&a, time * 2);
    assert_eq!(
        (state("n.md"), state("sub/m.md")),
        (RecordState::Deleted, there("bread"))
    );
    // The time has run since the first look that did not find it.
    hold(time * 2);
    a.disk.asked.lock().unwrap().clear();
    assert_eq!(state("sub/m.md"), RecordState::Deleted);
    // Nobody asks for one that is deleted already.
    assert_eq!(*a.disk.asked.lock().unwrap(), ["sub/m.md"]);
}

/// Your user deletes it after your app has made its list, or the list comes from an old index.
#[test]
fn a_listed_file_that_is_gone_counts_as_missing() {
    let world = World::new();
    let time = Duration::from_secs(300);
    let [a, b] = two(&world, time);
    let file = a.at("n.md");
    let goes = move || fs::remove_file(file).unwrap();
    *a.disk.after_scan.lock().unwrap() = Some(Box::new(goes));
    assert_eq!(failed(&a.sync()), []);
    assert_eq!(a.state("n.md"), Some(there("milk")));
    bellhop_sync::testing::time_passes(&a.files, time);
    a.sync();
    b.sync();
    assert_eq!((a.get("n.md"), b.get("n.md")), (None, None));
}

/// The wait begins once the list is right, also when it is no wait at all.
#[test]
fn an_old_list_ends_no_deletion() {
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    a.remove("n.md");
    let old = FoundFile::new("n.md", a.at("n.md"));
    *a.disk.old_list.lock().unwrap() = vec![old];
    assert_eq!(failed(&a.sync()), []);
    assert_eq!(a.state("n.md"), Some(there("milk")));
    a.disk.old_list.lock().unwrap().clear();
    a.sync();
    b.sync();
    assert_eq!((a.get("n.md"), b.get("n.md")), (None, None));
}

/// Then something else than a deletion can be the reason.
#[test]
fn a_listed_file_that_is_gone_from_a_new_place_or_has_a_problem_is_not_deleted() {
    for has_problem in [false, true] {
        let world = World::new();
        let time = Duration::from_secs(300);
        let [a, _b] = two(&world, time);
        let gone = if has_problem {
            *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some("no".into())));
            a.at("n.md")
        } else {
            fs::create_dir(a.at("other")).unwrap();
            fs::rename(a.at("n.md"), a.at("other/n.md")).unwrap();
            let place = ("n.md".into(), "other/n.md".into());
            a.disk.places.lock().unwrap().extend([place]);
            a.at("other")
        };
        let away = a.at(".away");
        let goes = move || fs::rename(gone, away).unwrap();
        *a.disk.after_scan.lock().unwrap() = Some(Box::new(goes));
        let state = a.state("n.md");
        assert!(matches!(state, Some(RecordState::Blocked(_))), "{state:?}");
        assert!(matches!(a.state("n.md"), Some(RecordState::Blocked(_))));
        bellhop_sync::testing::time_passes(&a.files, time);
        assert_eq!(a.state("n.md"), None);
    }
}

/// It came back and went again between two looks, and only the sync has seen it.
#[test]
fn a_file_that_a_sync_reads_or_writes_begins_a_new_wait() {
    let world = World::new();
    let time = Duration::from_secs(300);
    let [a, _b] = two(&world, time);
    let (old, new) = (ContentHash::of(b"milk"), b"beer");
    let read = || assert!(a.files.read("n.md").unwrap().is_some());
    let write = || {
        let applied = a.files.apply_write("n.md", new, Some(old)).unwrap();
        assert_eq!(applied, ApplyOutcome::Applied);
    };
    for sees in [&read as &dyn Fn(), &write] {
        fs::rename(a.at("n.md"), a.at(".away")).unwrap();
        assert_eq!(a.state("n.md"), Some(there("milk")));
        fs::rename(a.at(".away"), a.at("n.md")).unwrap();
        sees();
        fs::rename(a.at("n.md"), a.at(".away")).unwrap();
        bellhop_sync::testing::time_passes(&a.files, time);
        let state = a.state("n.md");
        assert!(!matches!(state, None | Some(RecordState::Deleted)));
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
    b.files.mark_deleted("n.md").unwrap();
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

/// The app stops right after the write, and then loses the file.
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
}

/// Until a look has read the file again, nobody knows that it still has the old text.
#[test]
fn a_text_that_another_device_sets_back_comes_here_too() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    b.put("n.md", "beer");
    b.sync();
    a.disk.scans.store(2, Ordering::Relaxed);
    assert!(a.try_sync(&CancelToken::new()).is_err());
    a.disk.scans.store(usize::MAX, Ordering::Relaxed);
    assert_eq!(a.get("n.md").unwrap(), "beer");
    fs::rename(a.at("n.md"), a.at(".away")).unwrap();
    b.put("n.md", "milk");
    b.sync();
    a.sync();
    fs::rename(a.at(".away"), a.at("n.md")).unwrap();
    for side in [&a, &b] {
        side.sync();
        assert_eq!(side.get("n.md").unwrap(), "milk");
    }
}

/// The same when a sync has read an edit that no look has seen.
#[test]
fn a_file_that_changed_since_the_look_is_not_the_old_one() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    assert_eq!(a.state("n.md"), Some(there("milk")));
    a.put("n.md", "beer");
    a.files.read("n.md").unwrap();
    a.remove("n.md");
    assert!(matches!(a.state("n.md"), Some(RecordState::Blocked(_))));
}

/// An edit came after the look, so the look says nothing about the file any more.
#[test]
fn a_backup_has_the_name_of_the_file_and_not_of_the_record() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    let mut places = a.disk.places.lock().unwrap();
    places.insert("42".into(), "n.md".into());
    drop(places);
    assert_eq!(a.state("42"), Some(there("milk")));
    a.put("n.md", "beer");
    a.files.read("42").unwrap();
    let beer = ContentHash::of(b"beer");
    // Two files have this record now, and nobody knows which one goes.
    *a.disk.odd.lock().unwrap() = Some(("42".into(), Some("two files".into())));
    assert!(a.files.apply_delete("42", beer).is_err());
    assert_eq!(a.get("n.md").as_deref(), Some("beer"));
    *a.disk.odd.lock().unwrap() = None;
    a.files.apply_delete("42", beer).unwrap();
    let notes = a.at(".bellhop/backups/notes");
    let folder = fs::read_dir(notes).unwrap().next().unwrap().unwrap();
    assert_eq!(
        fs::read_to_string(folder.path().join("n.md")).unwrap(),
        "beer"
    );
}

/// The guide names this limit: a file that no look has found can come back over the text of another
/// device. A call of `list` before the first sync is enough of a look.
#[test]
fn a_file_that_a_look_has_found_does_not_come_back_over_another_text() {
    for is_found in [true, false] {
        let world = World::new();
        let [a, b] = ["a", "b"].map(|name| side(&world, name, NEVER));
        a.put("n.md", "beer");
        a.sync();
        b.put("n.md", "milk");
        if is_found {
            b.files.list().unwrap();
        }
        b.remove("n.md");
        b.sync();
        // The other program ends its write.
        b.put("n.md", "milk");
        for side in [&b, &a, &b] {
            side.sync();
        }
        let texts: String = b.all().into_iter().map(|it| it.1).collect();
        assert!(texts.contains("milk"));
        assert_eq!(texts.contains("beer"), is_found);
        // The other device has a backup, because it uses `synced_folder()` too.
        assert_eq!(a.backups(), ["beer"]);
    }
}

/// It was away before that, for so long that the sync writes it again.
#[test]
fn a_file_that_a_sync_has_written_waits_from_then_on() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    // Nobody can read it, so it is no deletion later.
    *a.disk.odd.lock().unwrap() = Some(("n.md".into(), Some("no".into())));
    a.files.list().unwrap();
    *a.disk.odd.lock().unwrap() = None;
    a.remove("n.md");
    a.files.list().unwrap();
    time_passes(&a, NEVER);
    let (from, to) = (a.at("n.md"), a.at(".away"));
    let goes = move || fs::rename(from, to).unwrap();
    *a.disk.after_apply.lock().unwrap() = Some(Box::new(goes));
    a.sync();
    assert!(a.at(".away").exists());
    assert!(matches!(a.state("n.md"), Some(RecordState::Blocked(_))));
}

/// Else the backup has the edit, and the text that comes back after it goes without one.
#[test]
fn a_backup_has_the_text_that_goes() {
    let world = World::new();
    let [_a, b] = two(&world, NEVER);
    let milk = ContentHash::of(b"milk");
    b.put("n.md", "beer");
    let file = b.at("n.md");
    let comes_back = move || fs::write(file, "milk").unwrap();
    *b.disk.after_read.lock().unwrap() = Some(Box::new(comes_back));
    let applied = (b.files).apply_write("n.md", b"bread", Some(milk)).unwrap();
    assert_eq!(applied, ApplyOutcome::ChangedLocally);
    assert_eq!(b.get("n.md").as_deref(), Some("milk"));
    assert!(b.backups().is_empty());
}

/// The disk can fail when the file is already there.
#[test]
fn a_file_that_the_app_wrote_before_an_error_waits() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    b.put("new.md", "milk");
    b.sync();
    a.disk.fails.store(true, Ordering::Relaxed);
    // Before any look can find it.
    let (from, to) = (a.at("new.md"), a.at(".away"));
    let goes = move || fs::rename(from, to).unwrap();
    *a.disk.after_apply.lock().unwrap() = Some(Box::new(goes));
    assert!(a.sync().failed.iter().any(|it| it.record.name == "new.md"));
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
}

/// Nobody has read it in the new folder, and in the old one it is gone.
#[test]
fn a_file_that_moved_and_cannot_be_read_is_not_deleted() {
    let world = World::new();
    let time = Duration::from_secs(300);
    let [a, b] = two(&world, time);
    fs::create_dir(a.at("other")).unwrap();
    fs::rename(a.at("n.md"), a.at("other/n.md")).unwrap();
    let place = ("n.md".into(), "other/n.md".into());
    a.disk.places.lock().unwrap().extend([place]);
    let has = |problem| *a.disk.odd.lock().unwrap() = Some(("n.md".into(), problem));
    has(Some("no".to_owned()));
    a.sync();
    // Your app cannot tell any more which record it is, and no second file comes beside it.
    has(None);
    a.sync();
    bellhop_sync::testing::time_passes(&a.files, time);
    let why = RecordState::Blocked("its file is there, and is no record now".into());
    assert_eq!(a.state("n.md"), Some(why));
    has(Some("no".to_owned()));
    a.sync();
    fs::rename(a.at("other"), a.at(".away")).unwrap();
    a.sync();
    bellhop_sync::testing::time_passes(&a.files, time);
    assert_eq!(a.state("n.md"), None);
    a.sync();
    b.sync();
    assert_eq!(b.get("n.md").unwrap(), "milk");
}

/// It is there when the look asks for the folder, and gone when it asks for the file.
#[test]
fn a_folder_that_goes_between_two_questions_deletes_nothing() {
    let world = World::new();
    let [a, _b] = two(&world, Duration::ZERO);
    let (sub, away) = (a.at("sub"), a.at(".away"));
    fs::rename(&sub, &away).unwrap();
    let (to, from) = (sub.clone(), away.clone());
    let comes = move || fs::rename(from, to).unwrap();
    let goes = move || fs::rename(sub, away).unwrap();
    // The first two are for the other file.
    let plan: Vec<Option<Hook>> = vec![None, None, Some(Box::new(comes)), Some(Box::new(goes))];
    bellhop_sync::testing::fs::plan(plan);
    assert!(matches!(a.state("sub/m.md"), Some(RecordState::Blocked(_))));
    assert!(!a.at("sub").exists());
}

#[test]
fn what_another_device_replaces_or_deletes_is_backed_up_first() {
    let world = World::new();
    let [a, b] = two(&world, NEVER);
    a.put("n.md", "beer");
    a.sync();
    a.remove("sub/m.md");
    a.files.mark_deleted("sub/m.md").unwrap();
    a.sync();
    // Where they go, something else is.
    let backups = b.at(".bellhop/backups");
    fs::write(&backups, "").unwrap();
    assert_eq!(b.sync().failed.len(), 2);
    assert_eq!(b.get("n.md").unwrap(), "milk");
    assert_eq!(b.get("sub/m.md").unwrap(), "bread");
    fs::remove_file(backups).unwrap();
    b.sync();
    assert_eq!(b.all(), a.all());
    let mut backups = b.backups();
    backups.sort();
    assert_eq!(backups, ["bread", "milk"]);
    assert!(a.backups().is_empty());
}

/// Also between the two kinds, because both would send their records under one name.
#[test]
fn a_name_that_is_open_is_refused() {
    let world = World::new();
    let a = side(&world, "a", NEVER);
    let bellhop = &a.device.bellhop;
    let again = bellhop.synced_folder(FILES, Texts(a.at("")));
    assert!(matches!(again.why(), Err(Cause::CollectionOpen(name)) if name == FILES));
    let other = bellhop.kv(FILES, ConflictPolicy::keep_both());
    assert!(matches!(other.why(), Err(Cause::CollectionOpen(_))));
    let never = bellhop.synced_folder("bellhop/x", Texts(a.at("")));
    assert!(matches!(never.why(), Err(Cause::CollectionName(_))));
}

/// The next start of the app can be in another folder of the system.
#[test]
fn a_path_from_where_the_app_started_is_kept_whole() {
    let world = World::new();
    let device = world.device("a");
    let home = tempfile::tempdir_in(".").unwrap();
    fs::create_dir(home.path().join(".bellhop")).unwrap();
    let note = home.path().join("n.md");
    fs::write(&note, "milk").unwrap();
    let here = PathBuf::from(home.path().file_name().unwrap());
    let files = device.bellhop.synced_folder(FILES, Texts(here)).unwrap();
    let is_whole = |place: &str| {
        files.list().unwrap();
        let db = rusqlite::Connection::open(common::state_file(&device.config)).unwrap();
        let sql = "SELECT known ->> ?1 FROM files";
        let file = db.query_row(sql, [place], |row| row.get::<_, String>(0));
        Path::new(&file.unwrap()).is_absolute()
    };
    assert!(is_whole("$.Read.file"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&note, fs::Permissions::from_mode(0o0)).unwrap();
        // Root can read it all the same.
        assert!(fs::read(&note).is_ok() || is_whole("$.Unread"));
    }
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

/// The files and folders that an editor or your user has moved away on one device, with the
/// place of each and where it is now. A move can be planned for the middle of a sync, and then
/// nothing is there yet.
#[derive(Default)]
struct Away(Vec<(String, PathBuf)>);

impl Away {
    /// Where the file is now.
    fn place(&self, side: &Side, name: &str) -> PathBuf {
        let place = side.disk.place(name);
        let mut all = (self.0.iter().filter(|it| it.1.exists())).filter_map(|(what, to)| {
            let rest = place.strip_prefix(what.as_str())?;
            Some(match rest.strip_prefix('/') {
                Some(rest) => to.join(rest),
                None => to.clone(),
            })
        });
        all.next().unwrap_or_else(|| side.at(name))
    }

    /// Nothing of it is away, and nothing in it.
    fn is_free(&self, what: &str) -> bool {
        !(self.0.iter()).any(|(it, _)| it.starts_with(what) || what.starts_with(it.as_str()))
    }

    /// Everything that is away, or only the files that nothing says are not deleted. An editor
    /// does not look what is there now.
    fn come_back(&mut self, side: &Side, is_all: bool, gone: &mut BTreeSet<String>) {
        let disk = &side.disk;
        for hook in [&disk.after_scan, &disk.after_read, &disk.before_apply] {
            *hook.lock().unwrap() = None;
        }
        self.0.retain(|it| it.1.exists());
        let home = side.home.path();
        let comes = |it: &mut (String, PathBuf)| {
            is_all || !(it.1.is_dir() || home.join(&it.0).is_symlink())
        };
        for (what, away) in self.0.extract_if(.., comes) {
            let to = home.join(what);
            if to.is_symlink() {
                fs::remove_file(&to).unwrap();
            }
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            if !away.is_dir() || !to.exists() {
                gone.extend(fs::read_to_string(&to));
                fs::rename(away, to).unwrap();
                continue;
            }
            for file in fs::read_dir(&away).unwrap() {
                let file = file.unwrap();
                let to = to.join(file.file_name());
                gone.extend(fs::read_to_string(&to));
                fs::rename(file.path(), to).unwrap();
            }
            fs::remove_dir(away).unwrap();
        }
    }
}

/// Nothing is there that it would replace.
fn moves(from: &Path, to: &Path) {
    if from.exists() && !to.exists() {
        fs::rename(from, to).unwrap();
    }
}

/// What the users of a world have written, and what they replaced or deleted themselves.
#[derive(Default)]
struct Written {
    all: Vec<(&'static str, String)>,
    gone: BTreeSet<String>,
}

impl Written {
    fn write(&mut self, place: &Path, name: &'static str, text: String) {
        let old = fs::read_to_string(place).ok();
        if old.as_ref() != Some(&text) && fs::write(place, &text).is_ok() {
            self.gone.extend(old);
            self.gone.remove(&text);
            self.all.push((name, text));
        }
    }
}

fn no_text_is_nowhere(seed: u64) {
    const NAMES: [&str; 6] = ["x.md", "y.md", "sub/z.md", "sub/w.md", "x.jpg", "sub/y.mov"];
    let limits = MemoryLimits {
        request: Limits {
            batch_writes: 100,
            batch_bytes: 8 << 20,
            record_bytes: 5 << 20,
        },
        ..MemoryLimits::default()
    };
    bellhop_sync::testing::fs::set_rest(Duration::ZERO);
    // Longer than all the steps. Time passes only where the test says so.
    let time = Duration::from_secs(300);
    let mut rng = Rng::new(seed);
    let world = World::seeded_with(&mut rng, limits);
    // Only the app itself writes on "c", so there a file that is gone is deleted. A folder can
    // go away there too.
    let mut sides = ["a", "b", "c"].map(|name| {
        let time = if name == "c" { Duration::ZERO } else { time };
        (side(&world, name, time), Away::default())
    });
    let mut texts = Written::default();
    for step in 0..80 {
        let (which, name) = (rng.below(3), NAMES[rng.below(NAMES.len())]);
        let has = |(side, away): &(Side, Away)| fs::read_to_string(away.place(side, name)).ok();
        let others = [1, 2].map(|it| has(&sides[(which + it) % 3]));
        let (side, away) = &mut sides[which];
        let others_write = side.missing_time > Duration::ZERO;
        let home = side.home.path().to_owned();
        match rng.below(33) {
            // Also in the editor that has it away. Sometimes it is an older text again.
            it @ 0..=6 => {
                let place = away.place(side, name);
                let folder = place.parent().unwrap();
                if folder.starts_with(&home) && !folder.is_symlink() && !folder.exists() {
                    fs::create_dir_all(folder).unwrap();
                }
                let old: Vec<_> = texts.all.iter().filter(|it| it.0 == name).collect();
                let is_old = it == 6 && !old.is_empty();
                // An edit of this older text can still be on its way, and is one of this text too.
                if is_old {
                    let is_synced = side.try_sync(&CancelToken::new()).is_ok();
                    let now = fs::read_to_string(away.place(side, name)).ok();
                    if !is_synced || others.iter().any(|it| *it != now) {
                        continue;
                    }
                }
                let text = match is_old {
                    true => old[rng.below(old.len())].1.clone(),
                    false if name.ends_with(".md") => format!("text {step}"),
                    // No two of them are the same: one is empty, and the others end with their step.
                    false => match rng.below(10) {
                        0 if texts.all.iter().all(|it| !it.1.is_empty()) => String::new(),
                        1 => {
                            let end = step.to_string();
                            "x".repeat(PART + 1 - end.len()) + &end
                        }
                        _ => format!("bytes {step}"),
                    },
                };
                let place = away.place(side, name);
                texts.write(&place, name, text);
            }
            7 | 8 if away.place(side, name) == side.at(name) => {
                let Some(text) = side.get(name) else { continue };
                texts.gone.insert(text);
                side.remove(name);
                side.disk.known.lock().unwrap().remove(name);
                if rng.below(2) == 0 {
                    side.files.mark_deleted(name).unwrap();
                }
            }
            // A file or a folder goes away, now or in the middle of a sync.
            9..=11 => {
                let what = match rng.below(4) {
                    0 => "sub".to_owned(),
                    1 => "other".to_owned(),
                    _ if others_write => side.disk.place(name),
                    _ => continue,
                };
                let (from, to) = (home.join(&what), home.join(format!(".away{step}")));
                if !away.is_free(&what) || from.is_symlink() {
                    continue;
                }
                let (to_now, stays) = (to.clone(), rng.below(3));
                let empty = home.join(".empty");
                fs::create_dir_all(&empty).unwrap();
                let is_folder = !what.contains('.');
                let goes = move || {
                    if fs::rename(&from, &to_now).is_err() {
                        return;
                    }
                    // A new folder has its place, or a link.
                    match stays {
                        0 if is_folder => fs::create_dir(from).unwrap(),
                        #[cfg(unix)]
                        1 => std::os::unix::fs::symlink(empty, from).unwrap(),
                        _ => {}
                    }
                };
                let disk = &side.disk;
                match rng.below(6) {
                    // A sync looks before the server answers, and after it.
                    0 if rng.below(2) == 0 => {
                        let later = disk.clone();
                        let first = move || {
                            *later.after_scan.lock().unwrap() = Some(Box::new(goes));
                        };
                        *disk.after_scan.lock().unwrap() = Some(Box::new(first));
                    }
                    0 => *disk.after_scan.lock().unwrap() = Some(Box::new(goes)),
                    1 => *disk.after_read.lock().unwrap() = Some(Box::new(goes)),
                    2 => *disk.before_apply.lock().unwrap() = Some(Box::new(goes)),
                    3 => {
                        let mut plan: Vec<_> = (0..rng.below(12)).map(|_| None).collect();
                        plan.push(Some(Box::new(goes) as Hook));
                        bellhop_sync::testing::fs::plan(plan);
                        let _ = side.try_sync(&CancelToken::new());
                    }
                    _ => goes(),
                }
                away.0.push((what, to));
            }
            // Something is there for a moment, between two calls to the disk.
            12 | 13 => {
                let Some((what, to)) = away.0.iter().find(|it| it.1.exists()) else {
                    continue;
                };
                let (from, to) = (home.join(what), to.clone());
                if from.is_symlink() || !from.parent().unwrap().is_dir() {
                    continue;
                }
                let mut plan: Vec<Option<Hook>> = Vec::new();
                plan.extend((0..rng.below(8)).map(|_| None));
                let (here, there) = (from.clone(), to.clone());
                plan.push(Some(Box::new(move || moves(&there, &here))));
                plan.extend((0..rng.below(2)).map(|_| None));
                plan.push(Some(Box::new(move || moves(&from, &to))));
                bellhop_sync::testing::fs::plan(plan);
                let _ = side.try_sync(&CancelToken::new());
            }
            14 | 15 => away.come_back(side, true, &mut texts.gone),
            // No file is away that long, but a folder can be, or a link is in its place. What
            // your user deleted counts now.
            16 => {
                away.come_back(side, rng.below(2) == 0, &mut texts.gone);
                // Without a look in between, nobody can tell two absences from a long one.
                Watched(side).list().unwrap();
                time_passes(side, time);
            }
            // Two short absences, and only a sync has seen the file in between.
            17 if others_write => {
                away.come_back(side, false, &mut texts.gone);
                let state = side.state(name);
                let (from, to) = (side.at(name), home.join(".short"));
                // A link can be at the new place of a file, where nobody has looked yet.
                if !matches!(state, Some(RecordState::There(_))) || !from.is_file() {
                    continue;
                }
                let is_write = rng.below(2) == 0;
                for is_first in [true, false] {
                    fs::rename(&from, &to).unwrap();
                    if is_first {
                        Watched(side).list().unwrap();
                    }
                    time_passes(side, time / 2);
                    if !is_first {
                        Watched(side).list().unwrap();
                    }
                    fs::rename(&to, &from).unwrap();
                    if is_large(name) {
                        Watched(side).list().unwrap();
                    } else if is_write {
                        let same = fs::read(&from).unwrap();
                        let old = ContentHash::of(&same);
                        side.files.apply_write(name, &same, Some(old)).unwrap();
                    } else {
                        side.files.read(name).unwrap();
                    }
                }
            }
            // The user moves the file to another folder, and often nobody can read it there.
            18 | 19 if others_write => {
                let to = match rng.below(3) {
                    0 => name.to_owned(),
                    1 => format!("sub/{}", name.replace('/', " ")),
                    _ => format!("other/{}", name.replace('/', " ")),
                };
                let (from, file) = (side.at(name), home.join(&to));
                let is_there = away.place(side, name) == from && from.is_file();
                let folder = file.parent().unwrap();
                if !is_there || from.is_symlink() || !away.is_free(&to) || folder.is_symlink() {
                    continue;
                }
                fs::create_dir_all(folder).unwrap();
                fs::rename(from, file).unwrap();
                side.disk.places.lock().unwrap().insert(name.into(), to);
                // Until a look finds it there, it is only gone from the old folder.
                side.disk.known.lock().unwrap().remove(name);
                if rng.below(2) == 0 {
                    *side.disk.odd.lock().unwrap() = Some((name.into(), Some("no".into())));
                }
                if rng.below(2) == 0 {
                    Watched(side).list().unwrap();
                }
            }
            // Nobody can read it, or the scan leaves it out.
            20 => {
                let odd = [Some("no".to_owned()), Some("no".to_owned()), None];
                let odd = odd[rng.below(3)].clone();
                *side.disk.odd.lock().unwrap() = Some((name.into(), odd));
            }
            21 => *side.disk.odd.lock().unwrap() = None,
            // Large files stay on the server from now on, or come again.
            26 | 27 => drop(side.disk.leaves.fetch_xor(true, Ordering::Relaxed)),
            28 => side.files.download(name).unwrap(),
            // The old folder can come back later, over what the server has given.
            30 | 31 => {
                for name in NAMES {
                    if side.files.gone_with_folder(name).is_some() {
                        side.disk.known.lock().unwrap().remove(name);
                        BROUGHT.fetch_add(1, Ordering::Relaxed);
                    }
                    side.files.bring_back(name).unwrap();
                }
            }
            // A large file gets the name of the other one.
            29 if is_large(name) && away.place(side, name) == side.at(name) => {
                let other = if name == "x.jpg" {
                    "sub/y.mov"
                } else {
                    "x.jpg"
                };
                let (from, to) = (side.at(name), side.at(other));
                let is_free = away.place(side, other) == to && !to.exists();
                if !from.is_file() || !is_free || fs::rename(from, to).is_err() {
                    continue;
                }
                side.disk.known.lock().unwrap().remove(name);
                if rng.below(2) == 0 {
                    side.files.mark_deleted(name).unwrap();
                }
            }
            22 => {
                let faults = [Fault::LostRequest, Fault::LostReply, Fault::Twice];
                let fault = faults[rng.below(3)];
                side.device.link.faults.lock().unwrap().push_back(fault);
            }
            23 if rng.below(3) == 0 => {
                side.device.link.faults.lock().unwrap().clear();
                side.device.leave();
                side.device.join(&world.owner).unwrap();
                side.disk.known.lock().unwrap().clear();
                side.restart();
            }
            23 => side.restart(),
            // The sync ends in the middle, because it is stopped, or the whole folder is away,
            // or the app dies or fails after a write.
            24 => {
                let cancel = CancelToken::after(rng.below(30).try_into().unwrap());
                let _ = side.try_sync(&cancel);
            }
            25 => match rng.below(4) {
                0 => side.dies_during_a_sync(),
                // Another text is saved just before the backup, and the old one is back after it.
                3 => {
                    side.disk.swaps.store(true, Ordering::Relaxed);
                    let _ = side.try_sync(&CancelToken::new());
                    side.disk.swaps.store(false, Ordering::Relaxed);
                }
                1 => {
                    side.disk.fails.store(true, Ordering::Relaxed);
                    let _ = side.try_sync(&CancelToken::new());
                    side.disk.fails.store(false, Ordering::Relaxed);
                }
                _ => {
                    side.disk.scans.store(rng.below(3), Ordering::Relaxed);
                    let _ = side.try_sync(&CancelToken::new());
                    side.disk.scans.store(usize::MAX, Ordering::Relaxed);
                }
            },
            _ => drop(side.try_sync(&CancelToken::new())),
        }
        // What was planned for a sync does not happen in the next one.
        bellhop_sync::testing::fs::plan(Vec::new());
        let wrong = side.disk.wrong.lock().unwrap();
        assert!(wrong.is_empty(), "seed {seed}: {wrong:?} is only away");
    }
    for (side, away) in &mut sides {
        side.device.link.faults.lock().unwrap().clear();
        away.come_back(side, true, &mut texts.gone);
        *side.disk.odd.lock().unwrap() = None;
        LEFT.fetch_add(side.files.waiting_files().unwrap().len(), Ordering::Relaxed);
        side.disk.leaves.store(false, Ordering::Relaxed);
        side.missing_time = Duration::ZERO;
        side.restart();
        for folder in ["sub", "other"] {
            fs::create_dir_all(side.home.path().join(folder)).unwrap();
        }
        // A deletion after another folder came waits for this yes.
        for (name, state) in side.files.list().unwrap() {
            // One with this reason is only not read yet.
            if matches!(state, RecordState::Blocked(why) if why != "the next look at its file decides")
            {
                side.files.mark_deleted(&name).unwrap();
            }
        }
    }
    for _ in 0..4 {
        for (side, _) in &sides {
            side.sync();
        }
    }
    let all = sides[0].0.all();
    for (_, content) in all.iter().filter(|it| !it.0.ends_with(".md")) {
        ARRIVED[size(content)].fetch_add(1, Ordering::Relaxed);
    }
    let mut backups = BTreeSet::new();
    let there: BTreeSet<_> = all.iter().map(|it| it.1.clone()).collect();
    for (side, _) in &sides {
        assert_eq!(side.all(), all, "seed {seed}");
        backups.extend(side.backups());
    }
    let is_only_backup = |it: &&(_, String)| backups.contains(&it.1) && !there.contains(&it.1);
    let only_backups =
        (texts.all.iter()).filter(|it| !texts.gone.contains(&it.1) && is_only_backup(it));
    ONLY_BACKUPS.fetch_add(only_backups.count(), Ordering::Relaxed);
    let nowhere: BTreeSet<_> = (texts.all.into_iter().map(|it| it.1))
        .filter(|it| !texts.gone.contains(it) && !there.contains(it) && !backups.contains(it))
        .collect();
    assert!(nowhere.is_empty(), "seed {seed}: {nowhere:?} is nowhere");
}

/// `BELLHOP_DISK_SEEDS=1000` runs more seeds, `BELLHOP_FIRST_SEED=1000` begins with another
/// one, and `BELLHOP_SEED=17` runs one of them.
#[test]
fn no_text_is_nowhere_in_any_order() {
    let number = |name| {
        std::env::var(name)
            .ok()
            .map(|it| it.parse::<u64>().unwrap())
    };
    if let Some(seed) = number("BELLHOP_SEED") {
        return no_text_is_nowhere(seed);
    }
    let seeds = number("BELLHOP_DISK_SEEDS").unwrap_or(40);
    let first = number("BELLHOP_FIRST_SEED").unwrap_or(0);
    let next = std::sync::atomic::AtomicU64::new(first);
    let failed = AtomicUsize::new(0);
    // The disk is slow, so several run at the same time.
    std::thread::scope(|scope| {
        for _ in 0..4 * std::thread::available_parallelism().unwrap().get() {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= first + seeds {
                        return;
                    }
                    let result = std::panic::catch_unwind(|| no_text_is_nowhere(seed));
                    if result.is_err() {
                        eprintln!("seed {seed} failed");
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    let backups = ONLY_BACKUPS.load(Ordering::Relaxed);
    println!("{backups} texts are only in the backups");
    assert_eq!(failed.into_inner(), 0, "of {seeds} orders");
    let arrived = ARRIVED.each_ref().map(|it| it.load(Ordering::Relaxed));
    println!("{arrived:?} pictures and videos are on all devices: empty, small, large");
    let left = LEFT.load(Ordering::Relaxed);
    println!("{left} files were only on the server at the end");
    let brought = BROUGHT.load(Ordering::Relaxed);
    println!("{brought} records of a folder that was gone came from the server");
    // A few orders can go without one of them.
    assert!(seeds < 40 || arrived.iter().all(|it| *it > 0) && left > 0);
    assert!(seeds < 1000 || brought > 0);
}

/// Nobody looked in between, so nobody knows that it came back.
#[test]
fn two_absences_without_a_look_between_them_are_one() {
    let world = World::new();
    let [a, _b] = two(&world, NEVER);
    let (at, away) = (a.at("n.md"), a.at(".away"));
    fs::rename(&at, &away).unwrap();
    assert_eq!(a.state("n.md"), Some(there("milk")));
    fs::rename(&away, &at).unwrap();
    fs::rename(&at, &away).unwrap();
    time_passes(&a, NEVER);
    assert_eq!(a.state("n.md"), Some(RecordState::Deleted));
}

/// The time of an absence is only in memory, so a clock that is wrong deletes nothing.
#[test]
fn an_absence_begins_anew_when_the_app_starts() {
    let world = World::new();
    let [mut a, _b] = two(&world, NEVER);
    a.remove("n.md");
    assert_eq!(a.state("n.md"), Some(there("milk")));
    a.restart();
    a.state("n.md");
    time_passes(&a, NEVER / 2);
    a.restart();
    a.state("n.md");
    time_passes(&a, NEVER / 2);
    assert_ne!(a.state("n.md"), Some(RecordState::Deleted));
    time_passes(&a, NEVER / 2);
    assert_eq!(a.state("n.md"), Some(RecordState::Deleted));
}

/// Only its bytes are its name, so nothing can keep it.
#[cfg(unix)]
#[test]
fn a_file_whose_path_is_not_unicode_is_named_in_each_report() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    struct Odd(PathBuf);
    impl FolderStore for Odd {
        fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
            Ok(vec![FoundFile::new(
                "n",
                self.0.join(OsStr::from_bytes(b"\xff.md")),
            )])
        }
        fn read(&self, _: &str) -> Result<Option<Vec<u8>>, BoxError> {
            Ok(Some(b"milk".to_vec()))
        }
        fn back_up(&self, _: &OldFile<'_>) -> Result<(), BoxError> {
            panic!("nothing is replaced");
        }
        fn apply_write(
            &self,
            _: &str,
            _: &[u8],
            _: Option<ContentHash>,
        ) -> Result<ApplyOutcome, BoxError> {
            panic!("nothing comes");
        }
        fn apply_delete(&self, _: &str, _: ContentHash) -> Result<ApplyOutcome, BoxError> {
            panic!("nothing goes");
        }
        fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
            Ok(conflict.keep_both_suffixed())
        }
    }
    let (world, home) = (World::new(), tempfile::tempdir().unwrap());
    let device = world.device("a");
    let odd = Odd(home.path().to_owned());
    let folder = device.bellhop.synced_folder("odd", odd).unwrap();
    for _ in 0..2 {
        let report = device.bellhop.sync_if_on(&[&folder], &CancelToken::new());
        let report = Report(report.unwrap().unwrap());
        assert_eq!(failed(&report), [("n", "its path is not Unicode")]);
    }
}

/// The example gives such a file a name of its own, and the other files go on. A Mac has no
/// such names.
#[cfg(target_os = "linux")]
#[test]
fn the_example_syncs_the_files_beside_one_whose_name_is_not_unicode() {
    use std::os::unix::ffi::OsStrExt;
    let world = World::new();
    let [a, b] = two(&world, Duration::ZERO);
    // This one is Unicode, and syncs.
    a.put("\u{fffd}.md", "bread");
    for (odd, name) in [
        (&b"\xff.md"[..], r#"./"\xFF.md""#),
        (b"\xfe.md", r#"./"\xFE.md""#),
    ] {
        let odd = a.at("").join(std::ffi::OsStr::from_bytes(odd));
        fs::write(&odd, "eggs").unwrap();
        a.put("n.md", name);
        for _ in 0..2 {
            assert_eq!(failed(&a.sync()), [(name, "its path is not Unicode")]);
        }
        fs::remove_file(odd).unwrap();
        b.sync();
        assert_eq!(b.all(), a.all());
        assert_eq!(b.get("\u{fffd}.md").unwrap(), "bread");
    }
}

/// Your app was stopped just as it made the state file, which has no tables yet.
#[test]
fn a_folder_works_with_a_state_file_without_tables() {
    let world = World::new();
    let mut a = side(&world, "a", NEVER);

    a.device.bellhop = world.stranger("other", "notes", Direction::Both).bellhop;
    a.restart();
    fs::write(state_file(&a.device.config), "").unwrap();
    a.device.restart();
    a.restart();
    assert_eq!(a.files.waiting_files().unwrap(), []);
    a.files.mark_deleted("n").unwrap();
    a.put("n", "milk");
    assert_eq!(a.sync().uploaded, 1);
}
