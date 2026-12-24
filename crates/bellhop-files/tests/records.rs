//! The records of files: which file each edit names, and how an app keeps them.

mod common;

use bellhop_files::{FileKey, FileRecord, open_entry, seal_entry};
use bellhop_protocol::ids::PartHash;
use bellhop_sync::{Collection, ContentHash};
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
        app: b"image.jpg".to_vec(),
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
    let edit = |device: &Device, app: &[u8]| {
        let mut record = device.table.0.get("n");
        record.app = app.to_vec();
        device.table.0.put("n", &record);
    };
    edit(&a, b"from a ");
    edit(&b, b"from b");
    a.sync();
    assert_eq!(world.held(&a), file);
    b.sync();
    assert_eq!(b.table.0.get("n").app, b"from bfrom a ");
    assert_eq!(world.held(&a), file);
}

#[test]
fn what_is_no_file_record_does_not_sync() {
    let (world, a, _) = World::new();
    let mut rows = a.table.0.0.lock().unwrap();
    rows.insert("n".into(), b"milk".to_vec());
    drop(rows);
    let report = a.sync();
    assert_eq!(report.failed[0].0, "n");
    assert_eq!(world.server.rows(a.vault.place().0), []);
    let applied = a.table.apply("n", Some(&b"milk".to_vec()), None);
    assert!(applied.is_err());
}

#[test]
fn an_entry_opens_only_with_its_own_key() {
    let record = record();
    let mut entry = seal_entry(&[7; 32], &record);
    assert_eq!(open_entry(&[7; 32], &entry).as_ref(), Some(&record));
    assert_ne!(seal_entry(&[7; 32], &record), entry);
    assert_eq!(open_entry(&[8; 32], &entry), None);
    entry[30] ^= 1;
    assert_eq!(open_entry(&[7; 32], &entry), None);
    assert_eq!(open_entry(&[7; 32], b"short"), None);
}
