//! Files between devices, with the server and the store in memory.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bellhop_files::{
    Error, FileKey, FileRecord, FileRecords, Files, PART, open_file_record, seal_file_record,
};
use bellhop_protocol::ids::{Bytes, PartHash};
use bellhop_sync::testing::UPLOAD_SECONDS;
use bellhop_sync::{Call, CallError, CancelToken, ContentHash, Direction, FileCall, Refusal};
use common::{Change, Device, Report, Table, World};

const MINUTE: Duration = Duration::from_secs(60);

impl Device {
    fn files(&self) -> Files<'_> {
        Files {
            account: &self.account,
            carrier: self.network,
            cancel: &self.cancel,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    fn prepare(&self, content: &[u8]) -> FileRecord {
        fs::write(self.path("image"), content).unwrap();
        let (source, copy) = (self.path("image"), self.path("copy"));
        self.files()
            .prepare(&source, &copy, b"image.jpg".to_vec())
            .unwrap()
    }

    /// Uploads a file and syncs its record.
    fn add(&self, name: &str, content: &[u8]) -> FileRecord {
        let record = self.prepare(content);
        self.files().upload(&record, &self.path("copy")).unwrap();
        self.table.0.put(name, &record);
        self.sync();
        record
    }

    fn download(&self, record: &FileRecord) -> Result<Vec<u8>, Error> {
        let to = self.path("download");
        self.files().download(record, &to)?;
        Ok(fs::read(to).unwrap())
    }

    /// Its own file of an image that other devices have too.
    fn twin(&self, content: &[u8]) -> FileRecord {
        let mut record = self.prepare(content);
        record.about = b"keep both".to_vec();
        self.table.0.put("n", &record);
        record
    }

    /// Syncs until nothing waits. Nobody asks the app to merge two of the same image.
    fn settle(&self) -> Report {
        let syncs = std::iter::repeat_with(|| self.sync()).take(4);
        let mut settled = syncs.skip_while(|report| !report.undecided.is_empty());
        let report = settled.next().expect("a record waits for ever");
        assert_eq!(report.conflict_copies, [""; 0]);
        report
    }

    /// Syncs while the server answers no question about a file.
    fn sync_without_check(&self) {
        *self.server.refusal.lock().unwrap() = Some(Refusal::Unavailable);
        assert_eq!(self.sync().undecided, ["n"]);
        *self.server.refusal.lock().unwrap() = None;
    }

    /// Checks by hand. Returns how many records still wait.
    fn check(&self, time: Duration) -> usize {
        self.account.check(&self.table, time, &self.cancel).unwrap()
    }

    fn got(&self) -> usize {
        self.network.got.load(Ordering::Relaxed)
    }

    fn sent(&self) -> usize {
        self.network.sent.lock().unwrap().len()
    }
}

/// Bytes without a pattern that fits a part.
fn bytes(size: usize) -> Vec<u8> {
    (0..size).map(|at| (at % 251) as u8).collect()
}

/// Changes one byte in a file, without a new file.
fn change_byte(path: &Path, at: usize) {
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(at as u64)).unwrap();
    file.write_all(&[255]).unwrap();
}

#[test]
fn a_file_goes_from_one_device_to_another() {
    let (_, a, b) = World::new();
    let contents = [0, 5, PART, PART + 5000].map(bytes);
    // Its last bytes look like the padding.
    for content in contents.into_iter().chain([b"milk\0\0".to_vec()]) {
        a.add("n", &content);
        b.sync();
        let size = content.len();
        assert!(
            b.download(&b.table.0.get("n")).unwrap() == content,
            "{size}"
        );
    }
    assert_eq!(b.table.0.get("n").about, b"image.jpg");
}

#[test]
fn after_a_broken_upload_only_the_missing_parts_go() {
    let (_, a, _) = World::new();
    let content = bytes(PART * 2 + 9);
    let record = a.prepare(&content);
    let key = [7; 32];
    let entry = seal_file_record(&key, &record).unwrap();
    *a.network.breaks_after.lock().unwrap() = Some(2);
    let copy = a.path("copy");
    let broken = a.files().upload(&record, &copy);
    assert!(matches!(broken, Err(Error::FileStore(_))), "{broken:?}");

    // The app starts again, and has only its own database.
    *a.network.breaks_after.lock().unwrap() = None;
    let record = open_file_record(&key, &entry).unwrap();
    assert_eq!(a.files().missing(&record).unwrap(), [2]);
    a.files().upload(&record, &copy).unwrap();
    assert_eq!(a.sent(), 3);
    assert!(a.download(&record).unwrap() == content);
    // Its answer was lost.
    a.files().upload(&record, &copy).unwrap();
    assert_eq!(a.sent(), 3);
}

/// The part of a file has the account in it, so no other account can take it. A
/// link would take the room that the file needs when it was prepared again.
#[test]
fn a_file_from_another_account_takes_no_room() {
    let ((_, before, _), (_, a, b)) = (World::new(), World::new());
    let old = before.prepare(b"milk");
    a.server.sent.lock().unwrap().clear();
    let result = a.files().upload(&old, &before.path("copy"));
    assert!(matches!(result, Err(Error::StartAgain)), "{result:?}");
    assert!(a.server.sent.lock().unwrap().is_empty());
    a.add("n", b"milk");
    b.sync();
    assert_eq!(b.download(&b.table.0.get("n")).unwrap(), b"milk");
}

fn upload(device: &Device, record: &FileRecord) {
    let copy = device.path("copy");
    device.files().upload(record, &copy).unwrap();
}

/// Two devices with a file each of the same image. The server has both files, and the
/// record of the first one.
fn twins(content: &[u8]) -> (World, Device, Device, FileRecord, FileRecord) {
    let (world, a, b) = World::new();
    let (ours, theirs) = (a.twin(content), b.twin(content));
    upload(&a, &ours);
    upload(&b, &theirs);
    a.sync();
    (world, a, b, ours, theirs)
}

/// As after both have set up sync with another account.
#[test]
fn an_image_that_two_devices_have_is_there_once() {
    // When the first device sends its file, and whether the second one does.
    for (first, second, parts) in [
        ("before its record", true, 1),
        ("before its record", false, 0),
        ("after its record", true, 1),
        ("after its record", false, 0),
        ("never", true, 0),
        ("never", false, 0),
    ] {
        let (world, a, b) = World::new();
        let (ours, theirs) = (a.twin(b"milk"), b.twin(b"milk"));
        if first == "before its record" {
            upload(&a, &ours);
        }
        a.sync();
        if first == "after its record" {
            upload(&a, &ours);
        }
        if second {
            upload(&b, &theirs);
        }
        let report = b.settle();
        assert_eq!(b.got(), parts, "{first} {second}");
        let stays = if first == "never" { &theirs } else { &ours };
        // Then the app sends it.
        let is_missing = first == "never" && !second;
        assert_eq!(report.no_file.len(), usize::from(is_missing));
        if is_missing {
            upload(&b, &theirs);
            b.sync();
        }
        a.settle();
        for device in [&a, &b] {
            assert_eq!(device.table.0.get("n"), *stays, "{first} {second}");
        }
        assert_eq!(world.held(&a), Some(stays.file.id));
        assert!(a.download(stays).unwrap() == b"milk");
    }
}

/// The server does not notice that a part is lost or wrong, so a download has to.
#[test]
fn a_broken_file_gives_way_to_the_whole_one() {
    let damages: [fn(&mut Vec<u8>); 2] = [Vec::clear, |part| part[3] ^= 1];
    for damage in damages {
        let (world, a, b, ours, theirs) = twins(b"milk");
        let at = (a.account.place().0, ours.file.id, 0);
        world.server.store(|parts| {
            let mut part = parts.remove(&at).unwrap();
            damage(&mut part);
            if !part.is_empty() {
                parts.insert(at, part);
            }
        });
        b.settle();
        a.settle();
        for device in [&a, &b] {
            assert_eq!(device.table.0.get("n"), theirs);
        }
        assert_eq!(world.held(&a), Some(theirs.file.id));
        assert!(a.download(&theirs).unwrap() == b"milk");
    }
}

/// The server had no file of this device, so the other one stayed without a look at it.
/// Before the next sync the user adds the image again.
#[test]
fn a_new_file_needs_a_check_of_its_own() {
    let (world, a, b) = World::new();
    let ours = a.twin(b"milk");
    b.twin(b"milk");
    upload(&a, &ours);
    a.sync();
    let at = (a.account.place().0, ours.file.id, 0);
    world
        .server
        .store(|parts| parts.get_mut(&at).unwrap()[3] ^= 1);
    assert_eq!(b.sync().undecided, ["n"]);
    assert_eq!(b.got(), 0);
    let new = b.twin(b"milk");
    upload(&b, &new);
    b.settle();
    a.settle();
    for device in [&a, &b] {
        assert_eq!(device.table.0.get("n"), new);
    }
    assert_eq!(world.held(&a), Some(new.file.id));
}

/// The database is from before the uploads. One of the files is whole in the store.
#[test]
fn after_a_restore_the_whole_file_stays() {
    for whole_is_first in [true, false] {
        let (world, a, b) = World::new();
        let (ours, theirs) = (a.twin(b"milk"), b.twin(b"milk"));
        let before = world.server.backup();
        upload(&a, &ours);
        upload(&b, &theirs);
        world.server.restore(before);
        a.sync();
        let (stays, lost) = if whole_is_first {
            (&ours, &theirs)
        } else {
            (&theirs, &ours)
        };
        let lost = (a.account.place().0, lost.file.id, 0);
        world.server.store(|parts| parts.remove(&lost).unwrap());
        b.settle();
        a.settle();
        // The record named no file so far.
        for device in [&b, &a] {
            device.settle();
            assert_eq!(device.table.0.get("n"), *stays, "{whole_is_first}");
        }
        assert_eq!(world.held(&a), Some(stays.file.id));
        assert!(a.download(stays).unwrap() == b"milk");
    }
}

#[test]
fn a_check_that_stops_drops_nothing_and_goes_on_at_the_same_part() {
    for by in ["the store", "the server", "the user, who closes the app"] {
        let (_, a, mut b, ours, theirs) = twins(&bytes(PART + 9));
        *b.network.stops_after.lock().unwrap() = Some(1);
        assert_eq!(b.sync().undecided, ["n"]);
        assert_eq!(b.network.got.load(Ordering::Relaxed), 1);
        *b.server.refusal.lock().unwrap() = match by {
            "the server" => Some(Refusal::Unavailable),
            _ => None,
        };
        // The rest syncs meanwhile.
        let note = a.prepare(b"eggs");
        a.table.0.put("m", &note);
        a.sync();
        let report = b.sync();
        assert_eq!(report.undecided, ["n"], "{by}");
        assert_eq!(b.table.0.get("n"), theirs);
        assert_eq!(b.table.0.get("m"), note);

        if by == "the user, who closes the app" {
            b.restart();
        }
        *b.server.refusal.lock().unwrap() = None;
        *b.network.stops_after.lock().unwrap() = None;
        b.settle();
        assert_eq!(b.table.0.get("n"), ours);
        assert_eq!(b.got(), 2, "{by}");
    }
}

/// Such a server can never say which file is whole, so the record must not wait for
/// that.
#[test]
fn the_app_decides_with_a_server_without_files() {
    let (_, _, b, ours, theirs) = twins(b"milk");
    b.sync_without_check();
    *b.server.refusal.lock().unwrap() = Some(Refusal::BadRequest);
    assert_eq!(b.check(MINUTE), 0);
    *b.server.refusal.lock().unwrap() = None;
    assert_eq!(b.sync().undecided, [""; 0]);
    assert_eq!(b.got(), 0);
    let there: BTreeSet<_> = (b.table.0.0.lock().unwrap().values().cloned()).collect();
    assert_eq!(there, [&ours, &theirs].map(|it| it.encode()).into());
}

#[test]
fn a_check_can_stop_at_each_step() {
    for steps in 0.. {
        let (_, _, b, ours, theirs) = twins(b"milk");
        b.sync_without_check();
        let cancel = CancelToken::after(steps);
        let result = b.account.check(&b.table, MINUTE, &cancel);
        assert_eq!(b.table.0.get("n"), theirs);
        b.settle();
        assert_eq!(b.table.0.get("n"), ours, "{steps}");
        assert!(b.got() <= 2, "{steps}");
        match result {
            Ok(waiting) => {
                assert_eq!(waiting, 0);
                assert!(steps > 5);
                break;
            }
            Err(error) => assert!(matches!(error, bellhop_sync::Error::Cancelled), "{error}"),
        }
    }
}

/// Such as without Wi-Fi.
#[test]
fn a_check_takes_no_longer_than_the_app_wants() {
    let (_, _, mut b, ours, theirs) = twins(&bytes(2 * PART + 9));
    let table = FileRecords::new(Table::default(), b.network);
    b.table = std::mem::replace(&mut b.table, table).check_for(Duration::ZERO);
    for _ in 0..2 {
        assert_eq!(b.sync().undecided, ["n"]);
        assert_eq!(b.check(Duration::ZERO), 1);
    }
    // Each part takes longer than the time, so a check has one at most. With a slow
    // server it has one too, or it would never end.
    *b.network.part_takes.lock().unwrap() = Duration::from_millis(60);
    *b.server.takes.lock().unwrap() = Duration::from_millis(60);
    for before in 0..3 {
        while b.got() == before {
            let waiting = b.check(Duration::from_millis(50));
            assert_eq!(waiting, usize::from(b.got() < 3));
        }
        assert_eq!(b.got(), before + 1);
    }
    assert_eq!(b.table.0.get("n"), theirs);
    b.sync();
    assert_eq!(b.table.0.get("n"), ours);
}

/// The server counts all calls together, so no other one comes before its time.
#[test]
fn a_busy_server_ends_the_check_and_the_syncs() {
    let (_, _, mut b, ..) = twins(b"milk");
    b.config.foreground_interval = Duration::from_millis(5);
    b.restart();
    *b.server.busy.lock().unwrap() = Some(300);
    let calls = || b.server.sent.lock().unwrap().len();
    let table = FileRecords::new(Table::default(), b.network);
    let table = std::mem::replace(&mut b.table, table);
    let _syncing = (b.bellhop).start_sync(vec![Arc::new(table)], |_| {});
    let is_whole = |call: &Call| matches!(call, Call::File(FileCall::IsWhole { .. }));
    let is_busy = || b.server.sent.lock().unwrap().iter().any(is_whole);
    let start = std::time::Instant::now();
    while !is_busy() {
        assert!(start.elapsed() < MINUTE);
        std::thread::sleep(Duration::from_millis(5));
    }
    let before = calls();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(calls(), before);
}

/// A user who writes a note does not wait for a video.
#[test]
fn another_thread_syncs_during_a_check() {
    let (world, _, b, ours, _) = twins(b"milk");
    let b: &'static Device = Box::leak(Box::new(b));
    let happens = || {
        b.table.0.put("m", &b.prepare(b"eggs"));
        assert_eq!(b.sync().uploaded, 1);
    };
    *b.network.meanwhile.lock().unwrap() = Some(Box::new(happens));
    b.sync();
    assert_eq!(world.server.rows(b.account.place().0).len(), 2);
    b.settle();
    assert_eq!(b.table.0.get("n"), ours);
}

/// The other device replaces its file while this one looks at it, and the store loses
/// a part of the new one. That the old one is whole says nothing about it.
#[test]
fn a_late_answer_is_not_for_a_newer_file() {
    let (world, a, b, _, theirs) = twins(b"milk");
    let (a, b): (&'static Device, &'static Device) = (Box::leak(a.into()), Box::leak(b.into()));
    let server = world.server.clone();
    let happens = move || {
        let newer = a.twin(b"milk");
        upload(a, &newer);
        a.sync();
        let lost = (a.account.place().0, newer.file.id, 0);
        server.store(|parts| parts.remove(&lost).unwrap());
        b.sync_without_check();
    };
    *b.network.meanwhile.lock().unwrap() = Some(Box::new(happens));
    b.sync();
    b.settle();
    a.settle();
    for device in [a, b] {
        assert_eq!(device.table.0.get("n"), theirs);
    }
}

/// The first part was right before the check stopped, and is lost when it goes on.
#[test]
fn a_part_that_is_lost_during_the_check_counts() {
    let (world, a, b, ours, theirs) = twins(&bytes(PART + 9));
    *b.network.stops_after.lock().unwrap() = Some(1);
    b.sync();
    *b.network.stops_after.lock().unwrap() = None;
    let first = (a.account.place().0, ours.file.id, 0);
    world.server.store(|parts| parts.remove(&first).unwrap());
    b.settle();
    assert_eq!(b.table.0.get("n"), theirs);
    assert_eq!(world.held(&b), Some(theirs.file.id));
}

/// The first device sends its file after the check found none, and before the sync.
/// The second one never sent its own, or the store lost a part of it.
#[test]
fn a_file_that_comes_after_the_check_is_looked_at() {
    for is_sent in [false, true] {
        let (world, a, b) = World::new();
        let (ours, theirs) = (a.twin(b"milk"), b.twin(b"milk"));
        a.sync();
        if is_sent {
            upload(&b, &theirs);
            let part = (b.account.place().0, theirs.file.id, 0);
            world.server.store(|parts| parts.remove(&part).unwrap());
        }
        assert_eq!(b.sync().undecided, ["n"]);
        upload(&a, &ours);
        a.sync();
        assert_eq!(world.held(&a), Some(ours.file.id));
        assert_eq!(b.sync().undecided, ["n"]);
        b.settle();
        a.settle();
        assert_eq!(b.table.0.get("n"), ours);
        assert_eq!(world.held(&a), Some(ours.file.id));
        assert_eq!(b.download(&ours).unwrap(), b"milk");
    }
}

/// Else the check would download a file for a record that is not there any more.
#[test]
fn a_twin_that_the_user_deleted_is_not_checked() {
    let (_, _, b, ..) = twins(b"milk");
    b.sync_without_check();
    b.table.0.0.lock().unwrap().remove("n");
    b.check(MINUTE);
    assert_eq!(b.got(), 0);
}

#[test]
fn a_record_that_the_app_cannot_read_now_costs_no_part() {
    let (_, _, b, ours, _) = twins(&bytes(PART + 9));
    *b.network.stops_after.lock().unwrap() = Some(1);
    b.sync();
    *b.network.stops_after.lock().unwrap() = None;
    b.table.0.3.store(true, Ordering::Relaxed);
    assert_eq!(b.check(MINUTE), 1);
    b.table.0.3.store(false, Ordering::Relaxed);
    b.settle();
    assert_eq!(b.table.0.get("n"), ours);
    assert_eq!(b.got(), 2);
}

/// Another device writes during the sync, so there is a second round. The image is
/// another one by then.
#[test]
fn what_is_decided_in_a_later_round_is_not_open() {
    let (_, a, b) = World::new();
    let put = |device: &Device, name: &str, content: &[u8], about: &[u8]| {
        let mut record = device.prepare(content);
        record.about = about.to_vec();
        device.table.0.put(name, &record);
    };
    put(&a, "n", b"milk", b"keep both");
    a.sync();
    put(&b, "n", b"milk", b"keep both");
    put(&b, "m", b"eggs", b"keep both");
    put(&a, "n", b"bread", b"keep both");
    put(&a, "m", b"butter", b"keep both");
    let a = Arc::new(a);
    let other = Arc::clone(&a);
    let happens = move || drop(other.sync());
    *b.server.before_write.lock().unwrap() = Some(Box::new(happens));
    let report = b.sync();
    assert_eq!(report.conflict_copies.len(), 2, "{report:?}");
    assert_eq!(report.undecided, [""; 0]);
}

/// Else a new name or a new image of the user would be lost.
#[test]
fn two_edits_of_an_image_are_no_twins() {
    for (content, app) in [(&b"milk"[..], &b"holiday.jpg"[..]), (b"eggs", b"keep both")] {
        for edits in ["at once", "while it waits, here", "while it waits, there"] {
            let (_, a, b) = World::new();
            let milk = |device: &Device, content, about: &[u8]| {
                let mut record = device.prepare(content);
                record.about = about.to_vec();
                device.table.0.put("n", &record);
                record
            };
            let ours = milk(&a, b"milk", b"keep both");
            a.sync();
            if edits != "at once" {
                milk(&b, b"milk", b"keep both");
                assert_eq!(b.sync().undecided, ["n"]);
            }
            if edits == "while it waits, there" {
                milk(&a, content, app);
                a.sync();
            } else {
                milk(&b, content, app);
            }
            let report = b.sync();
            assert_eq!(report.undecided, [""; 0]);
            assert_eq!(report.merged + report.conflict_copies.len(), 1, "{edits}");
            assert_ne!(b.table.0.get("n"), ours);
        }
    }
}

/// The first file is broken, and the other two devices find that out at once.
#[test]
fn three_devices_end_with_one_whole_file() {
    let (world, a, b, ours, second) = twins(b"milk");
    let c = world.device("c");
    let third = c.twin(b"milk");
    upload(&c, &third);
    let lost = (a.account.place().0, ours.file.id, 0);
    world.server.store(|parts| parts.remove(&lost).unwrap());
    for device in [&b, &c] {
        assert_eq!(device.sync().undecided, ["n"]);
    }
    for device in [&b, &c, &a, &b] {
        device.settle();
    }
    for device in [&a, &b, &c] {
        assert_eq!(device.table.0.get("n"), second);
        assert!(device.download(&second).unwrap() == b"milk");
    }
    assert_ne!(second, third);
}

/// The first part is up when the user changes it.
#[test]
fn a_file_that_changes_during_the_upload_arrives_in_one_version_and_then_in_the_new_one() {
    let (world, a, b) = World::new();
    let old = bytes(PART + 9);
    let record = a.prepare(&old);
    *a.network.breaks_after.lock().unwrap() = Some(1);
    a.files().upload(&record, &a.path("copy")).unwrap_err();
    for at in [3, PART + 3] {
        change_byte(&a.path("image"), at);
    }
    *a.network.breaks_after.lock().unwrap() = None;
    a.files().upload(&record, &a.path("copy")).unwrap();
    a.table.0.put("n", &record);
    a.sync();
    b.sync();
    assert!(b.download(&b.table.0.get("n")).unwrap() == old);

    let new = fs::read(a.path("image")).unwrap();
    let next = a.add("n", &new);
    assert_ne!(next.file, record.file);
    b.sync();
    assert!(b.download(&b.table.0.get("n")).unwrap() == new);
    assert_eq!(world.held(&a), Some(next.file.id));
}

/// The keys of the files that it knows already stay in its table: see the threat
/// model.
#[test]
fn a_removed_device_gets_no_link_and_no_later_file() {
    let (world, a, b) = World::new();
    let old = a.add("n", b"milk");
    b.sync();
    fs::copy(a.path("copy"), b.path("copy")).unwrap();
    let gone = a.account.devices();
    let gone = gone.iter().find(|device| device.name == "b").unwrap().id;
    a.account.remove_device(gone).unwrap();
    let new = a.add("n", b"eggs");
    let refused = |result: Result<(), Error>| {
        let unauthorized = CallError::Refused(Refusal::Unauthorized);
        assert_eq!(
            result.unwrap_err().to_string(),
            Error::Sync(bellhop_sync::Error::Call(unauthorized)).to_string()
        );
    };
    refused(b.download(&old).map(drop));
    refused(b.files().upload(&old, &b.path("copy")));
    // The record with the new key is under keys that the device never got.
    let row = &world.server.rows(a.account.place().0)[0];
    assert_eq!(row.file_id, Some(new.file.id));
    assert!(row.key_epoch > b.account.place().1);
}

/// Two contents under one key would give both away.
#[test]
fn bytes_that_changed_never_leave_the_device() {
    let (_, a, _) = World::new();
    let record = a.prepare(&bytes(PART + 9));
    change_byte(&a.path("copy"), PART + 3);
    let changed = a.files().upload(&record, &a.path("copy"));
    assert!(matches!(changed, Err(Error::StartAgain)), "{changed:?}");
    assert_eq!(a.sent(), 1);
}

#[test]
fn an_upload_that_took_too_many_days_starts_again() {
    let (world, a, _) = World::new();
    let record = a.prepare(&bytes(PART + 9));
    *a.network.breaks_after.lock().unwrap() = Some(1);
    a.files().upload(&record, &a.path("copy")).unwrap_err();
    *a.network.breaks_after.lock().unwrap() = None;
    world.server.advance_clock(UPLOAD_SECONDS);
    let late = a.files().upload(&record, &a.path("copy"));
    assert!(matches!(late, Err(Error::StartAgain)), "{late:?}");
}

/// A device that only asked for a file takes no days from the one that sends it.
#[test]
fn the_days_of_an_upload_begin_with_its_first_part() {
    let (world, a, _) = World::new();
    let record = a.prepare(&bytes(PART + 9));
    a.files().missing(&record).unwrap();
    world.server.advance_clock(UPLOAD_SECONDS - 1);
    *a.network.breaks_after.lock().unwrap() = Some(1);
    a.files().upload(&record, &a.path("copy")).unwrap_err();
    *a.network.breaks_after.lock().unwrap() = None;
    world.server.advance_clock(2);
    a.files().upload(&record, &a.path("copy")).unwrap();
}

#[test]
fn a_broken_download_goes_on_and_a_wrong_byte_comes_again() {
    let (_, a, b) = World::new();
    let content = bytes(PART * 2 + 9);
    let record = a.add("n", &content);
    fs::write(b.path("download"), &content[..PART * 2]).unwrap();
    change_byte(&b.path("download"), 3);
    assert!(b.download(&record).unwrap() == content);
    assert_eq!(b.network.got.load(Ordering::Relaxed), 2);
}

/// A server that lies: it changes, swaps or cuts parts, or gives an old file.
#[test]
fn a_false_part_is_thrown_away() {
    let (world, a, _) = World::new();
    let content = bytes(PART + 9);
    let old = a.add("n", &content);
    let record = a.add("n", &content);
    let changes: [Change; 4] = [
        |part| part[9] ^= 1,
        |part| part.truncate(4096),
        |part| part.push(0),
        Vec::clear,
    ];
    for change in changes {
        *a.network.change.lock().unwrap() = Some(change);
        a.network.got.store(0, Ordering::Relaxed);
        let damaged = a.files().download(&record, &a.path("new"));
        assert!(matches!(damaged, Err(Error::Damaged(0))), "{damaged:?}");
        assert_eq!(a.network.got.load(Ordering::Relaxed), 2);
        assert_eq!(fs::read(a.path("new")).unwrap(), b"");
    }
    *a.network.change.lock().unwrap() = None;

    let account = a.account.place().0;
    let place = |record: &FileRecord, index| (account, record.file.id, index);
    world.server.store(|parts| {
        let first = parts[&place(&old, 0)].clone();
        parts.insert(place(&record, 0), first);
    });
    let swapped = a.files().download(&record, &a.path("new"));
    assert!(matches!(swapped, Err(Error::Damaged(0))), "{swapped:?}");
}

#[test]
fn a_fault_on_the_way_is_tried_once_more() {
    static TRIES: AtomicUsize = AtomicUsize::new(0);
    let (_, a, _) = World::new();
    let record = a.add("n", b"milk");
    *a.network.change.lock().unwrap() = Some(|part| {
        if TRIES.fetch_add(1, Ordering::Relaxed) == 0 {
            part.clear();
        }
    });
    assert_eq!(a.download(&record).unwrap(), b"milk");
}

/// The server keeps a file back, loses it, or says that one is finished that is
/// not. A device cannot tell these apart.
#[test]
fn a_file_that_the_server_does_not_have_is_named_as_that() {
    let (world, a, b) = World::new();
    let missing = |record: &FileRecord| {
        let error = b.download(record).unwrap_err();
        assert!(matches!(error, Error::NotThere), "{error:?}");
    };
    missing(&a.prepare(b"milk"));

    let record = a.add("n", b"milk");
    world.server.store(BTreeMap::clear);
    missing(&record);

    let record = a.prepare(&bytes(PART + 9));
    *a.server.lie.lock().unwrap() = Some(serde_json::json!([]));
    a.files().missing(&record).unwrap();
    *a.server.lie.lock().unwrap() = None;
    missing(&record);
}

#[test]
fn a_server_cannot_ask_for_other_parts_or_give_too_few_links() {
    let (_, a, _) = World::new();
    let record = a.add("n", b"milk");
    let bad = |result: Result<(), Error>| {
        let bad = Error::Sync(bellhop_sync::Error::BadAnswer);
        assert_eq!(result.unwrap_err().to_string(), bad.to_string());
    };
    let lie = |answer| *a.server.lie.lock().unwrap() = Some(answer);
    lie(serde_json::json!([0, 1]));
    bad(a.files().missing(&record).map(drop));
    lie(serde_json::json!([
        "https://store.test/1",
        "https://store.test/2"
    ]));
    bad(a.files().upload_links(&record, &[0]).map(drop));
    bad(a.files().read(&record, &[0], &mut |_, _| Ok(())));
    lie(serde_json::json!([]));
    bad(a.files().read(&record, &[0], &mut |_, _| Ok(())));
}

/// The state file, the app's database, what goes to the store, and the text
/// that an app writes into a log.
#[test]
fn the_key_of_a_file_is_nowhere_in_plain() {
    let (world, a, b) = World::new();
    let record = a.add("n", b"milk and eggs");
    b.sync();
    let entry = seal_file_record(&[7; 32], &record).unwrap();
    fs::write(a.path("entry"), entry).unwrap();
    fs::write(a.path("log"), format!("{record:?} {:?}", Error::StartAgain)).unwrap();
    for part in &*a.network.sent.lock().unwrap() {
        fs::write(a.path("part"), part).unwrap();
    }
    let rows = world.server.rows(a.account.place().0);
    fs::write(a.path("rows"), serde_json::to_vec(&rows).unwrap()).unwrap();
    fs::remove_file(a.path("image")).unwrap();
    fs::remove_file(a.path("copy")).unwrap();
    let key = record.file.key.0;
    let mut looked = 0;
    for folder in [&a.folder, &b.folder] {
        for file in fs::read_dir(folder).unwrap() {
            let path = file.unwrap().path();
            let content = fs::read(&path).unwrap();
            let has = |text: &[u8]| content.windows(text.len()).any(|window| window == text);
            assert!(!has(&key) && !has(b"milk"), "{}", path.display());
            assert!(!has(format!("{key:?}").as_bytes()), "{}", path.display());
            looked += 1;
        }
    }
    assert!(looked >= 6);
}

/// Every text in a message, and the bytes that it stands for.
fn texts(value: &serde_json::Value, found: &mut Vec<Vec<u8>>) {
    match value {
        serde_json::Value::String(text) => {
            let bytes = serde_json::from_value::<Bytes>(value.clone());
            found.extend(bytes.ok().map(|bytes| bytes.0));
            found.push(text.clone().into_bytes());
        }
        serde_json::Value::Array(values) => values.iter().for_each(|it| texts(it, found)),
        serde_json::Value::Object(fields) => fields.values().for_each(|it| texts(it, found)),
        _ => {}
    }
}

#[test]
fn neither_the_server_nor_the_store_gets_a_name_a_content_or_a_key() {
    let (_, a, b) = World::new();
    let record = a.add("Holiday", b"a beach in Portugal");
    b.sync();
    assert_eq!(b.download(&record).unwrap(), b"a beach in Portugal");
    let mut sent = a.network.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    for device in [&a, &b] {
        for call in &*device.server.sent.lock().unwrap() {
            sent.push(call.route().1.into_bytes());
            if let Some(body) = call.body().unwrap() {
                texts(&serde_json::from_slice(&body).unwrap(), &mut sent);
            }
        }
    }
    let has = |secret: &[u8]| {
        let mut windows = sent.iter().flat_map(|bytes| bytes.windows(secret.len()));
        windows.any(|window| window == secret)
    };
    // The id is no secret, so the search finds what was sent.
    assert!(has(&record.file.id.0));
    for secret in ["images", "Holiday", "image.jpg", "beach"] {
        assert!(!has(secret.as_bytes()), "{secret}");
    }
    assert!(!has(&record.file.key.0));
}

#[test]
fn somebody_can_stop_an_upload_and_a_download() {
    let (_, a, _) = World::new();
    let record = a.add("n", b"milk");
    a.cancel.cancel();
    let stopped = |result: Result<(), Error>| {
        let cancelled = Error::Sync(bellhop_sync::Error::Cancelled);
        assert_eq!(result.unwrap_err().to_string(), cancelled.to_string());
    };
    stopped(a.files().upload(&record, &a.path("copy")));
    stopped(a.files().download(&record, &a.path("new")));
    let (image, copy) = (a.path("image"), a.path("copy"));
    fs::write(&image, b"eggs").unwrap();
    stopped(a.files().prepare(&image, &copy, Vec::new()).map(drop));
    assert_eq!(fs::read(copy).unwrap(), b"milk");
}

#[test]
fn a_file_is_never_its_own_copy() {
    let (_, a, _) = World::new();
    let (image, copy) = (a.path("image"), a.path("copy"));
    fs::write(&image, b"milk").unwrap();
    let prepare = |copy: &Path| a.files().prepare(&image, copy, Vec::new());
    assert!(matches!(prepare(&image), Err(Error::Io(_))));
    fs::hard_link(&image, &copy).unwrap();
    prepare(&copy).unwrap();
    change_byte(&copy, 0);
    assert_eq!(fs::read(&image).unwrap(), b"milk");
}

#[test]
fn a_player_gets_parts_in_its_own_order() {
    let (_, a, _) = World::new();
    let content = bytes(2 * PART + 5);
    let record = a.add("n", &content);
    let mut got = Vec::new();
    let mut each = |index, part| {
        got.push((index, part));
        Ok(())
    };
    let order = [2, 0, 2, 1];
    a.files().read(&record, &order, &mut each).unwrap();
    let parts: Vec<_> = content.chunks(PART).collect();
    let right = order.map(|index| (index, parts[index as usize].to_vec()));
    assert!(got == right);
}

/// Else each try would end in the same way, for as long as the part is there.
#[test]
fn a_wrong_part_that_the_store_keeps_ends_the_upload() {
    let (world, a, _) = World::new();
    fs::write(a.path("image"), b"milk").unwrap();
    let record = a.files().prepare(&a.path("image"), &a.path("copy"), vec![]);
    let record = record.unwrap();
    let place = (a.account.place().0, record.file.id, 0);
    world
        .server
        .store(|parts| parts.insert(place, b"short".to_vec()));
    a.network.has_old_parts.store(true, Ordering::Relaxed);
    let result = a.files().upload(&record, &a.path("copy"));
    assert!(matches!(result, Err(Error::StartAgain)), "{result:?}");
}

/// The server takes a file that is whole for whole.
#[test]
fn a_file_that_lost_a_part_goes_up_under_a_new_key() {
    let (world, a, b) = World::new();
    a.add("n", b"milk");
    world.server.store(|parts| parts.clear());
    let old = a.table.0.get("n");
    a.files().upload(&old, &a.path("image")).unwrap();
    assert!(matches!(a.download(&old), Err(Error::NotThere)));
    // This says only that the server has a file with this name.
    assert!(a.files().give_back(&old, Some(&a.path("image"))).unwrap());
    assert!(matches!(a.download(&old), Err(Error::NotThere)));
    a.add("n", b"milk");
    b.sync();
    assert_eq!(b.download(&b.table.0.get("n")).unwrap(), b"milk");
}

/// After a restore, the device without the bytes comes first. Its version is the
/// same as the one of the device that has them.
#[test]
fn a_file_that_the_server_lost_comes_back_from_the_device_that_has_it() {
    let (world, a, b) = World::new();
    let before = world.server.backup();
    let record = a.add("n", b"milk");
    b.sync();
    world.server.restore(before);
    world.server.store(BTreeMap::clear);

    assert_eq!(b.sync().no_file, ["n"]);
    assert!(!b.files().give_back(&record, None).unwrap());
    assert_eq!(world.held(&b), None);
    // It opens without its file, and can change.
    assert_eq!(b.table.0.get("n").about, b"image.jpg");
    let mut edited = record.clone();
    edited.about = b"holiday.jpg".to_vec();
    b.table.0.put("n", &edited);
    assert_eq!(b.sync().no_file, ["n"]);

    // Each sync names it until the file is back, and that can take some time.
    world.server.advance_clock(UPLOAD_SECONDS);
    for _ in 0..2 {
        assert_eq!(a.sync().no_file, ["n"]);
    }
    let copy = a.path("copy");
    assert!(a.files().give_back(&record, Some(&copy)).unwrap());
    assert_eq!(a.sync().no_file, [""; 0]);
    assert_eq!(world.held(&a), Some(record.file.id));
    assert_eq!(b.sync().no_file, [""; 0]);
    assert!(b.table.0.get("n") == edited);
    assert_eq!(b.download(&edited).unwrap(), b"milk");
}

/// The sender is gone, and the server does not know the file for a while.
#[test]
fn a_device_that_only_receives_names_a_file_again() {
    let (world, a, b) = World::new();
    a.table.0.2.set(Direction::SendOnly).unwrap();
    b.table.0.2.set(Direction::ReceiveOnly).unwrap();
    let record = a.prepare(b"milk");
    let file = record.file.id;
    world.server.set_files(&[file]);
    a.table.0.put("n", &record);
    a.sync();
    b.sync();
    let named = || {
        let rows = world.server.rows(b.account.place().0);
        rows.iter().find_map(|row| row.file_id)
    };
    assert_eq!(named(), Some(file));
    let sender = b.account.devices().into_iter().find(|it| it.name == "a");
    b.account.remove_device(sender.unwrap().id).unwrap();
    world.server.set_files(&[]);
    for _ in 0..2 {
        assert_eq!(b.sync().no_file, ["n"]);
        assert_eq!(named(), None);
    }
    world.server.set_files(&[file]);
    let report = b.sync();
    assert_eq!((report.uploaded, report.no_file.len()), (1, 0));
    assert_eq!(named(), Some(file));
    assert_eq!(b.sync().uploaded, 0);
}

/// Two notes with one image each name its file.
#[test]
fn each_record_of_a_lost_file_is_named_and_none_is_written_in_vain() {
    let (world, a, b) = World::with(|limits| limits.request.batch_writes = 1);
    let record = FileRecord {
        file: FileKey::random(),
        size: 4,
        content: ContentHash::of(b"milk"),
        parts: vec![PartHash([5; 32])],
        key_epoch: 1,
        returned: 0,
        about: Vec::new(),
    };
    let names = ["n1", "n2", "n3"];
    for name in names {
        a.table.0.put(name, &record);
    }
    for (device, uploaded) in [(&a, 3), (&a, 0), (&b, 0)] {
        let mut report = device.sync().0;
        report.no_file.sort();
        assert_eq!(
            (report.uploaded, &report.no_file[..]),
            (uploaded, &names.map(String::from)[..])
        );
    }
    world.server.set_files(&[record.file.id]);
    let report = b.sync();
    assert_eq!((report.uploaded, report.no_file.len()), (3, 0));
}

/// The database is from before the upload, and the store is not.
#[test]
fn a_file_that_the_store_still_has_comes_back_without_its_bytes() {
    let (world, a, b) = World::new();
    let before = world.server.backup();
    let record = a.add("n", b"milk");
    b.sync();
    world.server.restore(before);
    assert_eq!(b.sync().no_file, ["n"]);
    assert!(b.files().give_back(&record, None).unwrap());
    b.sync();
    assert_eq!(world.held(&b), Some(record.file.id));
    assert_eq!(b.download(&record).unwrap(), b"milk");
}

/// The record of the old file is gone with the restore, and so are its bytes.
#[test]
fn a_newer_file_does_not_wait_for_a_lost_one() {
    let (world, a, b) = World::new();
    let before = world.server.backup();
    a.add("n", b"milk");
    b.sync();
    world.server.restore(before);
    world.server.store(BTreeMap::clear);
    let newer = a.prepare(b"eggs");
    a.files().upload(&newer, &a.path("copy")).unwrap();
    a.table.0.put("n", &newer);
    assert_eq!(a.sync().no_file, [""; 0]);
    assert_eq!(world.held(&a), Some(newer.file.id));
    b.sync();
    assert_eq!(b.download(&b.table.0.get("n")).unwrap(), b"eggs");
}

#[test]
fn a_full_disk_or_a_large_file_is_an_error_of_its_own() {
    let (_, a, _) = World::new();
    let gone = a
        .files()
        .prepare(&a.path("nothing"), &a.path("copy"), vec![]);
    assert!(matches!(gone, Err(Error::Io(_))), "{gone:?}");
    let mut record = a.prepare(b"milk");
    record.size = 1 << 40;
    let large = a.files().missing(&record).unwrap_err();
    let too_large = bellhop_sync::Error::from(Refusal::TooLarge);
    assert_eq!(large.to_string(), too_large.to_string());
}

/// The part under way ends. Nothing of it reaches the app, and no other part goes.
#[test]
fn a_transfer_stops_when_the_user_turns_sync_off() {
    let (world, a, b) = World::new();
    let content = bytes(2 * PART + 9);
    let record = a.add("n", &content);
    a.sync();
    b.sync();
    let (a, b) = (Arc::new(a), Arc::new(b));
    let turn_off = |device: &Arc<Device>| {
        let it = device.clone();
        let happens = move || it.bellhop.disconnect().unwrap();
        *device.network.meanwhile.lock().unwrap() = Some(Box::new(happens));
    };
    let left = |result| matches!(result, Err(Error::Sync(bellhop_sync::Error::Left)));
    turn_off(&b);
    let to = b.path("out");
    assert!(left(b.files().download(&record, &to)));
    assert_eq!((b.got(), fs::metadata(&to).unwrap().len()), (1, 0));
    assert!(left(
        b.files()
            .read(&record, &[0], &mut |_, _| panic!("it got a part"))
    ));
    assert_eq!(b.got(), 1);

    // While the app writes a part, the next one is not asked for.
    let c = world.device("c");
    let read = c.files().read(&record, &[0, 1], &mut |_, _| {
        c.bellhop.disconnect().unwrap();
        Ok(())
    });
    assert!(left(read));
    assert_eq!(c.got(), 1);

    let new = a.prepare(&bytes(2 * PART + 10));
    let before = a.sent();
    turn_off(&a);
    assert!(left(a.files().upload(&new, &a.path("copy"))));
    assert_eq!(a.sent(), before + 1);
}
