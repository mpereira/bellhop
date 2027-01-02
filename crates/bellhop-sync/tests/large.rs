//! Large files in a synced folder, between devices with real folders.

#[path = "files/mod.rs"]
mod files;
#[path = "common/rng.rs"]
mod rng;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bellhop_protocol::file::PART;
use bellhop_protocol::wire::{Call, FileCall, Refusal};
use bellhop_sync::testing::{self, fs as disk};
use bellhop_sync::{
    ApplyOutcome, BackupDir, BoxError, CancelToken, Conflict, ContentHash, ErrorAction,
    FolderStore, FoundFile, MergeOutcome, OldFile, PromptReason, RetryReason, Status, SyncState,
    SyncedFolder, WaitingFile,
};
use files::{Device, Report, World};
use rng::Rng;

const HOUR: Duration = Duration::from_hours(1);
const YEAR: Duration = Duration::from_hours(9000);

/// An app with notes and other files in one folder.
struct Store {
    /// The scan gives the first file the name of the second.
    other_name: Mutex<Option<(&'static str, &'static str)>>,
    home: PathBuf,
    backups: PathBuf,
    delete_after: Duration,
    is_note: AtomicBool,
    /// A sync has written a note here.
    has_written: AtomicBool,
    has_no_large: AtomicBool,
    /// The first line of each file is only for this device.
    has_header: AtomicBool,
    /// No large file comes by itself.
    leaves: AtomicBool,
    /// Happens during the next look at the folder, or when Bellhop asks about a large file.
    in_scan: Mutex<Option<Happens>>,
    in_question: Mutex<Option<Happens>>,
    /// The same at each question.
    at_question: Mutex<Option<AtQuestion>>,
    /// Or when it asks for the place of one.
    in_path: Mutex<Option<Happens>>,
    /// The scan does not name it.
    left_out: Mutex<Option<String>>,
    /// The scan has a problem with each file.
    is_odd: AtomicBool,
}

fn all_in(folder: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for it in fs::read_dir(folder).into_iter().flatten() {
        let path = it.unwrap().path();
        match path.is_dir() {
            true => all.extend(all_in(&path)),
            false => all.push(path),
        }
    }
    all.sort();
    all
}

fn texts(folder: &Path) -> BTreeMap<String, String> {
    let text = |path: PathBuf| {
        let name = path.strip_prefix(folder).unwrap().to_str().unwrap();
        (
            name.to_owned(),
            String::from_utf8(fs::read(&path).unwrap()).unwrap(),
        )
    };
    all_in(folder).into_iter().map(text).collect()
}

fn no_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        text => text.map(Some),
    }
}

type Happens = Box<dyn FnOnce() + Send>;
type AtQuestion = Box<dyn Fn(&WaitingFile) + Send>;

fn happens(what: &Mutex<Option<Happens>>) {
    let what = what.lock().unwrap().take();
    what.into_iter().for_each(|it| it());
}

impl Store {
    fn has_note(&self, name: &str) -> bool {
        name.ends_with(".md") || self.is_note.load(Ordering::Relaxed)
    }
}

impl FolderStore for Store {
    fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
        fs::metadata(&self.home)?;
        happens(&self.in_scan);
        let found = |path: PathBuf| {
            let name = path.strip_prefix(&self.home).unwrap().to_str().unwrap();
            let mut found = FoundFile::new(name, &path);
            found.large = !self.has_note(name);
            let is_odd = self.is_odd.load(Ordering::Relaxed);
            found.problem = is_odd.then(|| "it is odd".into());
            found
        };
        let mut all: Vec<_> = all_in(&self.home).into_iter().map(found).collect();
        if let Some((from, to)) = *self.other_name.lock().unwrap() {
            let its = all.iter_mut().filter(|it| it.name == from);
            its.for_each(|it| it.name = to.into());
            // In both orders, one of them is the last.
            all.rotate_left(1);
        }
        let left_out = self.left_out.lock().unwrap();
        all.retain(|it| Some(&it.name) != left_out.as_ref());
        Ok(all)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        let is_note = self.has_note(name) || self.has_written.load(Ordering::Relaxed);
        assert!(is_note, "{name} is large");
        let text = no_file(&self.home.join(name))?;
        Ok(match self.has_header.load(Ordering::Relaxed) {
            true => text.map(|it| it.splitn(2, |it| *it == b'\n').last().unwrap().to_vec()),
            false => text,
        })
    }

    fn back_up(&self, old: &OldFile<'_>) -> Result<(), BoxError> {
        BackupDir::new(&self.backups, YEAR, u64::MAX).save(old)
    }

    fn path_of(&self, name: &str) -> Result<PathBuf, BoxError> {
        assert!(!name.ends_with(".md"), "{name} is a note");
        happens(&self.in_path);
        if self.has_no_large.load(Ordering::Relaxed) {
            return Err("no large files".into());
        }
        Ok(self.home.join(name))
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        let path = self.home.join(name);
        if no_file(&path)?.map(|it| ContentHash::of(&it)) != expected {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, content)?;
        self.has_written.store(true, Ordering::Relaxed);
        Ok(ApplyOutcome::Applied)
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        let path = self.home.join(name);
        if self.read(name)?.map(|it| ContentHash::of(&it)) != Some(expected) {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        fs::remove_file(path)?;
        Ok(ApplyOutcome::Applied)
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        Ok(conflict.keep_both_suffixed())
    }

    fn auto_download(&self, file: &WaitingFile) -> bool {
        happens(&self.in_question);
        if let Some(it) = &*self.at_question.lock().unwrap() {
            it(file);
        }
        !self.leaves.load(Ordering::Relaxed)
    }

    fn delete_after(&self, _name: &str) -> Duration {
        self.delete_after
    }
}

struct Side {
    device: Device,
    store: Arc<Store>,
    folder: Option<SyncedFolder<Arc<Store>>>,
}

fn side(device: Device) -> Side {
    let store = Arc::new(Store {
        home: device.folder.join("home"),
        backups: device.folder.join("backups"),
        delete_after: HOUR,
        is_note: AtomicBool::default(),
        has_written: AtomicBool::default(),
        has_no_large: AtomicBool::default(),
        has_header: AtomicBool::default(),
        leaves: AtomicBool::default(),
        in_scan: Mutex::default(),
        in_question: Mutex::default(),
        at_question: Mutex::default(),
        in_path: Mutex::default(),
        left_out: Mutex::default(),
        is_odd: AtomicBool::default(),
        other_name: Mutex::default(),
    });
    fs::create_dir(&store.home).unwrap();
    let folder = device
        .bellhop
        .synced_folder("notes", store.clone())
        .unwrap();
    Side {
        device,
        store,
        folder: Some(folder),
    }
}

/// Every file is old enough at once.
fn two() -> (World, Side, Side) {
    disk::set_rest(Duration::ZERO);
    let (world, a, b) = World::new();
    (world, side(a), side(b))
}

impl Side {
    fn folder(&self) -> &SyncedFolder<Arc<Store>> {
        self.folder.as_ref().unwrap()
    }

    fn sync(&self) -> Report {
        let report = (self.device.bellhop).sync_if_on(&[self.folder()], &self.device.cancel);
        Report(report.unwrap().unwrap())
    }

    /// The app ends by force and starts again.
    fn restart(&mut self) {
        self.folder = None;
        self.device.restart();
        let folder = self
            .device
            .bellhop
            .synced_folder("notes", self.store.clone());
        self.folder = Some(folder.unwrap());
    }

    fn put(&self, name: &str, text: &str) {
        let path = self.store.home.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_file(self.store.home.join(name)).unwrap();
    }

    fn hour_passes(&self) {
        self.folder().list_now();
        testing::time_passes(self.folder(), HOUR);
    }

    fn texts(&self) -> BTreeMap<String, String> {
        texts(&self.store.home)
    }

    fn backups(&self) -> Vec<String> {
        let mut all: Vec<_> = texts(&self.store.backups).into_values().collect();
        all.sort();
        all
    }

    fn sent(&self) -> usize {
        self.device.network.sent.lock().unwrap().len()
    }

    fn got(&self) -> usize {
        self.device.network.got.load(Ordering::Relaxed)
    }
}

trait ListNow {
    fn list_now(&self);
}

impl ListNow for SyncedFolder<Arc<Store>> {
    fn list_now(&self) {
        bellhop_sync::RecordStore::list(self).unwrap();
    }
}

fn there(all: &[(&str, &str)]) -> BTreeMap<String, String> {
    let pair = |it: &(&str, &str)| (it.0.to_owned(), it.1.to_owned());
    all.iter().map(pair).collect()
}

/// Until nothing changes any more.
fn settle(sides: &[&Side]) {
    for _ in 0..4 {
        for side in sides {
            let _ = side.sync();
        }
    }
}

#[test]
fn notes_and_files_of_every_size_reach_the_other_device() {
    let (_world, a, b) = two();
    let large = "x".repeat(PART + 1);
    a.put("n.md", "milk");
    a.put("sub/empty.jpg", "");
    a.put("small.jpg", "sun");
    a.put("large.mov", &large);
    assert!(a.sync().failed.is_empty());
    let report = b.sync();
    assert!(report.failed.is_empty(), "{report:?}");
    let all = [
        ("n.md", "milk"),
        ("sub/empty.jpg", ""),
        ("small.jpg", "sun"),
        ("large.mov", &*large),
    ];
    assert_eq!(b.texts(), there(&all));
    // Nothing goes twice, and an empty file needs no download.
    settle(&[&b, &a]);
    assert_eq!((a.sent(), a.got(), b.sent(), b.got()), (4, 0, 0, 3));
    assert_eq!(a.texts(), b.texts());
    assert_eq!(b.backups(), [""; 0]);
}

#[test]
fn an_edit_replaces_the_file_and_the_old_one_is_a_backup() {
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    b.put("p.jpg", "moon");
    settle(&[&b, &a]);
    assert_eq!(a.texts(), there(&[("p.jpg", "moon")]));
    assert_eq!(
        (a.backups(), b.backups()),
        (vec!["sun".to_owned()], Vec::new())
    );
}

#[test]
fn a_file_that_is_gone_for_long_is_deleted_everywhere() {
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    b.remove("p.jpg");
    settle(&[&b, &a]);
    assert_eq!(a.texts(), there(&[("p.jpg", "sun")]));
    b.hour_passes();
    settle(&[&b, &a]);
    assert_eq!((a.texts(), b.texts()), (there(&[]), there(&[])));
    assert_eq!(a.backups(), ["sun"]);
}

#[test]
fn two_edits_are_two_files() {
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    a.put("p.jpg", "moon");
    b.put("p.jpg", "star");
    settle(&[&a, &b]);
    let all: Vec<_> = b.texts().into_iter().collect();
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(
        all[0].0.starts_with("p (from a ") && all[0].1 == "moon",
        "{all:?}"
    );
    assert_eq!(all[1], ("p.jpg".into(), "star".into()));
    assert_eq!(a.texts(), b.texts());
}

#[test]
fn the_same_picture_on_two_devices_is_one_file() {
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    a.sync();
    b.put("p.jpg", "sun");
    settle(&[&b, &a]);
    assert_eq!((a.sent(), b.sent(), b.got()), (1, 0, 0));
    assert_eq!(
        (a.texts(), b.texts()),
        (there(&[("p.jpg", "sun")]), there(&[("p.jpg", "sun")]))
    );
}

/// The copy has just come and still has to rest. Without its record, the server would let go of
/// its bytes once the other one is there.
#[test]
fn both_files_of_a_conflict_go_up_in_one_sync() {
    let (world, a, b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    b.put("p.jpg", "moon");
    b.sync();
    a.put("p.jpg", "star");
    std::thread::sleep(Duration::from_millis(600));
    disk::set_rest(Duration::from_millis(500));
    a.sync();
    disk::set_rest(Duration::ZERO);
    let c = side(world.device("c"));
    c.sync();
    let mut all: Vec<_> = c.texts().into_values().collect();
    all.sort();
    assert_eq!(all, ["moon", "star"]);
    settle(&[&a, &b]);
    assert_eq!((a.texts(), b.texts()), (c.texts(), c.texts()));
}

/// Another program has it away for a moment, and puts it back over what is there then.
#[test]
fn a_file_that_goes_before_it_is_read_keeps_its_place() {
    let (_world, a, b) = two();
    b.put("p.jpg", "moon");
    b.sync();
    a.put("p.jpg", "star");
    a.folder().list_now();
    let [here, away] = ["home/p.jpg", "p.jpg"].map(|it| a.device.folder.join(it));
    fs::rename(&here, &away).unwrap();
    a.sync();
    assert_eq!(a.texts(), there(&[]));
    fs::rename(&away, &here).unwrap();
    settle(&[&a, &b]);
    let mut all: Vec<_> = b.texts().into_values().collect();
    all.sort();
    assert_eq!(all, ["moon", "star"]);
}

/// The state file is lost, and the copy of a conflict is there and not read yet.
#[test]
fn a_conflict_finds_its_copy_before_it_is_read() {
    let (_world, mut a, b) = before(Theirs::Edit);
    a.put("p.jpg", "me");
    a.put("q.jpg", "sky");
    // Only a download works.
    stops(&a.device.network, true);
    *a.device.network.stops_after.lock().unwrap() = None;
    a.sync();
    assert_eq!(a.texts().len(), 3);
    a.device.config.file_time = Duration::ZERO;
    a.folder = None;
    a.device.lose_state();
    a.restart();
    stops(&a.device.network, false);
    // Each sync reads only one, and the smallest one first. So the copy is the last one, and
    // the conflict comes before that.
    settle(&[&a, &b]);
    let mut all: Vec<_> = a.texts().into_values().collect();
    all.sort();
    assert_eq!(all, ["me", "moon", "sky"]);
    assert_eq!(a.texts(), b.texts());
}

/// Your app finds a problem with it while the server is asked. It was read already, and the
/// network was gone before it could go up.
#[test]
fn a_large_file_does_not_go_up_from_the_look_before_the_answer() {
    for is_edit in [false, true] {
        let (_world, a, _b) = two();
        if is_edit {
            a.put("p.jpg", "sun");
            a.sync();
        }
        let sent = a.sent();
        assert_eq!(sent, usize::from(is_edit));
        a.put("p.jpg", "moon");
        *a.device.network.breaks_after.lock().unwrap() = Some(sent);
        a.sync();
        a.folder().list_now();
        *a.device.network.breaks_after.lock().unwrap() = None;
        let store = a.store.clone();
        *a.store.in_scan.lock().unwrap() = Some(Box::new(move || {
            let again = store.clone();
            let is_odd = move || again.is_odd.store(true, Ordering::Relaxed);
            *store.in_scan.lock().unwrap() = Some(Box::new(is_odd));
        }));
        let failed = a.sync().0.failed;
        assert_eq!((a.sent(), failed.len()), (sent, 1), "{is_edit}");
        a.store.is_odd.store(false, Ordering::Relaxed);
        a.sync();
        assert_eq!(a.sent(), sent + 1);
    }
}

#[test]
fn an_edit_while_a_new_file_is_read_goes_up_too() {
    for steps in 0.. {
        let (_world, a, b) = two();
        a.put("p.jpg", "one");
        let (file, acted) = (a.store.home.join("p.jpg"), Arc::new(AtomicBool::new(false)));
        let done = acted.clone();
        let mut plan: Vec<Option<Box<dyn FnOnce() + Send>>> = Vec::new();
        plan.resize_with(steps, || None);
        plan.push(Some(Box::new(move || {
            done.store(true, Ordering::Relaxed);
            fs::write(file, "two").unwrap();
        })));
        disk::plan(plan);
        a.sync();
        disk::plan(Vec::new());
        if !acted.load(Ordering::Relaxed) {
            assert!(steps > 5);
            break;
        }
        settle(&[&a, &b]);
        assert_eq!(b.texts(), there(&[("p.jpg", "two")]), "{steps}");
    }
}

/// The old version is known, and that is no reason to read the new one too early.
#[test]
fn an_edit_that_goes_on_waits_too() {
    let (_world, a, b) = two();
    a.put("v.mov", "one");
    settle(&[&a, &b]);
    disk::set_rest(HOUR);
    a.put("v.mov", "one, tw");
    settle(&[&a, &b]);
    assert_eq!((a.sent(), &*b.texts()["v.mov"]), (1, "one"));
    disk::set_rest(Duration::ZERO);
    settle(&[&a, &b]);
    assert_eq!((a.sent(), &*b.texts()["v.mov"]), (2, "one, tw"));
}

/// Another drive is at the place of the first one, and has the file too for a while.
#[test]
fn a_file_in_another_folder_is_not_read_for_the_old_one() {
    let (_world, a, b) = two();
    a.put("sub/p.jpg", "sun");
    settle(&[&a, &b]);
    fs::rename(a.store.home.join("sub"), a.device.folder.join("sub")).unwrap();
    a.put("sub/p.jpg", "sun");
    *a.store.left_out.lock().unwrap() = Some("sub/p.jpg".into());
    settle(&[&a, &b]);
    a.remove("sub/p.jpg");
    a.hour_passes();
    settle(&[&a, &b]);
    assert_eq!(b.texts(), there(&[("sub/p.jpg", "sun")]));
}

/// The app has only notes, and a newer version of it on another device makes one a video.
#[test]
fn an_app_without_large_files_keeps_its_note() {
    let (_world, a, b) = two();
    let is_note = |is| {
        a.store.is_note.store(is, Ordering::Relaxed);
        b.store.is_note.store(is, Ordering::Relaxed);
    };
    is_note(true);
    a.put("p.jpg", "note");
    settle(&[&a, &b]);
    a.store.is_note.store(false, Ordering::Relaxed);
    a.put("p.jpg", "video");
    a.sync();
    b.store.has_no_large.store(true, Ordering::Relaxed);
    let report = b.sync();
    assert!(report.failed[0].reason.contains("no large"), "{report:?}");
    assert_eq!(b.texts(), there(&[("p.jpg", "note")]));
}

/// What the app gives for a note can be less than what is in the file.
#[test]
fn a_note_with_more_in_its_file_becomes_a_large_file() {
    let (_world, a, b) = two();
    for side in [&a, &b] {
        side.store.is_note.store(true, Ordering::Relaxed);
        side.store.has_header.store(true, Ordering::Relaxed);
    }
    a.put("p.jpg", "header of a\nnote");
    b.put("p.jpg", "header of b\nnote");
    settle(&[&a, &b]);
    a.store.is_note.store(false, Ordering::Relaxed);
    a.put("p.jpg", "video");
    a.sync();
    b.store.is_note.store(false, Ordering::Relaxed);
    // The app can still read what is a note until then.
    b.store.has_written.store(true, Ordering::Relaxed);
    settle(&[&b]);
    assert_eq!(b.texts(), there(&[("p.jpg", "video")]));
    assert_eq!(b.backups(), ["note"]);
}

/// Two versions of an app do not agree about what is large.
#[test]
fn one_file_that_is_a_note_elsewhere_comes_to_rest() {
    let (_world, a, b) = two();
    b.store.is_note.store(true, Ordering::Relaxed);
    a.put("p.jpg", "sun");
    b.put("p.jpg", "sun");
    settle(&[&a, &b]);
    for side in [&a, &b, &a, &b] {
        let report = side.sync();
        assert_eq!((report.uploaded, report.applied), (0, 0), "{report:?}");
    }
    assert_eq!((a.texts(), a.backups().len()), (b.texts(), 0));
}

/// The next request would come before the time that the server named.
#[test]
fn a_busy_server_ends_the_sync() {
    let (_world, a, _b) = two();
    a.put("p.jpg", "sun");
    *a.device.network.busy.lock().unwrap() = Some(100);
    let report = (a.device.bellhop).sync_if_on(&[a.folder()], &a.device.cancel);
    assert_eq!(
        report.unwrap_err().retry_after(),
        Some(Duration::from_secs(100))
    );
    assert!(matches!(
        a.device.bellhop.status().state,
        SyncState::Failed(_)
    ));
}

#[test]
fn a_file_that_cannot_come_holds_up_no_other_one() {
    let (_world, a, mut b) = two();
    b.device.config.file_time = Duration::ZERO;
    b.restart();
    a.put("p.jpg", "sun");
    a.sync();
    *b.device.network.change.lock().unwrap() = Some(|part| part[0] ^= 1);
    b.sync();
    *b.device.network.change.lock().unwrap() = None;
    a.put("larger.jpg", "the moon");
    a.sync();
    settle(&[&b]);
    assert_eq!(b.texts(), there(&[("larger.jpg", "the moon")]));
}

#[test]
fn any_time_for_files_is_right() {
    let (_world, mut a, b) = two();
    a.device.config.file_time = Duration::MAX;
    a.restart();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    assert_eq!(b.texts(), a.texts());
}

/// After a stop in a conflict, the copy goes away. It counts as there for an hour, but once
/// this device has sent its own version, only a backup would have the other one.
#[test]
fn a_copy_that_goes_after_a_stop_comes_again() {
    for name in ["p.jpg", "n.md"] {
        let done = (0..).find_map(|steps| {
            let (_world, a, b) = two();
            a.put(name, "sun");
            a.sync();
            b.put(name, "moon");
            let stops = CancelToken::after(steps);
            let ended = b.device.bellhop.sync_if_on(&[b.folder()], &stops);
            let copy = b.texts().into_keys().find(|it| it != name);
            let Some(copy) = copy else {
                assert!(ended.is_err());
                return None;
            };
            b.folder().list_now();
            b.remove(&copy);
            settle(&[&b, &a]);
            b.hour_passes();
            settle(&[&b, &a]);
            let mut all: Vec<_> = a.texts().into_values().collect();
            all.sort();
            assert_eq!(
                (all, a.texts()),
                (vec!["moon".into(), "sun".into()], b.texts())
            );
            Some(())
        });
        done.unwrap();
    }
}

/// Such as after a stop, when the scan of the app does not leave them out.
#[test]
fn what_bellhop_moves_is_no_record() {
    let (_world, a, b) = two();
    a.put(".bellhop-moving/0123456789abcdef/p.jpg", "sun");
    a.put("n.md", "milk");
    settle(&[&a, &b]);
    assert_eq!(b.texts(), there(&[("n.md", "milk")]));
}

/// What another device did, before this one syncs.
#[derive(Clone, Copy, Debug)]
enum Theirs {
    New,
    Edit,
    Deletion,
    Note,
}

const THEIRS: [Theirs; 4] = [Theirs::New, Theirs::Edit, Theirs::Deletion, Theirs::Note];

/// The second device has a change that this one does not have yet.
fn before(theirs: Theirs) -> (World, Side, Side) {
    let (world, a, b) = two();
    if !matches!(theirs, Theirs::New) {
        a.put("p.jpg", "sun");
        settle(&[&a, &b]);
    }
    match theirs {
        Theirs::New | Theirs::Edit => b.put("p.jpg", "moon"),
        Theirs::Deletion => {
            b.remove("p.jpg");
            b.folder().mark_deleted("p.jpg").unwrap();
        }
        // An older version of the app took it for a note.
        Theirs::Note => {
            b.store.is_note.store(true, Ordering::Relaxed);
            b.store.has_written.store(true, Ordering::Relaxed);
            b.put("p.jpg", "moon");
        }
    }
    let _ = b.sync();
    b.store.is_note.store(false, Ordering::Relaxed);
    (world, a, b)
}

/// Everything that a user could still find on one of the devices.
fn anywhere(sides: &[&Side]) -> Vec<String> {
    let texts = sides
        .iter()
        .flat_map(|it| it.texts().into_values().chain(it.backups()));
    texts.collect()
}

#[test]
fn a_stop_at_any_step_loses_nothing() {
    for theirs in THEIRS {
        let mut steps = 0;
        loop {
            let (_world, mut a, b) = before(theirs);
            let mut plan: Vec<Option<Box<dyn FnOnce() + Send>>> = Vec::new();
            plan.resize_with(steps, || None);
            plan.push(Some(Box::new(|| {
                std::panic::resume_unwind(Box::new("stopped"))
            })));
            disk::plan(plan);
            let sync = std::panic::AssertUnwindSafe(|| a.sync());
            let is_stopped = std::panic::catch_unwind(sync).is_err();
            disk::plan(Vec::new());
            a.restart();
            settle(&[&a, &b]);
            a.hour_passes();
            settle(&[&a, &b]);
            let end = match theirs {
                Theirs::Deletion => there(&[]),
                _ => there(&[("p.jpg", "moon")]),
            };
            assert_eq!(
                (a.texts(), b.texts()),
                (end.clone(), end),
                "{theirs:?} {steps}"
            );
            if !matches!(theirs, Theirs::New) {
                assert_eq!(a.backups(), ["sun"], "{theirs:?} {steps}");
            }
            if !is_stopped {
                break;
            }
            steps += 1;
        }
        println!("{theirs:?}: {steps} steps");
        assert!(steps > 5);
    }
}

#[test]
fn another_program_can_act_between_any_two_steps() {
    type Act = fn(&Path);
    let acts: [(&str, Act); 4] = [
        ("writes", |file| fs::write(file, "edit").unwrap()),
        ("replaces", |file| {
            let other = file.with_file_name("other.tmp");
            fs::write(&other, "edit").unwrap();
            fs::rename(other, file).unwrap();
        }),
        ("deletes and writes", |file| {
            let _ = fs::remove_file(file);
            fs::write(file, "edit").unwrap();
        }),
        ("deletes", |file| drop(fs::remove_file(file))),
    ];
    // The disk is slow, so all of them run at the same time.
    std::thread::scope(|scope| {
        for theirs in THEIRS {
            for (what, act) in acts {
                scope.spawn(move || {
                    let mut steps = 0;
                    loop {
                        let (_world, a, b) = before(theirs);
                        let mut plan: Vec<Option<Box<dyn FnOnce() + Send>>> = Vec::new();
                        plan.resize_with(steps, || None);
                        let (file, acted) =
                            (a.store.home.join("p.jpg"), Arc::new(AtomicBool::new(false)));
                        let done = acted.clone();
                        plan.push(Some(Box::new(move || {
                            done.store(true, Ordering::Relaxed);
                            act(&file);
                        })));
                        disk::plan(plan);
                        let _ = a.sync();
                        disk::plan(Vec::new());
                        settle(&[&a, &b]);
                        a.hour_passes();
                        settle(&[&a, &b]);
                        let story = format!(
                            "{theirs:?}, {what} at {steps}: {:?} {:?}",
                            a.texts(),
                            a.backups()
                        );
                        assert_eq!(a.texts(), b.texts(), "{story}");
                        let texts: Vec<_> = a.texts().into_values().collect();
                        let everything = anywhere(&[&a, &b]);
                        if !acted.load(Ordering::Relaxed) {
                            break;
                        }
                        if what != "deletes" {
                            assert!(texts.contains(&"edit".into()), "{story}");
                            if !matches!(theirs, Theirs::Deletion) {
                                assert!(everything.contains(&"moon".into()), "{story}");
                            }
                        } else if !matches!(theirs, Theirs::Deletion) {
                            // Who deletes the old one has not seen the new one.
                            assert!(everything.contains(&"moon".into()), "{story}");
                        }
                        steps += 1;
                    }
                    println!("{theirs:?}, {what}: {steps} steps");
                    assert!(steps > 5);
                });
            }
        }
    });
}

/// Only the app itself ends, and what is on its disk stays.
fn stops(network: &files::Network, is_on: bool) {
    *network.breaks_after.lock().unwrap() = is_on.then(|| network.sent.lock().unwrap().len());
    *network.stops_after.lock().unwrap() = is_on.then(|| network.got.load(Ordering::Relaxed));
}

/// The server has "sun", and "moon" is here and not uploaded. Then this goes on.
fn moon_after(an_edit: bool, with_a_restart: bool) -> (World, Side, Side) {
    let (world, a, mut b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a]);
    if an_edit {
        settle(&[&b]);
    } else {
        // The record comes, and its bytes do not.
        stops(&b.device.network, true);
        b.sync();
        assert_eq!(b.texts(), there(&[]));
    }
    stops(&b.device.network, true);
    b.put("p.jpg", "moon");
    b.sync();
    if with_a_restart {
        b.restart();
    }
    (world, a, b)
}

#[test]
fn a_file_that_was_made_without_the_newest_version_replaces_nothing() {
    for with_a_restart in [false, true] {
        for then in ["goes up", "is edited", "is gone"] {
            for an_edit in [true, false] {
                let (_world, a, b) = moon_after(an_edit, with_a_restart);
                match then {
                    "is edited" => b.put("p.jpg", "star"),
                    "is gone" => b.remove("p.jpg"),
                    _ => {}
                }
                b.sync();
                if then == "is gone" {
                    b.hour_passes();
                }
                stops(&b.device.network, false);
                settle(&[&b, &a]);
                let story = format!("{then}, edit {an_edit}, restart {with_a_restart}");
                assert_eq!(a.texts(), b.texts(), "{story}");
                let texts = b.texts();
                let all: Vec<_> = texts.values().map(|it| &**it).collect();
                let expected: &[&str] = match (then, an_edit) {
                    ("is gone", true) => &[],
                    ("is gone", false) => &["sun"],
                    ("is edited", true) => &["star"],
                    ("is edited", false) => &["sun", "star"],
                    (_, true) => &["moon"],
                    (_, false) => &["sun", "moon"],
                };
                assert_eq!(all, expected, "{story}");
                if let Some(last) = expected.last().filter(|_| then != "is gone") {
                    assert_eq!(texts["p.jpg"], *last, "{story}");
                }
            }
        }
    }
}

#[test]
fn a_file_that_is_not_downloaded_is_not_deleted() {
    let (_world, a, mut b) = two();
    a.put("p.jpg", "sun");
    a.put("q.jpg", "");
    a.put("n.md", "milk");
    a.sync();
    stops(&b.device.network, true);
    for _ in 0..3 {
        b.sync();
        b.hour_passes();
        b.folder().mark_deleted("p.jpg").unwrap();
        b.restart();
        stops(&b.device.network, true);
    }
    assert_eq!(b.texts(), there(&[("n.md", "milk"), ("q.jpg", "")]));
    stops(&b.device.network, false);
    settle(&[&b, &a]);
    assert_eq!(a.texts().len(), 3);
    assert_eq!(a.texts(), b.texts());
}

/// Its user has not seen the newer version, so that one stays.
#[test]
fn a_deletion_of_an_older_version_deletes_no_newer_one() {
    for says_it in [true, false] {
        let (_world, a, b) = two();
        a.put("p.jpg", "sun");
        settle(&[&a, &b]);
        a.put("p.jpg", "moon");
        a.sync();
        stops(&b.device.network, true);
        b.sync();
        b.remove("p.jpg");
        match says_it {
            true => b.folder().mark_deleted("p.jpg").unwrap(),
            false => b.hour_passes(),
        }
        stops(&b.device.network, false);
        settle(&[&b, &a]);
        assert_eq!(
            (a.texts(), b.texts()),
            (there(&[("p.jpg", "moon")]), a.texts())
        );
    }
}

#[test]
fn a_file_at_the_name_of_a_deleted_one_is_new() {
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    b.remove("p.jpg");
    b.folder().mark_deleted("p.jpg").unwrap();
    b.put("p.jpg", "moon");
    settle(&[&b, &a]);
    assert_eq!(
        (a.texts(), b.texts()),
        (there(&[("p.jpg", "moon")]), a.texts())
    );
}

/// Between two steps on the disk, or between two of the sync itself.
#[test]
fn a_stop_in_a_conflict_keeps_both_files() {
    for on_disk in [true, false] {
        for steps in 0.. {
            let (_world, mut a, b) = before(Theirs::Edit);
            a.put("p.jpg", "star");
            let mut plan: Vec<Option<Box<dyn FnOnce() + Send>>> = Vec::new();
            plan.resize_with(steps, || None);
            plan.push(Some(Box::new(|| {
                std::panic::resume_unwind(Box::new("stopped"))
            })));
            let mut cancel = CancelToken::new();
            match on_disk {
                true => disk::plan(plan),
                false => cancel = CancelToken::after(steps.try_into().unwrap()),
            }
            let sync = || a.device.bellhop.sync_if_on(&[a.folder()], &cancel);
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(sync));
            disk::plan(Vec::new());
            a.restart();
            settle(&[&a, &b]);
            let mut all: Vec<_> = a.texts().into_values().collect();
            all.sort();
            assert_eq!(all, ["moon", "star"], "{on_disk} {steps}");
            assert_eq!(a.texts(), b.texts(), "{on_disk} {steps}");
            if matches!(ended, Ok(Ok(_))) {
                assert!(steps > 5);
                break;
            }
        }
    }
}

/// Such as after a user has moved a picture, and made a new one at its old place.
#[test]
fn two_files_with_one_name_end_a_sync() {
    let (_world, mut a, b) = two();
    // A sync that does not end goes on for this long.
    a.device.config.file_time = Duration::from_secs(10);
    a.restart();
    a.put("p.jpg", "sun");
    a.put("moved/p.jpg", "moon");
    *a.store.other_name.lock().unwrap() = Some(("moved/p.jpg", "p.jpg"));
    let begin = std::time::Instant::now();
    a.sync();
    assert!(begin.elapsed() < a.device.config.file_time / 2);
    *a.store.other_name.lock().unwrap() = None;
    settle(&[&a, &b]);
    assert_eq!(a.texts(), b.texts());
}

/// Such as a recording that goes on.
#[test]
fn a_file_that_still_changes_waits() {
    let (_world, a, b) = two();
    disk::set_rest(HOUR);
    a.put("v.mov", "one");
    a.put("n.md", "milk");
    let report = a.sync();
    assert!(report.failed.is_empty(), "{report:?}");
    b.sync();
    assert_eq!((a.sent(), b.texts()), (0, there(&[("n.md", "milk")])));
    disk::set_rest(Duration::ZERO);
    a.put("v.mov", "one, two");
    settle(&[&a, &b]);
    assert_eq!((a.sent(), &*b.texts()["v.mov"]), (1, "one, two"));
}

#[test]
fn a_note_comes_while_a_video_is_on_its_way() {
    let (_world, a, mut b) = two();
    a.put("v.mov", &"x".repeat(2 * PART + 1));
    settle(&[&a]);
    b.device.config.file_time = Duration::ZERO;
    b.restart();
    for (at, text) in ["one", "two"].iter().enumerate() {
        a.put("n.md", text);
        a.sync();
        b.sync();
        // One part for each sync.
        assert_eq!((b.got(), b.texts()), (at + 1, there(&[("n.md", text)])));
        // The parts from before the stop stay.
        b.restart();
    }
    b.sync();
    assert_eq!((b.got(), a.texts()), (3, b.texts()));
}

#[test]
fn a_note_does_not_wait_until_all_videos_are_read() {
    let (_world, mut a, b) = two();
    a.device.config.file_time = Duration::ZERO;
    a.restart();
    for at in 0..40 {
        a.put(&format!("{at}.mov"), &at.to_string());
    }
    a.put("n.md", "milk");
    a.sync();
    b.sync();
    assert_eq!(b.texts().get("n.md").map(|it| &**it), Some("milk"));
    assert!(b.texts().len() < 41, "{:?}", b.texts());
    for _ in 0..40 {
        a.sync();
    }
    settle(&[&b]);
    assert_eq!(b.texts(), a.texts());
}

/// The next sync comes at once while more can move, and else only at its usual time.
#[test]
fn the_time_between_two_syncs_is_none_of_a_file_that_moves() {
    for is_stopped in [false, true] {
        let (_world, mut a, _b) = two();
        let config = &mut a.device.config;
        config.file_time = Duration::ZERO;
        (config.foreground_interval, config.background_interval) = (HOUR, HOUR);
        a.restart();
        for name in ["1.mov", "2.mov", "3.mov"] {
            a.put(name, &name.repeat(PART / 2));
        }
        // On the thread of the worker, a file has to rest for 2 seconds.
        std::thread::sleep(Duration::from_millis(2100));
        stops(&a.device.network, is_stopped);
        let (tell, told) = std::sync::mpsc::channel();
        let folder = Arc::new(a.folder().clone());
        let changed = move |status: &Status| {
            let _ = tell.send(status.state);
        };
        let _syncing = (a.device.bellhop.start_sync(vec![folder], changed)).unwrap();
        let mut syncs = 0;
        // Some to read the files and some to send them, and then nothing happens any more.
        while syncs < 20 {
            let is_done = syncs > 0 && (is_stopped || a.sent() == 9);
            let wait = Duration::from_secs(if is_done { 1 } else { 20 });
            match told.recv_timeout(wait) {
                Ok(state) => syncs += usize::from(state == SyncState::Syncing),
                Err(_) => break,
            }
        }
        assert_eq!(a.sent(), if is_stopped { 0 } else { 9 });
        assert!((1..20).contains(&syncs), "{is_stopped}: {syncs}");
        println!("{is_stopped}: {syncs} syncs");
    }
}

#[test]
fn a_damaged_file_comes_only_after_a_start_or_a_new_version() {
    let (_world, a, mut b) = two();
    a.put("p.jpg", "sun");
    a.sync();
    *b.device.network.change.lock().unwrap() = Some(|part| part[0] ^= 1);
    let mut got = 0;
    for at in 0..3 {
        let report = b.sync();
        assert_eq!(report.failed.len(), 1, "{report:?}");
        assert!(report.failed[0].reason.contains("damaged"), "{report:?}");
        if at == 0 {
            got = b.got();
        }
    }
    assert_eq!((b.got(), b.texts()), (got, there(&[])));
    b.restart();
    *b.device.network.change.lock().unwrap() = None;
    assert!(b.sync().failed.is_empty());
    assert_eq!(b.texts(), a.texts());
}

#[cfg(unix)]
#[test]
fn a_full_disk_gets_no_file() {
    let (_world, a, mut b) = two();
    a.put("p.jpg", "sun");
    a.put("n.md", "milk");
    a.sync();
    b.device.config.min_free_bytes = u64::MAX;
    b.restart();
    let report = b.sync();
    assert!(report.failed[0].reason.contains("no room"), "{report:?}");
    assert_eq!((b.got(), b.texts()), (0, there(&[("n.md", "milk")])));
}

/// The old file stays, and it is no edit of the new one.
#[test]
fn without_a_backup_nothing_goes() {
    for is_deleted in [true, false] {
        let (_world, a, mut b) = two();
        a.put("p.jpg", "sun");
        settle(&[&a, &b]);
        match is_deleted {
            true => {
                a.remove("p.jpg");
                a.folder().mark_deleted("p.jpg").unwrap();
            }
            false => a.put("p.jpg", "moon"),
        }
        a.sync();
        fs::write(&b.store.backups, "no folder").unwrap();
        for _ in 0..3 {
            let report = b.sync();
            assert_eq!(report.failed.len(), 1, "{report:?}");
            assert_eq!(b.texts(), there(&[("p.jpg", "sun")]));
        }
        fs::remove_file(&b.store.backups).unwrap();
        b.restart();
        settle(&[&b, &a]);
        assert_eq!(a.texts(), b.texts());
        assert_eq!(
            (b.texts().len(), b.backups()),
            (usize::from(!is_deleted), vec!["sun".into()])
        );
    }
}

#[test]
fn nothing_goes_over_a_file_that_the_scan_leaves_out() {
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    a.sync();
    *b.store.left_out.lock().unwrap() = Some("p.jpg".into());
    b.put("p.jpg", "moon");
    for _ in 0..2 {
        let report = b.sync();
        assert!(
            report.failed[0].reason.contains("has its place"),
            "{report:?}"
        );
    }
    assert_eq!((b.got(), b.texts()), (0, there(&[("p.jpg", "moon")])));
}

/// A stop in the middle, and then no sync any more.
#[test]
fn sync_that_is_turned_off_leaves_every_file_at_its_place() {
    let mut is_moving = 0;
    // An update of your app can come before the next start, and then the file is an older one.
    for (steps, is_older) in (0..20).flat_map(|steps| [(steps, false), (steps, true)]) {
        let (_world, a, b) = before(Theirs::Edit);
        let mut plan: Vec<Option<Box<dyn FnOnce() + Send>>> = Vec::new();
        plan.resize_with(steps, || None);
        plan.push(Some(Box::new(|| {
            std::panic::resume_unwind(Box::new("stopped"))
        })));
        disk::plan(plan);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a.sync()));
        disk::plan(Vec::new());
        is_moving += usize::from(!a.store.home.join("p.jpg").exists());
        if is_older {
            let state = a.device.config.data_dir.join("state.db");
            let state = rusqlite::Connection::open(state).unwrap();
            state.pragma_update(None, "user_version", 7).unwrap();
        }
        a.device.bellhop.disconnect().unwrap();
        // The old one is there or in the backups, and the server has the new one.
        let texts = a.texts();
        let is_there = texts.get("p.jpg").is_some_and(|it| it == "sun");
        assert!(
            is_there != (a.backups() == ["sun"]),
            "{steps} {is_older}: {texts:?}"
        );
        assert!(!a.device.folder.join("state.db-parts").exists());
        drop(b);
    }
    assert!(is_moving > 0);
}

/// The server's database is from before the upload. A device with the file sends it again, and
/// for one without it the parts in the store are enough.
#[test]
fn a_file_that_the_server_has_lost_goes_up_again() {
    for has_parts in [true, false] {
        let (world, a, b) = two();
        a.put("n.md", "milk");
        settle(&[&a, &b]);
        let backup = world.server.backup();
        a.put("p.jpg", "sun");
        settle(&[&a, &b]);
        world.server.restore(backup);
        if !has_parts {
            world.server.store(std::collections::BTreeMap::clear);
        }
        for side in [&a, &b] {
            side.device
                .network
                .has_old_parts
                .store(true, Ordering::Relaxed);
        }
        settle(&[&b, &a]);
        assert!(b.sync().failed.is_empty() && a.sync().failed.is_empty());
        let c = side(world.device("c"));
        c.sync();
        assert_eq!(c.texts(), a.texts(), "{has_parts}");
        assert_eq!(b.texts(), a.texts());
    }
}

/// The folder can come back with the old file in it.
#[test]
fn a_folder_that_goes_during_a_move_takes_no_file_with_it() {
    for steps in 0..24 {
        let (_world, a, b) = two();
        a.put("sub/p.jpg", "sun");
        settle(&[&a, &b]);
        b.put("sub/p.jpg", "moon");
        b.sync();
        let [from, to] = ["home/sub", "away"].map(|it| a.device.folder.join(it));
        let mut plan: Vec<Option<Box<dyn FnOnce() + Send>>> = Vec::new();
        plan.resize_with(steps, || None);
        let (moon, here, away) = (there(&[("sub/p.jpg", "moon")]), from.clone(), to.clone());
        plan.push(Some(Box::new(move || fs::rename(here, away).unwrap())));
        disk::plan(plan);
        let _ = a.sync();
        disk::plan(Vec::new());
        let _ = a.sync();
        if from.exists() {
            // The old file has a backup, so the new one did not have to wait for the folder.
            assert_eq!(
                (a.texts(), a.backups()),
                (moon.clone(), vec!["sun".into()]),
                "{steps}"
            );
            assert!(!texts(&to).values().any(|it| it == "sun"), "{steps}");
        } else {
            fs::rename(to, from).unwrap();
        }
        // A file that could not be moved is tried again later.
        let mut a = a;
        a.restart();
        settle(&[&a, &b]);
        let all: Vec<_> = a.texts().into_values().collect();
        assert_eq!(all, ["moon"], "{steps}");
        assert_eq!(
            (a.backups(), b.texts()),
            (vec!["sun".into()], a.texts()),
            "{steps}"
        );
    }
}

/// Such as when another program puts the whole folder there again. The move goes by the folder
/// that has the file now, or it would wait for the old one for ever.
#[test]
fn a_file_that_comes_in_another_folder_goes_on() {
    for steps in 0..24 {
        for (is_edit, is_late) in [(true, false), (true, true), (false, false)] {
            let (_world, a, b) = two();
            b.put("sub/p.jpg", "sun");
            let [from, to] = ["home/sub", "away"].map(|it| b.device.folder.join(it));
            let mut plan: Vec<Option<Box<dyn FnOnce() + Send>>> = Vec::new();
            plan.resize_with(steps, || None);
            plan.push(Some(Box::new(move || {
                fs::rename(&from, &to).unwrap();
                fs::create_dir(&from).unwrap();
                for it in [".bellhop-moving", "p.jpg"] {
                    let _ = fs::rename(to.join(it), from.join(it));
                }
            })));
            if is_late {
                settle(&[&b, &a]);
                a.put("sub/p.jpg", "moon");
                a.sync();
            }
            disk::plan(plan);
            let _ = b.sync();
            disk::plan(Vec::new());
            let mut b = b;
            b.restart();
            settle(&[&b, &a]);
            let text = if is_late { "moon" } else { "sun" };
            assert_eq!(a.texts(), there(&[("sub/p.jpg", text)]), "{steps}");
            if is_edit {
                a.put("sub/p.jpg", "moon");
                settle(&[&a, &b]);
                assert_eq!(b.backups(), ["sun"], "{steps}");
            } else {
                b.remove("sub/p.jpg");
                b.hour_passes();
                settle(&[&b, &a]);
                assert_eq!(b.texts(), there(&[]), "{steps}");
            }
            assert_eq!(a.texts(), b.texts(), "{steps}");
        }
    }
}

/// The bytes are up, and then the server has another version before the record comes.
#[test]
fn an_upload_that_comes_second_is_still_there() {
    for is_deleted in [true, false] {
        let (_world, a, b) = two();
        a.put("p.jpg", "sun");
        settle(&[&a, &b]);
        b.put("p.jpg", "moon");
        match is_deleted {
            true => {
                a.remove("p.jpg");
                a.folder().mark_deleted("p.jpg").unwrap();
            }
            false => a.put("p.jpg", "star"),
        }
        let a = Arc::new(a);
        let first = a.clone();
        let comes = move || {
            disk::set_rest(Duration::ZERO);
            first.sync();
        };
        *b.device.network.before_write.lock().unwrap() = Some(Box::new(comes));
        settle(&[&b, &a]);
        let all: Vec<_> = b.texts().into_values().collect();
        let expected: &[&str] = if is_deleted {
            &["moon"]
        } else {
            &["star", "moon"]
        };
        assert_eq!(
            (&*all, a.texts()),
            (
                &*expected
                    .iter()
                    .map(|it| (*it).to_owned())
                    .collect::<Vec<_>>(),
                b.texts()
            )
        );
        assert_eq!(b.texts()["p.jpg"], "moon");
    }
}

/// Such as after the state file was lost. Its content is the one that the deletion is of.
#[test]
fn a_deletion_takes_a_file_that_nobody_here_has_uploaded() {
    let (_world, a, mut b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    b.folder = None;
    b.device.lose_state();
    b.restart();
    stops(&b.device.network, true);
    b.sync();
    a.remove("p.jpg");
    a.folder().mark_deleted("p.jpg").unwrap();
    settle(&[&a, &b]);
    stops(&b.device.network, false);
    settle(&[&b, &a]);
    assert_eq!((a.texts(), b.texts()), (there(&[]), there(&[])));
    assert_eq!(b.backups(), ["sun"]);
}

/// Such as after a crash of the computer.
#[test]
fn parts_that_the_disk_has_lost_come_again() {
    let (_world, a, mut b) = two();
    a.put("v.mov", &"x".repeat(2 * PART + 1));
    a.sync();
    b.device.config.file_time = Duration::ZERO;
    b.restart();
    b.sync();
    let parts = all_in(&b.device.config.data_dir.join("state.db-parts"));
    fs::write(&parts[0], "y".repeat(PART)).unwrap();
    b.sync();
    let report = b.sync();
    assert!(
        report.failed[0].reason.contains("damaged here"),
        "{report:?}"
    );
    assert_eq!(b.texts(), there(&[]));
    b.restart();
    (0..3).for_each(|_| drop(b.sync()));
    assert_eq!(b.texts(), a.texts());
}

type Plan = Vec<Option<Box<dyn FnOnce() + Send>>>;

/// These things happen before these calls to the disk.
fn plan(all: Vec<(usize, Box<dyn FnOnce() + Send>)>) {
    let mut plan = Plan::new();
    for (step, happens) in all {
        plan.resize_with(step, || None);
        plan.push(Some(happens));
    }
    disk::plan(plan);
}

/// Where the old file of "p.jpg" is while Bellhop moves it.
fn moving(side: &Side) -> PathBuf {
    let number = u64::from_be_bytes(ContentHash::of(b"p.jpg").0[..8].try_into().unwrap());
    let folder = side.store.home.join(".bellhop-moving");
    folder.join(format!("{number:016x}")).join("p.jpg")
}

/// An error of the disk does not say that nothing is there.
#[test]
fn a_look_that_fails_lets_no_file_go() {
    // An older stop has left a file, and then the state file was lost.
    for steps in 0..30 {
        let (_world, a, b) = before(Theirs::Edit);
        let old = moving(&a);
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, "old").unwrap();
        plan(vec![(steps, Box::new(disk::fail))]);
        a.sync();
        disk::plan(Vec::new());
        settle(&[&a, &b]);
        let all = anywhere(&[&a, &b]);
        assert!(
            ["old", "sun", "moon"]
                .iter()
                .all(|it| all.contains(&(*it).into())),
            "{steps}: {all:?}"
        );
    }
    // Sync goes off after a stop, and another file is at the place.
    disk::set_simple(true);
    for (stop, steps) in (0..30).flat_map(|stop| [0, 1, 2, 3].map(|it| (stop, it))) {
        let (_world, mut a, _b) = before(Theirs::Edit);
        plan(vec![(
            stop,
            Box::new(|| std::panic::resume_unwind(Box::new("stopped"))),
        )]);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a.sync()));
        disk::plan(Vec::new());
        a.restart();
        a.put("p.jpg", "edit");
        plan(vec![(steps, Box::new(disk::fail))]);
        a.device.bellhop.disconnect().unwrap();
        disk::plan(Vec::new());
        let all = anywhere(&[&a]);
        assert!(all.contains(&"edit".into()), "{stop} {steps}: {all:?}");
    }
    disk::set_simple(false);
}

/// Bellhop has taken out an edit that it did not know, and stops. Then another file takes the
/// place, on a drive that cannot rename without replacing.
#[test]
fn a_taken_place_ends_a_move_on_any_drive() {
    let mut is_taken = 0;
    for is_simple in [true, false] {
        disk::set_simple(is_simple);
        for (edit, stop) in (0..20).flat_map(|edit| (1..6).map(move |it| (edit, edit + it))) {
            let (_world, mut a, b) = before(Theirs::Edit);
            let place = a.store.home.join("p.jpg");
            let edits = move || drop(fs::write(place, "edit"));
            plan(vec![
                (edit, Box::new(edits)),
                (
                    stop,
                    Box::new(|| std::panic::resume_unwind(Box::new("stopped"))),
                ),
            ]);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a.sync()));
            disk::plan(Vec::new());
            let is_out = fs::read(moving(&a)).is_ok_and(|it| it == b"edit");
            is_taken += usize::from(is_simple && is_out);
            a.restart();
            a.put("p.jpg", "star");
            settle(&[&a, &b]);
            assert!(a.sync().failed.is_empty(), "{edit} {stop}");
            assert_eq!(a.texts(), b.texts(), "{edit} {stop}");
            let all = anywhere(&[&a, &b]);
            assert!(
                all.contains(&"star".into()) && all.contains(&"moon".into()),
                "{all:?}"
            );
            assert!(
                !is_out || all.contains(&"edit".into()),
                "{edit} {stop}: {all:?}"
            );
        }
    }
    disk::set_simple(false);
    assert!(is_taken > 0);
}

/// "p.jpg" is on the server, and "b" has left it there.
fn left() -> (World, Side, Side) {
    left_with(|_| {})
}

fn left_with(change: impl FnOnce(&mut testing::MemoryLimits)) -> (World, Side, Side) {
    disk::set_rest(Duration::ZERO);
    let (world, a, b) = World::with(change);
    let (a, b) = (side(a), side(b));
    b.store.leaves.store(true, Ordering::Relaxed);
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    assert_eq!((b.waiting(), b.got()), (vec![("p.jpg".into(), 3)], 0));
    (world, a, b)
}

impl Side {
    fn waiting(&self) -> Vec<(String, u64)> {
        let all = self.folder().waiting_files().unwrap().into_iter();
        all.map(|it| (it.name, it.size)).collect()
    }
}

/// It is no deletion, whatever time passes, and a sync with it asks no more than any other one.
#[test]
fn a_file_that_stays_on_the_server_is_not_deleted() {
    let (world, a, mut b) = left();
    let backup = world.server.backup();
    for _ in 0..2 {
        b.restart();
        b.hour_passes();
        let calls = b.device.network.calls.lock().unwrap().len();
        let report = b.sync();
        assert_eq!((report.applied, report.uploaded), (0, 0));
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(b.device.network.calls.lock().unwrap().len() - calls <= 2);
    }
    // Your user cannot have deleted it here.
    b.folder().mark_deleted("p.jpg").unwrap();
    // A new version stays there too.
    a.put("p.jpg", "stars");
    settle(&[&a, &b]);
    assert_eq!((b.waiting(), b.got()), (vec![("p.jpg".into(), 5)], 0));
    // Also after the server went back.
    world.server.restore(backup);
    settle(&[&b, &a]);
    b.hour_passes();
    settle(&[&b, &a]);
    assert_eq!(a.texts(), there(&[("p.jpg", "stars")]));
    assert_eq!(b.waiting(), [("p.jpg".into(), 5)]);
    // Another device deletes it.
    a.remove("p.jpg");
    a.folder().mark_deleted("p.jpg").unwrap();
    settle(&[&a, &b]);
    assert_eq!((b.waiting(), b.texts()), (vec![], there(&[])));
}

#[test]
fn a_file_comes_when_the_user_or_the_app_wants_it() {
    for is_user in [true, false] {
        let (_world, a, mut b) = left();
        // It was never here, so this says nothing.
        b.folder().mark_deleted("p.jpg").unwrap();
        match is_user {
            true => b.folder().download("p.jpg").unwrap(),
            false => b.store.leaves.store(false, Ordering::Relaxed),
        }
        stops(&b.device.network, true);
        b.sync();
        b.hour_passes();
        b.restart();
        b.sync();
        assert_eq!(b.waiting().len(), 1, "it is still on its way");
        // The wish holds for a new version too.
        a.put("p.jpg", "stars");
        a.sync();
        b.sync();
        stops(&b.device.network, false);
        settle(&[&b, &a]);
        assert_eq!((b.waiting(), b.texts()), (vec![], a.texts()));
        assert_eq!(b.texts(), there(&[("p.jpg", "stars")]));
        // From now on it is here, so each new version comes.
        b.store.leaves.store(true, Ordering::Relaxed);
        a.put("p.jpg", "moon");
        settle(&[&a, &b]);
        assert_eq!((b.waiting(), b.texts()), (vec![], a.texts()));
    }
}

/// The same content needs no transfer. Another one is a file of its own, and so is the one on
/// the server, without a download.
#[test]
fn a_file_at_the_name_of_one_on_the_server_replaces_nothing() {
    let (_world, a, b) = left();
    b.put("p.jpg", "sun");
    settle(&[&b, &a]);
    assert_eq!((b.waiting(), b.got(), b.sent()), (vec![], 0, 0));
    assert_eq!(a.texts(), b.texts());

    for is_note in [false, true] {
        let (_world, a, b) = left();
        b.store.is_note.store(is_note, Ordering::Relaxed);
        b.put("p.jpg", "moon");
        settle(&[&b, &a]);
        let waiting = b.waiting();
        assert_eq!((waiting.len(), b.got()), (1, 0));
        assert!(waiting[0].0.starts_with("p (from "), "{waiting:?}");
        let mut all: Vec<_> = a.texts().into_iter().collect();
        assert_eq!(all.pop(), Some(("p.jpg".into(), "moon".into())));
        assert_eq!(all, [(waiting[0].0.clone(), "sun".into())]);
        // Nothing is left to do.
        for side in [&a, &b] {
            let report = side.sync();
            assert_eq!((report.applied, report.uploaded), (0, 0), "{report:?}");
        }
    }

    // Another device has replaced or deleted the one that waits, so nobody needs it any more.
    for is_deleted in [false, true] {
        let (_world, a, b) = left();
        if is_deleted {
            a.remove("p.jpg");
            a.folder().mark_deleted("p.jpg").unwrap();
        } else {
            a.put("p.jpg", "star");
        }
        a.sync();
        b.put("p.jpg", "moon");
        settle(&[&b, &a]);
        let mut all: Vec<_> = a.texts().into_values().collect();
        all.sort();
        let mut expected = vec!["moon"];
        expected.extend((!is_deleted).then_some("star"));
        assert_eq!(all, expected);
        assert_eq!(b.waiting().len(), expected.len() - 1);
    }

    // It has deleted the one that waits and taken that back. So it replaced nothing.
    let (_world, a, b) = left();
    a.remove("p.jpg");
    a.folder().mark_deleted("p.jpg").unwrap();
    a.sync();
    a.put("p.jpg", "sun");
    a.sync();
    b.put("p.jpg", "moon");
    settle(&[&b, &a]);
    let all: BTreeSet<_> = a.texts().into_values().collect();
    assert_eq!(all, ["moon", "sun"].map(String::from).into());
    assert_eq!(b.waiting().len(), 1);

    // Your user has asked for it before.
    let (_world, a, b) = left();
    b.folder().download("p.jpg").unwrap();
    b.put("p.jpg", "moon");
    settle(&[&b, &a]);
    assert_eq!((b.waiting(), b.texts()), (vec![], a.texts()));
    assert_eq!(b.texts().len(), 2);

    // Another one with the same content waits too, and nobody has asked for that one.
    let (world, a, b) = two();
    b.store.leaves.store(true, Ordering::Relaxed);
    a.put("a.jpg", "sun");
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    let named: BTreeSet<_> = world.server.named().into_iter().collect();
    assert_eq!((b.waiting().len(), named.len()), (2, 2));
    b.folder().download("p.jpg").unwrap();
    b.put("p.jpg", "moon");
    settle(&[&b, &a]);
    let is_here = |it: &String| it.starts_with("p (from ");
    assert!(b.texts().keys().any(is_here), "{:?}", b.waiting());

    // Both names can also have one file.
    let (world, a, b) = two();
    b.store.leaves.store(true, Ordering::Relaxed);
    for name in ["a.jpg", "p.jpg"] {
        a.put(name, "sun");
        settle(&[&a, &b]);
    }
    let named: BTreeSet<_> = world.server.named().into_iter().collect();
    assert_eq!((b.waiting().len(), named.len()), (2, 1));
    b.folder().download("a.jpg").unwrap();
    b.put("a.jpg", "moon");
    settle(&[&b, &a]);
    let is_here = |it: &String| it.starts_with("a (from ");
    assert!(b.texts().keys().any(is_here), "{:?}", b.waiting());
}

/// A note of another app version comes under the name.
#[test]
fn a_note_takes_the_place_of_a_file_on_the_server() {
    let (_world, a, b) = left();
    a.store.is_note.store(true, Ordering::Relaxed);
    b.store.is_note.store(true, Ordering::Relaxed);
    a.put("p.jpg", "text");
    settle(&[&a, &b]);
    assert_eq!(
        (b.waiting(), b.texts()),
        (vec![], there(&[("p.jpg", "text")]))
    );
}

#[test]
fn only_the_version_that_the_user_saw_is_deleted() {
    let (_world, a, b) = left();
    let seen = b.folder().waiting_files().unwrap().remove(0);
    a.put("p.jpg", "moon");
    settle(&[&a, &b]);
    assert!(!b.folder().delete_waiting(&seen).unwrap());
    settle(&[&b, &a]);
    assert_eq!(a.texts(), there(&[("p.jpg", "moon")]));
    // Through a window and back.
    let seen = b.folder().waiting_files().unwrap().remove(0);
    let seen = serde_json::from_str(&serde_json::to_string(&seen).unwrap()).unwrap();
    assert!(b.folder().delete_waiting(&seen).unwrap());
    assert!(!b.folder().delete_waiting(&seen).unwrap());
    // Your user takes that back, and then deletes it all the same.
    b.folder().bring_back("p.jpg").unwrap();
    settle(&[&b, &a]);
    assert_eq!(a.texts(), there(&[("p.jpg", "moon")]));
    assert_eq!(
        b.folder().waiting_files().unwrap(),
        std::slice::from_ref(&seen)
    );
    assert!(b.folder().delete_waiting(&seen).unwrap());
    settle(&[&b, &a]);
    assert_eq!((a.texts(), b.waiting()), (there(&[]), vec![]));
}

/// Your user is in the list while a sync looks at the folder, or asks about a new version.
#[test]
fn what_the_user_says_during_a_sync_counts() {
    let cases = [(false, 0), (false, 1), (false, 3), (true, 0), (true, 1)];
    for (is_wanted, at) in cases.into_iter().chain([(true, 2), (true, 3)]) {
        let (_world, a, b) = left();
        let folder = b.folder().clone();
        let seen = folder.waiting_files().unwrap().remove(0);
        if is_wanted {
            folder.download("p.jpg").unwrap();
        }
        let mut delete: Happens = Box::new(move || assert!(folder.delete_waiting(&seen).unwrap()));
        if at == 3 {
            // In the second look, because no other one of this sync comes after it.
            let (store, second) = (b.store.clone(), delete);
            delete = Box::new(move || *store.in_scan.lock().unwrap() = Some(second));
        }
        let store = &b.store;
        let during = [
            &store.in_scan,
            &store.in_question,
            &store.in_path,
            &store.in_scan,
        ][at];
        *during.lock().unwrap() = Some(delete);
        settle(&[&b, &a]);
        assert_eq!((a.texts(), b.waiting()), (there(&[]), vec![]));
    }

    // Another file is at its name, and your user deletes it while it gets a name of its own.
    let (_world, a, b) = left();
    let folder = b.folder().clone();
    let seen = folder.waiting_files().unwrap().remove(0);
    b.put("p.jpg", "moon");
    b.folder().list_now();
    let delete = move || assert!(folder.delete_waiting(&seen).unwrap());
    *b.store.in_path.lock().unwrap() = Some(Box::new(delete));
    assert_eq!(b.sync().conflict_copies, []);
    settle(&[&b, &a]);
    assert!(b.store.in_path.lock().unwrap().is_none());
    assert_eq!(
        (a.texts(), b.waiting()),
        (there(&[("p.jpg", "moon")]), vec![])
    );

    // The app wants the file now, and your user deletes it during one of its questions.
    for (at, says_no) in (0..12).map(|it| (it / 2, it % 2 > 0)) {
        let (_world, a, b) = left();
        b.store.leaves.store(false, Ordering::Relaxed);
        let (folder, store) = (b.folder().clone(), b.store.clone());
        let seen = folder.waiting_files().unwrap().remove(0);
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        *b.store.at_question.lock().unwrap() = Some(Box::new(move |_| {
            if count.fetch_add(1, Ordering::Relaxed) == at {
                let is_deleted = folder.delete_waiting(&seen).unwrap();
                assert!(is_deleted, "{at}");
                store.leaves.store(says_no, Ordering::Relaxed);
            }
        }));
        b.sync();
        let was_asked = asked.load(Ordering::Relaxed) > at;
        *b.store.at_question.lock().unwrap() = None;
        settle(&[&b, &a]);
        let expected = if was_asked {
            there(&[])
        } else {
            there(&[("p.jpg", "sun")])
        };
        assert_eq!(
            (a.texts(), b.waiting()),
            (expected, vec![]),
            "{at} {says_no}"
        );
        assert!(was_asked || at > 1, "{at}");
    }

    let (_world, a, b) = left();
    a.put("p.jpg", "moon");
    a.sync();
    let folder = b.folder().clone();
    // Only the first question about the new version comes before its mark.
    let was_asked = Arc::new(AtomicBool::default());
    let once = was_asked.clone();
    *b.store.at_question.lock().unwrap() = Some(Box::new(move |file| {
        if file.size == 4 && !once.swap(true, Ordering::Relaxed) {
            folder.download("p.jpg").unwrap();
        }
    }));
    settle(&[&b]);
    *b.store.at_question.lock().unwrap() = None;
    assert!(was_asked.load(Ordering::Relaxed));
    assert_eq!(b.texts(), there(&[("p.jpg", "moon")]));
}

/// A copy to another drive can take long, and your user can delete the file during it. A yes to
/// that is true, and the file does not come back.
#[test]
fn a_deletion_counts_until_the_file_is_at_its_place() {
    // At once, because a deletion waits for the database while the file goes to its place, and
    // here that comes to its end only without an answer.
    let answers: Vec<_> = std::thread::scope(|all| {
        let one = |step| all.spawn(move || is_deleted_before(step));
        let all: Vec<_> = (0..16).map(one).collect();
        all.into_iter().map(|it| it.join().unwrap()).collect()
    });
    assert!(
        answers.contains(&true) && answers.contains(&false),
        "{answers:?}"
    );
}

/// Whether the deletion before this call to the disk was in time.
fn is_deleted_before(step: usize) -> bool {
    let (_world, a, b) = left();
    let folder = b.folder().clone();
    let seen = folder.waiting_files().unwrap().remove(0);
    folder.download("p.jpg").unwrap();
    let said = Arc::new(Mutex::new(None));
    let now = said.clone();
    let delete = move || *now.lock().unwrap() = folder.delete_waiting(&seen).ok();
    plan(vec![(step, Box::new(delete))]);
    b.sync();
    disk::plan(Vec::new());
    settle(&[&b, &a]);
    let is_deleted = *said.lock().unwrap() == Some(true);
    let expected = match is_deleted {
        true => there(&[]),
        false => there(&[("p.jpg", "sun")]),
    };
    assert_eq!(
        (a.texts(), b.texts()),
        (expected.clone(), expected),
        "{step}"
    );
    assert_eq!(b.waiting(), [], "{step}");
    is_deleted
}

/// The mark is written first, and then the record is accepted. Nothing that another device does
/// after a stop in between is lost.
#[test]
fn a_stop_beside_a_mark_deletes_nothing() {
    for (what, has_other) in [
        ("stays", false),
        ("edit", false),
        ("deletion", false),
        ("stays", true),
    ] {
        let mut more = 0;
        for steps in 0.. {
            let (_world, a, mut b) = two();
            b.store.leaves.store(true, Ordering::Relaxed);
            a.put("p.jpg", "sun");
            a.sync();
            if has_other {
                b.sync();
                b.put("p.jpg", "star");
            }
            let cancel = CancelToken::after(steps);
            let ended = b.device.bellhop.sync_if_on(&[b.folder()], &cancel);
            b.restart();
            match what {
                "edit" => a.put("p.jpg", "moon"),
                "deletion" => {
                    a.remove("p.jpg");
                    a.folder().mark_deleted("p.jpg").unwrap();
                }
                _ => {}
            }
            a.sync();
            b.hour_passes();
            settle(&[&b, &a]);
            let mut all: Vec<_> = a.texts().into_values().collect();
            all.sort();
            // Just before the record counts, the mark can be the only trace of a file. So there
            // the older version stays as well.
            let has_more = what != "stays" && all.last().is_some_and(|it| it == "sun");
            if has_more {
                all.pop();
                more += 1;
            }
            let end: &[&str] = match (what, has_other) {
                ("edit", _) => &["moon"],
                ("deletion", _) => &[],
                (_, false) => &["sun"],
                (_, true) => &["star", "sun"],
            };
            assert_eq!(all, end, "{what} {has_other} {steps}");
            assert_eq!(
                b.waiting().len(),
                usize::from(what != "deletion") + usize::from(has_more),
                "{what} {steps}"
            );
            if ended.is_ok() {
                assert!(steps > 5 && more <= 1, "{more}");
                break;
            }
        }
    }
}

/// Else no record would name the file on the server any more, and it would be deleted there.
#[test]
fn a_full_account_lets_go_of_no_file_on_the_server() {
    for wants in ["nobody", "user", "app"] {
        let (world, a, b) = left_with(|it| it.quota.records = 1);
        let account = a.device.account.place().0;
        let file = world.server.rows(account)[0].file_id;
        b.put("p.jpg", "moon");
        for _ in 0..3 {
            assert_eq!(b.sync().no_room.len(), 1, "{wants}");
            assert_eq!(world.server.rows(account)[0].file_id, file, "{wants}");
            // It has a name of its own by now, and the server has not heard of that.
            let copy = b.folder().waiting_files().unwrap().remove(0);
            match wants {
                "user" => b.folder().download(&copy.name).unwrap(),
                "app" => b.store.leaves.store(false, Ordering::Relaxed),
                _ => {}
            }
        }
        // Without the other file, there is no conflict any more.
        b.folder()
            .delete_waiting(&b.folder().waiting_files().unwrap()[0])
            .unwrap();
        settle(&[&b, &a]);
        assert_eq!(a.texts(), there(&[("p.jpg", "moon")]), "{wants}");
    }
}

/// Something else has the name of its copy, or the server goes back just as that arrives.
#[test]
fn a_copy_that_the_server_has_not_heard_of_lets_go_of_no_file() {
    for is_taken in [true, false] {
        let (world, a, b) = left_with(|it| it.quota.records = 1);
        let account = a.device.account.place().0;
        let file = world.server.rows(account)[0].file_id;
        b.put("p.jpg", "moon");
        if !is_taken {
            let (server, backup) = (world.server.clone(), world.server.backup());
            let restore = move || server.restore(backup);
            *b.device.network.before_write.lock().unwrap() = Some(Box::new(restore));
        }
        b.sync();
        let copy = b.waiting().remove(0).0;
        if is_taken {
            b.put(&copy, "star");
        }
        for _ in 0..4 {
            let report = b.sync();
            assert_eq!(world.server.rows(account)[0].file_id, file, "{is_taken}");
            let named = report.failed.iter().any(|it| it.record.name == copy);
            assert_eq!(named, is_taken, "{report:?}");
        }
    }
}

/// Only this device knows that the server has "moon", since the server went back. Meanwhile,
/// another device changes or deletes the version from before it. Your user can want the file,
/// or put something else at its name.
#[test]
fn a_restore_with_another_edit_lets_go_of_no_file() {
    for at in 0..36 {
        let (is_edit, stops) = (at & 1 > 0, at & 2 > 0);
        let (says, puts) = (
            ["", "wants", "app"][at / 12],
            ["", "sky", "star"][at / 4 % 3],
        );
        let (world, a, b) = left();
        let c = side(world.device("c"));
        settle(&[&c]);
        let backup = world.server.backup();
        a.put("p.jpg", "moon");
        a.sync();
        if stops {
            // Between the mark and the entry of its file.
            let state = b.device.config.data_dir.join("state.db");
            let state = rusqlite::Connection::open(state).unwrap();
            let stop = "CREATE TRIGGER stop BEFORE INSERT ON files_here
                BEGIN SELECT RAISE(ABORT, 'the app ends'); END";
            state.execute_batch(stop).unwrap();
            let ended = b.device.bellhop.sync_if_on(&[b.folder()], &b.device.cancel);
            assert!(ended.is_err());
            assert_eq!(b.waiting(), [("p.jpg".into(), 4)]);
            state.execute_batch("DROP TRIGGER stop").unwrap();
        }
        b.sync();
        world.server.restore(backup);
        if is_edit {
            c.put("p.jpg", "star");
        } else {
            c.remove("p.jpg");
            c.folder().mark_deleted("p.jpg").unwrap();
        }
        match says {
            "wants" => b.folder().download("p.jpg").unwrap(),
            "app" => b.store.leaves.store(false, Ordering::Relaxed),
            _ => {}
        }
        if !puts.is_empty() {
            b.put("p.jpg", puts);
        }
        settle(&[&c, &b]);
        world.server.purge();
        settle(&[&b, &c]);
        let mut all: Vec<_> = c.texts().into_values().collect();
        all.sort();
        let mut both = vec!["moon"];
        both.extend((puts == "sky").then_some("sky"));
        both.extend((is_edit || puts == "star").then_some("star"));
        assert_eq!(all, both, "{is_edit} {stops} {says} {puts}");
        assert_eq!(b.waiting().len() + b.texts().len(), both.len());
        if !says.is_empty() {
            assert!(b.texts().values().any(|it| it == "moon"), "{says} {puts}");
        }
    }
}

/// The same, and the first sync after the restore stops. Then this device can have the record of
/// "star" beside the mark of "moon", and your user puts something else there.
#[test]
fn a_stop_after_a_restore_lets_go_of_no_file() {
    // The third device can also edit its version once more after the stop.
    for (steps, last) in (0..).flat_map(|it| [(it, "star"), (it, "comet")]) {
        let (world, a, b) = left();
        let c = side(world.device("c"));
        settle(&[&c]);
        let backup = world.server.backup();
        a.put("p.jpg", "moon");
        a.sync();
        b.sync();
        world.server.restore(backup);
        c.put("p.jpg", "star");
        settle(&[&c]);
        let cancel = CancelToken::after(steps);
        let is_over = b.device.bellhop.sync_if_on(&[b.folder()], &cancel).is_ok();
        b.put("p.jpg", "sky");
        c.put("p.jpg", last);
        settle(&[&c, &b]);
        world.server.purge();
        settle(&[&b, &c]);
        let all: BTreeSet<_> = c.texts().into_values().collect();
        for text in ["moon", "sky", last] {
            assert!(all.contains(text), "{steps} {all:?}");
        }
        if is_over && last == "comet" {
            break;
        }
    }
}

/// The copy of a conflict is at the server before the edit. The user deletes it on a device that
/// has neither, just before the edit takes the other name of the file.
#[test]
fn a_deleted_copy_that_waits_comes_back() {
    for is_wanted in [false, true] {
        let (world, a, b) = left();
        let c = side(world.device("c"));
        c.store.leaves.store(true, Ordering::Relaxed);
        settle(&[&c]);
        stops(&b.device.network, true);
        b.put("p.jpg", "moon");
        b.sync();
        c.sync();
        let copy = c.folder().waiting_files().unwrap().remove(0);
        assert!(copy.name.starts_with("p (from "), "{copy:?}");
        assert!(c.folder().delete_waiting(&copy).unwrap());
        let b = Arc::new(b);
        let other = b.clone();
        *c.device.network.before_write.lock().unwrap() = Some(Box::new(move || {
            disk::set_rest(Duration::ZERO);
            stops(&other.device.network, false);
            other.sync();
        }));
        let mut kept = c.sync().kept.clone();
        if is_wanted {
            c.folder().download("p.jpg").unwrap();
        }
        kept.extend(c.sync().kept.clone());
        assert_eq!(kept.len(), 1, "{kept:?}");
        c.sync();
        world.server.purge();
        settle(&[&c, &b, &a]);
        let mut all: Vec<_> = a.texts().into_values().collect();
        all.sort();
        assert_eq!(all, ["moon", "sun"]);
    }
}

/// The mark is there and its record is not, when your user puts another file at the name.
#[test]
fn a_stop_beside_a_mark_holds_up_no_other_file() {
    for (steps, is_edited) in (0..).flat_map(|it| [(it, false), (it, true)]) {
        let (_world, a, b) = two();
        b.store.leaves.store(true, Ordering::Relaxed);
        a.put("p.jpg", "sun");
        a.sync();
        let cancel = CancelToken::after(steps);
        let is_over = b.device.bellhop.sync_if_on(&[b.folder()], &cancel).is_ok();
        b.put("p.jpg", "star");
        if is_edited {
            a.put("p.jpg", "moon");
        }
        settle(&[&a, &b]);
        assert_eq!(b.sync().failed, [], "{steps}");
        let all: BTreeSet<_> = a.texts().into_values().collect();
        let last = if is_edited { "moon" } else { "sun" };
        assert!(
            all.contains("star") && all.contains(last),
            "{steps} {all:?}"
        );
        if is_over && is_edited {
            break;
        }
    }
}

/// The server has deleted the version that waits here, and got the same content as another file.
/// The new name is for that one, so nobody has to send it again. After a restore of the server
/// and its file store, or when the store has lost the newer one, only the older one can be
/// there, and then that one stays.
#[test]
fn a_waiting_file_that_the_server_has_deleted_and_got_again_stays() {
    for (store, says) in [
        ("purged", ""),
        ("purged", "wants"),
        ("purged", "app"),
        ("restored", ""),
        ("lost", ""),
        ("lost, and nobody knows", ""),
    ] {
        let (world, a, b) = left();
        let c = side(world.device("c"));
        c.store.leaves.store(true, Ordering::Relaxed);
        let backup = world.server.backup();
        a.put("p.jpg", "star");
        a.sync();
        if store == "purged" {
            world.server.purge();
        }
        a.put("p.jpg", "sun");
        a.sync();
        c.sync();
        if store != "purged" {
            let new = world.server.named()[0];
            if store == "restored" {
                world.server.restore(backup);
            }
            (world.server).store(|parts| parts.retain(|at, _| at.1 != new));
            if store != "lost, and nobody knows" {
                c.folder().download("p.jpg").unwrap();
                c.sync();
            }
        }
        match says {
            "wants" => b.folder().download("p.jpg").unwrap(),
            "app" => b.store.leaves.store(false, Ordering::Relaxed),
            _ => {}
        }
        b.put("p.jpg", "moon");
        assert_eq!(b.sync().failed, [], "{store} {says}");
        settle(&[&b, &c]);
        assert_eq!(b.texts().len(), 1 + usize::from(!says.is_empty()));
        world.server.purge();
        // The device that has sent both is gone.
        let d = side(world.device("d"));
        settle(&[&d]);
        assert_eq!(d.sync().failed, []);
        let all: BTreeSet<_> = d.texts().into_values().collect();
        assert_eq!(all, ["moon", "sun"].map(String::from).into());
    }
}

/// The new name needs no download, so the file is there before the deletion counts. Nothing is
/// lost, and your user can delete it once more.
#[test]
fn a_deletion_during_a_new_name_can_leave_a_file_with_bytes_that_are_here() {
    let (_world, a, b) = left();
    let folder = b.folder().clone();
    let seen = folder.waiting_files().unwrap().remove(0);
    b.put("q.jpg", "sun");
    b.sync();
    b.put("p.jpg", "moon");
    b.folder().list_now();
    let delete = move || assert!(folder.delete_waiting(&seen).unwrap());
    *b.store.in_path.lock().unwrap() = Some(Box::new(delete));
    assert_eq!(b.sync().conflict_copies.len(), 1);
    settle(&[&b, &a]);
    let all: Vec<_> = a.texts().into_iter().collect();
    assert_eq!((all.len(), a.texts()), (3, b.texts()));
    assert!(all[0].0.starts_with("p (from ") && all[0].1 == "sun");
}

/// Each of the two still saw the file under the name that the other one replaced. Only a device
/// that had it under the name of the other one has a backup, such as the one that made it.
#[test]
fn the_last_two_names_of_a_file_can_be_replaced_at_once() {
    for waits in [false, true] {
        let (world, a, b) = two();
        let c = side(world.device("c"));
        for side in [&a, &b] {
            side.store.leaves.store(waits, Ordering::Relaxed);
        }
        c.put("n.jpg", "sun");
        c.sync();
        c.put("album.jpg", "sun");
        c.sync();
        settle(&[&a, &b]);
        let named: BTreeSet<_> = world.server.named().into_iter().collect();
        assert_eq!((c.texts().len(), named.len()), (2, 1));
        a.folder().download("album.jpg").unwrap();
        b.folder().download("n.jpg").unwrap();
        settle(&[&a, &b]);
        a.put("album.jpg", "star");
        b.put("n.jpg", "moon");
        settle(&[&a, &b]);
        settle(&[&c, &a, &b]);
        for side in [&a, &b] {
            assert_eq!(side.backups().contains(&"sun".into()), !waits);
        }
        assert!(c.backups().contains(&"sun".into()));
        assert!(!c.texts().values().any(|it| it == "sun"));
    }
}

/// A sync brings "p.jpg" back as the last name of its file, and then finds another picture under
/// that name. It has just written a large file there, and asks the app for no note.
#[test]
fn a_large_file_that_has_just_come_back_is_not_read_as_a_note() {
    let (_world, a, b) = two();
    deletes_one_of_two_names(&a, &b);
    let a = Arc::new(Mutex::new(a));
    let other = a.clone();
    *b.device.network.before_write.lock().unwrap() = Some(Box::new(move || {
        disk::set_rest(Duration::ZERO);
        let a = other.lock().unwrap();
        a.put("q.jpg", "star");
        a.sync();
    }));
    b.sync();
    let a = a.lock().unwrap();
    a.put("p.jpg", "moon");
    a.sync();
    let report = b.sync();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.kept[0].name, "p.jpg");
    let copy = report.conflict_copies[0].name.clone();
    settle(&[&a, &b]);
    let all = there(&[("p.jpg", "sun"), ("q.jpg", "star"), (&copy, "moon")]);
    assert_eq!((a.texts(), b.texts()), (all.clone(), all));
}

/// The phone has seen the deletion, and its new pictures come after it. The restore counts from a
/// lower number again, so for the laptop the deletion seems to be the later one.
#[test]
fn a_deleted_copy_can_come_back_after_a_restore() {
    for is_restored in [false, true] {
        let (world, a, b) = two();
        let backup = world.server.backup();
        for text in ["milk", "bread", "salt"] {
            a.put("n.md", text);
            a.sync();
        }
        deletes_one_of_two_names(&a, &b);
        settle(&[&b, &a]);
        a.put("p.jpg", "moon");
        a.put("q.jpg", "star");
        if is_restored {
            world.server.restore(backup);
        }
        a.sync();
        let report = b.sync();
        settle(&[&a, &b]);
        let mut all = there(&[("n.md", "salt"), ("q.jpg", "star"), ("p.jpg", "moon")]);
        if is_restored {
            assert_eq!(report.kept[0].name, "p.jpg");
            all.insert("p.jpg".into(), "sun".into());
            all.insert(report.conflict_copies[0].name.clone(), "moon".into());
        }
        assert_eq!((a.texts(), b.texts()), (all.clone(), all));
    }
}

/// The app wants the files now, and that is no yes to their deletion.
#[test]
fn deletions_of_waiting_files_wait_for_a_yes_too() {
    let (_world, a, b) = left();
    a.put("q.jpg", "moon");
    settle(&[&a, &b]);
    for name in ["p.jpg", "q.jpg"] {
        a.remove(name);
        a.folder().mark_deleted(name).unwrap();
    }
    let paused = a.sync().paused[0].clone();
    a.device.bellhop.approve_deletes(&paused).unwrap();
    a.sync();
    for wants in ["nobody", "user", "app"] {
        match wants {
            "user" => b.folder().download("p.jpg").unwrap(),
            "app" => b.store.leaves.store(false, Ordering::Relaxed),
            _ => {}
        }
        assert_eq!(b.sync().paused[0].count, 2, "{wants}");
    }
    let paused = b.sync().paused[0].clone();
    b.device.bellhop.approve_deletes(&paused).unwrap();
    settle(&[&b, &a]);
    assert_eq!(
        (b.waiting(), a.texts(), b.texts()),
        (vec![], there(&[]), there(&[]))
    );

    // Two of four are few enough, and each counts once.
    let (_world, a, b) = left();
    for name in ["q.jpg", "r.jpg", "s.jpg"] {
        a.put(name, name);
    }
    settle(&[&a, &b]);
    for name in ["p.jpg", "q.jpg"] {
        a.remove(name);
        a.folder().mark_deleted(name).unwrap();
    }
    assert!(a.sync().paused.is_empty());
    b.store.leaves.store(false, Ordering::Relaxed);
    assert!(b.sync().paused.is_empty());
    settle(&[&b, &a]);
    assert_eq!((b.texts(), a.texts().len()), (a.texts(), 2));
}

/// Your user wants the file, and it has just been deleted on another device.
#[test]
fn a_wanted_file_that_is_deleted_elsewhere_goes() {
    let (_world, a, b) = left();
    a.remove("p.jpg");
    a.folder().mark_deleted("p.jpg").unwrap();
    a.sync();
    b.folder().download("p.jpg").unwrap();
    settle(&[&b, &a]);
    assert_eq!(
        (b.waiting(), a.texts(), b.texts()),
        (vec![], there(&[]), there(&[]))
    );
}

/// The server is back at a time before the upload, and the device with the file is gone. The
/// store still has all of it, until a purge comes that finds no record with its name.
#[test]
fn a_file_that_only_the_store_has_is_not_lost() {
    for (is_whole, wants) in [
        (true, "nobody"),
        (true, "user"),
        (true, "app"),
        (false, "nobody"),
        (false, "user"),
    ] {
        let (world, a, mut b) = left();
        a.put("n.md", "milk");
        settle(&[&a, &b]);
        let backup = world.server.backup();
        a.put("q.jpg", "moon");
        settle(&[&a, &b]);
        world.server.restore(backup);
        if !is_whole {
            world.server.store(BTreeMap::clear);
        }
        match wants {
            "user" => b.folder().download("q.jpg").unwrap(),
            "app" => b.store.leaves.store(false, Ordering::Relaxed),
            _ => {}
        }
        let failed: Vec<_> = b.sync().0.failed;
        assert_eq!(failed.len(), usize::from(!is_whole), "{wants} {failed:?}");
        assert!(failed.iter().all(|it| it.is_lost_file()));
        world.server.purge();
        if wants == "nobody" || !is_whole {
            assert!(b.waiting().contains(&("q.jpg".to_owned(), 4)));
        }
        b.restart();
        b.folder().download("q.jpg").unwrap();
        b.sync();
        assert_eq!(b.texts().contains_key("q.jpg"), is_whole);
    }
}

/// The hash of a file is all that says which one waits.
fn text_of<'a>(texts: &'a [String], file: &WaitingFile) -> &'a String {
    let file = serde_json::to_value(file).unwrap();
    let is_it = |it: &&String| serde_json::json!(ContentHash::of(it.as_bytes()).0) == file["hash"];
    texts.iter().find(is_it).unwrap()
}

/// Three devices leave files on the server or get them, in any order. The server goes back to a
/// backup, and deletes what no record names. In the end, each text is on all devices that nobody
/// has replaced or deleted.
fn nothing_that_waits_is_lost(seed: u64) {
    const NAMES: [&str; 3] = ["p.jpg", "q.jpg", "sub/r.jpg"];
    disk::set_rest(Duration::ZERO);
    let mut rng = Rng::new(seed);
    let (world, a, b) = World::new();
    let mut sides = [side(a), side(b), side(world.device("c"))];
    let (mut texts, mut gone) = (Vec::<String>::new(), BTreeSet::new());
    let mut backup = world.server.backup();
    let mut story = Vec::new();
    let all_sync = |sides: &[Side; 3]| {
        // Twice, so that each one has heard of all the others.
        (0..6).all(|it| {
            let side = &sides[it % 3];
            let report = side
                .device
                .bellhop
                .sync_if_on(&[side.folder()], &side.device.cancel);
            report.is_ok_and(|it| it.unwrap().failed.is_empty())
        })
    };
    // One that was removed here comes only when somebody asks for it.
    let all_come = |sides: &[Side; 3]| {
        for _ in 0..2 {
            for side in sides {
                for it in side.folder().waiting_files().unwrap() {
                    side.folder().download(&it.name).unwrap();
                }
            }
            settle(&[&sides[0], &sides[1], &sides[2]]);
        }
    };
    for step in 0..40 {
        let (at, name) = (rng.below(3), NAMES[rng.below(3)]);
        let (what, less) = (rng.below(20), rng.below(30));
        story.push((what, at, name, less));
        let side = &sides[at];
        let old = fs::read_to_string(side.store.home.join(name)).ok();
        let waiting = side.folder().waiting_files().unwrap();
        match what {
            0..=3 => {
                gone.extend(old);
                texts.push(format!("text {step}"));
                side.put(name, texts.last().unwrap());
            }
            4 if old.is_some() => {
                gone.extend(old);
                side.remove(name);
                side.folder().mark_deleted(name).unwrap();
            }
            5 | 6 => drop(side.store.leaves.fetch_xor(true, Ordering::Relaxed)),
            7 if !waiting.is_empty() => {
                let it = &waiting[less % waiting.len()];
                side.folder().download(&it.name).unwrap();
            }
            8 if !waiting.is_empty() => {
                let it = &waiting[less % waiting.len()];
                if side.folder().delete_waiting(it).unwrap() {
                    gone.insert(text_of(&texts, it).clone());
                }
            }
            9 => stops(&side.device.network, less % 2 == 0),
            10 => sides[at].restart(),
            11 => {
                let cancel = CancelToken::after(less.try_into().unwrap());
                let _ = side.device.bellhop.sync_if_on(&[side.folder()], &cancel);
            }
            12 => backup = world.server.backup(),
            13 => world.server.restore(backup.clone()),
            // Some days later. A device that has not synced for so long is a gap of its own.
            14 if all_sync(&sides) => world.server.purge(),
            // Whether it can go now or not.
            16 => drop(side.frees(name)),
            // A new name, or the place of another file.
            15 if old.is_some() => {
                let to = NAMES[less % 3];
                if to != name {
                    gone.extend(fs::read_to_string(side.store.home.join(to)).ok());
                    fs::create_dir_all(side.store.home.join("sub")).unwrap();
                    rename(side, name, to);
                    side.folder().mark_deleted(name).unwrap();
                }
            }
            _ => drop((side.device.bellhop).sync_if_on(&[side.folder()], &side.device.cancel)),
        }
    }
    for side in &sides {
        stops(&side.device.network, false);
        side.store.leaves.store(false, Ordering::Relaxed);
    }
    all_come(&sides);
    world.server.purge();
    all_come(&sides);
    // Many deletions wait for a yes on one device, and then on the next.
    for side in sides.iter().cycle().take(9) {
        for paused in &side.sync().paused {
            side.device.bellhop.approve_deletes(paused).unwrap();
        }
        all_come(&sides);
    }
    // After a restore the server can be without a file that waits. Its entry stays, and so does
    // the file at its name, until your user lets go of it. That text must be old, so it does not
    // count as deleted here.
    for side in &sides {
        for it in side.folder().waiting_files().unwrap() {
            let report = side.sync();
            let is_lost = bellhop_sync::FailedRecord::is_lost_file;
            assert!(report.failed.iter().any(is_lost), "{seed} {it:?} {story:?}");
            assert!(side.folder().delete_waiting(&it).unwrap());
        }
    }
    all_come(&sides);
    let all = sides[0].texts();
    for side in &sides {
        assert_eq!(
            (side.waiting(), side.texts()),
            (vec![], all.clone()),
            "{seed} {story:?}"
        );
    }
    let there: BTreeSet<_> = all.into_values().collect();
    let is_lost = |it: &&String| !gone.contains(*it) && !there.contains(*it);
    let lost: Vec<_> = texts.iter().filter(is_lost).collect();
    assert!(
        lost.is_empty(),
        "{seed}: {lost:?} is nowhere, after {story:?}"
    );
}

/// Two devices have a picture of their own under one name, the server goes back to a backup
/// without either, and the device that left one of them there gets a new picture at its name.
#[test]
fn a_waiting_file_stays_after_a_conflict_a_restore_and_a_new_file() {
    for left_out in ["nothing", "conflict", "restore", "new picture"] {
        disk::set_rest(Duration::ZERO);
        let (world, a, b) = World::new();
        let (a, b, c) = (side(a), side(b), side(world.device("c")));
        let before = world.server.backup();
        c.store.leaves.store(true, Ordering::Relaxed);
        b.put("p.jpg", "sun");
        if left_out != "conflict" {
            a.put("p.jpg", "moon");
        }
        b.sync();
        c.sync();
        assert_eq!(c.waiting(), [("p.jpg".into(), 3)]);
        if left_out != "restore" {
            world.server.restore(before);
        }
        if left_out != "new picture" {
            c.put("p.jpg", "rain");
        }
        settle(&[&a, &b, &c]);
        let mut all: Vec<_> = a.texts().into_values().collect();
        all.sort();
        let mut expected = vec!["moon", "rain", "sun"];
        expected.retain(|it| {
            !matches!(
                (left_out, *it),
                ("conflict", "moon") | ("new picture", "rain")
            )
        });
        assert_eq!(all, expected, "{left_out}");
    }
}

/// Nobody can tell that this is a short absence, because Bellhop watches the waiting file at
/// this name and not the new one. Both stay, and the one that your user puts there last wins.
#[test]
fn a_waiting_file_takes_the_place_of_a_new_one_that_is_away() {
    let (_world, a, b) = two();
    b.store.leaves.store(true, Ordering::Relaxed);
    a.put("sub/p.jpg", "sun");
    settle(&[&a, &b]);
    b.put("sub/p.jpg", "moon");
    b.folder().list_now();
    let (home, away) = (b.store.home.join("sub"), b.device.folder.join("away"));
    fs::rename(&home, &away).unwrap();
    b.folder().download("sub/p.jpg").unwrap();
    b.sync();
    assert_eq!(b.texts(), there(&[("sub/p.jpg", "sun")]));
    assert_eq!(texts(&away), there(&[("p.jpg", "moon")]));
    fs::rename(away.join("p.jpg"), home.join("p.jpg")).unwrap();
    settle(&[&b, &a]);
    assert_eq!(a.texts(), there(&[("sub/p.jpg", "moon")]));
    assert_eq!(a.backups(), ["sun"]);
}

#[test]
fn nothing_that_waits_is_lost_in_any_order() {
    let number = |name| {
        std::env::var(name)
            .ok()
            .map(|it| it.parse::<u64>().unwrap())
    };
    let first = number("BELLHOP_FIRST_SEED").unwrap_or(0);
    let last = first + number("BELLHOP_DISK_SEEDS").unwrap_or(40);
    let next = std::sync::atomic::AtomicU64::new(first);
    let failed = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|scope| {
        for _ in 0..2 * std::thread::available_parallelism().unwrap().get() {
            scope.spawn(|| {
                while let Some(seed) =
                    Some(next.fetch_add(1, Ordering::Relaxed)).filter(|it| *it < last)
                {
                    if std::panic::catch_unwind(|| nothing_that_waits_is_lost(seed)).is_err() {
                        // Also when the app or the library fails, which does not know the seed.
                        println!("BELLHOP_FIRST_SEED={seed} BELLHOP_DISK_SEEDS=1 replays it");
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    assert_eq!(failed.into_inner(), 0, "of {} orders", last - first);
}

/// "p.jpg" and "q.jpg" are one file on both devices, and the second one deletes "p.jpg".
fn deletes_one_of_two_names(a: &Side, b: &Side) {
    a.put("p.jpg", "sun");
    a.sync();
    a.put("q.jpg", "sun");
    settle(&[a, b]);
    b.remove("p.jpg");
    b.folder().mark_deleted("p.jpg").unwrap();
}

/// "p.jpg" is on both devices, and the first one gives it the name "q.jpg".
fn renamed(is_marked: bool) -> (World, Side, Side) {
    let (world, a, b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    rename(&a, "p.jpg", "q.jpg");
    // The app did it itself, so the old name goes before anybody has read the new one.
    if is_marked {
        a.folder().mark_deleted("p.jpg").unwrap();
    }
    (world, a, b)
}

fn rename(side: &Side, from: &str, to: &str) {
    let [from, to] = [from, to].map(|it| side.store.home.join(it));
    fs::rename(from, to).unwrap();
}

#[test]
fn a_new_name_moves_no_bytes() {
    // The second device can sync between the new name and the end of the old one, or only later.
    for (is_marked, is_often) in [(true, false), (false, false), (false, true)] {
        let (_world, a, b) = renamed(is_marked);
        // Nobody asks about a file whose bytes are here.
        b.store.leaves.store(true, Ordering::Relaxed);
        a.sync();
        if is_often {
            b.sync();
            assert_eq!(b.texts(), there(&[("p.jpg", "sun"), ("q.jpg", "sun")]));
        }
        a.hour_passes();
        a.sync();
        settle(&[&b, &a]);
        assert_eq!((a.sent(), b.got()), (1, 1), "{is_marked} {is_often}");
        assert_eq!(a.texts(), there(&[("q.jpg", "sun")]));
        assert_eq!((b.texts(), b.backups()), (a.texts(), vec!["sun".into()]));
    }
}

#[test]
fn two_files_change_their_names_with_each_other() {
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    a.put("q.jpg", "moon");
    settle(&[&a, &b]);
    rename(&a, "p.jpg", "r");
    rename(&a, "q.jpg", "p.jpg");
    rename(&a, "r", "q.jpg");
    settle(&[&a, &b]);
    assert_eq!(a.sent(), 2);
    assert_eq!(a.texts(), there(&[("p.jpg", "moon"), ("q.jpg", "sun")]));
    assert_eq!(b.texts(), a.texts());
}

/// The other device deletes or replaces the old file at each moment of a rename. The server lets go
/// at once of what no record names.
#[test]
fn a_change_of_the_old_file_takes_no_bytes_from_the_new_name() {
    for (edit, moment, stops) in (0..5).flat_map(|at| {
        [None, Some("moon")]
            .into_iter()
            .flat_map(move |edit| [false, true].map(|stops| (edit, at, stops)))
    }) {
        let case = format!("{edit:?} {moment} {stops}");
        let (world, mut a, b) = renamed(false);
        match edit {
            Some(text) => b.put("p.jpg", text),
            None => {
                b.remove("p.jpg");
                b.folder().mark_deleted("p.jpg").unwrap();
            }
        }
        let (b, server) = (Arc::new(b), world.server.clone());
        let other = {
            let b = b.clone();
            move || {
                b.sync();
                server.purge();
            }
        };
        let during = |a: &Side| {
            let other = Box::new(other.clone());
            *a.device.network.before_write.lock().unwrap() = Some(other);
        };
        if moment == 0 {
            other();
        }
        if moment == 1 {
            during(&a);
        }
        a.sync();
        world.server.purge();
        let named = || {
            let files = world.server.named();
            (files.len(), files.iter().collect::<BTreeSet<_>>().len())
        };
        // Both names have records with one file. Before that, the server can have let go of it, and
        // then it goes up once more.
        if moment >= 2 {
            assert_eq!(named(), (2, 1), "{case}");
        }
        if stops {
            a.restart();
        }
        if moment == 2 {
            other();
        }
        if moment == 3 {
            during(&a);
        }
        let _ = a.folder().mark_deleted("p.jpg");
        a.sync();
        assert!(a.device.network.before_write.lock().unwrap().is_none());
        world.server.purge();
        if moment == 4 {
            other();
        }
        for _ in 0..3 {
            for side in [&a, &*b] {
                let report = side.sync();
                assert!(report.failed.is_empty(), "{case}: {report:?}");
                world.server.purge();
            }
        }
        let c = side(world.device("c"));
        assert!(c.sync().failed.is_empty(), "{case}");
        let mut all = there(&[("q.jpg", "sun")]);
        all.extend(edit.map(|text| ("p.jpg".to_owned(), text.to_owned())));
        for side in [&c, &a, &*b] {
            assert_eq!(side.texts(), all, "{case}");
        }
    }
}

/// The file on the server gets a second name first, as when a new file comes to its place.
#[test]
fn a_file_with_a_new_name_replaces_no_waiting_one() {
    for stops in [false, true] {
        let (world, a, mut b) = two();
        a.put("p.jpg", "sun");
        b.put("q.jpg", "moon");
        b.sync();
        b.store.leaves.store(true, Ordering::Relaxed);
        a.sync();
        b.sync();
        assert_eq!(b.waiting(), [("p.jpg".into(), 3)]);
        rename(&b, "q.jpg", "p.jpg");
        b.folder().mark_deleted("q.jpg").unwrap();
        b.sync();
        if stops {
            b.restart();
        }
        settle(&[&b, &a]);
        world.server.purge();
        let c = side(world.device("c"));
        settle(&[&c, &a, &b]);
        for side in [&a, &c] {
            let texts: BTreeSet<_> = side.texts().into_values().collect();
            assert_eq!(texts, BTreeSet::from(["moon".into(), "sun".into()]));
        }
        assert_eq!(b.sent(), 1);
    }
}

/// Several files here have the content, and in one of the two rounds the one that is looked at
/// first is away, whatever their order is.
#[test]
fn a_new_name_finds_the_copy_that_is_here() {
    let (_world, a, b) = two();
    a.put("k.jpg", "sun");
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    let got = b.got();
    for (gone, new) in [
        (&["k.jpg"][..], "q.jpg"),
        (&["p.jpg", "q.jpg"][..], "r.jpg"),
    ] {
        gone.iter()
            .for_each(|name| rename(&b, name, &format!("../{name}")));
        a.put(new, "sun");
        a.sync();
        b.sync();
        assert_eq!((b.got(), &*b.texts()[new]), (got, "sun"));
        gone.iter()
            .for_each(|name| rename(&b, &format!("../{name}"), name));
        settle(&[&a, &b]);
        assert_eq!(b.texts(), a.texts());
    }
}

/// A file with a new time has to be read again, and until then nobody knows whether it is still
/// the same picture. So a copy of it that goes meanwhile could be the last one.
#[test]
fn a_deleted_copy_comes_back_while_the_other_one_is_not_read_yet() {
    for is_saved_again in [false, true] {
        let (_world, a, b) = two();
        a.put("p.jpg", "sun");
        settle(&[&a, &b]);
        a.put("q.jpg", "sun");
        settle(&[&a, &b]);
        if is_saved_again {
            b.put("p.jpg", "sun");
            // Some systems have no other time that changes.
            let path = b.store.home.join("p.jpg");
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH + HOUR).unwrap();
        }
        let delete = || {
            a.remove("q.jpg");
            a.folder().mark_deleted("q.jpg").unwrap();
            a.sync();
            b.sync().kept.len()
        };
        assert_eq!(delete(), usize::from(is_saved_again));
        settle(&[&a, &b]);
        assert_eq!(a.texts().contains_key("q.jpg"), is_saved_again);
        assert_eq!(b.texts(), a.texts());
        if is_saved_again {
            // By now it is read, and the picture has another name.
            assert_eq!(delete(), 0);
            assert_eq!(b.texts(), there(&[("p.jpg", "sun")]));
        }
    }
}

/// The old name is away on this device, so there is nothing to copy.
#[test]
fn a_new_name_keeps_the_parts_that_are_here() {
    for comes_back in [false, true] {
        let (_world, a, mut b) = two();
        let large = "x".repeat(2 * PART + 1);
        a.put("v.mov", &large);
        settle(&[&a, &b]);
        b.device.config.file_time = Duration::ZERO;
        b.restart();
        rename(&b, "v.mov", "../away");
        a.put("w.mov", &large);
        a.sync();
        let before = b.got();
        b.sync();
        if comes_back {
            rename(&b, "../away", "v.mov");
        }
        b.sync();
        b.sync();
        // The device has to read a file that comes back, and gets one more part meanwhile.
        let got = if comes_back { 2 } else { 3 };
        assert_eq!(
            (b.got() - before, b.texts()["w.mov"].len()),
            (got, large.len())
        );
        // They go when the copy is there.
        let parts = b.device.config.data_dir.join("state.db-parts");
        let left = |it: fs::DirEntry| it.path().extension() == Some("part".as_ref());
        assert!(!fs::read_dir(parts).unwrap().any(|it| left(it.unwrap())));
    }
}

/// Several files have the content, and the server has let go of all but one.
#[test]
fn a_new_name_takes_the_file_that_a_record_names() {
    let (world, a, b) = two();
    let others = ["k.jpg", "l.jpg", "m.jpg", "n.jpg", "o.jpg"];
    for name in others.into_iter().chain(["p.jpg"]) {
        a.put(name, "sun");
    }
    settle(&[&a, &b]);
    for name in others {
        a.remove(name);
        a.folder().mark_deleted(name).unwrap();
        settle(&[&a, &b]);
    }
    world.server.purge();
    let sent = a.sent();
    rename(&a, "p.jpg", "q.jpg");
    a.folder().mark_deleted("p.jpg").unwrap();
    settle(&[&a, &b]);
    assert_eq!((a.sent(), b.texts()), (sent, there(&[("q.jpg", "sun")])));
}

/// The app was closed for long in the middle of an upload.
#[test]
fn an_upload_that_took_too_many_days_goes_up_in_the_next_sync() {
    let (world, mut a, mut b) = two();
    a.put("v.mov", &"x".repeat(2 * PART + 1));
    a.device.config.file_time = Duration::ZERO;
    a.restart();
    while a.sent() == 0 {
        a.sync();
    }
    let days = Duration::from_secs(testing::UPLOAD_SECONDS);
    world.server.advance_clock(days);
    for it in [&mut a, &mut b] {
        // Also on a slow computer, all parts move in one sync.
        it.device.config.file_time = HOUR;
        it.restart();
        it.sync();
    }
    assert_eq!((a.sent(), b.texts()), (4, a.texts()));
}

/// The server let go of the file long ago, and the new upload took too long as well.
#[test]
fn a_new_name_of_a_forgotten_file_goes_up_as_a_new_one() {
    let (world, mut a, b) = two();
    let large = "x".repeat(2 * PART + 1);
    a.put("v.mov", &large);
    settle(&[&a, &b]);
    rename(&a, "v.mov", "../away");
    a.folder().mark_deleted("v.mov").unwrap();
    settle(&[&a, &b]);
    world.server.purge();
    rename(&a, "../away", "w.mov");
    a.device.config.file_time = Duration::ZERO;
    a.restart();
    let before = a.sent();
    while a.sent() == before {
        a.sync();
    }
    let refusal = &a.device.network.refusal;
    *refusal.lock().unwrap() = Some(bellhop_protocol::wire::Refusal::NoFile);
    // A server that takes no new one either is named, so nobody waits for nothing.
    let failed = a.sync().0.failed;
    assert_eq!((failed.len(), &*failed[0].record.name), (1, "w.mov"));
    *refusal.lock().unwrap() = None;
    let old = world.server.named();
    settle(&[&a, &b]);
    assert!(old.is_empty());
    assert_eq!(
        (a.sent() - before, b.texts()["w.mov"].len()),
        (4, large.len())
    );
}

/// The new name comes long after the end of the old one, and the server has let go of the file.
#[test]
fn a_file_that_the_server_let_go_of_goes_up_under_its_new_name() {
    let (world, a, b) = two();
    a.put("n.md", "milk");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    rename(&a, "p.jpg", "../away");
    a.folder().mark_deleted("p.jpg").unwrap();
    settle(&[&a, &b]);
    world.server.restore(backup);
    world.server.store(std::collections::BTreeMap::clear);
    for side in [&a, &b] {
        let network = &side.device.network;
        network.has_old_parts.store(true, Ordering::Relaxed);
    }
    rename(&a, "../away", "q.jpg");
    settle(&[&a, &b]);
    assert_eq!(a.sent(), 2);
    assert_eq!(a.texts(), there(&[("n.md", "milk"), ("q.jpg", "sun")]));
    assert_eq!(b.texts(), a.texts());
}

/// Another program writes to the old file, or a stop comes, while the new name takes its bytes.
/// Before or after that, another file does the same, so some steps come after the last look at the
/// old file and before the copy.
#[test]
fn a_new_name_takes_only_the_bytes_that_it_means() {
    for is_stop in [true, false] {
        for step in 0..60 {
            let (_world, a, mut b) = two();
            a.put("p.jpg", "sun");
            a.put("x.jpg", "rain");
            settle(&[&a, &b]);
            for (from, to) in [("p.jpg", "q.jpg"), ("x.jpg", "y.jpg")] {
                rename(&a, from, to);
                a.folder().mark_deleted(from).unwrap();
            }
            a.sync();
            let old = b.store.home.join("p.jpg");
            plan(vec![(
                step,
                Box::new(move || match is_stop {
                    true => std::panic::resume_unwind(Box::new("stopped")),
                    false => fs::write(old, "edit").unwrap(),
                }),
            )]);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| b.sync()));
            disk::plan(Vec::new());
            b.restart();
            settle(&[&b, &a]);
            assert!(b.sync().failed.is_empty(), "{is_stop} {step}");
            assert_eq!(a.texts(), b.texts(), "{is_stop} {step}");
            assert_eq!(a.texts()["q.jpg"], "sun", "{is_stop} {step}");
            assert_eq!(a.texts()["y.jpg"], "rain", "{is_stop} {step}");
            if !is_stop && fs::exists(b.store.home.join("p.jpg")).unwrap() {
                assert_eq!(a.texts()["p.jpg"], "edit", "{step}");
            }
        }
    }
}

/// A player asks for less than a part at once, and for the end of the file first.
#[test]
fn a_player_gets_any_bytes_of_a_file_on_the_server() {
    let (_world, a, b) = two();
    b.store.leaves.store(true, Ordering::Relaxed);
    let text = "0123456789".repeat(PART / 10 + 1);
    a.put("v.mov", &text);
    settle(&[&a, &b]);
    let cancel = CancelToken::new();
    let file = &b.folder().waiting_files().unwrap()[0];
    let read = |from: usize, to: usize| {
        let range = from as u64..to as u64;
        let bytes = b.folder().read_range(file, range, &cancel).unwrap();
        bytes.map(|it| String::from_utf8(it).unwrap())
    };
    let (part, all) = (PART, text.len());
    let ranges = [
        (all - 1, all + 9),
        (0, 5),
        (part - 3, part + 3),
        (0, all),
        (part, part + 1),
    ];
    for (from, to) in ranges {
        assert_eq!(read(from, to).unwrap(), text[from..to.min(all)]);
    }
    for (from, to) in [(3, 3), (5, 3), (all, all + 1), (all + PART, usize::MAX)] {
        assert_eq!(read(from, to).unwrap(), "");
    }
    assert_eq!(b.got(), 2);
    assert_eq!(b.texts(), there(&[]));
    // A newer version, and then the file itself.
    a.put("v.mov", "sun");
    settle(&[&a, &b]);
    assert_eq!(read(0, 5), None);
    let file = &b.folder().waiting_files().unwrap()[0];
    // A damaged entry here is no newer version, or the app would ask for the list for ever.
    let state = rusqlite::Connection::open(b.device.config.data_dir.join("state.db")).unwrap();
    let entry: Vec<u8> = state
        .query_row("SELECT entry FROM files_here", [], |row| row.get(0))
        .unwrap();
    let change = |to: &[u8]| {
        let changed = state.execute("UPDATE files_here SET entry = ?1", [to]);
        assert_eq!(changed.unwrap(), 1);
    };
    change(&entry[1..]);
    assert!(b.folder().read_range(file, 0..5, &cancel).is_err());
    change(&entry);
    b.folder().download("v.mov").unwrap();
    b.sync();
    assert_eq!(b.folder().read_range(file, 0..5, &cancel).unwrap(), None);
    assert_eq!(b.texts(), there(&[("v.mov", "sun")]));
}

/// Nothing comes for a range of which one part is missing or wrong, and the right bytes come later.
#[test]
fn a_player_gets_no_byte_that_is_not_checked() {
    type Fault = fn(&World, &Side);
    let network = |side: &Side| side.device.network.clone();
    let faults: [(&str, Fault); 6] = [
        ("no network", |_, b| {
            // The first part comes, and the second one does not.
            *b.device.network.stops_after.lock().unwrap() = Some(1);
        }),
        ("no bytes", |world, _| {
            world.server.store(BTreeMap::clear);
        }),
        ("no file", |_, b| {
            *b.device.network.refusal.lock().unwrap() = Some(Refusal::NoFile);
        }),
        ("another byte", |_, b| {
            *b.device.network.change.lock().unwrap() = Some(|part| part[7] ^= 1);
        }),
        ("too short", |_, b| {
            *b.device.network.change.lock().unwrap() = Some(|part| part.truncate(9));
        }),
        ("parts in another order", |world, _| {
            world.server.store(|parts| {
                let mut all: Vec<_> = parts.values().cloned().collect();
                all.reverse();
                parts
                    .values_mut()
                    .zip(all)
                    .for_each(|(old, new)| *old = new);
            });
        }),
    ];
    for (what, begins) in faults {
        let (world, a, b) = two();
        b.store.leaves.store(true, Ordering::Relaxed);
        let text = "0123456789".repeat(PART / 10 + 1);
        a.put("v.mov", &text);
        settle(&[&a, &b]);
        let file = &b.folder().waiting_files().unwrap()[0];
        let read = || (b.folder()).read_range(file, 0..u64::MAX, &CancelToken::new());
        let parts = world.server.store(|parts| parts.clone());
        begins(&world, &b);
        // A wrong part is not kept for the next call either.
        for _ in 0..2 {
            let error = read().unwrap_err();
            let cause = std::error::Error::source(&error).and_then(|it| it.downcast_ref());
            let is_of_the_app = cause.is_some_and(|_: &std::io::Error| true);
            assert_eq!(is_of_the_app, what == "no network", "{what}");
            let action = error.action();
            let expected = match what {
                "no network" => ErrorAction::RetryLater(RetryReason::Unreachable),
                _ => ErrorAction::PromptUser(PromptReason::NoFile),
            };
            assert_eq!(action, expected, "{what}");
        }
        assert_eq!(b.texts(), there(&[]));
        world.server.store(|now| *now = parts);
        let network = network(&b);
        *network.stops_after.lock().unwrap() = None;
        *network.refusal.lock().unwrap() = None;
        *network.change.lock().unwrap() = None;
        if ["no bytes", "parts in another order"].contains(&what) {
            // The server took it for lost, and the next sync says that it is back.
            assert_eq!(
                read().unwrap_err().action(),
                ErrorAction::PromptUser(PromptReason::NoFile)
            );
            b.sync();
        }
        assert_eq!(read().unwrap().unwrap(), text.as_bytes(), "{what}");
        let stopped = CancelToken::new();
        stopped.cancel();
        // What is in memory needs no server.
        assert!(b.folder().read_range(file, 0..5, &stopped).is_ok());
        b.device.bellhop.disconnect().unwrap();
        assert_eq!(read().unwrap_err().action(), ErrorAction::Ignore, "{what}");
    }
}

/// Its target can be the file of somebody else, so Bellhop does not follow it.
#[cfg(unix)]
#[test]
fn a_link_in_the_place_of_a_large_file_stays() {
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    let other = b.device.folder.join("other.jpg");
    fs::write(&other, "mine").unwrap();
    b.remove("p.jpg");
    std::os::unix::fs::symlink(&other, b.store.home.join("p.jpg")).unwrap();
    *b.store.left_out.lock().unwrap() = Some("p.jpg".into());
    a.put("p.jpg", "moon");
    a.sync();
    b.hour_passes();
    let report = b.sync();
    assert_eq!(report.failed[0].reason, "its file is a link now");
    assert_eq!(fs::read_to_string(&other).unwrap(), "mine");
    assert!(
        fs::symlink_metadata(b.store.home.join("p.jpg"))
            .unwrap()
            .is_symlink()
    );
    a.sync();
    assert_eq!(a.texts(), there(&[("p.jpg", "moon")]));
}

/// The copy needs room like a download. The old name goes meanwhile, and leaves a backup.
#[cfg(unix)]
#[test]
fn a_new_name_waits_for_room_on_the_disk() {
    let (_world, a, mut b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    let home = &a.store.home;
    fs::rename(home.join("p.jpg"), home.join("q.jpg")).unwrap();
    a.hour_passes();
    a.sync();
    let room = std::mem::replace(&mut b.device.config.min_free_bytes, u64::MAX);
    b.restart();
    let report = b.sync();
    assert_eq!(report.failed[0].record.name, "q.jpg");
    assert!(report.failed[0].reason.contains("no room"), "{report:?}");
    assert_eq!((b.texts(), b.backups()), (there(&[]), vec!["sun".into()]));
    b.device.config.min_free_bytes = room;
    b.restart();
    b.sync();
    assert_eq!(b.texts(), there(&[("q.jpg", "sun")]));
}

/// Your app can show how far a download is.
#[test]
fn a_waiting_file_says_how_much_of_it_is_here() {
    let (_world, a, mut b) = two();
    a.put("v.mov", &"x".repeat(2 * PART + 1));
    a.sync();
    b.store.leaves.store(true, Ordering::Relaxed);
    b.device.config.file_time = Duration::ZERO;
    b.restart();
    b.sync();
    let done = |b: &Side| b.folder().waiting_files().unwrap().pop().map(|it| it.done);
    assert_eq!(done(&b), Some(0));
    b.folder().download("v.mov").unwrap();
    for parts in 1..3 {
        b.sync();
        assert_eq!(done(&b), Some((parts * PART) as u64));
    }
    b.sync();
    assert_eq!((done(&b), b.texts()), (None, a.texts()));
}

/// Nothing uses them any more.
#[test]
fn the_parts_of_an_older_version_go() {
    let (_world, a, mut b) = two();
    let has_parts = |b: &Side| {
        let all = all_in(&b.device.config.data_dir);
        all.iter().any(|it| it.extension() == Some("part".as_ref()))
    };
    a.put("v.mov", &"x".repeat(2 * PART + 1));
    a.sync();
    b.device.config.file_time = Duration::ZERO;
    b.restart();
    b.sync();
    assert!(has_parts(&b));
    a.put("v.mov", "short");
    a.sync();
    settle(&[&b]);
    assert!(!has_parts(&b));
    assert_eq!(b.texts(), there(&[("v.mov", "short")]));
}

/// It took too long, and the server has let go of its parts.
#[test]
fn an_upload_that_the_server_has_forgotten_begins_again() {
    let (_world, mut a, b) = two();
    a.device.config.file_time = Duration::ZERO;
    a.restart();
    a.put("v.mov", &"x".repeat(2 * PART + 1));
    while a.sent() == 0 {
        a.sync();
    }
    *a.device.network.refusal.lock().unwrap() = Some(Refusal::NoFile);
    a.sync();
    *a.device.network.refusal.lock().unwrap() = None;
    settle(&[&a, &b]);
    assert_eq!((a.sent(), b.texts()), (4, a.texts()));
}

/// The scan leaves out what it cannot see, and nobody knows whether it is there.
#[cfg(unix)]
#[test]
fn a_folder_that_nobody_may_open_deletes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (_world, a, b) = two();
    a.put("sub/n.md", "milk");
    a.put("sub/p.jpg", "sun");
    settle(&[&a, &b]);
    let sub = a.store.home.join("sub");
    let rights = |mode| fs::set_permissions(&sub, fs::Permissions::from_mode(mode)).unwrap();
    rights(0);
    // Root can open it all the same.
    if fs::read_dir(&sub).is_ok() {
        return rights(0o755);
    }
    a.hour_passes();
    let why = "its file cannot be read";
    let failed: Vec<_> = a.sync().failed.iter().map(|it| it.reason.clone()).collect();
    rights(0o755);
    assert_eq!(failed, [why, why]);
    a.sync();
    b.sync();
    assert_eq!((b.texts().len(), a.texts()), (2, b.texts()));
}

/// The server's database still says that it has the file. No record changes for that.
#[test]
fn a_part_that_the_store_lost_goes_up_again() {
    let (world, a, b) = left();
    world.server.store(BTreeMap::clear);
    // Nobody asked for it yet.
    a.sync();
    assert_eq!(a.sent(), 1);
    b.folder().download("p.jpg").unwrap();
    let failed = b.sync().0.failed;
    assert!(failed.len() == 1 && failed[0].is_lost_file(), "{failed:?}");
    world.server.purge();
    assert_eq!(b.waiting(), [("p.jpg".into(), 3)]);
    let report = a.sync();
    assert_eq!((a.sent(), report.uploaded), (2, 0), "{report:?}");
    assert!(b.sync().failed.is_empty());
    assert_eq!(b.texts(), there(&[("p.jpg", "sun")]));
    a.sync();
    assert_eq!(a.sent(), 2);
}

/// The store takes no other part in its place. So the same content goes up as a new file, and
/// an edit still wins.
#[test]
fn a_part_with_another_size_goes_up_as_a_new_file() {
    for has_edit in [false, true] {
        let (world, a, b) = left();
        let old = world.server.named();
        let c = side(world.device("c"));
        c.sync();
        let short =
            |parts: &mut BTreeMap<_, Vec<u8>>| parts.values_mut().for_each(|it| it.truncate(9));
        world.server.store(short);
        b.folder().download("p.jpg").unwrap();
        // The server cannot look for a while, which is no reason to give the file up.
        let network = b.device.network.clone();
        *b.device.network.meanwhile.lock().unwrap() = Some(Box::new(move || {
            *network.refusal.lock().unwrap() = Some(Refusal::Unavailable);
        }));
        let failed = b.sync().0.failed;
        assert!(failed.len() == 1 && !failed[0].is_lost_file(), "{failed:?}");
        *b.device.network.refusal.lock().unwrap() = None;
        let failed = b.sync().0.failed;
        assert!(failed.len() == 1 && failed[0].is_lost_file(), "{failed:?}");
        if has_edit {
            c.put("p.jpg", "moon");
        }
        a.device
            .network
            .has_old_parts
            .store(true, Ordering::Relaxed);
        settle(&[&a, &c, &b]);
        let text = if has_edit { "moon" } else { "sun" };
        for side in [&a, &b, &c] {
            assert_eq!(side.texts(), there(&[("p.jpg", text)]));
            assert!(side.sync().failed.is_empty());
        }
        assert_ne!(world.server.named(), old);
    }
}

/// Only a device that had the record before asks for the file again.
#[test]
fn a_new_device_waits_for_a_lost_part_that_came_back() {
    let (world, a, b) = two();
    a.put("p.jpg", "sun");
    a.sync();
    let mut lost = BTreeMap::new();
    world.server.store(|parts| lost = std::mem::take(parts));
    assert!(b.sync().failed[0].is_lost_file());
    world.server.store(|parts| *parts = lost);
    for _ in 0..2 {
        assert!(b.sync().failed[0].is_lost_file());
    }
    a.sync();
    b.sync();
    assert_eq!((a.sent(), b.texts()), (1, there(&[("p.jpg", "sun")])));
}

/// The store refuses the first part each time, and each sync has time for one.
#[test]
fn a_cut_part_does_not_go_up_again_and_again() {
    let (world, mut a, b) = left();
    a.put("p.jpg", &"x".repeat(2 * PART + 1));
    settle(&[&a, &b]);
    let mut index = 0;
    world.server.store(|parts| {
        parts.retain(|_, part| part.len() > PART);
        parts.values_mut().for_each(|it| {
            index += 1;
            it.truncate(if index == 1 { 9 } else { usize::MAX });
        });
    });
    b.folder().download("p.jpg").unwrap();
    assert!(b.sync().failed[0].is_lost_file());
    a.device.config.file_time = Duration::ZERO;
    a.restart();
    a.device
        .network
        .has_old_parts
        .store(true, Ordering::Relaxed);
    for _ in 0..8 {
        a.sync();
    }
    settle(&[&b]);
    assert_eq!(b.texts(), a.texts());
}

/// The next file has to wait too.
#[test]
fn a_busy_server_ends_the_sync_also_when_a_part_is_missing() {
    let (world, _a, b) = left();
    world.server.store(BTreeMap::clear);
    b.folder().download("p.jpg").unwrap();
    let network = b.device.network.clone();
    *b.device.network.meanwhile.lock().unwrap() = Some(Box::new(move || {
        *network.busy.lock().unwrap() = Some(100);
    }));
    let report = (b.device.bellhop).sync_if_on(&[b.folder()], &b.device.cancel);
    let wait = Some(Duration::from_secs(100));
    assert_eq!(report.unwrap_err().retry_after(), wait);
}

/// Another record still names the old file, and no device has it any more.
#[test]
fn a_newer_file_does_not_wait_for_a_lost_one() {
    let (world, a, b) = left();
    a.put("q.jpg", "sun");
    settle(&[&a, &b]);
    assert_eq!((b.waiting().len(), a.sent()), (2, 1));
    world.server.store(BTreeMap::clear);
    b.folder().download("q.jpg").unwrap();
    assert!(b.sync().failed[0].is_lost_file());
    fs::remove_file(a.store.home.join("q.jpg")).unwrap();
    a.put("p.jpg", "moon");
    a.sync();
    b.store.leaves.store(false, Ordering::Relaxed);
    b.sync();
    assert_eq!(b.texts(), there(&[("p.jpg", "moon")]));
}

/// Its right parts are no reason to send the file again.
#[test]
fn a_store_that_is_down_makes_nobody_send_a_file_again() {
    let (_world, a, b) = left();
    b.folder().download("p.jpg").unwrap();
    *b.device.network.stops_after.lock().unwrap() = Some(0);
    b.device.network.calls.lock().unwrap().clear();
    let failed = b.sync().0.failed;
    assert!(failed.len() == 1 && !failed[0].is_lost_file(), "{failed:?}");
    let asks = |it: &Call| matches!(it, Call::File(FileCall::Reserve { .. }));
    assert!(!b.device.network.calls.lock().unwrap().iter().any(asks));
    a.sync();
    assert_eq!(a.sent(), 1);
    *b.device.network.stops_after.lock().unwrap() = None;
    b.sync();
    assert_eq!(b.texts(), there(&[("p.jpg", "sun")]));
}

/// The edit wins, and keeps its own file, whether it comes before the question about the old
/// file, during it or after it.
#[test]
fn an_edit_wins_over_the_question_for_a_lost_file() {
    for when in ["before", "during", "after"] {
        let (world, a, b) = left();
        let a = Arc::new(a);
        world.server.store(BTreeMap::clear);
        a.put("p.jpg", "moon");
        b.folder().download("p.jpg").unwrap();
        match when {
            "before" => drop(a.sync()),
            "during" => {
                let a = a.clone();
                let edit = move || drop(a.sync());
                *b.device.network.meanwhile.lock().unwrap() = Some(Box::new(edit));
            }
            _ => {}
        }
        b.sync();
        for _ in 0..3 {
            a.sync();
            b.sync();
        }
        world.server.purge();
        for side in [&*a, &b] {
            assert_eq!(side.texts(), there(&[("p.jpg", "moon")]), "{when}");
            assert!(side.sync().failed.is_empty(), "{when}");
        }
        assert_eq!(world.server.named().len(), 1);
    }
}

/// The server has nothing to compare the bytes with, and takes nobody's word for it.
#[test]
fn a_part_with_wrong_bytes_stays_until_the_file_changes() {
    let (world, a, b) = left();
    world
        .server
        .store(|parts| parts.values_mut().for_each(|it| it[0] ^= 1));
    b.folder().download("p.jpg").unwrap();
    let failed = b.sync().0.failed;
    assert!(failed.len() == 1 && !failed[0].is_lost_file(), "{failed:?}");
    a.sync();
    assert_eq!(a.sent(), 1);
    a.put("p.jpg", "moon");
    settle(&[&a, &b]);
    assert_eq!(b.texts(), there(&[("p.jpg", "moon")]));
}

/// "p.jpg" is on both devices, and each of them gets new files by itself.
fn on_both() -> (World, Side, Side) {
    let (world, a, b) = two();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    (world, a, b)
}

impl Side {
    fn frees(&self, name: &str) -> Result<bool, bellhop_sync::Error> {
        self.folder().remove_download(name, &CancelToken::new())
    }

    /// What is on its way to its place, and takes room too.
    fn parts(&self) -> Vec<PathBuf> {
        all_in(&self.device.config.data_dir.join("state.db-parts"))
    }
}

/// It is no deletion, whatever time passes, and only your user brings it back.
#[test]
fn a_removed_download_stays_on_the_server_until_the_user_wants_it() {
    let (_world, a, mut b) = on_both();
    // Also the device that has sent it can let go of it.
    assert!(a.frees("p.jpg").unwrap());
    settle(&[&a, &b]);
    a.folder().download("p.jpg").unwrap();
    settle(&[&a, &b]);
    assert_eq!((a.texts(), a.waiting()), (b.texts(), vec![]));

    assert!(b.frees("p.jpg").unwrap());
    let is_removed = |b: &Side, size| {
        assert_eq!((b.texts(), b.backups()), (there(&[]), vec![]));
        assert_eq!(b.waiting(), [("p.jpg".to_owned(), size)]);
        assert_eq!(all_in(&b.store.home), [""; 0].map(PathBuf::from));
    };
    is_removed(&b, 3);
    assert!(!b.frees("p.jpg").unwrap());
    b.folder().mark_deleted("p.jpg").unwrap();
    for _ in 0..2 {
        b.restart();
        b.hour_passes();
        let report = b.sync();
        assert_eq!((report.applied, report.uploaded), (0, 0), "{report:?}");
        is_removed(&b, 3);
    }
    // Neither does a new version come by itself.
    a.put("p.jpg", "stars");
    settle(&[&a, &b]);
    is_removed(&b, 5);
    b.folder().download("p.jpg").unwrap();
    settle(&[&b, &a]);
    assert_eq!((b.texts(), b.waiting()), (a.texts(), vec![]));
    // From now on it is here, so each new version comes.
    a.put("p.jpg", "moon");
    settle(&[&a, &b]);
    assert_eq!((b.texts(), b.waiting()), (a.texts(), vec![]));
}

#[test]
fn a_download_is_removed_only_when_the_server_has_all_of_it() {
    type Before = fn(&World, &Side, &Side);
    let retry = ErrorAction::RetryLater(RetryReason::ServerBusy);
    let no_file = ErrorAction::PromptUser(PromptReason::NoFile);
    let cases: [(&str, Before, Option<ErrorAction>); 10] = [
        (
            "an outage",
            |_, _, b| *b.device.network.refusal.lock().unwrap() = Some(Refusal::Unavailable),
            Some(retry),
        ),
        (
            "a lost part",
            |world, _, _| world.server.store(BTreeMap::clear),
            Some(no_file),
        ),
        (
            "a part of another size",
            |world, _, _| {
                let cut = |it: &mut Vec<u8>| it.truncate(9);
                world.server.store(|all| all.values_mut().for_each(cut));
            },
            Some(no_file),
        ),
        (
            "a restore",
            |world, _, _| world.server.restore(world.server.backup()),
            Some(retry),
        ),
        (
            "a restore that nobody noticed",
            |world, _, b| world.server.tamper(b.device.account.place().0, Vec::clear),
            None,
        ),
        ("an edit", |_, _, b| b.put("p.jpg", "rain"), None),
        (
            "a problem that the app has with it",
            |_, _, b| b.store.is_odd.store(true, Ordering::Relaxed),
            None,
        ),
        (
            "two files for one record",
            |_, _, b| {
                b.put("r.jpg", "rain");
                *b.store.other_name.lock().unwrap() = Some(("r.jpg", "p.jpg"));
            },
            None,
        ),
        (
            "an edit that Bellhop has read",
            |_, _, b| {
                b.put("p.jpg", "rain");
                b.folder().list_now();
                b.device.network.is_full.store(true, Ordering::Relaxed);
                b.sync();
                b.sync();
            },
            None,
        ),
        (
            "a missing file",
            |_, _, b| {
                b.remove("p.jpg");
                b.folder().list_now();
            },
            None,
        ),
    ];
    for (what, before, error) in cases {
        let (world, a, b) = on_both();
        before(&world, &a, &b);
        let texts = b.texts();
        let is_removed = b.frees("p.jpg");
        assert_eq!(
            is_removed.as_ref().err().map(bellhop_sync::Error::action),
            error,
            "{what}"
        );
        assert!(!is_removed.unwrap_or(false), "{what}");
        assert_eq!((b.texts(), b.waiting()), (texts, vec![]), "{what}");
    }
    // Another device has replaced or deleted it, and this one has not heard of that.
    for is_deleted in [false, true] {
        let (_world, a, b) = on_both();
        if is_deleted {
            a.remove("p.jpg");
            a.folder().mark_deleted("p.jpg").unwrap();
        } else {
            a.put("p.jpg", "moon");
        }
        a.sync();
        assert!(!b.frees("p.jpg").unwrap(), "{is_deleted}");
        settle(&[&b, &a]);
        assert_eq!((b.texts(), b.backups()), (a.texts(), vec!["sun".into()]));
    }
    // That news can come after more than fits into one answer.
    let (_world, a, mut b) = on_both();
    (
        b.device.config.max_record_bytes,
        b.device.config.max_answer_bytes,
    ) = (2000, 30_000);
    b.restart();
    for at in 0..40 {
        a.put(&format!("{at}.md"), &"milk ".repeat(200));
    }
    a.sync();
    a.put("p.jpg", "moon");
    a.sync();
    assert!(!b.frees("p.jpg").unwrap());
    settle(&[&b, &a]);
    assert!(b.frees("p.jpg").unwrap());
    // News about another record does not matter, and neither does its own upload.
    let (_world, a, b) = two();
    b.put("p.jpg", "sun");
    b.sync();
    a.put("q.jpg", "moon");
    a.sync();
    assert!(b.frees("p.jpg").unwrap());
    // The app has another folder now, and the file is still in the old one.
    let (_world, _a, mut b) = on_both();
    let old = b.store.home.clone();
    b.folder = None;
    b.device.folder.push("new");
    fs::create_dir(&b.device.folder).unwrap();
    let device = std::mem::replace(&mut b.device, _a.device);
    let b = side(device);
    assert!(!b.frees("p.jpg").unwrap());
    b.put("p.jpg", "moon");
    assert!(!b.frees("p.jpg").unwrap());
    assert_eq!(texts(&old), there(&[("p.jpg", "sun")]));
    assert_eq!(b.texts(), there(&[("p.jpg", "moon")]));
    // The version that replaced it is too large for this device.
    let (_world, a, mut b) = on_both();
    (
        b.device.config.max_record_bytes,
        b.device.config.max_answer_bytes,
    ) = (2000, 30_000);
    b.restart();
    a.store.is_note.store(true, Ordering::Relaxed);
    a.put("p.jpg", &"milk ".repeat(1000));
    a.sync();
    b.sync();
    assert!(!b.frees("p.jpg").unwrap());
    assert_eq!(b.texts(), there(&[("p.jpg", "sun")]));
    // Another file is at the name of one that waits.
    let (_world, a, b) = left();
    b.put("p.jpg", "moon");
    b.folder().list_now();
    assert!(!b.frees("p.jpg").unwrap());
    settle(&[&b, &a]);
    assert_eq!((a.texts().len(), b.waiting().len()), (2, 1));
    // A new file, a note, and one that nobody knows.
    let (_world, _a, b) = on_both();
    b.put("n.md", "milk");
    b.sync();
    b.put("q.jpg", "moon");
    b.folder().list_now();
    for name in ["n.md", "q.jpg", "r.jpg"] {
        assert!(!b.frees(name).unwrap(), "{name}");
    }
    assert_eq!(b.texts().len(), 3);
}

/// Windows refuses to move or to delete it.
#[test]
fn a_download_that_is_in_use_stays() {
    for call in ["rename", "remove_file"] {
        let (_world, a, b) = on_both();
        disk::refuse(call);
        assert!(!b.frees("p.jpg").unwrap(), "{call}");
        assert_eq!(b.waiting(), []);
        settle(&[&b, &a]);
        assert_eq!((b.texts(), b.backups()), (a.texts(), vec![]));
        assert!(b.frees("p.jpg").unwrap(), "{call}");
    }
    // Another program can write to it in the first moment after its download.
    let (_world, a, b) = two();
    a.put("p.jpg", "sun");
    a.sync();
    disk::set_rest(HOUR);
    b.sync();
    assert_eq!(b.texts().len(), 1);
    assert!(!b.frees("p.jpg").unwrap());
    // Somebody has saved it just now, and can do that again.
    let (_world, _a, b) = on_both();
    b.put("p.jpg", "moon");
    disk::set_rest(HOUR);
    settle(&[&b]);
    assert!(!b.frees("p.jpg").unwrap());
    disk::set_rest(Duration::ZERO);
    b.sync();
    assert!(b.frees("p.jpg").unwrap());
}

/// The other systems let it go. Who has it open can read on, and what they write is nowhere.
#[cfg(unix)]
#[test]
fn a_write_into_an_open_file_after_its_removal_is_lost() {
    use std::io::{Read, Write};
    let (_world, a, b) = on_both();
    let mut file = fs::File::options();
    let mut file = file
        .read(true)
        .append(true)
        .open(b.store.home.join("p.jpg"))
        .unwrap();
    assert!(b.frees("p.jpg").unwrap());
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "sun");
    file.write_all(b"set").unwrap();
    settle(&[&b, &a]);
    assert_eq!(anywhere(&[&a, &b]), ["sun"]);
    assert_eq!(b.waiting().len(), 1);
}

/// A file that is there again is an edit like any other, and the same one is the download.
#[test]
fn a_program_can_save_a_removed_download_again() {
    for text in ["sun", "moon"] {
        let (_world, a, b) = on_both();
        assert!(b.frees("p.jpg").unwrap());
        b.put("p.jpg", text);
        settle(&[&b, &a]);
        let mut all = a.texts();
        assert_eq!(all.remove("p.jpg").as_deref(), Some(text));
        let copies: Vec<_> = all.into_values().collect();
        assert_eq!(copies, ["sun"][usize::from(text == "sun")..]);
        // The copy of a removed download is not here either.
        assert_eq!(b.waiting().len(), copies.len());
        assert_eq!(b.texts(), there(&[("p.jpg", text)]));
    }
}

/// The server goes back to a time before the file, or another device gives it a new name or
/// deletes it.
#[test]
fn a_removed_download_is_no_deletion_whatever_others_do() {
    let (world, a, b) = two();
    let backup = world.server.backup();
    a.put("p.jpg", "sun");
    settle(&[&a, &b]);
    assert!(b.frees("p.jpg").unwrap());
    world.server.restore(backup);
    settle(&[&b, &a]);
    b.hour_passes();
    settle(&[&b, &a]);
    let sun = there(&[("p.jpg", "sun")]);
    assert_eq!((a.texts(), b.waiting().len()), (sun, 1));

    let (_world, a, b) = on_both();
    assert!(b.frees("p.jpg").unwrap());
    rename(&a, "p.jpg", "q.jpg");
    a.folder().mark_deleted("p.jpg").unwrap();
    settle(&[&a, &b]);
    b.hour_passes();
    settle(&[&b, &a]);
    let moved = there(&[("q.jpg", "sun")]);
    assert_eq!((a.texts(), b.texts()), (moved, there(&[])));
    assert_eq!(b.waiting(), [("q.jpg".into(), 3)]);

    // Another file here has the content of the one with the new name.
    b.put("r.jpg", "sun");
    settle(&[&b, &a]);
    rename(&a, "q.jpg", "p.jpg");
    a.folder().mark_deleted("q.jpg").unwrap();
    settle(&[&a, &b]);
    assert_eq!(b.texts(), there(&[("r.jpg", "sun")]));
    assert_eq!(b.waiting(), [("p.jpg".into(), 3)]);
    assert_eq!(b.parts(), Vec::<PathBuf>::new());
    rename(&a, "p.jpg", "q.jpg");
    a.folder().mark_deleted("p.jpg").unwrap();
    b.remove("r.jpg");
    b.folder().mark_deleted("r.jpg").unwrap();
    settle(&[&a, &b, &a]);

    a.remove("q.jpg");
    a.folder().mark_deleted("q.jpg").unwrap();
    settle(&[&a, &b]);
    assert_eq!((b.texts(), b.waiting()), (there(&[]), vec![]));
}

/// It is stopped before each step on the disk, or another program or your user does something
/// there.
#[test]
fn a_removal_deletes_nothing_elsewhere_whatever_happens_at_any_step() {
    type Act = fn(&Path, &SyncedFolder<Arc<Store>>);
    let acts: [(&str, Act); 7] = [
        ("stops", |_, _| {
            std::panic::resume_unwind(Box::new("stopped"))
        }),
        ("fails", |_, _| disk::fail()),
        ("writes", |file, _| fs::write(file, "edit").unwrap()),
        ("replaces", |file, _| {
            let other = file.with_file_name("other.tmp");
            fs::write(&other, "edit").unwrap();
            fs::rename(other, file).unwrap();
        }),
        ("wants", |_, folder| folder.download("p.jpg").unwrap()),
        ("deletes", |_, folder| {
            for it in folder.waiting_files().unwrap() {
                assert!(!folder.delete_waiting(&it).unwrap());
            }
        }),
        ("deletes and stops", |_, folder| {
            for it in folder.waiting_files().unwrap() {
                assert!(!folder.delete_waiting(&it).unwrap());
            }
            std::panic::resume_unwind(Box::new("stopped"))
        }),
    ];
    std::thread::scope(|scope| {
        for (what, act) in acts {
            scope.spawn(move || {
                for steps in 0.. {
                    let (_world, a, mut b) = on_both();
                    let mut plan: Vec<Option<Happens>> = Vec::new();
                    plan.resize_with(steps, || None);
                    let acted = Arc::new(AtomicBool::new(false));
                    let (file, folder) = (b.store.home.join("p.jpg"), b.folder().clone());
                    let done = acted.clone();
                    plan.push(Some(Box::new(move || {
                        done.store(true, Ordering::Relaxed);
                        act(&file, &folder);
                    })));
                    disk::plan(plan);
                    let free = std::panic::AssertUnwindSafe(|| b.frees("p.jpg"));
                    let is_removed = std::panic::catch_unwind(free);
                    disk::plan(Vec::new());
                    b.restart();
                    settle(&[&b, &a]);
                    b.hour_passes();
                    settle(&[&b, &a]);
                    let story = format!("{what} at {steps}: {is_removed:?} {:?}", b.waiting());
                    if !acted.load(Ordering::Relaxed) {
                        assert!(is_removed.unwrap().unwrap());
                        assert!(steps > 3, "{story}");
                        break;
                    }
                    let everything = anywhere(&[&a, &b]);
                    let is_edit = matches!(what, "writes" | "replaces");
                    assert!(everything.contains(&"sun".into()), "{story}");
                    assert_eq!(everything.contains(&"edit".into()), is_edit, "{story}");
                    if !is_edit {
                        assert_eq!(a.texts(), there(&[("p.jpg", "sun")]), "{story}");
                    }
                }
            });
        }
    });
}

/// The file is on its way out before it is in the list. Else `delete_waiting` could return
/// `true` in between, and the removal would undo the deletion.
#[test]
fn a_removed_download_is_on_its_way_before_it_is_in_the_list() {
    let (_world, _a, b) = on_both();
    let state = b.device.config.data_dir.join("state.db");
    let check = "CREATE TRIGGER order_of_writes BEFORE INSERT ON left_files
        WHEN (SELECT known ->> 'Out' FROM files WHERE name = 'p.jpg') IS NULL
        BEGIN SELECT RAISE(ABORT, 'it is in the list too early'); END";
    let state = rusqlite::Connection::open(state).unwrap();
    state.execute_batch(check).unwrap();
    assert!(b.frees("p.jpg").unwrap());
}

/// It waits for a sync, and a button can end that.
#[test]
fn a_removal_waits_for_the_sync_that_runs() {
    let (_world, _a, b) = on_both();
    let (folder, cancel) = (b.folder().clone(), CancelToken::new());
    let (now, stop) = (Arc::new(Mutex::new(None)), cancel.clone());
    let result = now.clone();
    *b.store.in_scan.lock().unwrap() = Some(Box::new(move || {
        std::thread::scope(|scope| {
            let removal = scope.spawn(|| folder.remove_download("p.jpg", &cancel));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!removal.is_finished());
            stop.cancel();
            *result.lock().unwrap() = Some(removal.join().unwrap());
        });
    }));
    b.sync();
    let error = now.lock().unwrap().take().unwrap().unwrap_err();
    assert_eq!(error.action(), ErrorAction::Ignore);
    assert_eq!(b.texts(), there(&[("p.jpg", "sun")]));
}

/// A sync stops at any moment, also after a restore of the server. When a download can go then,
/// a new device gets the file, although the server has deleted what no record names.
#[test]
fn a_removed_download_is_always_named_at_the_server() {
    for goes_back in [false, true] {
        let (mut removed, mut kept) = (0, 0);
        for steps in 0..80 {
            let (world, a, b) = two();
            a.put("p.jpg", "sun");
            settle(&[&a, &b]);
            let backup = world.server.backup();
            b.put("p.jpg", "moon");
            if goes_back {
                b.sync();
                b.sync();
                world.server.restore(backup);
            }
            let cancel = CancelToken::after(steps);
            let _ = b.device.bellhop.sync_if_on(&[b.folder()], &cancel);
            if !b.frees("p.jpg").unwrap_or(false) {
                kept += 1;
                assert_eq!(
                    (b.texts(), b.waiting()),
                    (there(&[("p.jpg", "moon")]), vec![])
                );
                continue;
            }
            removed += 1;
            world.server.purge();
            let c = side(world.device("c"));
            c.sync();
            assert_eq!(
                c.texts(),
                there(&[("p.jpg", "moon")]),
                "{goes_back} {steps}"
            );
        }
        assert!(removed > 5 && kept > 5, "{removed} {kept}");
    }
}

/// The server compares only sizes, and this device cannot know better without a download.
#[test]
fn wrong_bytes_at_the_server_show_only_after_a_removal() {
    let (world, _a, b) = on_both();
    let change = |it: &mut Vec<u8>| it[7] ^= 1;
    (world.server).store(|all| all.values_mut().for_each(change));
    assert!(b.frees("p.jpg").unwrap());
    b.folder().download("p.jpg").unwrap();
    let failed = b.sync().0.failed;
    assert!(
        failed.len() == 1 && failed[0].reason.contains("damaged"),
        "{failed:?}"
    );
    assert_eq!((b.texts(), b.waiting().len()), (there(&[]), 1));
}

/// The same content is here under another name, so nothing would have to be downloaded. The
/// room is what counts.
#[test]
fn a_removed_download_does_not_come_back_from_another_file() {
    let (_world, a, b) = on_both();
    a.put("q.jpg", "moon");
    settle(&[&a, &b]);
    assert!(b.frees("p.jpg").unwrap());
    a.put("p.jpg", "moon");
    settle(&[&a, &b]);
    assert_eq!(b.texts(), there(&[("q.jpg", "moon")]));
    assert_eq!(b.waiting(), [("p.jpg".into(), 4)]);
    assert_eq!(b.parts(), Vec::<PathBuf>::new());
    b.folder().download("p.jpg").unwrap();
    settle(&[&b, &a]);
    assert_eq!((b.texts(), b.waiting()), (a.texts(), vec![]));

    // It is here already for another name, which waits for a backup.
    let (_world, a, b) = on_both();
    a.put("q.jpg", "star");
    settle(&[&a, &b]);
    assert!(b.frees("p.jpg").unwrap());
    fs::write(&b.store.backups, "no folder").unwrap();
    for name in ["q.jpg", "p.jpg"] {
        a.put(name, "moon");
        a.sync();
        assert_eq!(b.sync().failed.len(), 1);
    }
    assert_eq!(b.texts(), there(&[("q.jpg", "star")]));
    fs::remove_file(&b.store.backups).unwrap();
    b.folder().download("p.jpg").unwrap();
    settle(&[&b, &a]);
    assert_eq!((b.texts(), b.waiting()), (a.texts(), vec![]));
}

/// The app stops just before the newer version of a removed download counts. Then Bellhop has
/// forgotten that your user removed it. Nothing is lost.
#[test]
fn a_stop_can_bring_a_removed_download_back() {
    let (_world, a, b) = on_both();
    assert!(b.frees("p.jpg").unwrap());
    a.put("p.jpg", "moon");
    a.sync();
    let state = b.device.config.data_dir.join("state.db");
    let state = rusqlite::Connection::open(state).unwrap();
    let stop = "CREATE TRIGGER stop BEFORE INSERT ON files_here
        BEGIN SELECT RAISE(ABORT, 'the app ends'); END";
    state.execute_batch(stop).unwrap();
    let ended = b.device.bellhop.sync_if_on(&[b.folder()], &b.device.cancel);
    assert!(ended.is_err());
    state.execute_batch("DROP TRIGGER stop").unwrap();
    settle(&[&b, &a]);
    assert_eq!(a.texts(), there(&[("p.jpg", "moon")]));
    assert_eq!((b.texts(), b.waiting()), (a.texts(), vec![]));
}

/// Another version of your app has the state file now, also while this one runs.
#[test]
fn a_folder_leaves_the_state_file_of_another_version_alone() {
    for (version, expected) in [(99, ErrorAction::UpdateApp), (7, ErrorAction::ResetSync)] {
        let (_world, _a, b) = on_both();
        assert!(b.frees("p.jpg").unwrap());
        let waiting = b.folder().waiting_files().unwrap().remove(0);
        b.put("n.md", "one");
        let state = b.device.config.data_dir.join("state.db");
        let state = rusqlite::Connection::open(state).unwrap();
        let known = || -> String {
            let all = "SELECT group_concat(name || known) FROM
                (SELECT name, known FROM files UNION ALL SELECT name, known FROM left_files)";
            state.query_row(all, [], |row| row.get(0)).unwrap()
        };
        let before = known();
        state.pragma_update(None, "user_version", version).unwrap();
        let (folder, cancel) = (b.folder(), CancelToken::new());
        for (call, error) in [
            ("waiting_files", folder.waiting_files().err()),
            ("download", folder.download("p.jpg").err()),
            ("delete_waiting", folder.delete_waiting(&waiting).err()),
            ("mark_deleted", folder.mark_deleted("p.jpg").err()),
            (
                "read_range",
                folder.read_range(&waiting, 0..1, &cancel).err(),
            ),
            ("remove_download", b.frees("p.jpg").err()),
            (
                "sync_if_on",
                (b.device.bellhop.sync_if_on(&[folder], &cancel)).err(),
            ),
        ] {
            assert_eq!(error.map(|it| it.action()), Some(expected), "{call}");
        }
        assert_eq!(known(), before);
    }
}

#[test]
fn a_folder_works_before_the_first_sync() {
    let (world, a, _) = two();
    a.put("p.jpg", "sun");
    settle(&[&a]);
    let c = side(world.device("c"));
    assert_eq!(c.waiting(), []);
    c.folder().download("p.jpg").unwrap();
    c.folder().mark_deleted("q.jpg").unwrap();
    settle(&[&c, &a]);
    assert_eq!(c.texts(), a.texts());
}
