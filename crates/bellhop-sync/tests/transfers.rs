//! Files between devices, with the server and the store in memory.

mod files;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bellhop_protocol::file::{FileKey, FileRecord, PART, Padded};
use bellhop_protocol::ids::{Bytes, PartHash};
use bellhop_protocol::wire::{FileCall, Refusal};
use bellhop_sync::internal::{
    CallError, Cause, FileError as Error, Files, open_file_record, seal_file_record,
};
use bellhop_sync::testing::UPLOAD_SECONDS;
use bellhop_sync::{CancelToken, ContentHash, Direction, FailedRecord};
use files::{Change, Device, Report, World};

impl Device {
    fn files(&self) -> Files<'_> {
        Files::new(&self.bellhop, &self.cancel).unwrap()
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
        self.table.put(name, &record);
        self.sync();
        record
    }

    fn download(&self, record: &FileRecord) -> Result<Vec<u8>, Error> {
        let to = self.path("download");
        self.files().download(record, &to)?;
        Ok(fs::read(to).unwrap())
    }

    fn got(&self) -> usize {
        self.network.got.load(Ordering::Relaxed)
    }

    fn sent(&self) -> usize {
        self.network.sent.lock().unwrap().len()
    }
}

/// The records whose file the server does not have.
fn lost(report: &Report) -> Vec<&str> {
    let failed = report.failed.iter();
    let is_lost = |it: &FailedRecord| it.is_lost_file();
    assert!(failed.clone().all(is_lost), "{report:?}");
    failed.map(|it| &*it.record.name).collect()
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
        assert!(b.download(&b.table.get("n")).unwrap() == content, "{size}");
    }
    assert_eq!(b.table.get("n").about, b"image.jpg");
}

/// A slow or busy server and a slow network cost time, and never bytes.
#[test]
fn a_download_that_stops_goes_on_later() {
    let (_, a, b) = World::new();
    let content = bytes(PART * 2 + 9);
    let record = a.add("n", &content);
    let network = &b.network;
    let sync_error = |refused: Result<Vec<u8>, Error>| match refused.unwrap_err() {
        Error::Sync(error) => error,
        other => panic!("{other}"),
    };

    *network.busy.lock().unwrap() = Some(300);
    let busy = sync_error(b.download(&record));
    assert_eq!(busy.retry_after(), Some(Duration::from_mins(5)));
    *network.busy.lock().unwrap() = None;

    *network.refusal.lock().unwrap() = Some(Refusal::Unavailable);
    let error = sync_error(b.download(&record)).into_cause();
    let is_unavailable = matches!(error, Cause::Call(CallError::Refused(Refusal::Unavailable)));
    assert!(is_unavailable, "{error}");
    *network.refusal.lock().unwrap() = None;
    assert_eq!(b.got(), 0);

    *network.stops_after.lock().unwrap() = Some(1);
    let stopped = b.download(&record);
    assert!(matches!(stopped, Err(Error::FileStore(_))), "{stopped:?}");
    *network.stops_after.lock().unwrap() = None;

    let time = Duration::from_millis(20);
    *network.takes.lock().unwrap() = time;
    *network.part_takes.lock().unwrap() = time;
    let (start, before) = (std::time::Instant::now(), b.got());
    assert!(b.download(&record).unwrap() == content);
    let parts = u32::try_from(b.got() - before).unwrap();
    assert!(start.elapsed() >= time * (parts + 1));
}

/// The first one syncs its record while the second one is about to send its own.
#[test]
fn a_file_that_comes_just_before_a_write_is_kept() {
    let (_, a, b) = World::new();
    let ours = b.prepare(b"eggs");
    b.files().upload(&ours, &b.path("copy")).unwrap();
    b.table.put("n", &ours);
    let network = b.network.clone();
    *network.before_write.lock().unwrap() = Some(Box::new(move || {
        a.add("n", b"milk");
    }));
    let report = b.sync();
    assert_eq!((report.uploaded, report.merged), (0, 1), "{report:?}");
    // The table of this test keeps the file of the other one.
    assert_eq!(b.download(&b.table.get("n")).unwrap(), b"milk");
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
    a.network.calls.lock().unwrap().clear();
    let result = a.files().upload(&old, &before.path("copy"));
    assert!(matches!(result, Err(Error::StartAgain)), "{result:?}");
    assert!(a.network.calls.lock().unwrap().is_empty());
    a.add("n", b"milk");
    b.sync();
    assert_eq!(b.download(&b.table.get("n")).unwrap(), b"milk");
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
    a.table.put("n", &record);
    a.sync();
    b.sync();
    assert!(b.download(&b.table.get("n")).unwrap() == old);

    let new = fs::read(a.path("image")).unwrap();
    let next = a.add("n", &new);
    assert_ne!(next.file, record.file);
    b.sync();
    assert!(b.download(&b.table.get("n")).unwrap() == new);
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
    let gone = a.bellhop.devices().unwrap();
    let gone = gone.iter().find(|device| device.name == "b").unwrap().id;
    a.bellhop.remove_device(gone, &CancelToken::new()).unwrap();
    let new = a.add("n", b"eggs");
    let refused = |result: Result<(), Error>| {
        let unauthorized = CallError::Refused(Refusal::Unauthorized);
        assert_eq!(
            result.unwrap_err().to_string(),
            Error::from(Cause::Call(unauthorized)).to_string()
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
    world
        .server
        .advance_clock(Duration::from_secs(UPLOAD_SECONDS));
    let late = a.files().upload(&record, &a.path("copy"));
    assert!(matches!(late, Err(Error::StartAgain)), "{late:?}");
}

/// A device that only asked for a file takes no days from the one that sends it.
#[test]
fn the_days_of_an_upload_begin_with_its_first_part() {
    let (world, a, _) = World::new();
    let record = a.prepare(&bytes(PART + 9));
    a.files().missing(&record).unwrap();
    world
        .server
        .advance_clock(Duration::from_secs(UPLOAD_SECONDS - 1));
    *a.network.breaks_after.lock().unwrap() = Some(1);
    a.files().upload(&record, &a.path("copy")).unwrap_err();
    *a.network.breaks_after.lock().unwrap() = None;
    world.server.advance_clock(Duration::from_secs(2));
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
    *a.network.lie.lock().unwrap() = Some(serde_json::json!([]));
    a.files().missing(&record).unwrap();
    *a.network.lie.lock().unwrap() = None;
    missing(&record);
}

#[test]
fn a_server_cannot_ask_for_other_parts_or_give_too_few_links() {
    let (_, a, _) = World::new();
    let record = a.add("n", b"milk");
    let bad = |result: Result<(), Error>| {
        let bad = Error::from(Cause::BadAnswer);
        assert_eq!(result.unwrap_err().to_string(), bad.to_string());
    };
    let lie = |answer| *a.network.lie.lock().unwrap() = Some(answer);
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
        for call in &*device.network.calls.lock().unwrap() {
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
        let cancelled = Error::from(Cause::Cancelled);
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
    let old = a.table.get("n");
    a.files().upload(&old, &a.path("image")).unwrap();
    assert!(matches!(a.download(&old), Err(Error::NotThere)));
    // This says only that the server has a file with this name.
    assert!(a.files().give_back(&old, Some(&a.path("image"))).unwrap());
    assert!(matches!(a.download(&old), Err(Error::NotThere)));
    // It looks into the store only when somebody asks for that.
    let (file, size) = (old.file.id, Padded::of(old.size));
    let is_whole: bool = a
        .account
        .file_call(FileCall::IsWhole { file, size }, &CancelToken::new())
        .unwrap();
    assert!(!is_whole);
    a.add("n", b"milk");
    b.sync();
    assert_eq!(b.download(&b.table.get("n")).unwrap(), b"milk");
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

    assert_eq!(lost(&b.sync()), ["n"]);
    assert!(!b.files().give_back(&record, None).unwrap());
    assert_eq!(world.held(&b), None);
    // It opens without its file, and can change.
    assert_eq!(b.table.get("n").about, b"image.jpg");
    let mut edited = record.clone();
    edited.about = b"holiday.jpg".to_vec();
    b.table.put("n", &edited);
    assert_eq!(lost(&b.sync()), ["n"]);

    // Each sync names it until the file is back, and that can take some time.
    world
        .server
        .advance_clock(Duration::from_secs(UPLOAD_SECONDS));
    for _ in 0..2 {
        assert_eq!(lost(&a.sync()), ["n"]);
    }
    let copy = a.path("copy");
    assert!(a.files().give_back(&record, Some(&copy)).unwrap());
    assert_eq!(lost(&a.sync()), [""; 0]);
    assert_eq!(world.held(&a), Some(record.file.id));
    assert_eq!(lost(&b.sync()), [""; 0]);
    assert!(b.table.get("n") == edited);
    assert_eq!(b.download(&edited).unwrap(), b"milk");
}

/// The sender is gone, and the server does not know the file for a while.
#[test]
fn a_device_that_only_receives_names_a_file_again() {
    let (world, a, b) = World::new();
    a.table.2.set(Direction::SendOnly).unwrap();
    b.table.2.set(Direction::ReceiveOnly).unwrap();
    let record = a.prepare(b"milk");
    let file = record.file.id;
    world.server.set_files(&[file]);
    a.table.put("n", &record);
    a.sync();
    b.sync();
    let named = || {
        let rows = world.server.rows(b.account.place().0);
        rows.iter().find_map(|row| row.file_id)
    };
    assert_eq!(named(), Some(file));
    let sender = b
        .bellhop
        .devices()
        .unwrap()
        .into_iter()
        .find(|it| it.name == "a");
    b.bellhop
        .remove_device(sender.unwrap().id, &CancelToken::new())
        .unwrap();
    world.server.set_files(&[]);
    for _ in 0..2 {
        assert_eq!(lost(&b.sync()), ["n"]);
        assert_eq!(named(), None);
    }
    world.server.set_files(&[file]);
    let report = b.sync();
    assert_eq!((report.uploaded, report.failed.len()), (1, 0));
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
        a.table.put(name, &record);
    }
    for (device, uploaded) in [(&a, 3), (&a, 0), (&b, 0)] {
        let report = device.sync();
        let mut lost = lost(&report);
        lost.sort_unstable();
        assert_eq!((report.uploaded, &lost[..]), (uploaded, &names[..]));
    }
    world.server.set_files(&[record.file.id]);
    let report = b.sync();
    assert_eq!((report.uploaded, report.failed.len()), (3, 0));
}

/// The database is from before the upload, and the store is not.
#[test]
fn a_file_that_the_store_still_has_comes_back_without_its_bytes() {
    let (world, a, b) = World::new();
    let before = world.server.backup();
    let record = a.add("n", b"milk");
    b.sync();
    world.server.restore(before);
    assert_eq!(lost(&b.sync()), ["n"]);
    assert!(b.files().give_back(&record, None).unwrap());
    b.sync();
    assert_eq!(world.held(&b), Some(record.file.id));
    assert_eq!(b.download(&record).unwrap(), b"milk");
}

/// Two devices made their own file of one image, and the server names neither after a restore.
#[test]
fn a_file_that_is_back_is_not_replaced_by_one_that_is_missing() {
    for has_both in [false, true] {
        let (world, a, b) = World::new();
        let before = world.server.backup();
        let first = a.add("n", b"milk");
        b.sync();
        let other = a.prepare(b"milk");
        if has_both {
            a.files().upload(&other, &a.path("copy")).unwrap();
        }
        world.server.restore(before);
        assert_eq!(lost(&b.sync()), ["n"]);
        a.table.put("n", &other);
        a.sync();
        if !has_both {
            assert!(b.files().give_back(&first, None).unwrap());
            // The file store cannot answer for a while, so nobody knows which one is there.
            *b.network.refusal.lock().unwrap() = Some(Refusal::Unavailable);
            b.bellhop.sync_if_on(&[&b.table], &b.cancel).unwrap_err();
            assert!(b.table.get("n") == first);
            *b.network.refusal.lock().unwrap() = None;
        }
        for device in [&b, &a, &b, &a] {
            device.sync();
        }
        // They agree also when the store has both and nobody gave one back.
        assert_eq!((a.sync().uploaded, b.sync().uploaded), (0, 0));
        assert!(a.table.get("n") == b.table.get("n"));
        if !has_both {
            assert_eq!(world.held(&a), Some(first.file.id));
            assert_eq!(a.download(&first).unwrap(), b"milk");
        }
    }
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
    a.table.put("n", &newer);
    assert_eq!(lost(&a.sync()), [""; 0]);
    assert_eq!(world.held(&a), Some(newer.file.id));
    b.sync();
    assert_eq!(b.download(&b.table.get("n")).unwrap(), b"eggs");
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

fn left<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Sync(error)) if matches!(error.cause(), Cause::Left))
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
    turn_off(&b);
    let (files, to) = (b.files(), b.path("out"));
    assert!(left(files.download(&record, &to)));
    assert_eq!((b.got(), fs::metadata(&to).unwrap().len()), (1, 0));
    let read = files.read(&record, &[0], &mut |_, _| panic!("it got a part"));
    assert!(left(read) && left(Files::new(&b.bellhop, &b.cancel)));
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
