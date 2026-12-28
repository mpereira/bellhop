//! Records that Bellhop keeps for the app, in `data.db`.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use bellhop_sync::{
    Applied, CancelToken, Collection, Conflict, ContentHash, Error, ErrorAction, RecordCollection,
    RecordState, RecoveryWords, Stage, SyncReport,
};
use common::{Device, Fault, Report, Rng, World, merged, words};

const NOTES: &str = "notes";
const UUID: &str = "0b7f3c52-6a0e-4a57-9d0b-3a1f0c5d7e21";

fn notes(device: &Device) -> RecordCollection {
    device
        .bellhop
        .collection(NOTES, Conflict::KeepBoth)
        .unwrap()
}

/// An app with a merge of its own. For a name with "whole" it cannot merge.
fn merging(device: &Device) -> RecordCollection {
    let merge = |base: Option<&[u8]>, ours: &[u8], theirs: &[u8]| {
        base.map(|base| merged(base, ours, theirs))
    };
    (device.bellhop)
        .collection(NOTES, Conflict::Merge(Box::new(merge)))
        .unwrap()
}

fn try_sync(
    device: &Device,
    notes: &RecordCollection,
    cancel: &CancelToken,
) -> Result<SyncReport, Error> {
    device.account().sync(&[notes], cancel)
}

fn sync(device: &Device, notes: &RecordCollection) -> Report {
    let report = try_sync(device, notes, &CancelToken::default()).unwrap();
    assert!(!report.unfinished);
    Report(report)
}

fn all(notes: &RecordCollection) -> Vec<(String, String)> {
    let mut names = notes.names().unwrap();
    names.sort();
    let text = |name: &str| String::from_utf8(notes.get(name).unwrap().unwrap()).unwrap();
    names
        .iter()
        .map(|name| (name.clone(), text(name)))
        .collect()
}

fn get(notes: &RecordCollection, name: &str) -> Option<String> {
    let content = notes.get(name).unwrap();
    content.map(|it| String::from_utf8(it).unwrap())
}

/// Two devices, each with the record `n`, which says "milk".
fn two(world: &World) -> [(Device, RecordCollection); 2] {
    let devices = ["a", "b"].map(|name| {
        let device = world.device(name);
        let notes = notes(&device);
        (device, notes)
    });
    devices[0].1.put("n", b"milk").unwrap();
    for (device, notes) in &devices {
        sync(device, notes);
        assert_eq!(get(notes, "n").as_deref(), Some("milk"));
    }
    devices
}

fn data_file(device: &Device) -> std::path::PathBuf {
    device.config.folder.join("data.db")
}

#[test]
fn a_record_is_kept_without_sync() {
    let world = World::new();
    let a = world.stranger("a", NOTES, bellhop_sync::Direction::Both);
    let records = notes(&a);
    assert_eq!(get(&records, "n"), None);
    records.put("n", b"milk").unwrap();
    records.put("m", b"").unwrap();
    records.put("n", b"bread").unwrap();
    records.delete("m").unwrap();
    records.delete("nobody has it").unwrap();
    drop(records);
    let records = notes(&a);
    assert_eq!(all(&records), [("n".into(), "bread".into())]);
    // It says nothing about an account.
    assert!(!a.bellhop.is_on());
    assert!(matches!(a.bellhop.stage().unwrap(), Stage::Off));
    // Another collection has names of its own.
    let other = a.bellhop.collection("other", Conflict::KeepBoth).unwrap();
    assert_eq!(all(&other), []);
}

#[test]
fn what_was_written_before_sync_arrives() {
    let world = World::new();
    let [(b, others), _] = two(&world);
    let mut a = world.stranger("c", NOTES, bellhop_sync::Direction::Both);
    let records = notes(&a);
    records.put("m", b"bread").unwrap();
    // A deletion from before the account deletes nothing in it.
    records.put("n", b"old").unwrap();
    records.delete("n").unwrap();
    a.join(&world.owner).unwrap();
    sync(&a, &records);
    sync(&b, &others);
    let both = [("m".into(), "bread".into()), ("n".into(), "milk".into())];
    assert_eq!(all(&records), both);
    assert_eq!(all(&others), both);
}

#[test]
fn an_edit_and_a_deletion_arrive() {
    let world = World::new();
    let [(a, records), (b, others)] = two(&world);
    records.put("m", b"bread").unwrap();
    records.delete("n").unwrap();
    sync(&a, &records);
    sync(&b, &others);
    assert_eq!(all(&others), [("m".into(), "bread".into())]);
    let report = sync(&b, &others);
    assert_eq!((report.uploaded, report.applied), (0, 0));
}

#[test]
fn a_write_in_between_is_not_overwritten() {
    let world = World::new();
    let [(_a, records), _] = two(&world);
    let old = Some(ContentHash::of(b"milk"));
    records.put("n", b"eggs").unwrap();
    for content in [Some(b"bread".to_vec()), None] {
        let applied = records.apply("n", content.as_ref(), old).unwrap();
        assert_eq!(applied, Applied::ChangedLocally);
    }
    records.delete("n").unwrap();
    let applied = records.apply("n", None, old).unwrap();
    assert_eq!(applied, Applied::ChangedLocally);
    assert_eq!(
        records.list().unwrap(),
        [("n".into(), RecordState::Deleted)]
    );
}

/// This user did not delete it. When the record comes back, no old deletion waits for it.
/// "milk" stands open in an editor of b while a sync brings what a wrote. Then the user of b
/// saves "milk eggs", or deletes the record.
#[test]
fn a_text_from_an_editor_overwrites_no_newer_one() {
    let world = World::new();
    let [(a, on_a), (b, on_b)] = two(&world);
    let read = ContentHash::of(b"milk");
    on_a.put("n", b"milk bread").unwrap();
    sync(&a, &on_a);
    sync(&b, &on_b);
    let changed = Applied::ChangedLocally;
    let saved = on_b.put_if_unchanged("n", b"milk eggs", Some(read));
    assert_eq!(saved.unwrap(), changed);
    assert_eq!(on_b.delete_if_unchanged("n", read).unwrap(), changed);
    assert_eq!(get(&on_b, "n").as_deref(), Some("milk bread"));

    // The app has shown both, and the user has made one of them.
    let read = ContentHash::of(b"milk bread");
    let saved = on_b.put_if_unchanged("n", b"milk bread eggs", Some(read));
    assert_eq!(saved.unwrap(), Applied::Applied);
    sync(&b, &on_b);
    sync(&a, &on_a);
    assert_eq!(get(&on_a, "n").as_deref(), Some("milk bread eggs"));
    let read = ContentHash::of(b"milk bread eggs");
    let deleted = on_a.delete_if_unchanged("n", read).unwrap();
    assert_eq!(deleted, Applied::Applied);
    sync(&a, &on_a);
    sync(&b, &on_b);
    assert_eq!(get(&on_b, "n"), None);
}

/// Another device deleted the record meanwhile. The app asks its user, and `put` makes it again.
#[test]
fn a_text_from_an_editor_brings_no_deleted_record_back() {
    let world = World::new();
    let [(a, on_a), (b, on_b)] = two(&world);
    on_a.delete("n").unwrap();
    sync(&a, &on_a);
    sync(&b, &on_b);
    let read = ContentHash::of(b"milk");
    let saved = on_b.put_if_unchanged("n", b"milk eggs", Some(read));
    assert_eq!(saved.unwrap(), Applied::ChangedLocally);
    let deleted = on_b.delete_if_unchanged("n", read).unwrap();
    assert_eq!(deleted, Applied::ChangedLocally);
    assert_eq!(get(&on_b, "n"), None);
}

/// The editor opened a name without a record.
#[test]
fn a_new_text_from_an_editor_overwrites_no_record() {
    let world = World::new();
    let [(a, on_a), (b, on_b)] = two(&world);
    on_a.put("list", b"milk bread").unwrap();
    sync(&a, &on_a);
    sync(&b, &on_b);
    let saved = on_b.put_if_unchanged("list", b"eggs", None).unwrap();
    assert_eq!(saved, Applied::ChangedLocally);
    assert_eq!(get(&on_b, "list").as_deref(), Some("milk bread"));
    // Also a name that your user has deleted here before, which `put_if_new` leaves alone.
    on_b.delete("n").unwrap();
    for name in ["n", "new"] {
        let saved = on_b.put_if_unchanged(name, b"eggs", None).unwrap();
        assert_eq!(saved, Applied::Applied);
        assert_eq!(get(&on_b, name).as_deref(), Some("eggs"));
    }
}

#[test]
fn a_deletion_from_another_device_leaves_no_name() {
    let world = World::new();
    let [(a, records), (b, others)] = two(&world);
    others.delete("n").unwrap();
    sync(&b, &others);
    sync(&a, &records);
    assert_eq!(records.list().unwrap(), []);
    assert_eq!(others.list().unwrap(), [("n".into(), RecordState::Deleted)]);
    records.put("n", b"bread").unwrap();
    sync(&a, &records);
    sync(&b, &others);
    let there = RecordState::There(ContentHash::of(b"bread"));
    assert_eq!(others.list().unwrap(), [("n".into(), there)]);
}

#[test]
fn two_edits_are_both_there() {
    let world = World::new();
    let [(a, records), (b, others)] = two(&world);
    for name in ["ui.theme", UUID] {
        records.put(name, b"bread").unwrap();
        others.put(name, b"eggs").unwrap();
    }
    for _ in 0..2 {
        sync(&b, &others);
        sync(&a, &records);
    }
    let there = all(&records);
    assert_eq!(all(&others), there);
    let texts = there.iter().map(|it| it.1.as_str()).collect::<Vec<_>>();
    assert_eq!(texts.iter().filter(|it| **it == "bread").count(), 2);
    assert_eq!(texts.iter().filter(|it| **it == "eggs").count(), 2);
    // An app that reads its names as UUIDs finds the copy too.
    let like_uuid = |it: &&(String, String)| it.0.len() == 36 && it.0.matches('-').count() == 4;
    assert_eq!(there.iter().filter(like_uuid).count(), 2);
    let suffixed = |it: &(String, String)| it.0.starts_with("ui.theme (from ");
    assert!(there.iter().any(suffixed), "{there:?}");
}

#[test]
fn a_merge_of_the_app_is_used() {
    let world = World::new();
    let [(a, _), (b, _)] = two(&world);
    let (records, others) = (merging(&a), merging(&b));
    records.put("n", b"bread milk").unwrap();
    others.put("n", b"eggs milk").unwrap();
    // Neither knows a version that both started from, so the app says nothing.
    records.put("m", b"bread").unwrap();
    others.put("m", b"eggs").unwrap();
    for _ in 0..2 {
        sync(&b, &others);
        sync(&a, &records);
    }
    assert_eq!(get(&records, "n").as_deref(), Some("bread eggs milk"));
    assert_eq!(all(&records).len(), 3);
    assert_eq!(all(&others), all(&records));
}

#[test]
fn no_change_of_the_account_touches_a_record() {
    let world = World::new();
    let [(mut a, records), _] = two(&world);
    records.put("m", b"bread").unwrap();
    let before = all(&records);
    a.bellhop.forget().unwrap();
    assert_eq!(all(&records), before);
    let words = RecoveryWords::random();
    let invite = world.server.invite();
    a.account = Some(a.bellhop.create(&invite, &words).unwrap());
    assert_eq!(sync(&a, &records).uploaded, 2);
    assert_eq!(all(&records), before);
    a.lose_state();
    assert_eq!(sync(&a, &records).uploaded, 0);
    assert_eq!(all(&records), before);
}

#[test]
fn a_lost_database_deletes_nothing_elsewhere() {
    let world = World::new();
    let [(a, records), (b, others)] = two(&world);
    drop(records);
    for suffix in ["", "-wal", "-shm"] {
        let mut path = data_file(&a).into_os_string();
        path.push(suffix);
        let _ = std::fs::remove_file(path);
    }
    let records = notes(&a);
    assert_eq!(all(&records), []);
    sync(&a, &records);
    sync(&b, &others);
    assert_eq!(get(&records, "n").as_deref(), Some("milk"));
    assert_eq!(all(&others), all(&records));
}

/// The move from an older storage stopped, and your user goes on. Then it begins again.
#[test]
fn a_move_that_stopped_begins_again() {
    let world = World::new();
    let a = world.device("a");
    let records = notes(&a);
    let old = ["edited", "deleted", "same", "new"];
    let move_all = |names: &[&str]| {
        for name in names {
            records.put_if_new(name, b"old").unwrap();
        }
    };
    move_all(&old[..3]);
    records.put("edited", b"milk").unwrap();
    records.delete("deleted").unwrap();
    move_all(&old);
    let there = [("edited", "milk"), ("new", "old"), ("same", "old")];
    assert_eq!(
        all(&records),
        there.map(|(name, it)| (name.into(), it.into()))
    );
    assert_eq!(sync(&a, &records).uploaded, 3);
}

/// The window has to read the records again also after a sync that failed.
#[test]
fn a_sync_that_stops_can_have_changed_a_record() {
    let world = World::new();
    let [(a, records), (b, others)] = two(&world);
    others.put("n", b"bread").unwrap();
    sync(&b, &others);
    let stopped = (0..).find(|steps| {
        let result = try_sync(&a, &records, &CancelToken::after(*steps));
        assert!(result.is_err());
        get(&records, "n").as_deref() == Some("bread")
    });
    assert!(stopped.is_some());
    assert_eq!(sync(&a, &records).applied, 0);
}

#[test]
fn a_name_that_can_never_sync_is_refused() {
    let world = World::new();
    let a = world.device("a");
    for name in ["", "bellhop/notes"] {
        let error = a.bellhop.collection(name, Conflict::KeepBoth).err();
        assert!(matches!(error, Some(Error::CollectionName)), "{name}");
    }
}

/// Two with one name send each other's old texts as new edits.
#[test]
fn a_name_that_is_open_is_refused() {
    let world = World::new();
    let a = world.device("a");
    let records = Arc::new(notes(&a));
    let same = records.clone();
    drop(records);
    let error = a.bellhop.clone().collection(NOTES, Conflict::KeepBoth);
    let error = error.err().unwrap();
    assert!(error.to_string().contains(NOTES) && error.action() == ErrorAction::Fatal);
    assert!(a.bellhop.collection("lists", Conflict::KeepBoth).is_ok());
    drop(same);
    notes(&a);
}

/// Not stopped, so the guide says to delete the state file after a backup came back. Then
/// both texts stay. The two files of one backup can differ like this too, when the app ran.
#[test]
fn an_older_database_beside_a_newer_state_file_undoes_edits() {
    for keeps_state in [true, false] {
        let world = World::new();
        let [(mut a, records), (b, others)] = two(&world);
        let backup = data_file(&a).with_extension("backup");
        let copy = |from: &std::path::Path, to: &std::path::Path| {
            let from = rusqlite::Connection::open(from).unwrap();
            let _ = std::fs::remove_file(to);
            from.execute("VACUUM INTO ?1", [to.to_str()]).unwrap();
        };
        copy(&data_file(&a), &backup);
        records.put("n", b"bread").unwrap();
        sync(&a, &records);
        sync(&b, &others);
        drop(records);
        copy(&backup, &data_file(&a));
        if !keeps_state {
            a.lose_state();
        }
        let records = notes(&a);
        assert_eq!(get(&records, "n").as_deref(), Some("milk"));
        sync(&a, &records);
        sync(&b, &others);
        let texts: BTreeSet<_> = all(&others).into_iter().map(|it| it.1).collect();
        assert_eq!(texts.contains("bread"), !keeps_state, "{texts:?}");
        assert!(texts.contains("milk"));
    }
}

#[test]
fn a_file_of_a_newer_version_is_refused() {
    let world = World::new();
    let [(a, records), _] = two(&world);
    drop(records);
    let db = rusqlite::Connection::open(data_file(&a)).unwrap();
    db.pragma_update(None, "user_version", 1).unwrap();
    let error = a
        .bellhop
        .collection(NOTES, Conflict::KeepBoth)
        .err()
        .unwrap();
    assert_eq!(error.action(), ErrorAction::UpdateApp);
}

#[test]
fn threads_open_a_new_file_at_once() {
    let world = World::new();
    for round in 0..10 {
        let device = world.stranger(&format!("d{round}"), NOTES, bellhop_sync::Direction::Both);
        std::thread::scope(|scope| {
            for thread in 0..4 {
                let device = &device;
                scope.spawn(move || {
                    let name = format!("{thread}");
                    let records = device.bellhop.collection(&name, Conflict::KeepBoth);
                    records.unwrap().put("n", b"milk").unwrap();
                });
            }
        });
    }
}

/// The same collection, for the app on one thread and for the sync on another.
#[test]
fn a_thread_that_syncs_shares_the_records() {
    let world = World::new();
    let [(a, records), (b, others)] = two(&world);
    let records = Arc::new(records);
    let syncing = a.bellhop.keep_in_sync(vec![records.clone()], |_| {});
    records.put("n", b"bread").unwrap();
    syncing.now();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while get(&others, "n").as_deref() != Some("bread") {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(20));
        sync(&b, &others);
    }
}

/// Each edit adds a word that is only once in the world. At the end every device has every
/// word that nobody has deleted.
#[test]
fn no_word_is_lost_in_any_order() {
    // Real files are slow, so this is not the number for the server in memory.
    let seeds = std::env::var("BELLHOP_DISK_SEEDS").map_or(20, |it| it.parse().unwrap());
    for seed in 0..seeds {
        let mut rng = Rng::new(seed);
        let world = World::seeded(&mut rng);
        let mut devices = ["a", "b", "c"].map(|name| {
            let device = world.device(name);
            let notes = merging(&device);
            (device, notes)
        });
        let (mut written, mut deleted) = (BTreeSet::new(), BTreeSet::new());
        for step in 0..60 {
            let (device, notes) = &mut devices[rng.below(3)];
            let name = ["x", "y", UUID][rng.below(3)];
            match rng.below(13) {
                0..=4 => {
                    let word = format!("w{step}");
                    let text = get(notes, name).map_or(word.clone(), |it| format!("{it} {word}"));
                    notes.put(name, text.as_bytes()).unwrap();
                    written.insert(word);
                }
                5 => {
                    deleted.extend(words(&notes.get(name).unwrap().unwrap_or_default()));
                    notes.delete(name).unwrap();
                }
                6 => {
                    let faults = [Fault::LostRequest, Fault::LostReply, Fault::Twice];
                    let fault = faults[rng.below(3)];
                    device.link.faults.lock().unwrap().push_back(fault);
                }
                7 => device.lose_state(),
                8 => {
                    device.link.faults.lock().unwrap().clear();
                    device.bellhop.forget().unwrap();
                    device.join(&world.owner).unwrap();
                }
                9 => {
                    let cancel = CancelToken::after(rng.below(30).try_into().unwrap());
                    let _ = try_sync(device, notes, &cancel);
                }
                _ => drop(try_sync(device, notes, &CancelToken::default())),
            }
        }
        for (device, _) in &devices {
            device.link.faults.lock().unwrap().clear();
        }
        for _ in 0..4 {
            for (device, notes) in &devices {
                sync(device, notes);
            }
        }
        let there = all(&devices[0].1);
        for (_, notes) in &devices {
            assert_eq!(all(notes), there, "seed {seed}");
        }
        let there: BTreeSet<_> = there.iter().flat_map(|it| words(it.1.as_bytes())).collect();
        let lost: Vec<_> = (written.difference(&there))
            .filter(|it| !deleted.contains(*it))
            .collect();
        assert!(lost.is_empty(), "seed {seed}: {lost:?} is lost");
    }
}
