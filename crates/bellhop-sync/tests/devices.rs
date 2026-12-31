//! Devices that come and go, and a server that lies about them.

mod common;

use std::cell::RefCell;
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

use bellhop_protocol::bundle::KeyError;
use bellhop_protocol::bundle::Member;
use bellhop_protocol::envelope::{Body, OpenError, Payload, Place};
use bellhop_protocol::ids::{Author, Bytes, DeviceId, FileId, Token, WriteId};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::pairing::{Join, PairingCode as Code};
use bellhop_protocol::wire::{Bundle, Call, Refusal, Row};
use bellhop_sync::internal::{CallError, Cause, Seen};
use bellhop_sync::testing::MemoryLimits;
use bellhop_sync::{
    Bellhop, CancelToken, ContentHash, DeleteAccountOutcome, Direction, Error,
    PendingRecoveryWords, RecoveryWords, SecretStore, SetupProgress, WordsState,
};
use common::{
    Device, Fault, Retry, Rng, SERVER, Why, World, answers, joined, settle, shown, state_file,
};

/// The device that a lying server keeps quiet about.
static LEFT_OUT: Mutex<Option<DeviceId>> = Mutex::new(None);

fn names(bellhop: &Bellhop) -> Vec<String> {
    let devices = bellhop.devices().unwrap();
    let mut names: Vec<_> = devices.into_iter().map(|d| d.name).collect();
    names.sort();
    names
}

fn id(bellhop: &Bellhop) -> bellhop_sync::DeviceId {
    let devices = bellhop.devices().unwrap();
    devices.iter().find(|d| d.is_this_one).unwrap().id
}

/// The same id, as the protocol has it.
fn raw(id: bellhop_sync::DeviceId) -> DeviceId {
    DeviceId::from_text(&id.to_string()).unwrap()
}

fn refused<T, E: Into<Error>>(result: Result<T, E>) -> Refusal {
    match result.map_err(|error| error.into().into_cause()) {
        Err(Cause::Call(CallError::Refused(refusal))) => refusal,
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("it worked"),
    }
}

fn try_sync(device: &Device) -> Result<bellhop_sync::SyncReport, Cause> {
    device.try_sync(&CancelToken::new())
}

fn open(row: &Row, device: &Device) -> Result<Payload, OpenError> {
    Payload::open(&device.keys(), &Place::from(row), &row.ciphertext)
}

#[test]
fn a_new_device_costs_no_new_encryption_and_a_removed_one_does() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    a.notes.put("m", "two");
    settle(&[&a, &b]);
    let c = world.device("c");
    assert_eq!(a.sync().uploaded, 0);
    assert_eq!(names(&a.bellhop), ["a", "b", "c", "owner"]);
    c.sync();
    assert_eq!(c.notes.all(), a.notes.all());

    let old = world.row("n");
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    // Again, as after a lost answer.
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    assert_eq!(names(&a.bellhop), ["a", "b", "owner"]);
    assert_eq!(refused(try_sync(&c)), Refusal::Unauthorized);
    settle(&[&a, &b]);
    let new = world.row("n");
    assert!(open(&old, &c).is_ok());
    let last = c.keys().epoch();
    assert!(new.key_epoch > last);
    assert_eq!(open(&new, &c), Err(OpenError::NoKey(new.key_epoch)));
    // The number of the epoch alone is not what keeps the device out.
    let mut guess = c.keys();
    guess
        .account_keys
        .insert(new.key_epoch, guess.account_keys[&last].clone());
    let guess = Payload::open(&guess, &Place::from(&new), &new.ciphertext);
    assert_eq!(guess, Err(OpenError::Forged));
    assert_eq!(open(&new, &b).unwrap().name, "n");
    assert!(world.row("m").key_epoch > last);
    assert_eq!(a.sync().uploaded + b.sync().uploaded, 0);
}

/// The device that wrote a record can be gone, so one that only receives encrypts
/// it again. A record gets the new key also when the user has to do something
/// about it first.
#[test]
fn a_record_gets_the_new_key_from_any_device_that_has_it() {
    let world = World::new();
    let mut a = world.device_with("a", "notes", Direction::Both, 1);
    let b = world.device_with("b", "accounts", Direction::ReceiveOnly, 100);
    let c = world.device_with("c", "accounts", Direction::SendOnly, 100);
    for name in ["n", "o", "p"] {
        a.notes.put(name, "one");
        c.notes.put(name, "two");
    }
    settle(&[&a, &b, &c]);
    assert_eq!((a.sync().under_old_key, b.sync().under_old_key), (0, 0));
    let old = |keys: &Keys| {
        let rows = world.server.rows(world.keys.account).into_iter();
        rows.filter(|row| row.key_epoch < keys.epoch()).count()
    };

    // The removal itself encrypts no record again. The receiver then does, and
    // counts the notes, which its app does not have.
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    assert_eq!(old(&a.keys()), 7);
    assert_eq!(b.sync().under_old_key, 3);
    assert_eq!(old(&b.keys()), 3);
    assert_eq!(b.notes.get("n").unwrap(), "two");
    assert_eq!(a.sync().uploaded, 3);
    assert_eq!(b.sync().uploaded, 0);

    // An edit that is too large, and deletions that wait for a yes.
    a.config.max_record_bytes = 5000;
    a.restart();
    a.notes.put("n", &"x".repeat(10_000));
    a.notes.delete("o");
    a.notes.delete("p");
    replace(&a.bellhop);
    let report = a.try_sync(&CancelToken::new()).unwrap();
    assert_eq!((report.no_room.len(), report.paused.len()), (1, 1));
    assert_eq!((report.under_old_key, old(&a.keys())), (4, 4));
    assert_eq!(b.sync().under_old_key, 0);

    // A new sender with the same records has nothing to change but its own.
    let d = world.device_with("d", "accounts", Direction::SendOnly, 100);
    d.notes.put("n", "two");
    d.notes.put("o", "two");
    d.notes.put("p", "three");
    settle(&[&d, &b]);
    assert_eq!(b.notes.all(), d.notes.all());
}

/// The old version has no room any more, so it gets no new key and cannot go up
/// again after a restore. What replaces it is smaller, and must not wait for it.
#[test]
fn a_version_without_room_does_not_hold_up_what_replaces_it() {
    for restored in [false, true] {
        let world = World::new();
        let mut a = world.device("a");
        let (b, c) = (world.device("b"), world.device("c"));
        let backup = world.server.backup();
        a.notes.put("n", &"x".repeat(3000));
        a.notes.put("o", &"x".repeat(3000));
        settle(&[&a, &b]);
        if restored {
            world.server.restore(backup);
        } else {
            a.bellhop
                .remove_device(id(&c.bellhop), &CancelToken::new())
                .unwrap();
        }
        a.config.max_record_bytes = 1000;
        a.restart();
        a.notes.put("n", "one");
        a.notes.delete("o");
        let report = a.try_sync(&CancelToken::new()).unwrap();
        assert_eq!((report.no_room, report.under_old_key), (vec![], 0));
        b.sync();
        assert_eq!(b.notes.all(), a.notes.all());
    }
}

/// A restore brought an old password back, and the new version has no room. A new
/// device must not take the old one for what the sender wants.
#[test]
fn a_sender_that_cannot_repair_a_row_confirms_nothing() {
    let world = World::new();
    let mut mac = world.device_with("mac", "notes", Direction::SendOnly, 1000);
    mac.notes.put("n", "old");
    mac.sync();
    let backup = world.server.backup();
    mac.notes.put("n", &"x".repeat(3000));
    mac.sync();
    world.server.restore(backup);
    mac.config.max_record_bytes = 1000;
    mac.restart();
    // It is named once, also when an edit on top of it has no room either.
    for text in ["x", "y"] {
        mac.notes.put("n", &text.repeat(3000));
        let report = mac.try_sync(&CancelToken::new()).unwrap();
        assert_eq!(common::names(&report.no_room), ["n"]);
        let phone = world.device_with(text, "notes", Direction::ReceiveOnly, 1000);
        assert_eq!(phone.sync().waiting, ["notes"]);
        assert_eq!(phone.notes.get("n"), None);
    }
}

fn text(text: &str) -> Body {
    Body::Content(text.into())
}

/// What a forged version claims to be.
#[derive(Clone, Copy, PartialEq)]
enum Claim {
    New,
    /// The one that is there, by its id.
    Same,
    /// That one, which has seen more.
    SeenMore,
    /// Another one with the same own entry, which has seen more.
    SameEntry,
}

/// Writes a version with the keys of a removed device, as a server that works with
/// it can hand it out. It has seen the version in `seen`, and nothing in it says
/// who wrote it.
fn forge(world: &World, keys: &Keys, name: &str, body: Body, seen: Option<&Row>, claim: Claim) {
    let collection = world.keys.collection_id("notes");
    let record = match body {
        Body::Confirmation(_) => world.keys.confirmation_id(collection),
        _ => world.keys.record_id(collection, name),
    };
    let deleted = matches!(body, Body::Deleted(_));
    let known = seen.map(|row| {
        Payload::open(keys, &Place::from(row), &row.ciphertext)
            .unwrap()
            .history
    });
    let mut payload = Payload {
        name: name.into(),
        device: "gone".into(),
        repair: false,
        history: known.unwrap_or_default(),
        body,
    };
    let entry = (Author([9; 16]), 1);
    match claim {
        Claim::Same => {}
        Claim::SameEntry => payload.history.0.insert(0, entry),
        _ => payload.history = payload.history.edited(entry),
    }
    let write_id = seen.filter(|_| matches!(claim, Claim::Same | Claim::SeenMore));
    let write_id = write_id.map_or_else(WriteId::random, |row| row.write_id);
    let generation = world.server.generation();
    world.server.tamper(world.keys.account, |rows| {
        let mut row = Row {
            collection,
            record,
            seq: rows.iter().map(|row| row.seq).max().unwrap_or(0) + 1,
            write_id,
            key_epoch: keys.epoch(),
            deleted,
            file_id: None,
            generation,
            ciphertext: Bytes(vec![]),
            left_out: None,
        };
        row.ciphertext = payload.seal(keys, &Place::from(&row), 64).unwrap();
        rows.retain(|row| row.record != record);
        rows.push(row);
    });
}

/// Whether a device has sent anything of a forged version, in its own name.
fn hands_on(device: &Device) -> bool {
    let sent = device.link.sent.lock().unwrap();
    let writes = sent.iter().filter_map(|call| match call {
        Call::Write(batch) => Some(&batch.writes),
        _ => None,
    });
    writes.flatten().any(|write| {
        let place = Place {
            collection: write.collection,
            record: write.record,
            write_id: write.write_id,
            key_epoch: write.key_epoch,
            deleted: write.deleted,
            file_id: write.file_id,
        };
        let payload = Payload::open(&device.keys(), &place, &write.ciphertext).unwrap();
        let forged = payload
            .history
            .0
            .iter()
            .any(|(author, _)| author.0 == [9; 16]);
        forged || payload.body == text("false")
    })
}

/// The two change a note, delete one and add one. A device that has synced since
/// the removal takes none of it, also when the server claims a restore.
#[test]
fn a_removed_device_and_the_server_cannot_change_what_a_device_has() {
    for (direction, claim, restored) in [
        (Direction::Both, Claim::New, false),
        (Direction::Both, Claim::Same, false),
        (Direction::Both, Claim::SeenMore, false),
        (Direction::Both, Claim::New, true),
        (Direction::ReceiveOnly, Claim::New, false),
        (Direction::ReceiveOnly, Claim::Same, false),
        (Direction::ReceiveOnly, Claim::SeenMore, false),
    ] {
        let world = World::new();
        let sender = match direction {
            Direction::Both => Direction::Both,
            _ => Direction::SendOnly,
        };
        let mac = world.device_with("mac", "notes", sender, 100);
        let phone = world.device_with("phone", "notes", direction, 100);
        let gone = world.device("gone");
        for name in ["changed", "deleted", "same"] {
            mac.notes.put(name, "true");
        }
        settle(&[&mac, &phone, &gone]);
        let (changed, deleted) = (world.row("changed"), world.row("deleted"));
        let same = world.row("same");
        let keys = gone.keys();
        phone
            .bellhop
            .remove_device(id(&gone.bellhop), &CancelToken::new())
            .unwrap();
        settle(&[&mac, &phone]);
        if restored {
            world.server.restore(world.server.backup());
        }
        let mark = keys.content_mark(deleted.record, ContentHash::of(b"true"));
        for (name, body, seen) in [
            ("changed", text("false"), &changed),
            ("deleted", Body::Deleted(mark), &deleted),
            ("same", text("true"), &same),
        ] {
            forge(&world, &keys, name, body, Some(seen), claim);
        }
        forge(&world, &keys, "added", text("false"), None, Claim::New);
        let is_whole = |device: &Device| {
            assert_eq!(device.notes.get("changed").unwrap(), "true");
            assert_eq!(device.notes.get("deleted").unwrap(), "true");
        };
        // Each sync says it again, because the row stays there.
        let same = usize::from(claim != Claim::Same);
        for refused in [3 + same, 1] {
            let report = phone.sync();
            assert_eq!(
                (report.refused_versions, report.unfinished),
                (refused, false)
            );
            is_whole(&phone);
            assert_eq!(phone.notes.get("added"), None);
        }
        mac.sync();
        is_whole(&mac);
        assert!(!hands_on(&mac) && !hands_on(&phone));
        // They put theirs back, so a new device gets the true ones.
        let new = world.device_with("new", "notes", direction, 100);
        settle(&[&mac, &phone, &new]);
        for device in [&mac, &phone, &new] {
            is_whole(device);
        }
    }
}

/// A thief can guess the name of a note that the user writes next, and write it
/// first. The user's note goes over it.
#[test]
fn a_forged_note_does_not_get_into_a_new_one_of_the_user() {
    for direction in [Direction::Both, Direction::SendOnly, Direction::ReceiveOnly] {
        for refused_before in [false, true] {
            let world = World::new();
            let mac = world.device_with("mac", "notes", direction, 100);
            let gone = world.device("gone");
            let keys = gone.keys();
            mac.bellhop
                .remove_device(id(&gone.bellhop), &CancelToken::new())
                .unwrap();
            mac.sync();
            if direction == Direction::ReceiveOnly {
                let sender = world.device_with("sender", "notes", Direction::SendOnly, 100);
                settle(&[&sender, &mac]);
            }
            forge(&world, &keys, "n", text("false"), None, Claim::New);
            if refused_before {
                assert_eq!(mac.sync().refused_versions, 1);
            }
            mac.notes.put("n", "mine");
            assert_eq!(mac.sync().refused_versions, 1);
            assert_eq!(mac.notes.all(), [("n".into(), b"mine".to_vec())].into());
            assert!(!hands_on(&mac));
            if direction != Direction::ReceiveOnly {
                assert_eq!(mac.sync().refused_versions, 0);
                let new = world.device("new");
                new.sync();
                assert_eq!(new.notes.get("n").unwrap(), "mine");
            }
        }
    }
}

/// A row from before the removal that a device cannot take yet is taken later, as
/// long as it is that very row. It opens the door to no other one.
#[test]
fn what_waits_since_before_a_removal_is_no_forgery() {
    // The most in an answer to a device that takes less than the new one has. The first
    // answer has room for it, and in the second the server leaves it out.
    for answer in [None, Some(200_000), Some(30_000)] {
        let world = World::new();
        let (mac, mut phone) = (world.device("mac"), world.device("phone"));
        let (first, second) = (world.device("first"), world.device("second"));
        let long = "t".repeat(30_000);
        mac.notes.put("n", "one");
        mac.notes.put("other", "true");
        settle(&[&mac, &phone, &first]);
        mac.notes.put("n", &format!("one {long}"));
        mac.sync();
        let (keys, seen) = (first.keys(), world.row("other"));
        phone.notes.put("n", "one three");
        phone
            .bellhop
            .remove_device(id(&first.bellhop), &CancelToken::new())
            .unwrap();
        // The app cannot read its own note, or has a limit below the new one.
        if let Some(answer) = answer {
            (phone.config.max_record_bytes, phone.config.max_answer_bytes) = (2000, answer);
            phone.restart();
        } else {
            *phone.notes.unreadable.lock().unwrap() = Some("n".into());
        }
        phone.sync();
        forge(
            &world,
            &keys,
            "other",
            text("false"),
            Some(&seen),
            Claim::New,
        );
        let report = phone.sync();
        let counts = (report.refused_versions, report.too_large);
        assert_eq!(counts, (1, usize::from(answer.is_some())));
        assert_eq!(phone.notes.get("other").unwrap(), "true");
        *phone.notes.unreadable.lock().unwrap() = None;
        (phone.config.max_record_bytes, phone.config.max_answer_bytes) = (40_000, 200_000);
        phone.restart();
        assert_eq!(phone.sync().refused_versions, 0);
        assert_eq!(phone.notes.get("n").unwrap(), format!("one three {long}"));

        // A refused note is none that waits, when another device is removed.
        settle(&[&mac, &phone]);
        forge(&world, &keys, "added", text("false"), None, Claim::New);
        assert_eq!(phone.sync().refused_versions, 1);
        phone
            .bellhop
            .remove_device(id(&second.bellhop), &CancelToken::new())
            .unwrap();
        assert_eq!(phone.sync().refused_versions, 1);
        assert_eq!(phone.sync().refused_versions, 1);
        assert_eq!(phone.notes.get("added"), None);
    }
}

/// The thief deletes notes before the removal, so many that they wait for the
/// user. Later it writes other versions under the ids of those that wait.
#[test]
fn a_deletion_that_waits_lets_no_other_version_in() {
    let world = World::new();
    let gone = world.device("gone");
    let laptop = world.device_with("laptop", "notes", Direction::Both, 0);
    for name in ["a", "b", "c"] {
        gone.notes.put(name, "true");
    }
    settle(&[&gone, &laptop]);
    for name in ["a", "b", "c"] {
        gone.notes.delete(name).unwrap();
    }
    gone.sync();
    let (keys, seen) = (gone.keys(), world.row("a"));
    laptop
        .bellhop
        .remove_device(id(&gone.bellhop), &CancelToken::new())
        .unwrap();
    assert_eq!(laptop.sync().paused[0].count, 3);
    forge(
        &world,
        &keys,
        "a",
        text("false"),
        Some(&seen),
        Claim::SeenMore,
    );
    let report = laptop.sync();
    assert_eq!((report.refused_versions, report.paused[0].count), (1, 2));
    assert_eq!(laptop.notes.get("a").unwrap(), "true");
    assert!(!hands_on(&laptop));
    // The others are as they were, and the user can still say yes.
    laptop.bellhop.approve_deletes(&report.paused[0]).unwrap();
    laptop.sync();
    assert_eq!(laptop.notes.all(), [("a".into(), b"true".to_vec())].into());
}

/// The server gives a false note the number of the newest key, so that it does not
/// open. Then it gives it again with the number that is true.
#[test]
fn a_note_that_did_not_open_is_no_exception_later() {
    let world = World::new();
    let (mut mac, gone) = (world.device("mac"), world.device("gone"));
    mac.notes.put("n", "true");
    settle(&[&mac, &gone]);
    let (keys, seen) = (gone.keys(), world.row("n"));
    mac.bellhop
        .remove_device(id(&gone.bellhop), &CancelToken::new())
        .unwrap();
    settle(&[&mac]);
    // A new number, so that the mac notes again what it could not take in.
    world.device("tablet");
    forge(&world, &keys, "n", text("false"), Some(&seen), Claim::New);
    let label = |epoch| {
        let of = seen.record;
        world.server.tamper(world.keys.account, |rows| {
            let mut rows = rows.iter_mut().filter(|row| row.record == of);
            rows.next().unwrap().key_epoch = epoch;
        });
    };
    label(world.server.key_epoch(world.keys.account));
    assert_eq!(mac.sync().refused_versions, 1);
    label(keys.epoch());
    mac.restart();
    assert_eq!(mac.sync().refused_versions, 1);
    assert_eq!(mac.notes.get("n").unwrap(), "true");
    assert!(!hands_on(&mac));
}

/// Two devices wrote the same text, and one of them took the version of the other.
/// A thief writes that text once more, as a version that has seen everything.
#[test]
fn a_late_version_with_the_same_text_brings_no_history() {
    let world = World::new();
    let (mac, phone) = (world.device("mac"), world.device("phone"));
    let gone = world.device("gone");
    settle(&[&mac, &phone, &gone]);
    let backup = world.server.backup();
    phone.notes.put("n", "true");
    phone.sync();
    let seen = world.row("n");
    world.server.restore(backup);
    mac.notes.put("n", "true");
    settle(&[&mac, &phone, &gone]);
    let keys = gone.keys();
    mac.bellhop
        .remove_device(id(&gone.bellhop), &CancelToken::new())
        .unwrap();
    settle(&[&mac, &phone]);
    let claim = Claim::SameEntry;
    forge(&world, &keys, "n", text("true"), Some(&seen), claim);
    phone.sync();
    assert!(!hands_on(&phone));
}

/// A new device brings a new number and no new key. So nobody was removed, and an
/// edit under the old number is honest.
#[test]
fn a_device_that_was_added_makes_nothing_late() {
    let world = World::new();
    let (mac, tablet) = (world.device("mac"), world.device("tablet"));
    mac.notes.put("n", "one");
    settle(&[&mac, &tablet]);
    let backup = world.server.backup();
    world.device("new");
    mac.sync();
    world.server.restore_and_forget_the_command(backup);
    tablet.notes.put("n", "one two");
    tablet.sync();
    assert_eq!(mac.sync().refused_versions, 0);
    assert_eq!(mac.notes.get("n").unwrap(), "one two");
}

/// A false confirmation says that the sender has settled everything since a
/// restore. The backup still has a password that the sender withdrew.
#[test]
fn a_removed_device_and_the_server_cannot_confirm_for_the_sender() {
    for claim in [Claim::New, Claim::Same] {
        let world = World::new();
        let mac = world.device_with("mac", "notes", Direction::SendOnly, 100);
        let phone = world.device_with("phone", "notes", Direction::ReceiveOnly, 100);
        let gone = world.device("gone");
        mac.notes.put("n", "one");
        settle(&[&mac, &phone, &gone]);
        let record = world
            .keys
            .confirmation_id(world.keys.collection_id("notes"));
        let mut rows = world.server.rows(world.keys.account).into_iter();
        let seen = rows.find(|row| row.record == record).unwrap();
        let keys = gone.keys();
        phone
            .bellhop
            .remove_device(id(&gone.bellhop), &CancelToken::new())
            .unwrap();
        settle(&[&mac, &phone]);
        world.server.restore(world.server.backup());
        let confirmed = Body::Confirmation(world.server.generation());
        forge(&world, &keys, "", confirmed, Some(&seen), claim);
        for _ in 0..2 {
            assert_eq!(phone.sync().waiting, ["notes"]);
        }
        settle(&[&mac, &phone]);
        assert!(phone.sync().waiting.is_empty());
        assert!(!hands_on(&mac) && !hands_on(&phone));
    }
}

/// What stays of G1. A new device cannot know which old versions are true, and
/// hands on what it gets, under the new key.
#[test]
fn a_new_device_can_hand_on_what_a_removed_one_wrote() {
    let world = World::new();
    let (mac, gone) = (world.device("mac"), world.device("gone"));
    mac.notes.put("n", "true");
    settle(&[&mac, &gone]);
    let (seen, keys) = (world.row("n"), gone.keys());
    mac.bellhop
        .remove_device(id(&gone.bellhop), &CancelToken::new())
        .unwrap();
    mac.sync();
    forge(&world, &keys, "n", text("false"), Some(&seen), Claim::New);
    world.device("new").sync();
    assert_eq!(mac.sync().refused_versions, 0);
    assert_eq!(mac.notes.get("n").unwrap(), "false");
}

/// A new device gets the false one of two versions with one id first. The two are
/// a conflict then, and the devices come to rest with both texts.
#[test]
fn two_contents_under_one_id_are_a_conflict() {
    let world = World::new();
    let (mac, gone) = (world.device("mac"), world.device("gone"));
    mac.notes.put("n", "true");
    settle(&[&mac, &gone]);
    let (seen, keys) = (world.row("n"), gone.keys());
    mac.bellhop
        .remove_device(id(&gone.bellhop), &CancelToken::new())
        .unwrap();
    mac.sync();
    forge(&world, &keys, "n", text("false"), Some(&seen), Claim::Same);
    let new = world.device("new");
    new.sync();
    settle(&[&mac, &new]);
    assert_eq!(mac.notes.all(), new.notes.all());
    let mut texts: Vec<_> = mac.notes.all().into_values().collect();
    texts.sort();
    assert_eq!(texts, [b"false".to_vec(), b"true".to_vec()]);
    assert_eq!((mac.sync().uploaded, new.sync().uploaded), (0, 0));
}

/// The server knows nothing of a removal, and an honest device that has not heard
/// of it writes. The one that knows of it refuses that, and the note comes back
/// from the device that wrote it.
#[test]
fn an_edit_of_a_device_that_has_not_heard_comes_back() {
    for name in ["n", "added"] {
        let world = World::new();
        let (mac, tablet) = (world.device("mac"), world.device("tablet"));
        let gone = world.device("gone");
        mac.notes.put("n", "one");
        settle(&[&mac, &tablet]);
        let backup = world.server.backup();
        mac.bellhop
            .remove_device(id(&gone.bellhop), &CancelToken::new())
            .unwrap();
        mac.sync();
        world.server.restore_and_forget_the_command(backup);
        tablet.notes.put(name, "one two");
        tablet.sync();
        assert_eq!(mac.sync().refused_versions, 1);
        settle(&[&tablet, &mac]);
        assert_eq!(mac.notes.get(name).unwrap(), "one two");
        assert_eq!(tablet.notes.all(), mac.notes.all());
    }
}

/// Some records have the new key already, because a sync stopped halfway. The
/// server takes 100 in one request.
#[test]
fn a_new_key_hides_no_deletion_from_the_question() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::SendOnly, 200);
    let c = world.device("c");
    let all: Vec<_> = (0..220).map(|n| n.to_string()).collect();
    all.iter().for_each(|name| a.notes.put(name, "one"));
    a.sync();
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    let mut faults = vec![Fault::None; 3];
    faults.push(Fault::LostRequest);
    a.sync_and_fail(&faults);
    all.iter().for_each(|name| a.notes.lose(name));
    let paused = a.sync().0.paused;
    assert_eq!((paused.len(), paused[0].count), (1, all.len()));
    let rows = world.server.rows(world.keys.account);
    assert!(rows.iter().all(|row| !row.deleted));
}

/// The sender went back to a version that the receiver has seen replaced. The
/// two differ then, and a new key does not make the receiver write.
#[test]
fn a_receiver_puts_no_version_back_with_a_new_key() {
    let world = World::new();
    let mut mac = world.device_with("mac", "notes", Direction::SendOnly, 100);
    let phone = world.device_with("phone", "notes", Direction::ReceiveOnly, 100);
    let gone = world.device("gone");
    mac.notes.put("n", "one");
    settle(&[&mac, &phone]);
    let (backup, first) = (world.server.backup(), world.row("n").write_id);
    mac.notes.put("n", "two");
    settle(&[&mac, &phone]);
    world.server.restore(backup);
    mac.notes.put("n", "one");
    mac.lose_state();
    settle(&[&mac, &phone]);
    assert_eq!(phone.notes.get("n").unwrap(), "two");
    mac.bellhop
        .remove_device(id(&gone.bellhop), &CancelToken::new())
        .unwrap();
    assert_eq!(phone.sync().under_old_key, 1);
    assert_eq!(world.row("n").write_id, first);
    mac.sync();
    assert_eq!(phone.sync().under_old_key, 1);
    assert_eq!(mac.sync().under_old_key, 0);
}

/// This device has the newer version, and cannot put it back.
#[test]
fn a_restore_brings_rows_under_an_old_key_back() {
    for removed in [false, true] {
        let world = World::new();
        let (mut a, c) = (world.device("a"), world.device("c"));
        a.notes.put("n", "one");
        a.sync();
        let backup = world.server.backup();
        if removed {
            a.bellhop
                .remove_device(id(&c.bellhop), &CancelToken::new())
                .unwrap();
        }
        a.notes.put("n", &"x".repeat(2000));
        assert_eq!(a.sync().under_old_key, 0);
        world.server.restore(backup);
        a.config.max_record_bytes = 1000;
        a.restart();
        let report = a.try_sync(&CancelToken::new()).unwrap();
        assert_eq!(common::names(&report.no_room), ["n"]);
        assert_eq!(report.under_old_key, usize::from(removed));
        a.config.max_record_bytes = 10_000;
        a.restart();
        assert_eq!(a.sync().under_old_key, 0);
    }
}

#[test]
fn a_device_that_slept_through_changes_gets_the_newest_keys() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    for name in ["d", "e"] {
        let device = world.device(name);
        b.sync();
        b.bellhop
            .remove_device(id(&device.bellhop), &CancelToken::new())
            .unwrap();
    }
    b.notes.put("n", "one two");
    b.sync();
    a.notes.put("n", "one three");
    settle(&[&a, &c]);
    assert_eq!(c.notes.get("n").unwrap(), "one three two");
    assert_eq!(names(&a.bellhop), ["a", "b", "c", "owner"]);
}

#[test]
fn a_write_under_the_old_key_is_made_again_under_the_new_one() {
    let world = World::new();
    let (mut a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    settle(&[&a, &b]);
    a.notes.put("n", "one");
    // The write is lost, and the removal comes before the second try.
    a.sync_and_fail(&[Fault::None, Fault::None, Fault::LostRequest]);
    b.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    a.restart();
    settle(&[&a, &b]);
    assert_eq!(b.notes.get("n").unwrap(), "one");
    assert_eq!(world.row("n").key_epoch, b.keys().epoch());
}

#[test]
fn devices_that_remove_another_at_the_same_moment_agree() {
    for _ in 0..20 {
        let world = World::new();
        let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
        a.notes.put("n", "one");
        settle(&[&a, &b, &c]);
        let gone = id(&c.bellhop);
        std::thread::scope(|scope| {
            for device in [&a, &b] {
                scope.spawn(|| {
                    device
                        .bellhop
                        .remove_device(gone, &CancelToken::new())
                        .unwrap()
                });
            }
        });
        settle(&[&a, &b]);
        assert_eq!(a.keys(), b.keys());
        assert_eq!(names(&a.bellhop), ["a", "b", "owner"]);
        assert_eq!(refused(try_sync(&c)), Refusal::Unauthorized);
        assert_eq!(b.notes.get("n").unwrap(), "one");
    }
}

#[test]
fn a_change_of_devices_survives_every_lost_message() {
    for fault in [Fault::LostRequest, Fault::LostReply] {
        for at in 0..3 {
            let world = World::new();
            let (mut a, c) = (world.device("a"), world.device("c"));
            a.sync();
            let mut faults = vec![Fault::None; at];
            faults.push(fault);
            *a.link.faults.lock().unwrap() = faults.clone().into();
            let gone = id(&c.bellhop);
            assert!(a.bellhop.remove_device(gone, &CancelToken::new()).is_err());
            a.restart();
            a.bellhop.remove_device(gone, &CancelToken::new()).unwrap();
            assert_eq!(names(&a.bellhop), ["a", "owner"]);

            // The same for the last step of a pairing.
            let d = world.stranger("d", "notes", Direction::Both);
            let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
            let joining = d.joining(&pairing).unwrap();
            joining.poll_setup(&CancelToken::new()).unwrap();
            let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
            *a.link.faults.lock().unwrap() = faults.into();
            assert!(joiner.confirm(&a.gives_up()).is_err());
            joiner.confirm(&CancelToken::new()).unwrap();
            joined(joining.poll_setup(&CancelToken::new()).unwrap());
            assert_eq!(names(&d.bellhop), ["a", "d", "owner"]);
        }
    }
}

#[test]
fn the_words_bring_everything_back_when_all_devices_are_gone() {
    let world = World::new();
    let a = world.device("a");
    a.notes.put("n", "one");
    a.sync();
    let c = world.device("c");
    world
        .owner
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    a.sync();

    let new = world.stranger("new", "notes", Direction::Both);
    let other = PendingRecoveryWords::random();
    assert!(matches!(
        new.recover(other.words()),
        Err(Cause::UnknownWords)
    ));
    let words = RecoveryWords::parse(&world.words.to_text()).unwrap();
    new.recover(&words).unwrap();
    new.sync();
    assert_eq!(new.notes.get("n").unwrap(), "one");
    for device in new.bellhop.devices().unwrap() {
        if !device.is_this_one {
            new.bellhop
                .remove_device(device.id, &CancelToken::new())
                .unwrap();
        }
    }
    assert_eq!(names(&new.bellhop), ["new"]);
    assert_eq!(refused(try_sync(&a)), Refusal::Unauthorized);

    // The words work again, also after the keys have changed.
    let second = world.stranger("second", "notes", Direction::Both);
    second.recover(&words).unwrap();
    second.sync();
    assert_eq!(second.notes.get("n").unwrap(), "one");
    assert_eq!(names(&second.bellhop), ["new", "second"]);
    let words_id = common::id(&words).unwrap();
    let result = second.bellhop.remove_device(words_id, &CancelToken::new());
    assert!(matches!(result.why(), Err(Cause::MustStay)));
    let own = id(&second.bellhop);
    let result = second.bellhop.remove_device(own, &CancelToken::new());
    assert!(matches!(result.why(), Err(Cause::MustStay)));
}

/// Gives the account new words, as a user does who types some of them back.
fn replace(bellhop: &Bellhop) -> RecoveryWords {
    let new = bellhop.prepare_recovery_words(&CancelToken::new()).unwrap();
    bellhop
        .replace_recovery_words(&answers(&new), &CancelToken::new())
        .unwrap();
    let now = bellhop.recovery_words_status().unwrap();
    bellhop.acknowledge_recovery_words(&now).unwrap();
    new.words().clone()
}

/// A thief has a phone that knew the proof of the old words, and the server.
/// With the new words, the thief's account is not taken for the user's.
#[test]
fn a_removed_device_cannot_take_over_a_recovery_with_the_new_words() {
    let world = World::new();
    let (a, phone) = (world.device("a"), world.device("phone"));
    settle(&[&a, &phone]);
    let stolen = phone.bundle();
    a.bellhop
        .remove_device(id(&phone.bellhop), &CancelToken::new())
        .unwrap();
    assert_eq!(
        a.bellhop.recovery_words_status().unwrap().state,
        WordsState::Exposed
    );

    // What the phone makes for the words, with a key of its own.
    let forged = |words: &RecoveryWords, proof: &RecoveryWords| {
        let mut bundle = stolen.clone();
        bundle.keys.account_keys.insert(9, Secret::random());
        bundle.seal(&Member {
            recovery: Some(common::protocol(proof).proof()),
            ..common::protocol(words).member()
        })
    };
    let recover = |words: &RecoveryWords| {
        let laptop = world.stranger("laptop", "notes", Direction::Both);
        let sealed = forged(words, &world.words).unwrap();
        *laptop.link.bundle.lock().unwrap() = Some(Bundle {
            key_epoch: 9,
            sealed,
        });
        let shown = RefCell::new(Vec::new());
        let result = laptop.recover_with(words, &|devices| {
            let names = devices.iter().map(|device| device.name.clone());
            shown.borrow_mut().extend(names);
            None
        });
        (result, shown.into_inner())
    };
    // The old words open it. The list has the phone in it, so the user stops.
    let (result, shown) = recover(&world.words);
    assert!(matches!(result, Err(Cause::Cancelled)), "{result:?}");
    assert_eq!(shown, ["owner", "a", "phone"]);

    let new = replace(&a.bellhop);
    assert_eq!(
        a.bellhop.recovery_words_status().unwrap().state,
        WordsState::Current
    );
    let (result, shown) = recover(&new);
    let untrusted = matches!(result, Err(Cause::BadAnswer));
    assert!(untrusted && shown.is_empty(), "{result:?}");
    assert_eq!(names(&a.bellhop), ["a", "owner"]);
}

#[test]
fn the_old_words_work_until_the_new_ones_are_typed_back() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let new = a
        .bellhop
        .prepare_recovery_words(&CancelToken::new())
        .unwrap();
    let mut wrong = answers(&new);
    wrong[1] = "zebra zebra".into();
    let result = a
        .bellhop
        .replace_recovery_words(&wrong, &CancelToken::new());
    assert!(matches!(result.why(), Err(Cause::OtherWords)));
    let second = world.stranger("second", "notes", Direction::Both);
    second.recover(&world.words).unwrap();

    // One device is enough, and nobody has to be removed. A lost answer is no
    // problem.
    *a.link.faults.lock().unwrap() = [Fault::None, Fault::None, Fault::LostReply].into();
    let typed = answers(&new).map(|word| format!(" {} ", word.to_uppercase()));
    assert!(
        a.bellhop
            .replace_recovery_words(&typed, &CancelToken::new())
            .is_err()
    );
    // It did work, so only the new paper opens the account.
    let early = world.stranger("early", "notes", Direction::Both);
    let result = early.recover(&world.words);
    assert!(matches!(result, Err(Cause::UnknownWords)));
    a.bellhop
        .replace_recovery_words(&typed, &CancelToken::new())
        .unwrap();
    let third = world.stranger("third", "notes", Direction::Both);
    let result = third.recover(&world.words);
    assert!(matches!(result, Err(Cause::UnknownWords)));
    a.notes.put("n", "one two");
    settle(&[&a, &b]);
    third.recover(new.words()).unwrap();
    third.sync();
    assert_eq!(third.notes.get("n").unwrap(), "one two");
}

/// A stolen device removes them at the server, or the server leaves them out.
#[test]
fn words_that_are_gone_are_reported_and_can_be_replaced() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    settle(&[&a, &b]);
    let mut bundle = b.bundle();
    bundle.members.retain(|member| member.recovery.is_none());
    bundle.keys.account_keys.insert(9, Secret::random());
    let me = bundle.members.iter().find(|m| m.name == "a").unwrap();
    let sealed = bundle.seal(me).unwrap();
    *a.link.bundle.lock().unwrap() = Some(Bundle {
        key_epoch: 9,
        sealed,
    });
    drop(try_sync(&a));
    assert_eq!(
        a.bellhop.recovery_words_status().unwrap().state,
        WordsState::Missing
    );
    *a.link.bundle.lock().unwrap() = None;
    // Twice, because the server knows of the old words only the first time.
    drop(try_sync(&a));
    let before = a.keys();
    let new = replace(&a.bellhop);
    assert_eq!(
        a.bellhop.recovery_words_status().unwrap().state,
        WordsState::Current
    );
    let newest = |keys: &Keys| keys.account_keys.values().next_back().cloned();
    assert_ne!(
        newest(&before),
        newest(&a.keys()),
        "the finder knows the key"
    );
    let laptop = world.stranger("laptop", "notes", Direction::Both);
    laptop.recover(&new).unwrap();
}

/// The first try worked without an answer. Then somebody was removed who knew
/// those words, and another device replaced them.
#[test]
fn a_late_retry_does_not_bring_replaced_words_back() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    let first = a
        .bellhop
        .prepare_recovery_words(&CancelToken::new())
        .unwrap();
    *a.link.faults.lock().unwrap() = [Fault::None, Fault::None, Fault::LostReply].into();
    let typed = answers(&first);
    assert!(
        a.bellhop
            .replace_recovery_words(&typed, &CancelToken::new())
            .is_err()
    );
    settle(&[&b, &c]);
    b.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    let second = replace(&b.bellhop);
    let result = a
        .bellhop
        .replace_recovery_words(&typed, &CancelToken::new());
    let result = result.why();
    assert!(
        matches!(result, Err(Cause::Outdated(Seen::Words))),
        "{result:?}"
    );
    let laptop = world.stranger("laptop", "notes", Direction::Both);
    laptop.recover(&second).unwrap();
}

/// The device shows its list, or adds a device, before it hears that its words work.
#[test]
fn a_seen_device_does_not_make_the_words_foreign() {
    for pairs in [false, true] {
        let world = World::new();
        let a = world.device("a");
        let new = a
            .bellhop
            .prepare_recovery_words(&CancelToken::new())
            .unwrap();
        *a.link.faults.lock().unwrap() = [Fault::None, Fault::None, Fault::LostReply].into();
        assert!(
            a.bellhop
                .replace_recovery_words(&answers(&new), &CancelToken::new())
                .is_err()
        );
        if pairs {
            let b = world.stranger("b", "notes", Direction::Both);
            b.join(&a.bellhop).unwrap();
        } else {
            a.bellhop.acknowledge_devices(&[]).unwrap();
        }
        a.sync();
        assert!(opens(&world, new.words()));
        assert_eq!(
            a.bellhop.recovery_words_status().unwrap().state,
            WordsState::Current,
            "{pairs}"
        );
    }
}

/// The call hears of a change by another device before its own goes out.
#[test]
fn a_change_meanwhile_makes_nothing_foreign() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    let own = id(&b.bellhop);
    b.bellhop
        .rename_device(own, "phone", &CancelToken::new())
        .unwrap();
    replace(&a.bellhop);
    assert_eq!(
        a.bellhop.recovery_words_status().unwrap().state,
        WordsState::Current
    );
    b.bellhop
        .rename_device(own, "tablet", &CancelToken::new())
        .unwrap();
    let c = world.stranger("c", "notes", Direction::Both);
    c.join(&a.bellhop).unwrap();
    let devices = a.bellhop.devices().unwrap();
    let this = devices.iter().find(|device| device.name == "c").unwrap();
    assert!(!this.is_new, "the user let it in here");
}

/// Whether the words open the account. Nothing changes in it.
fn opens(world: &World, words: &RecoveryWords) -> bool {
    let looker = world.stranger("looker", "notes", Direction::Both);
    match looker.look(words) {
        Ok(_) => true,
        Err(Cause::UnknownWords) => false,
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn a_recovery_removes_every_device_that_is_not_kept() {
    for kept in [&[][..], &["b"], &["a", "b", "owner"]] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        a.notes.put("n", "one");
        settle(&[&a, &b]);
        let new = world.stranger("new", "notes", Direction::Both);
        let keep = |devices: &[bellhop_sync::Device]| {
            let kept = devices.iter().filter(|d| kept.contains(&&*d.name));
            Some(kept.map(|device| device.id).collect())
        };
        new.recover_with(&world.words, &keep).unwrap();
        // One request does it, so nobody ever sees a half of it.
        let sent = new.link.sent.lock().unwrap().clone();
        let changes = sent.iter().filter_map(|call| match call {
            Call::RaiseEpoch(raise) => Some((raise.add.is_some(), raise.remove.len())),
            _ => None,
        });
        let changes: Vec<_> = changes.collect();
        assert_eq!(changes, [(true, 3 - kept.len())]);

        let mut there = kept.to_vec();
        there.push("new");
        there.sort_unstable();
        assert_eq!(names(&new.bellhop), there);
        new.sync();
        assert_eq!(new.notes.get("n").unwrap(), "one");
        for device in [&a, &b] {
            if kept.contains(&&*device.name) {
                device.sync();
                assert_eq!(names(&device.bellhop), there);
            } else {
                assert_eq!(refused(try_sync(device)), Refusal::Unauthorized);
                let row = world.row("n");
                assert!(matches!(open(&row, device), Err(OpenError::NoKey(_))));
            }
        }
        let all_stay = kept.len() == 3;
        let words = [WordsState::Exposed, WordsState::Current][usize::from(all_stay)];
        assert_eq!(new.bellhop.recovery_words_status().unwrap().state, words);
    }
}

/// The user has lost no other device. They only want to be back in.
#[test]
fn a_full_account_can_be_recovered() {
    let world = World::new();
    let mut last = None;
    for number in 0.. {
        let device = world.stranger(&format!("d{number}"), "notes", Direction::Both);
        match device.join(&world.owner) {
            Ok(()) => last = Some(device),
            result => {
                assert_eq!(refused(result), Refusal::TooManyDevices);
                break;
            }
        }
    }
    let last = last.unwrap();
    last.sync();
    let there = last.bellhop.devices().unwrap().len();
    let new = world.stranger("new", "notes", Direction::Both);
    new.recover(&world.words).unwrap();
    last.sync();
    assert_eq!(last.bellhop.devices().unwrap().len(), there + 1);
    // It is no way around the limit for the devices, but the words can change.
    let late = world.stranger("late", "notes", Direction::Both);
    assert_eq!(refused(late.join(&last.bellhop)), Refusal::TooManyDevices);
    let words = last
        .bellhop
        .prepare_recovery_words(&CancelToken::new())
        .unwrap();
    last.bellhop
        .replace_recovery_words(&answers(&words), &CancelToken::new())
        .unwrap();
    let second = world.stranger("second", "notes", Direction::Both);
    second
        .recover_with(words.words(), &|_| Some(vec![]))
        .unwrap();
    assert_eq!(names(&second.bellhop), ["second"]);
}

/// Wherever it stops, all of the recovery has happened or nothing of it, and one
/// of the two papers opens the account.
#[test]
fn a_recovery_survives_every_stop() {
    let stops = [Fault::LostRequest, Fault::LostReply].into_iter();
    let stops = stops.flat_map(|fault| (0..4).map(move |at| Some((fault, at))));
    for stop in stops.chain([None]) {
        let world = World::new();
        let a = world.device("a");
        a.notes.put("n", "one");
        a.sync();
        let new = world.stranger("new", "notes", Direction::Both);
        if let Some((fault, at)) = stop {
            let mut faults = vec![Fault::None; at];
            faults.push(fault);
            *new.link.faults.lock().unwrap() = faults.into();
            let result = new.recover_with(&world.words, &|_| Some(vec![]));
            let lost = matches!(result, Err(Cause::Call(CallError::Network(_))));
            assert!(lost, "{stop:?}: {result:?}");
        } else {
            new.store.refuse();
            let result = new.recover_with(&world.words, &|_| Some(vec![]));
            assert!(matches!(result, Err(Cause::SecretStore(_))));
        }
        let done = matches!(stop, None | Some((Fault::LostReply, 3)));
        assert_eq!(try_sync(&a).is_err(), done, "{stop:?}");
        // The old words still work. They show what there is.
        let shown = RefCell::new(vec![]);
        new.recover_with(&world.words, &|devices| {
            shown.replace(devices.iter().map(|d| d.name.clone()).collect());
            Some(vec![])
        })
        .unwrap();
        let there = if done {
            vec!["new"]
        } else {
            vec!["owner", "a"]
        };
        assert_eq!(shown.into_inner(), there, "{stop:?}");
        assert_eq!(names(&new.bellhop), ["new"]);
        assert_eq!(
            new.bellhop.recovery_words_status().unwrap().state,
            WordsState::Exposed
        );

        // The new words take their place in a step of its own.
        let words = new
            .bellhop
            .prepare_recovery_words(&CancelToken::new())
            .unwrap();
        let replaced = if let Some((fault, at)) = stop.filter(|(_, at)| *at < 3) {
            let mut faults = vec![Fault::None; at];
            faults.push(fault);
            *new.link.faults.lock().unwrap() = faults.into();
            let result = new
                .bellhop
                .replace_recovery_words(&answers(&words), &CancelToken::new());
            assert!(result.is_err(), "{stop:?}");
            (fault, at) == (Fault::LostReply, 2)
        } else {
            false
        };
        assert_eq!(opens(&world, &world.words), !replaced, "{stop:?}");
        assert_eq!(opens(&world, words.words()), replaced, "{stop:?}");
        new.bellhop
            .replace_recovery_words(&answers(&words), &CancelToken::new())
            .unwrap();
        assert!(!opens(&world, &world.words) && opens(&world, words.words()));
        assert_eq!(
            new.bellhop.recovery_words_status().unwrap().state,
            WordsState::Current
        );
        new.sync();
        assert_eq!(new.notes.get("n").unwrap(), "one");
    }
}

fn epoch(device: &Device) -> u32 {
    device.keys().epoch()
}

#[test]
fn a_new_name_reaches_every_device() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let row = world.row("n");

    a.bellhop
        .rename_device(id(&b.bellhop), "Murilo's phone", &CancelToken::new())
        .unwrap();
    assert_eq!(names(&a.bellhop), ["Murilo's phone", "a", "owner"]);
    assert_eq!(b.sync().uploaded, 0);
    assert_eq!(a.sync().uploaded, 0);
    assert_eq!(names(&b.bellhop), ["Murilo's phone", "a", "owner"]);
    assert!(
        !b.bellhop
            .devices()
            .unwrap()
            .iter()
            .any(|device| device.is_new && device.is_this_one)
    );
    // The same key, so no note is encrypted again, and the words stay good.
    assert_eq!(world.row("n"), row);
    assert_eq!(
        a.bellhop.recovery_words_status().unwrap().state,
        WordsState::Current
    );

    // A device can also rename itself, and a recovery shows the newest names.
    b.bellhop
        .rename_device(id(&b.bellhop), "Phone", &CancelToken::new())
        .unwrap();
    let looker = world.stranger("looker", "notes", Direction::Both);
    let recovery = looker.look(&world.words).unwrap();
    let mut shown: Vec<_> = recovery.devices().iter().map(|d| &d.name[..]).collect();
    shown.sort_unstable();
    assert_eq!(shown, ["Phone", "a", "owner"]);
}

/// Other devices show the name next to what this one wrote.
#[test]
fn a_note_carries_the_newest_name() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    b.notes.put("n", "one");
    b.sync();
    a.bellhop
        .rename_device(id(&b.bellhop), "Phone", &CancelToken::new())
        .unwrap();
    // The app still has the first name in its config.
    b.restart();
    b.notes.put("n", "one two");
    b.sync();
    assert_eq!(open(&world.row("n"), &b).unwrap().device, "Phone");
}

#[test]
fn the_last_of_two_renames_wins() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    settle(&[&a, &b, &c]);
    a.bellhop
        .rename_device(id(&c.bellhop), "Work phone", &CancelToken::new())
        .unwrap();
    b.bellhop
        .rename_device(id(&c.bellhop), "Old phone", &CancelToken::new())
        .unwrap();
    settle(&[&a, &b, &c]);
    for device in [&a, &b, &c] {
        assert_eq!(names(&device.bellhop), ["Old phone", "a", "b", "owner"]);
    }
}

/// The other rename arrives after this device has asked for the newest keys.
#[test]
fn two_renames_at_the_same_moment_both_stay() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    settle(&[&a, &b]);
    let (first, second) = (id(&a.bellhop), id(&b.bellhop));
    let other = b.bellhop.clone();
    *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
        other
            .rename_device(first, "Laptop", &CancelToken::new())
            .unwrap();
    }));
    let before = epoch(&a);
    a.bellhop
        .rename_device(second, "Tablet", &CancelToken::new())
        .unwrap();
    assert!(a.link.before_write.lock().unwrap().is_none());
    assert_eq!(epoch(&a), before + 2);
    b.restart();
    b.sync();
    for device in [&a, &b] {
        assert_eq!(names(&device.bellhop), ["Laptop", "Tablet", "owner"]);
    }
}

#[test]
fn a_rename_does_not_bring_a_removed_device_back() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    settle(&[&a, &b, &c]);
    let gone = id(&c.bellhop);
    b.bellhop.remove_device(gone, &CancelToken::new()).unwrap();
    let before = epoch(&b);
    let result = a.bellhop.rename_device(gone, "Phone", &CancelToken::new());
    let result = result.why();
    assert!(
        matches!(result, Err(Cause::Outdated(Seen::Devices))),
        "{result:?}"
    );
    assert_eq!((names(&a.bellhop), epoch(&a)), (names(&b.bellhop), before));

    // The other way round, the removal finds the device by its id.
    let d = world.device("d");
    a.bellhop
        .rename_device(id(&d.bellhop), "Phone", &CancelToken::new())
        .unwrap();
    b.bellhop
        .remove_device(id(&d.bellhop), &CancelToken::new())
        .unwrap();
    assert_eq!(names(&b.bellhop), ["a", "b", "owner"]);

    // The recovery words are in the list too, and are no device.
    let words = common::id(&world.words).unwrap();
    let result = a.bellhop.rename_device(words, "Phone", &CancelToken::new());
    let result = result.why();
    assert!(
        matches!(result, Err(Cause::Outdated(Seen::Devices))),
        "{result:?}"
    );
}

#[test]
fn a_rename_without_an_answer_is_made_once() {
    for (fault, made) in [(Fault::LostRequest, false), (Fault::LostReply, true)] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        settle(&[&a, &b]);
        let before = epoch(&a);
        // The third request is the change itself.
        *a.link.faults.lock().unwrap() = [Fault::None, Fault::None, fault].into();
        let error = a
            .bellhop
            .rename_device(id(&b.bellhop), "Phone", &CancelToken::new())
            .unwrap_err();
        assert!(error.can_retry(), "{error}");
        assert_eq!(names(&a.bellhop), ["a", "b", "owner"]);
        b.sync();
        assert_eq!(names(&b.bellhop).contains(&"Phone".into()), made);
        a.bellhop
            .rename_device(id(&b.bellhop), "Phone", &CancelToken::new())
            .unwrap();
        assert_eq!(names(&a.bellhop), ["Phone", "a", "owner"]);
        assert_eq!(epoch(&a), before + 1);
    }
}

/// The answer to the old device is lost, and a third device renames the new one.
/// The old device must not say that the code is no longer valid.
#[test]
fn a_new_device_can_be_renamed_before_the_old_one_knows_that_it_is_in() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    let d = world.stranger("d", "notes", Direction::Both);
    let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
    let joining = d.joining(&pairing).unwrap();
    joining.poll_setup(&CancelToken::new()).unwrap();
    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
    *a.link.faults.lock().unwrap() = [Fault::None, Fault::None, Fault::LostReply].into();
    assert!(joiner.confirm(&a.gives_up()).is_err());
    joined(joining.poll_setup(&CancelToken::new()).unwrap());
    b.bellhop
        .rename_device(id(&d.bellhop), "Phone", &CancelToken::new())
        .unwrap();
    joiner.confirm(&CancelToken::new()).unwrap();
    assert_eq!(names(&a.bellhop), ["Phone", "a", "b", "owner"]);

    // The same for the last step of a recovery.
    let e = world.stranger("e", "notes", Direction::Both);
    let recovery = e.look(&world.words).unwrap();
    let keep: Vec<_> = recovery.devices().iter().map(|device| device.id).collect();
    *e.link.faults.lock().unwrap() = [Fault::None, Fault::None, Fault::LostReply].into();
    let finish = || recovery.finish_keeping(&keep, &CancelToken::new());
    assert!(finish().is_err_and(|error| error.can_retry()));
    b.sync();
    let new = b
        .bellhop
        .devices()
        .unwrap()
        .into_iter()
        .find(|device| device.name == "e");
    b.bellhop
        .rename_device(new.unwrap().id, "Tablet", &CancelToken::new())
        .unwrap();
    finish().unwrap();
    assert_eq!(names(&e.bellhop), ["Phone", "Tablet", "a", "b", "owner"]);
}

#[test]
fn a_name_is_tidied_and_never_empty() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    let long = "é".repeat(65);
    for (given, kept) in [
        ("  Phone\n", "Phone"),
        ("Pho\u{0}ne\u{7f}", "Phone"),
        ("Phone 📱", "Phone 📱"),
        (&long, &long[..128]),
        (&format!("{} x", "y".repeat(63)), &"y".repeat(63)),
        // The code tells two devices with one name apart.
        ("a", "a"),
    ] {
        a.bellhop
            .rename_device(id(&b.bellhop), given, &CancelToken::new())
            .unwrap();
        let devices = a.bellhop.devices().unwrap();
        let device = devices.iter().find(|device| device.id == id(&b.bellhop));
        assert_eq!(device.unwrap().name, kept);
    }

    // A name with nothing in it stops before anything is sent.
    let server = |device: &Device| device.link.sent.lock().unwrap().len();
    let mut c = world.stranger("c", "notes", Direction::Both);
    let before = server(&a);
    let result = a
        .bellhop
        .rename_device(id(&b.bellhop), " \n ", &CancelToken::new());
    let result = result.why();
    assert!(matches!(result, Err(Cause::Name)), "{result:?}");
    assert_eq!(server(&a), before);

    // The first name is tidied as well.
    c.config.device_name = " Phone ".into();
    c.restart();
    c.name = "Phone".into();
    c.join(&a.bellhop).unwrap();
    assert!(names(&c.bellhop).contains(&"Phone".into()));
}

#[test]
fn the_list_says_on_which_day_each_device_last_synced() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    let days = |devices: &[bellhop_sync::Device]| -> Vec<_> {
        let mut all: Vec<_> = devices
            .iter()
            .map(|device| {
                let since = device.last_synced?.duration_since(UNIX_EPOCH).unwrap();
                assert_eq!(since.as_secs() % 86_400, 0);
                Some((device.name.clone(), since.as_secs() / 86_400))
            })
            .collect();
        all.sort();
        all
    };
    let day = |name: &str, day| Some((name.to_owned(), day));
    world.server.advance_clock(Duration::from_hours(3 * 24));
    b.sync();
    world.server.advance_clock(Duration::from_hours(2 * 24));
    // A new name and a look at the words are no sync.
    assert_eq!(days(&a.bellhop.devices().unwrap()), [None, None]);
    a.bellhop
        .rename_device(id(&b.bellhop), "b.", &CancelToken::new())
        .unwrap();
    assert_eq!(
        days(&a.bellhop.devices().unwrap()),
        [None, None, day("b.", 3)]
    );
    a.bellhop
        .rename_device(id(&b.bellhop), "b", &CancelToken::new())
        .unwrap();
    let looker = world.stranger("looker", "notes", Direction::Both);
    looker.look(&world.words).unwrap();
    a.sync();
    assert_eq!(
        days(&a.bellhop.devices().unwrap()),
        [None, None, day("b", 3)]
    );
    b.sync();
    let all = [None, day("a", 5), day("b", 3)];
    assert_eq!(days(&b.bellhop.devices().unwrap()), all);
    let recovery = looker.look(&world.words).unwrap();
    assert_eq!(days(recovery.devices()), [None, day("a", 5), day("b", 5)]);

    // Only the server knows it, so it is not there before the first sync.
    a.restart();
    assert_eq!(days(&a.bellhop.devices().unwrap()), [None, None, None]);
}

/// The app calls the second step until it works. Each stop leaves one new device,
/// and none that nobody has.
#[test]
fn a_recovery_that_is_finished_again_adds_one_device() {
    let faults = [Fault::LostRequest, Fault::LostReply].into_iter();
    let stops = faults.flat_map(|fault| (0..4).map(move |at| Some((fault, at))));
    for stop in stops.chain([None]) {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        let new = world.stranger("new", "notes", Direction::Both);
        let recovery = new.look(&world.words).unwrap();
        let keep = [id(&a.bellhop)];
        // A link to nowhere is where the folder of the state file should be. So there
        // is nothing to delete, and nothing can be made.
        let in_the_way = new.config.data_dir.clone();
        if let Some((fault, at)) = stop {
            let mut faults = vec![Fault::None; at];
            faults.push(fault);
            *new.link.faults.lock().unwrap() = faults.into();
        } else {
            std::os::unix::fs::symlink("nowhere", &in_the_way).unwrap();
        }
        let result = recovery.finish_keeping(&keep, &CancelToken::new());
        match (stop, result.err().map(Error::into_cause)) {
            (Some(_), Some(error)) => assert!(error.can_retry(), "{stop:?}: {error}"),
            (None, Some(Cause::State(_))) => assert!(new.store.load().unwrap().is_none()),
            (_, other) => panic!("{stop:?}: {other:?}"),
        }
        if stop.is_none() {
            std::fs::remove_file(in_the_way).unwrap();
        }
        recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();
        assert_eq!(names(&new.bellhop), ["a", "new"], "{stop:?}");
        assert!(
            new.bellhop
                .devices()
                .unwrap()
                .iter()
                .all(|device| !device.is_new)
        );
        a.sync();
        assert_eq!(names(&a.bellhop), ["a", "new"], "{stop:?}");
        assert_eq!(refused(try_sync(&b)), Refusal::Unauthorized);

        // One more call must not take the state file from the open account.
        new.notes.put("n", "one");
        new.sync();
        recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();
        new.notes.delete("n");
        assert_eq!(new.sync().uploaded, 1);
    }
}

/// The keychain fails after the server has the new device, or the last answer is
/// lost. Then another device replaces the words, as it should after a removal.
#[test]
fn a_recovery_can_be_finished_after_the_words_were_replaced() {
    // The keychain can also have the account and say no.
    for fault in [None, Some(Fault::LostRequest), Some(Fault::LostReply)] {
        let keychain_fails = fault.is_some();
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        let new = world.stranger("new", "notes", Direction::Both);
        let recovery = new.look(&world.words).unwrap();
        let keep = [id(&a.bellhop)];
        if let Some(fault) = fault {
            new.store.faults.lock().unwrap().push_back(fault);
        } else {
            let mut faults = vec![Fault::None; 3];
            faults.push(Fault::LostReply);
            *new.link.faults.lock().unwrap() = faults.into();
        }
        let result = recovery.finish_keeping(&keep, &CancelToken::new());
        let error = result.err().unwrap();
        assert_eq!(
            matches!(error.cause(), Cause::SecretStore(_)),
            keychain_fails,
            "{error}"
        );
        a.sync();
        replace(&a.bellhop);
        // The words of now, and not those of the first try, which a removal made unsafe.
        let words = recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();
        assert_eq!(words, new.bellhop.recovery_words_status().unwrap());
        assert_ne!(words.state, WordsState::Exposed);
        new.sync();
        assert_eq!(words, new.bellhop.recovery_words_status().unwrap());
        assert_eq!(names(&new.bellhop), ["a", "new"]);
        assert_eq!(refused(try_sync(&b)), Refusal::Unauthorized);
    }
}

/// The removal log is newer than the backup. So the server knows the change of the
/// keys, and not the token of the new device.
#[test]
fn a_recovery_starts_again_when_a_restore_forgot_the_new_device() {
    for keychain_fails in [false, true] {
        let world = World::new();
        let a = world.device("a");
        let new = world.stranger("new", "notes", Direction::Both);
        let recovery = new.look(&world.words).unwrap();
        let backup = world.server.backup();
        let keep = [id(&a.bellhop)];
        if keychain_fails {
            new.store.refuse();
        } else {
            let faults = [Fault::None, Fault::None, Fault::LostReply];
            *new.link.faults.lock().unwrap() = faults.into();
        }
        let result = recovery.finish_keeping(&keep, &CancelToken::new());
        assert!(result.is_err());
        let there = new.look(&world.words).unwrap();
        assert!(there.devices().iter().any(|it| it.name == "new"));
        world.server.restore(backup);
        let result = recovery.finish_keeping(&keep, &CancelToken::new());
        assert!(matches!(result.why(), Err(Cause::Outdated(Seen::Recovery))));
        new.recover(&world.words).unwrap();
        new.sync();
    }
}

/// It still has its old secret, and the user first wants to see the account.
#[test]
fn a_removed_device_can_look_before_it_recovers() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.bellhop
        .remove_device(id(&b.bellhop), &CancelToken::new())
        .unwrap();
    assert_eq!(refused(try_sync(&b)), Refusal::Unauthorized);
    let recovery = b.look(&world.words).unwrap();
    let shown: Vec<_> = recovery.devices().iter().map(|it| &*it.name).collect();
    assert_eq!(shown, ["owner", "a"]);
    let keep: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
    let result = recovery.finish_keeping(&keep, &CancelToken::new());
    assert!(matches!(result.why(), Err(Cause::HasAccount)));
    b.leave();
    recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();
    assert_eq!(names(&b.bellhop), ["a", "b", "owner"]);
}

/// The laptop was offline when a recovery removed it, and pairs again. Its app
/// still has the notes, and Bellhop starts without a state file.
#[test]
fn a_removed_device_that_pairs_again_brings_its_unsent_edits() {
    let world = World::new();
    let (laptop, phone) = (world.device("laptop"), world.device("phone"));
    for name in ["same", "ours", "both", "gone", "gone here", "gone there"] {
        laptop.notes.put(name, "old");
    }
    laptop.notes.put("again", "old");
    settle(&[&laptop, &phone]);
    laptop.notes.delete("again");
    settle(&[&laptop, &phone]);
    laptop.notes.put("again", "old");
    laptop.notes.put("new", "laptop");
    laptop.notes.put("ours", "old laptop");
    laptop.notes.put("both", "old laptop");
    laptop.notes.put("gone there", "old laptop");
    laptop.notes.delete("gone");
    laptop.notes.delete("gone here");
    phone.notes.put("both", "old phone");
    phone.notes.put("gone here", "old phone");
    phone.notes.delete("gone there");
    phone.sync();

    let new = world.stranger("new", "notes", Direction::Both);
    new.recover_with(&world.words, &|_| Some(vec![])).unwrap();
    new.sync();
    assert_eq!(refused(try_sync(&laptop)), Refusal::Unauthorized);
    laptop.leave();
    laptop.join(&new.bellhop).unwrap();
    assert_eq!(laptop.sync().conflict_copies.len(), 2);
    settle(&[&new, &laptop]);
    assert_eq!(new.notes.all(), laptop.notes.all());
    let there = new.notes.all().into_iter();
    let there: Vec<_> = there
        .map(|(name, content)| {
            let name = name
                .split_once('+')
                .map_or(name.clone(), |it| format!("{}+copy", it.0));
            format!("{name}: {}", String::from_utf8(content).unwrap())
        })
        .collect();
    // Without its state file the laptop does not know what it had seen, so it
    // keeps both versions, and its own deletion is undone. "again" is missing: it
    // has the text that was deleted, and nothing tells that it was written anew.
    let expected = [
        "both: old laptop",
        "both+copy: old phone",
        "gone: old",
        "gone here: old phone",
        "gone there: old laptop",
        "new: laptop",
        "ours: old laptop",
        "ours+copy: old",
        "same: old",
    ];
    assert_eq!(there, expected);
}

/// Somebody joins while the user looks at the list.
#[test]
fn a_recovery_goes_on_only_with_the_devices_that_it_showed() {
    let world = World::new();
    let a = world.device("a");
    let laptop = world.stranger("laptop", "notes", Direction::Both);
    let other = RefCell::new(world.stranger("other", "notes", Direction::Both));
    let result = laptop.recover_with(&world.words, &|_| {
        other.borrow_mut().join(&a.bellhop).unwrap();
        Some(vec![])
    });
    assert!(
        matches!(result, Err(Cause::Outdated(Seen::Recovery))),
        "{result:?}"
    );
    let shown = RefCell::new(0);
    let show = |devices: &[bellhop_sync::Device]| {
        *shown.borrow_mut() = devices.len();
        Some(vec![])
    };
    laptop.recover_with(&world.words, &show).unwrap();
    assert_eq!(*shown.borrow(), 3);
    assert!(
        laptop
            .bellhop
            .devices()
            .unwrap()
            .iter()
            .all(|device| !device.is_new)
    );
}

/// Every device can show the warning, and any of them can end it.
#[test]
fn every_device_knows_whether_the_words_have_to_be_replaced() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    settle(&[&a, &b, &c]);
    assert_eq!(
        b.bellhop.recovery_words_status().unwrap().state,
        WordsState::Current
    );
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    b.sync();
    assert_eq!(
        b.bellhop.recovery_words_status().unwrap().state,
        WordsState::Exposed
    );
    replace(&b.bellhop);
    assert_eq!(
        b.bellhop.recovery_words_status().unwrap().state,
        WordsState::Current
    );
    a.sync();
    // The paper that a's user has may be the old one.
    let seen = a.bellhop.recovery_words_status().unwrap();
    assert_eq!(seen.state, WordsState::Replaced);
    // They are replaced once more before the user says that they have them.
    replace(&b.bellhop);
    a.sync();
    a.bellhop.acknowledge_recovery_words(&seen).unwrap();
    let newest = a.bellhop.recovery_words_status().unwrap();
    assert_eq!(newest.state, WordsState::Replaced);
    assert_ne!(newest, seen);
    a.bellhop.acknowledge_recovery_words(&newest).unwrap();
    assert_eq!(
        a.bellhop.recovery_words_status().unwrap().state,
        WordsState::Current
    );
}

/// A stolen device leaves the list by itself, so that nobody asks for new words.
#[test]
fn a_device_that_disappears_exposes_the_words_too() {
    let world = World::new();
    let (mut a, phone) = (world.device("a"), world.device("phone"));
    settle(&[&a, &phone]);
    // It can also change what the list says of the words, but not all of it:
    // other words are reported as replaced.
    let changes: [fn(&mut Member); 3] = [
        |_| {},
        |words| words.name = "words".into(),
        |words| words.recovery = Some(Secret::random()),
    ];
    for (at, change) in changes.iter().enumerate() {
        let mut bundle = phone.bundle();
        bundle.members.retain(|member| member.name != "phone");
        let words = bundle.members.iter_mut().find(|m| m.recovery.is_some());
        change(words.unwrap());
        bundle.keys.account_keys.insert(9, Secret::random());
        let me = bundle.members.iter().find(|m| m.name == "a").unwrap();
        let sealed = bundle.seal(me).unwrap();
        let secret = a.store.load().unwrap().unwrap();
        *a.link.bundle.lock().unwrap() = Some(Bundle {
            key_epoch: 9,
            sealed,
        });
        drop(try_sync(&a));
        assert_eq!(names(&a.bellhop), ["a", "owner"]);
        assert_eq!(
            a.bellhop.recovery_words_status().unwrap().state,
            WordsState::Exposed,
            "{at}"
        );
        a.store.save(&secret).unwrap();
        a.restart();
    }
}

#[test]
fn a_device_that_somebody_else_added_is_reported() {
    let world = World::new();
    let a = world.device("a");
    let foreign = |bellhop: &Bellhop| -> Vec<String> {
        let devices = bellhop.devices().unwrap().into_iter();
        devices.filter(|d| d.is_new).map(|d| d.name).collect()
    };
    assert_eq!(foreign(&a.bellhop), Vec::<String>::new());
    let b = world.stranger("b", "notes", Direction::Both);
    b.join(&a.bellhop).unwrap();
    // The user let it in here, and did not do that at the owner's device.
    assert_eq!(foreign(&a.bellhop), Vec::<String>::new());
    world.owner.sync_if_on(&[], &CancelToken::new()).unwrap();
    assert_eq!(foreign(&world.owner), ["b"]);
    let _c = world.device("c");
    assert_eq!(foreign(&world.owner), ["b"]);
    let seen: Vec<_> = world
        .owner
        .devices()
        .unwrap()
        .iter()
        .map(|d| d.id)
        .collect();
    b.bellhop.sync_if_on(&[], &CancelToken::new()).unwrap();
    let d = world.stranger("d", "notes", Direction::Both);
    d.join(&b.bellhop).unwrap();
    world.owner.sync_if_on(&[], &CancelToken::new()).unwrap();
    world.owner.acknowledge_devices(&seen).unwrap();
    // The user has not seen this one.
    assert_eq!(foreign(&world.owner), ["d"]);
    world.owner.acknowledge_devices(&[id(&d.bellhop)]).unwrap();

    // To say it again adds nothing to the secret.
    let size = || a.store.load().unwrap().unwrap().len();
    a.bellhop.acknowledge_devices(&seen).unwrap();
    let before = size();
    a.bellhop.acknowledge_devices(&seen).unwrap();
    assert_eq!(size(), before);
    assert_eq!(foreign(&world.owner), Vec::<String>::new());
}

/// The backup knows only the old words. All devices are gone after the restore.
#[test]
fn the_new_words_survive_a_restore() {
    for changed_again in [false, true] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        a.notes.put("n", "one");
        settle(&[&a, &b]);
        let backup = world.server.backup();
        let new = replace(&a.bellhop);
        if changed_again {
            a.bellhop
                .remove_device(id(&b.bellhop), &CancelToken::new())
                .unwrap();
        }
        world.server.restore(backup);
        let laptop = world.stranger("laptop", "notes", Direction::Both);
        let result = laptop.recover(&world.words);
        assert!(matches!(result, Err(Cause::UnknownWords)));
        laptop.recover(&new).unwrap();
        laptop.sync();
        assert_eq!(laptop.notes.get("n").unwrap(), "one");
        // They have the newest keys, so a goes on as well.
        settle(&[&a, &laptop]);
        assert_eq!(a.keys(), laptop.keys());
    }
}

#[test]
fn an_account_is_made_once_and_never_lost_by_accident() {
    let world = World::new();
    let device = world.stranger("first", "notes", Direction::Both);
    let words = PendingRecoveryWords::random();
    let invite = world.server.invite();
    let create = |words| {
        device
            .bellhop
            .create_account(SERVER, &invite, words, &answers(words), &CancelToken::new())
    };
    *device.link.faults.lock().unwrap() = [Fault::LostReply].into();
    assert!(create(&words).is_err());
    create(&words).unwrap();
    device.sync();
    let other = create(&PendingRecoveryWords::random());
    assert!(matches!(other.why(), Err(Cause::HasAccount)));

    let elsewhere = device.bellhop.create_account(
        "https://other.example",
        &invite,
        &words,
        &answers(&words),
        &CancelToken::new(),
    );
    assert!(matches!(elsewhere.why(), Err(Cause::HasAccount)));

    // Nothing replaces an account that is still there.
    let recovery = device.look(&world.words).unwrap();
    assert!(matches!(
        recovery.finish_keeping(&[], &CancelToken::new()).why(),
        Err(Cause::HasAccount)
    ));
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    let joining = device.joining(&pairing);
    assert!(matches!(joining.why(), Err(Cause::HasAccount)));

    let cancel = CancelToken::new();
    let account = device.bellhop.current_account().unwrap().unwrap();
    let ended = device.bellhop.delete_account(&account, &cancel);
    assert_eq!(ended.unwrap(), DeleteAccountOutcome::Deleted);
    assert!(matches!(try_sync(&device), Err(Cause::Left)));
}

#[test]
fn a_restore_does_not_bring_a_removed_device_back() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    b.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    b.notes.put("n", "one two");
    b.sync();
    world.server.restore(backup);
    assert_eq!(refused(try_sync(&c)), Refusal::Unauthorized);
    // a has not heard of the new key, and must not make another one.
    assert!(matches!(try_sync(&a), Err(Cause::Behind)));
    settle(&[&b, &a]);
    assert_eq!(a.notes.get("n").unwrap(), "one two");
    assert_eq!(a.keys(), b.keys());
    assert_eq!(names(&a.bellhop), ["a", "b", "owner"]);
}

/// The restored server takes edits under the key from before the removal. They
/// are honest, and nothing in the row tells them from those of a removed device.
#[test]
fn a_forgotten_command_after_a_removal_loses_no_edit() {
    for edited in [false, true] {
        let world = World::new();
        let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
        a.notes.put("n", "one");
        settle(&[&a, &b, &c]);
        let backup = world.server.backup();
        b.bellhop
            .remove_device(id(&c.bellhop), &CancelToken::new())
            .unwrap();
        if edited {
            b.notes.put("n", "one two");
        }
        b.sync();
        world.server.restore_and_forget_the_command(backup);
        a.notes.put("n", "one three");
        a.sync();
        settle(&[&b, &a]);
        assert_eq!(a.notes.all(), b.notes.all());
        let kept: Vec<_> = a.notes.all().into_values().flatten().collect();
        let kept = String::from_utf8(kept).unwrap();
        assert!(
            kept.contains("three") && (!edited || kept.contains("two")),
            "{kept}"
        );
    }
}

#[test]
fn the_words_help_when_nobody_has_the_newest_keys() {
    let world = World::new();
    let (mut a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    b.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    world.server.restore(backup);
    drop(b);
    a.notes.put("n", "one two");
    assert!(matches!(try_sync(&a), Err(Cause::Behind)));
    let new = world.stranger("new", "notes", Direction::Both);
    new.recover(&world.words).unwrap();
    new.sync();
    assert_eq!(new.notes.get("n").unwrap(), "one");
    settle(&[&a, &new]);
    assert_eq!(new.notes.get("n").unwrap(), "one two");
    a.restart();
    a.sync();
}

#[test]
fn who_reads_the_code_first_shows_other_digits_or_none() {
    let world = World::new();
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    let code = Code::parse(&pairing.code()).unwrap();
    assert_eq!(code.server, "https://sync.example");
    let joining = |name: &str| {
        let device = world.stranger(name, "notes", Direction::Both);
        (device.joining(&pairing).unwrap(), device.link)
    };
    let ((thief, _), (phone, _)) = (joining("thief"), joining("phone"));
    thief.poll_setup(&CancelToken::new()).unwrap();
    assert_eq!(
        refused(phone.poll_setup(&CancelToken::new())),
        Refusal::PairingClosed
    );
    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
    assert_eq!(joiner.name(), "thief");
    assert_eq!(
        shown(thief.poll_setup(&CancelToken::new()).unwrap()),
        Some(joiner.digits().to_owned())
    );
    // Without the yes, the thief gets nothing, and the code ends.
    assert!(shown(thief.poll_setup(&CancelToken::new()).unwrap()).is_some());
    world.server.advance_clock(pairing.valid_for());
    assert_eq!(
        refused(thief.poll_setup(&CancelToken::new())),
        Refusal::PairingClosed
    );
    assert_eq!(
        refused(joiner.confirm(&CancelToken::new())),
        Refusal::PairingClosed
    );
    assert_eq!(names(&world.owner), ["owner"]);
}

/// The new device asks again after each lost request. Its user sees the digits from
/// the moment that there are some, and no more that it waits.
#[test]
fn a_joining_device_survives_every_lost_request() {
    for fault in [Fault::LostRequest, Fault::LostReply] {
        for at in 0..8 {
            let world = World::new();
            let phone = world.stranger("phone", "notes", Direction::Both);
            let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
            let joining = phone.joining(&pairing).unwrap();
            let mut faults = vec![Fault::None; at];
            faults.push(fault);
            *phone.link.faults.lock().unwrap() = faults.into();
            let (mut digits, mut offline) = (None, 0);
            loop {
                match joining.poll_setup(&CancelToken::new()) {
                    Ok(SetupProgress::Waiting) => {
                        assert_eq!(digits, None, "{fault:?} {at}");
                        pairing.poll(&CancelToken::new()).unwrap();
                    }
                    Ok(SetupProgress::Compare(now)) => {
                        assert!(digits.is_none_or(|it| it == now), "{fault:?} {at}");
                        let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
                        assert_eq!(joiner.digits(), now);
                        digits = Some(now);
                        joiner.confirm(&CancelToken::new()).unwrap();
                        // After the yes it has no time limit any more.
                        world.server.advance_clock(pairing.valid_for());
                    }
                    Ok(SetupProgress::Done) => break,
                    Ok(SetupProgress::Retrying) => unreachable!("only a wait says it"),
                    Err(error) => {
                        assert!(error.can_retry(), "{fault:?} {at}: {error}");
                        offline += 1;
                    }
                }
            }
            assert!(digits.is_some());
            // The first step takes two requests, and the others one each.
            assert_eq!(offline, usize::from(at < 4), "{fault:?} {at}");
            assert_eq!(names(&phone.bellhop), ["owner", "phone"]);
        }
    }
}

/// A keychain that is locked once. The device is in the account already.
#[test]
fn a_device_whose_keychain_failed_still_joins() {
    let world = World::new();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    let joining = phone.joining(&pairing).unwrap();
    phone.store.refuse();
    joining.poll_setup(&CancelToken::new()).unwrap();
    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
    joiner.confirm(&CancelToken::new()).unwrap();
    assert!(matches!(
        joining.poll_setup(&CancelToken::new()).why(),
        Err(Cause::SecretStore(_))
    ));
    joined(joining.poll_setup(&CancelToken::new()).unwrap());
    phone.notes.put("n", "one");
    assert_eq!(phone.sync().uploaded, 1);

    // One more call must not take the state file from the open account.
    joined(joining.poll_setup(&CancelToken::new()).unwrap());
    phone.notes.delete("n");
    assert_eq!(phone.sync().uploaded, 1);
    assert!(world.row("n").deleted);
}

#[test]
fn a_server_that_exchanges_the_first_message_changes_the_digits() {
    let world = World::new();
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    let code = Code::parse(&pairing.code()).unwrap();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let joining = phone.joining(&pairing).unwrap();
    // The server keeps the phone's message, and sends its own with one name.
    *phone.link.faults.lock().unwrap() = [Fault::None, Fault::LostRequest].into();
    assert!(joining.poll_setup(&CancelToken::new()).is_err());
    let Some(Call::JoinPairing(id, message)) = phone.link.sent.lock().unwrap().pop() else {
        panic!("the phone sent no message");
    };
    let mut join = Join::open(&message, &code).unwrap();
    join.token = Token::random().hash();
    let forged = Call::JoinPairing(id, join.seal(&code));
    common::send(&world.server, None, &forged).unwrap();
    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
    assert_eq!(joiner.name(), "phone");

    // The phone gets the true number, because the code holds its hash.
    let state = common::send(&world.server, None, &Call::ReadPairing(id));
    let state: serde_json::Value = serde_json::from_slice(&state.unwrap()).unwrap();
    let answer: Bytes = serde_json::from_value(state["value"]["answer"].clone()).unwrap();
    let opening = bellhop_protocol::pairing::Opening::check(&answer, &code).unwrap();
    let on_phone = Code::digits(&code, &message, &opening);
    assert_ne!(on_phone, joiner.digits());
}

/// Makes the server name a device that nobody let in.
#[test]
fn a_device_that_the_server_adds_gets_no_keys() {
    let world = World::new();
    let (a, c) = (world.device("a"), world.device("c"));
    a.sync();
    *a.link.change.lock().unwrap() = Some(("devices", |answer| {
        let stranger = serde_json::to_value(DeviceId([7; 16])).unwrap();
        answer["value"].as_array_mut().unwrap().push(stranger);
    }));
    a.link.sent.lock().unwrap().clear();
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    let sent = a.link.sent.lock().unwrap();
    let raise = sent.iter().find_map(|call| match call {
        Call::RaiseEpoch(raise) => Some(raise),
        _ => None,
    });
    let raise = raise.unwrap();
    assert!(raise.remove.contains(&DeviceId([7; 16])));
    assert!(raise.bundles.iter().all(|(id, _)| *id != DeviceId([7; 16])));
    // The owner, a and the words.
    assert_eq!(raise.bundles.len(), 3);
}

#[test]
fn a_bundle_that_no_device_made_is_refused() {
    let world = World::new();
    let a = world.device("a");
    a.notes.put("n", "one");
    a.sync();
    let before = a.keys();
    // The server has a's bundle, but no account key for a proof.
    *a.link.change.lock().unwrap() = Some(("device", |answer| {
        let bundle = &mut answer["value"]["bundle"];
        bundle["key_epoch"] = 9.into();
        answer["key_epoch"] = 9.into();
    }));
    let result = try_sync(&a);
    assert!(
        matches!(result, Err(Cause::Keys(KeyError::Untrusted))),
        "{result:?}"
    );
    // It says that there is a newer key, and has none to give.
    *a.link.change.lock().unwrap() = Some(("device", |answer| {
        answer["key_epoch"] = 9.into();
    }));
    assert!(matches!(try_sync(&a), Err(Cause::Behind)));
    assert_eq!(a.keys(), before);
    *a.link.change.lock().unwrap() = None;
    assert_eq!(a.sync().uploaded, 0);
}

/// The server gives rows out in another place, an older version, with another
/// flag, with a file or under another epoch.
#[test]
fn a_changed_row_is_counted_and_changes_nothing() {
    type Lie = fn(&mut Vec<Row>, &[Row]);
    let lies: [(&str, Lie); 6] = [
        ("swaps two rows", |rows, _| {
            let first = rows[0].ciphertext.clone();
            rows[0].ciphertext = rows[1].ciphertext.clone();
            rows[1].ciphertext = first;
        }),
        ("swaps the ids of two rows", |rows, _| {
            let first = rows[0].record;
            rows[0].record = rows[1].record;
            rows[1].record = first;
        }),
        ("gives out older versions", |rows, old| {
            rows.clear();
            rows.extend_from_slice(old);
        }),
        ("says that all is deleted", |rows, _| {
            rows.iter_mut().for_each(|row| row.deleted = true);
        }),
        ("adds a file", |rows, _| {
            let file = Some(FileId([0; 16]));
            rows.iter_mut().for_each(|row| row.file_id = file);
        }),
        ("names another epoch", |rows, _| {
            rows.iter_mut().for_each(|row| row.key_epoch -= 1);
        }),
    ];
    for (what, lie) in lies {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        a.notes.put("n", "one");
        a.notes.put("m", "two");
        settle(&[&a, &b]);
        let account = world.keys.account;
        let old = world.server.rows(account);
        a.notes.put("n", "one more");
        a.notes.put("m", "two more");
        settle(&[&a, &b]);
        let content = b.notes.all();
        world.server.tamper(account, |rows| {
            lie(rows, &old);
            let newest = rows.iter().map(|row| row.seq).max().unwrap() + 10;
            for (row, seq) in rows.iter_mut().zip(newest..) {
                row.seq = seq;
            }
        });
        let report = b.sync();
        assert_eq!(report.refused_versions, 2, "a server that {what}");
        assert_eq!(b.notes.all(), content, "a server that {what}");
    }
}

/// Only a device can make a row that takes up room on another one.
#[test]
fn rows_that_no_device_wrote_are_not_stored() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let size = || {
        ["", "-wal"].map(|part| {
            let path = state_file(&b.config);
            let path = path.display();
            std::fs::metadata(format!("{path}{part}")).unwrap().len()
        })
    };
    let before = size();
    let other = world.keys.collection_id("not in this app");
    world.server.tamper(world.keys.account, |rows| {
        let newest = rows.iter().map(|row| row.seq).max().unwrap();
        let row = rows[0].clone();
        rows.extend((1..=2000u32).map(|n| {
            let mut row = row.clone();
            row.record.0[..4].copy_from_slice(&n.to_be_bytes());
            row.seq = newest + u64::from(n);
            row.ciphertext = Bytes(vec![7; 1000]);
            if n % 2 == 0 {
                row.collection = other;
            }
            row
        }));
    });
    assert_eq!(b.sync().refused_versions, 2000);
    b.bellhop.sync_if_on(&[], &CancelToken::new()).unwrap();
    let grown = size().iter().sum::<u64>() - before.iter().sum::<u64>();
    assert!(grown < 500_000, "the state file grew by {grown} bytes");
    // They do not hold up an honest edit.
    a.notes.put("n", "one two");
    a.sync();
    b.sync();
    assert_eq!(b.notes.get("n").unwrap(), "one two");
    // For all that the device knows, they are copies under the old key.
    let c = world.device("c");
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    a.sync();
    assert_eq!(a.sync().under_old_key, 2000);
}

/// A server can name them without end, and the device stops before that fills its disk.
#[test]
fn rows_that_are_too_large_do_not_fill_the_disk() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    b.config.max_record_bytes = 600;
    b.restart();
    a.notes.put("n", &"x".repeat(1000));
    a.sync();
    let first = world.row("n");
    let add = |numbers: std::ops::RangeInclusive<u32>, bytes| {
        world.server.tamper(world.keys.account, |rows| {
            let newest = rows.iter().map(|row| row.seq).max().unwrap();
            rows.extend(numbers.zip(newest + 1..).map(|(n, seq)| {
                let (mut row, ciphertext) = (first.clone(), Bytes(vec![7; bytes]));
                row.record.0[..4].copy_from_slice(&n.to_be_bytes());
                row.record.0[4] ^= 1; // The first one can start with such a number.
                (row.seq, row.ciphertext) = (seq, ciphertext);
                row
            }));
        });
    };
    add(1..=9_999, 601);
    assert_eq!(b.sync().too_large, 10_000);
    // One more, and then the first one gets smaller, which comes some pages later.
    add(10_000..=10_000, 601);
    add(20_000..=20_300, 100);
    a.notes.put("n", "one");
    a.sync();
    assert_eq!(b.sync().too_large, 10_000);
    assert_eq!(b.notes.get("n").unwrap(), "one");

    add(10_001..=10_001, 601);
    let file = || std::fs::metadata(state_file(&b.config)).unwrap().len();
    for _ in 0..3 {
        assert!(matches!(try_sync(&b), Err(Cause::BadAnswer)));
    }
    let noted = file();
    assert!(matches!(try_sync(&b), Err(Cause::BadAnswer)));
    let has_end = file() == noted && noted < 5_000_000;
    assert!(has_end, "the state file has {noted} bytes");
}

/// They came before the key changed, so nobody who left wrote them. However many they are,
/// each one replaces the text from before it once the app takes more.
#[test]
fn edits_that_were_too_large_are_not_lost_after_a_removal() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    let c = world.device("c");
    b.config.max_record_bytes = 600;
    b.restart();
    let names: Vec<_> = (0..2100).map(|n| format!("n{n}")).collect();
    names.iter().for_each(|name| a.notes.put(name, "old"));
    settle(&[&a, &b]);
    let large = format!("new {}", "x".repeat(1000));
    names.iter().for_each(|name| a.notes.put(name, &large));
    a.sync();
    b.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    assert_eq!(b.sync().too_large, names.len());
    b.config.max_record_bytes = 1 << 20;
    b.restart();
    // The device that wrote them is not there to bring them back.
    assert_eq!(b.sync().under_old_key, 0);
    for name in &names {
        assert!(b.notes.get(name).unwrap() == large, "{name}");
    }
}

/// The rows can come from a backup whose keys are lost.
#[test]
fn rows_without_a_key_do_not_stop_the_sync() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::SendOnly, 100);
    let b = world.device_with("b", "notes", Direction::ReceiveOnly, 100);
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    world.server.tamper(world.keys.account, |rows| {
        let newest = rows.iter().map(|row| row.seq).max().unwrap() + 10;
        for (row, seq) in rows.iter_mut().zip(newest..) {
            row.seq = seq;
            row.key_epoch = 0;
        }
    });
    assert_eq!(a.sync().refused_versions, 2);
    assert_eq!(b.sync().waiting, ["notes"]);
    assert_eq!(b.notes.get("n").unwrap(), "one");
}

#[test]
fn a_device_that_the_server_leaves_out_stays_in_its_own_list() {
    let world = World::new();
    let (a, c) = (world.device("a"), world.device("c"));
    a.sync();
    *a.link.change.lock().unwrap() = Some(("devices", |answer| {
        answer["value"].as_array_mut().unwrap().retain(|id| {
            let id: DeviceId = serde_json::from_value(id.clone()).unwrap();
            Some(id) != *LEFT_OUT.lock().unwrap()
        });
    }));
    *LEFT_OUT.lock().unwrap() = Some(raw(id(&a.bellhop)));
    let result = a.bellhop.remove_device(id(&c.bellhop), &CancelToken::new());
    let result = result.why();
    assert!(matches!(result, Err(Cause::BadAnswer)), "{result:?}");
    assert_eq!(names(&a.bellhop), ["a", "c", "owner"]);
    *a.link.change.lock().unwrap() = None;
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
}

#[test]
fn a_secret_that_cannot_be_kept_stops_everything() {
    let world = World::new();
    let device = world.stranger("x", "notes", Direction::Both);
    let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
    device.store.refuse();
    let result = device.bellhop.create_account(
        SERVER,
        &invite,
        &words,
        &answers(&words),
        &CancelToken::new(),
    );
    assert!(matches!(result.why(), Err(Cause::SecretStore(_))));
    // The invite was not used.
    device
        .bellhop
        .create_account(
            SERVER,
            &invite,
            &words,
            &answers(&words),
            &CancelToken::new(),
        )
        .unwrap();
}

/// Every text in a message, and the bytes that it stands for when it is base64.
fn texts(value: &serde_json::Value, found: &mut Vec<Vec<u8>>) {
    match value {
        serde_json::Value::String(text) => {
            let bytes = serde_json::from_value::<Bytes>(value.clone());
            found.extend(bytes.ok().map(|bytes| bytes.0));
            found.push(text.clone().into_bytes());
        }
        serde_json::Value::Array(values) => values.iter().for_each(|value| texts(value, found)),
        serde_json::Value::Object(fields) => fields.iter().for_each(|(name, value)| {
            found.push(name.clone().into_bytes());
            texts(value, found);
        }),
        _ => {}
    }
}

#[test]
fn the_server_gets_no_name_no_content_and_no_key() {
    let world = World::new();
    let words = PendingRecoveryWords::random();
    let a = world.stranger("Blue laptop", "Diary", Direction::Both);
    let invite = world.server.invite();
    a.bellhop
        .create_account(
            SERVER,
            &invite,
            &words,
            &answers(&words),
            &CancelToken::new(),
        )
        .unwrap();
    let b = world.stranger("Red phone", "Diary", Direction::Both);
    b.join(&a.bellhop).unwrap();
    let c = world.stranger("Old tablet", "Diary", Direction::Both);
    c.recover(words.words()).unwrap();

    a.notes.put("Monday", "swimming");
    settle(&[&a, &b, &c]);
    // A conflict, a removal with new keys, and a deletion.
    a.notes.put("Monday", "swimming running");
    b.notes.put("Monday", "swimming reading");
    settle(&[&a, &b, &c]);
    b.bellhop
        .rename_device(id(&a.bellhop), "Green desktop", &CancelToken::new())
        .unwrap();
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    settle(&[&a, &b]);
    assert_eq!(b.notes.get("Monday").unwrap(), "reading running swimming");
    b.notes.delete("Monday");
    settle(&[&a, &b]);

    let mut sent = Vec::new();
    let mut kinds = std::collections::BTreeSet::new();
    for device in [&a, &b, &c] {
        for call in device.link.sent.lock().unwrap().iter() {
            let (method, path) = call.route();
            kinds.insert((method, path.split('/').nth(3).unwrap_or("").to_owned()));
            sent.push(path.into_bytes());
            if let Some(body) = call.body().unwrap() {
                texts(&serde_json::from_slice(&body).unwrap(), &mut sent);
            }
        }
    }
    // The accounts, the epochs, the pairings and the records were all used.
    assert!(kinds.iter().filter(|(method, _)| *method != "GET").count() >= 5);

    let mut secrets: Vec<Vec<u8>> = [
        "Diary", "Monday", "swimming", "running", "reading", "laptop", "phone", "tablet", "desktop",
    ]
    .map(|text| text.as_bytes().to_vec())
    .into();
    for device in [&a, &b, &c] {
        let keys = device.keys();
        secrets.push(keys.id_key.0.to_vec());
        secrets.extend(keys.account_keys.values().map(|key| key.0.to_vec()));
    }
    for secret in secrets {
        let found = sent
            .iter()
            .any(|bytes| bytes.windows(secret.len()).any(|part| part == secret));
        assert!(!found, "{:?}", String::from_utf8_lossy(&secret));
    }
}

/// To encrypt a record again is not an edit of it.
#[test]
fn a_deleted_record_does_not_come_back_with_a_new_key() {
    for announced in [false, true] {
        let world = World::new();
        let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
        a.notes.put("n", "one");
        settle(&[&a, &b, &c]);
        let backup = world.server.backup();
        a.notes.delete("n");
        a.sync();
        if announced {
            world.server.restore(backup);
        } else {
            world.server.restore_and_forget_the_command(backup);
        }
        b.bellhop
            .remove_device(id(&c.bellhop), &CancelToken::new())
            .unwrap();
        settle(&[&b, &a]);
        assert_eq!(a.notes.get("n"), None);
        assert_eq!(b.notes.get("n"), None);
    }
}

/// The gap that is called G9 in the threat model. The devices change before a
/// restore and, without the command, again after it. Two keys then have one
/// number. Nothing is lost, and the report says that something is wrong.
#[test]
fn two_keys_with_one_number_are_reported() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    b.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    b.notes.put("n", "one two");
    b.sync();
    world.server.restore_and_forget_the_command(backup);
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    a.notes.put("n", "one three");
    a.sync();
    assert_eq!(a.keys().epoch(), b.keys().epoch());
    assert_ne!(a.keys(), b.keys());
    b.notes.put("n", "one two four");
    let report = try_sync(&b).unwrap();
    assert!(report.refused_versions > 0, "{report:?}");
    assert_eq!(b.notes.get("n").unwrap(), "one two four");
    assert_eq!(a.notes.get("n").unwrap(), "one three");

    // The way out is to pair one of them again.
    b.leave();
    b.join(&a.bellhop).unwrap();
    settle(&[&b, &a]);
    assert_eq!(a.notes.all(), b.notes.all());
    let kept: Vec<_> = a.notes.all().into_values().flatten().collect();
    let kept = String::from_utf8(kept).unwrap();
    for word in ["two", "three", "four"] {
        assert!(kept.contains(word), "{word} is missing in {kept}");
    }
}

/// Gap G9 too. The device that wrote after the restore is paired again. Nobody
/// has the key of its rows any more, so those records stay as they are.
#[test]
fn a_record_under_a_lost_key_stays_split() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    b.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    world.server.restore_and_forget_the_command(backup);
    a.bellhop
        .remove_device(id(&c.bellhop), &CancelToken::new())
        .unwrap();
    a.notes.put("n", "one two");
    a.sync();
    a.leave();
    a.join(&b.bellhop).unwrap();
    b.notes.put("n", "one three");
    a.notes.put("other", "four");
    settle(&[&a, &b]);
    for device in [&a, &b] {
        assert_eq!(try_sync(device).unwrap().refused_versions, 1);
    }
    assert_eq!(a.notes.get("n").unwrap(), "one two");
    assert_eq!(b.notes.get("n").unwrap(), "one three");
    assert_eq!(b.notes.get("other").unwrap(), "four");
}

/// Two phones without a name would look the same, and nobody could remove the right one.
#[test]
fn a_device_without_a_name_gets_that_of_its_kind() {
    let world = World::new();
    let mut a = world.device("a");
    a.bellhop.disconnect().unwrap();
    a.config.device_name = " ".into();
    a.restart();
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    let joining = a.joining(&pairing).unwrap();
    joining.poll_setup(&CancelToken::new()).unwrap();
    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
    assert!(joiner.name().len() > 2, "{joiner:?}");
}

/// One window has the list of another account. All devices of this one would go.
#[test]
fn a_list_from_another_recovery_removes_nobody() {
    let (world, other) = (World::new(), World::new());
    let stranger = other.device("stranger");
    let a = world.device("a");
    let new = world.stranger("new", "notes", Direction::Both);
    let recovery = new.look(&world.words).unwrap();
    for keep in [
        vec![id(&stranger.bellhop)],
        vec![id(&a.bellhop), id(&stranger.bellhop)],
    ] {
        let result = recovery.finish_keeping(&keep, &CancelToken::new());
        assert!(matches!(result.why(), Err(Cause::Outdated(Seen::Recovery))));
    }
    a.sync();
    assert_eq!(names(&world.owner), ["a", "owner"]);
}

/// Only a device that has the newest keys can make such a set, so this is one that was stolen and
/// works with the server.
#[test]
fn a_set_of_keys_for_another_account_is_refused() {
    let world = World::new();
    let (a, phone) = (world.device("a"), world.device("phone"));
    settle(&[&a, &phone]);
    let before = a.bundle();
    let others: [fn(&mut Keys); 2] = [
        |keys| keys.account = Keys::random().account,
        |keys| keys.id_key = Secret::random(),
    ];
    for change in others {
        let mut bundle = phone.bundle();
        bundle.keys.account_keys.insert(9, Secret::random());
        change(&mut bundle.keys);
        let me = bundle.members.iter().find(|m| m.name == "a").unwrap();
        let sealed = bundle.seal(me).unwrap();
        *a.link.bundle.lock().unwrap() = Some(Bundle {
            key_epoch: 9,
            sealed,
        });
        let result = try_sync(&a);
        assert!(
            matches!(result, Err(Cause::Keys(KeyError::Untrusted))),
            "{result:?}"
        );
        assert_eq!(a.keys().account, before.keys.account);
        assert_eq!(a.keys().epoch(), before.keys.epoch());
    }
    // The next whole answer is enough.
    *a.link.bundle.lock().unwrap() = None;
    a.sync();
}

/// Each time, another device changes the keys between the question and the change.
#[test]
fn a_change_that_always_comes_second_ends() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    settle(&[&a, &b]);
    let faults = [Fault::None, Fault::Refused(Refusal::EpochChanged)];
    *a.link.faults.lock().unwrap() = faults.into_iter().cycle().take(100).collect();
    let sent = || a.link.sent.lock().unwrap().len();
    let before = sent();
    let change = a
        .bellhop
        .rename_device(id(&b.bellhop), "phone", &CancelToken::new());
    assert_eq!(refused(change), Refusal::EpochChanged);
    assert_eq!(sent() - before, 20);
    // It goes through when nobody else changes them.
    a.link.faults.lock().unwrap().clear();
    a.bellhop
        .rename_device(id(&b.bellhop), "phone", &CancelToken::new())
        .unwrap();
    assert_eq!(names(&a.bellhop), ["a", "owner", "phone"]);
}

/// Each change of the devices adds a key. Fewer devices would fit again, or a higher limit.
#[test]
fn keys_that_have_grown_stop_a_recovery() {
    let mut limits = MemoryLimits::default();
    limits.request.record_bytes = 16_000;
    let world = World::seeded_with(&mut Rng::new(1), limits);
    let a = world.device("a");
    let me = id(&a.bellhop);
    let mut names = ["x", "y"].into_iter().cycle();
    let mut change = || (a.bellhop).rename_device(me, names.next().unwrap(), &CancelToken::new());
    let grown = (0..300).find_map(|_| change().err()).unwrap();
    assert_eq!(refused::<(), _>(Err(grown)), Refusal::TooLarge);
    let new = world.stranger("new", "notes", Direction::Both);
    assert_eq!(refused(new.recover(&world.words)), Refusal::TooLarge);
    // Nothing is lost, and the other device goes on.
    assert!(!new.has_account());
    a.sync();
}
