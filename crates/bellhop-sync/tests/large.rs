//! Large files in a synced folder, between devices with real folders.

#[path = "files/mod.rs"]
mod files;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bellhop_protocol::file::PART;
use bellhop_sync::testing::{self, fs as disk};
use bellhop_sync::{
    ApplyOutcome, BackupDir, BoxError, CancelToken, Conflict, ContentHash, FolderStore, FoundFile,
    MergeOutcome, OldFile, Status, SyncState, SyncedFolder,
};
use files::{Device, Report, World};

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
    /// The scan does not name it.
    left_out: Mutex<Option<String>>,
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

impl Store {
    fn has_note(&self, name: &str) -> bool {
        name.ends_with(".md") || self.is_note.load(Ordering::Relaxed)
    }
}

impl FolderStore for Store {
    fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
        fs::metadata(&self.home)?;
        let found = |path: PathBuf| {
            let name = path.strip_prefix(&self.home).unwrap().to_str().unwrap();
            let mut found = FoundFile::new(name, &path);
            found.large = !self.has_note(name);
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

    fn delete_after(&self) -> Duration {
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
        left_out: Mutex::default(),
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
    let (_world, a, b) = two();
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
    for steps in 0..20 {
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
        a.device.bellhop.disconnect().unwrap();
        // The old one is there or in the backups, and the server has the new one.
        let texts = a.texts();
        let is_there = texts.get("p.jpg").is_some_and(|it| it == "sun");
        assert!(is_there != (a.backups() == ["sun"]), "{steps}: {texts:?}");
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
