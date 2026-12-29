//! The records of files: which file each edit names, and how an app keeps them.

mod common;

use std::collections::BTreeMap;

use bellhop_files::{FileKey, FileRecord, open_file_record, seal_file_record};
use bellhop_protocol::file::Padded;
use bellhop_protocol::ids::{Bytes, PartHash};
use bellhop_sync::testing::LINK_SECONDS;
use bellhop_sync::{ContentHash, FileCall, RecordStore};
use common::{Device, World};

/// The record of a small file.
fn record() -> FileRecord {
    FileRecord {
        file: FileKey::random(),
        size: 4,
        content: ContentHash::of(b"milk"),
        parts: vec![PartHash([5; 32])],
        key_epoch: 1,
        returned: 0,
        about: b"image.jpg".to_vec(),
    }
}

/// Else the server would delete the bytes of a file that is still in use.
#[test]
fn every_edit_of_a_record_names_its_file() {
    let (world, a, b) = World::new();
    let record = record();
    let file = Some(record.file.id);
    world.server.set_files(&[record.file.id]);
    a.table.0.put("n", &record);
    a.sync();
    assert_eq!(world.held(&a), file);
    b.sync();
    let edit = |device: &Device, about: &[u8]| {
        let mut record = device.table.0.get("n");
        record.about = about.to_vec();
        device.table.0.put("n", &record);
    };
    edit(&a, b"from a ");
    edit(&b, b"from b");
    a.sync();
    assert_eq!(world.held(&a), file);
    b.sync();
    assert_eq!(b.table.0.get("n").about, b"from bfrom a ");
    assert_eq!(world.held(&a), file);
}

fn put(device: &Device, content: &[u8]) {
    let mut rows = device.table.0.0.lock().unwrap();
    rows.insert("n".into(), content.to_vec());
}

/// Of the app itself, and of another device with an app that made a mistake.
/// The merge of the test's table panics for anything else than file records.
#[test]
fn what_is_no_file_record_does_not_sync() {
    let (world, a, b) = World::new();
    let fails = |device: &Device| {
        // It stays so until somebody repairs it.
        for _ in 0..2 {
            assert_eq!(device.sync().failed[0].0, "n");
        }
    };
    put(&a, b"milk");
    fails(&a);
    assert_eq!(world.server.rows(a.account.place().0), []);

    // The other app syncs its table as it is.
    put(&b, b"eggs");
    let _ = b.account.sync(&[&b.table.0], &b.cancel).unwrap();
    let mine = record();
    a.table.0.put("n", &mine);
    fails(&a);
    assert_eq!(a.table.0.get("n"), mine);
    a.table.0.0.lock().unwrap().clear();
    fails(&a);
    assert!(a.table.list().unwrap().is_empty());

    // The other device has a right one again, and this one a wrong one.
    let right = record();
    world.server.set_files(&[right.file.id]);
    b.table.0.put("n", &right);
    b.sync();
    put(&a, b"milk");
    fails(&a);
    a.table.0.0.lock().unwrap().clear();
    assert_eq!(a.sync().failed, []);
    assert_eq!(a.table.0.get("n"), right);
}

/// Else the only key of a file could be gone.
#[test]
fn a_bad_merge_replaces_no_record() {
    let (world, a, b) = World::new();
    // Both had something else under this name, before they used file records.
    put(&a, b"eggs");
    let _ = a.account.sync(&[&a.table.0], &a.cancel).unwrap();
    let _ = b.account.sync(&[&b.table.0], &b.cancel).unwrap();
    let (mut mine, theirs) = (record(), record());
    world.server.set_files(&[mine.file.id, theirs.file.id]);
    b.table.0.put("n", &theirs);
    assert!(b.sync().failed.is_empty());
    mine.about = b"bad merge".to_vec();
    a.table.0.put("n", &mine);
    for _ in 0..2 {
        assert_eq!(a.sync().failed[0].0, "n");
        assert_eq!(a.table.0.get("n"), mine);
    }
    mine.about = b"image.jpg and ".to_vec();
    a.table.0.put("n", &mine);
    assert_eq!(a.sync().failed, []);
    assert_eq!(a.table.0.get("n").about, b"image.jpg and image.jpg");
}

#[test]
fn an_entry_opens_only_with_its_own_key() {
    let record = record();
    let mut entry = seal_file_record(&[7; 32], &record).unwrap();
    assert_eq!(open_file_record(&[7; 32], &entry).as_ref(), Some(&record));
    assert_ne!(seal_file_record(&[7; 32], &record), Some(entry.clone()));
    assert_eq!(open_file_record(&[8; 32], &entry), None);
    entry[30] ^= 1;
    assert_eq!(open_file_record(&[7; 32], &entry), None);
    assert_eq!(open_file_record(&[7; 32], b"short"), None);
    // Else an app could lose its only key of the file.
    let parts = Vec::new();
    let broken = FileRecord { parts, ..record };
    assert_eq!(seal_file_record(&[7; 32], &broken), None);
}

/// The server in memory must not hide a device that uses an old link.
#[test]
fn a_link_ends() {
    let (world, a, _) = World::new();
    let links = |call| a.account.file_call::<Vec<String>>(call, &a.cancel).unwrap();
    let file = record().file.id;
    let reserve = FileCall::Reserve {
        file,
        size: Padded(4096),
    };
    let missing: Vec<u32> = a.account.file_call(reserve, &a.cancel).unwrap();
    assert_eq!(missing, [0]);
    let part = [7; 4112];
    let upload = || {
        let parts = vec![(0, PartHash::of(&part))];
        links(FileCall::Upload { file, parts }).remove(0)
    };
    let old = upload();
    world.server.advance_clock(LINK_SECONDS);
    assert!(!world.server.put(&old, &part));
    assert!(world.server.put(&upload(), &part));
    let finish = FileCall::Finish { file };
    a.account.file_call::<()>(finish, &a.cancel).unwrap();
    let parts = vec![0];
    let old = links(FileCall::Download { file, parts }).remove(0);
    assert!(world.server.get(&old).is_some());
    world.server.advance_clock(LINK_SECONDS);
    assert!(world.server.get(&old).is_none());
}

/// The entry stays readable for as long as an app has a list of its files, so its label
/// follows no name of a version. `BELLHOP_WRITE_VECTORS=1` writes the file again.
#[test]
fn an_entry_from_before_opens() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../bellhop-protocol/tests/vectors/entry.json"
    );
    let key = [5; 32];
    if std::env::var("BELLHOP_WRITE_VECTORS").is_ok() {
        let record = record();
        let entry = seal_file_record(&key, &record).unwrap();
        let (record, entry) = (Bytes(record.encode()), Bytes(entry));
        let file =
            serde_json::json!({ "key": Bytes(key.to_vec()), "record": record, "entry": entry });
        let text = serde_json::to_string_pretty(&file).unwrap();
        std::fs::write(path, text + "\n").unwrap();
    }
    let file: BTreeMap<String, Bytes> =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(file["key"].0, key);
    let record = open_file_record(&key, &file["entry"].0).unwrap();
    assert_eq!(record.encode(), file["record"].0);
}
