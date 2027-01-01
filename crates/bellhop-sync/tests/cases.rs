//! The cases that were hard on paper, each on its own.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use bellhop_protocol::envelope::{Body, Payload, Place};
use bellhop_protocol::ids::{Author, Bytes, DeviceId, FileId, WriteId};
use bellhop_protocol::wire::{Call, Row};
use bellhop_sync::internal::Cause;
use bellhop_sync::testing::MemoryLimits;
use bellhop_sync::{CancelToken, Conflict, ContentHash, Direction, MergeOutcome, SyncReport};
use common::{Device, Fault, Report, Rng, Why, World, failed, names, settle, state_file, words};

// The first request asks for the device's state, the second for changes, and
// the third carries the writes.
const LOSE_WRITE_REPLY: [Fault; 3] = [Fault::None, Fault::None, Fault::LostReply];
const DELAY_WRITE: [Fault; 3] = [Fault::None, Fault::None, Fault::Late];
/// The most entries of a history, as `FORMAT.md` says.
const MOST_AUTHORS: usize = 256;

#[test]
fn an_edit_reaches_the_other_device_and_comes_back_merged() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    assert_eq!(b.notes.get("n").unwrap(), "one");
    a.notes.put("n", "one two");
    b.notes.put("n", "one three");
    settle(&[&a, &b]);
    assert_eq!(a.notes.get("n").unwrap(), "one three two");
    assert_eq!(a.notes.all(), b.notes.all());
}

#[test]
fn a_lost_reply_does_not_undo_what_others_did_since() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    a.notes.put("n", "one two");
    a.sync_and_fail(&LOSE_WRITE_REPLY);
    // The other device sees the edit, changes it, and goes back to the start.
    b.sync();
    assert_eq!(b.notes.get("n").unwrap(), "one two");
    b.notes.put("n", "one two three");
    b.sync();
    b.notes.put("n", "one");
    b.sync();
    settle(&[&a, &b]);
    assert_eq!(a.notes.get("n").unwrap(), "one");
    assert_eq!(b.notes.get("n").unwrap(), "one");
}

#[test]
fn a_restore_whose_counter_passes_the_offline_device_loses_no_edit() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("n", "one two");
    settle(&[&a, &b]);
    world.server.restore(backup);
    // Only b comes back, and writes until the numbers are higher than a knew.
    for index in 0..5 {
        b.notes.put(&format!("other{index}"), "x");
        b.sync();
    }
    a.notes.put("n", "one two three");
    settle(&[&a, &b]);
    for device in [&a, &b] {
        assert_eq!(device.notes.get("n").unwrap(), "one two three");
        assert_eq!(device.notes.all().len(), 6);
    }
}

#[test]
fn a_restore_brings_back_the_newest_content_and_deletions_in_any_order() {
    for newest_first in [true, false] {
        let world = World::new();
        let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
        for name in ["edited", "gone", "same"] {
            a.notes.put(name, "one");
        }
        settle(&[&a, &b, &c]);
        let backup = world.server.backup();
        a.notes.put("edited", "one two");
        a.notes.put("late", "new");
        settle(&[&a, &b]);
        // Only a knows the last changes.
        a.notes.put("edited", "one two three");
        a.notes.delete("gone");
        a.sync();
        world.server.restore(backup);
        let order = if newest_first {
            [&a, &b, &c]
        } else {
            [&c, &b, &a]
        };
        settle(&order);
        for device in order {
            assert_eq!(device.notes.get("edited").unwrap(), "one two three");
            assert_eq!(device.notes.get("gone"), None);
            assert_eq!(device.notes.get("late").unwrap(), "new");
            assert_eq!(device.notes.all().len(), 3, "{newest_first}");
        }
    }
}

#[test]
fn a_restore_that_rolls_back_the_devices_last_batch_is_noticed() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("n", "one two");
    a.sync_and_fail(&LOSE_WRITE_REPLY);
    world.server.restore(backup);
    settle(&[&b, &a]);
    a.notes.put("m", "after");
    settle(&[&a, &b]);
    assert_eq!(b.notes.get("n").unwrap(), "one two");
    assert_eq!(b.notes.get("m").unwrap(), "after");
}

#[test]
fn a_waiting_edit_survives_a_newer_deletion_after_a_restore() {
    for older_first in [true, false] {
        let world = World::new();
        let (old, new) = (world.device("old"), world.device("new"));
        old.notes.put("n", "one");
        settle(&[&old, &new]);
        let backup = world.server.backup();
        new.notes.put("n", "one two");
        settle(&[&new, &old]);
        old.notes.put("n", "one two waiting");
        new.notes.delete("n");
        new.sync();
        world.server.restore(backup);
        let order = if older_first {
            [&old, &new]
        } else {
            [&new, &old]
        };
        settle(&order);
        for device in order {
            assert_eq!(device.notes.get("n").unwrap(), "one two waiting");
        }
    }
}

#[test]
fn edits_made_after_a_restore_are_kept_beside_the_ones_it_took() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("n", "one two");
    a.sync();
    world.server.restore(backup);
    // b never saw "two", and passes its revision.
    for content in ["one x", "one x y", "one x y z"] {
        b.notes.put("n", content);
        b.sync();
    }
    settle(&[&a, &b]);
    assert_eq!(a.notes.all(), b.notes.all());
    let all = format!(
        "{:?}",
        a.notes
            .all()
            .values()
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect::<Vec<_>>()
    );
    for word in ["two", "x", "y", "z"] {
        assert!(all.contains(word), "{word} is missing in {all}");
    }
}

/// Nobody ran the command, so the device sends its batch again, and the server
/// has another row now or none. The phone still has the edit. What the user does
/// next on the laptop has seen it, and does not start a conflict, also after
/// another restore.
#[test]
fn a_device_remembers_an_edit_that_the_server_forgot() {
    for has_row in [true, false] {
        let world = World::new();
        let (mac, phone) = (world.device("mac"), world.device("phone"));
        let other = world.device("other");
        mac.notes.put("own", "one");
        settle(&[&mac, &phone, &other]);
        let before = world.server.backup();
        other.notes.put("n", "one");
        settle(&[&other, &mac]);
        let backup = if has_row {
            world.server.backup()
        } else {
            before
        };
        mac.notes.put("n", "one two");
        let third = [Fault::None, Fault::None, Fault::LostReply];
        mac.link.faults.lock().unwrap().extend(third);
        mac.try_sync(&CancelToken::new()).unwrap_err();
        phone.sync();
        assert_eq!(phone.notes.get("n").unwrap(), "one two");

        world.server.restore_and_forget_the_command(backup);
        if has_row {
            other.notes.put("n", "one three");
            other.sync();
        }
        mac.notes.put("n", "one");
        mac.sync();
        // The device goes on under another name, so its next edit has to say it.
        world.server.restore(world.server.backup());
        mac.notes.put("n", "one four");
        mac.sync();
        let report = phone.sync().0;
        assert_eq!(
            (report.conflict_copies.len(), report.refused_versions),
            (0, 0)
        );
        settle(&[&mac, &phone]);
        assert_eq!(phone.notes.all(), mac.notes.all());
        assert_eq!(mac.notes.all().len(), 2, "{:?}", mac.notes.all());
    }
}

/// A request arrives late, after the device has lost its state file and sent
/// another one that never arrives. The server's rows are older than that one, but
/// it never had it, and has done nothing wrong.
#[test]
fn a_write_that_never_arrived_makes_no_old_row_a_lie() {
    for stops in [false, true] {
        let world = World::new();
        let (mac, mut phone) = (world.device("mac"), world.device("phone"));
        mac.notes.put("n", "one");
        settle(&[&mac, &phone]);
        phone.notes.put("new", "two");
        let third = |fault| [Fault::None, Fault::None, fault];
        phone.link.faults.lock().unwrap().extend(third(Fault::Late));
        phone.try_sync(&CancelToken::new()).unwrap_err();
        phone.lose_state();
        phone.notes.put("n", "one three");
        phone
            .link
            .faults
            .lock()
            .unwrap()
            .extend(third(Fault::LostRequest));
        phone.try_sync(&CancelToken::new()).unwrap_err();
        phone.link.deliver_late();
        if stops {
            *phone.notes.stops_at.lock().unwrap() = Some(0);
            phone.try_sync(&CancelToken::new()).unwrap_err();
            *phone.notes.stops_at.lock().unwrap() = None;
        }
        assert_eq!(phone.sync().refused_versions, 0);
        settle(&[&mac, &phone]);
        assert_eq!(mac.notes.get("n").unwrap(), "one three");
        assert_eq!(mac.notes.get("new").unwrap(), "two");
    }
}

/// The second edit of b has not seen what the restore took from a. It is still
/// an edit of the version that a just dealt with, and nothing to deal with anew.
#[test]
fn an_edit_after_a_settled_restore_conflict_is_a_plain_edit() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("n", "one two");
    a.sync();
    world.server.restore(backup);
    b.notes.put("n", "one x");
    b.sync();
    // a takes b's edit, and its own upload does not arrive.
    a.sync_and_fail(&DELAY_WRITE);
    let settled = a.notes.all();
    b.notes.put("n", "one y");
    b.sync();
    settle(&[&a, &b]);
    assert_eq!(a.notes.all(), b.notes.all());
    assert_eq!(a.notes.all().len(), settled.len());
    let content = a.notes.get("n").unwrap();
    assert!(!content.contains('x'), "x came back in {content}");
    let all = format!(
        "{:?}",
        a.notes
            .all()
            .values()
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect::<Vec<_>>()
    );
    assert!(all.contains("two") && all.contains('y'), "{all}");
}

#[test]
fn a_restore_without_the_command_loses_no_edit() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("n", "one two");
    a.sync();
    world.server.restore_and_forget_the_command(backup);
    // b takes the number that a's edit had.
    b.notes.put("n", "one three");
    b.sync();
    a.notes.put("n", "one two four");
    a.sync();
    b.sync();
    let kept: String = [&a, &b]
        .iter()
        .flat_map(|d| d.notes.all().into_values())
        .map(|content| String::from_utf8(content).unwrap() + " ")
        .collect();
    for word in ["two", "three", "four"] {
        assert!(kept.contains(word), "{word} is missing in {kept}");
    }
}

/// Two versions with one content, each of which some device took for the other.
#[test]
fn devices_do_not_put_equal_contents_back_in_turns() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    let empty = world.server.backup();
    a.notes.put("n", "one");
    settle(&[&a, &c]);
    world.server.restore(empty.clone());
    b.notes.put("n", "one");
    settle(&[&b, &a]);
    world.server.restore(empty);
    settle(&[&c, &b, &a]);
    for device in [&a, &b, &c] {
        assert_eq!(device.sync().uploaded, 0);
        assert_eq!(device.notes.all().len(), 1);
    }
}

/// Two deletions, each of which some device took for the other.
#[test]
fn devices_do_not_put_equal_deletions_back_in_turns() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let first = world.server.backup();
    a.notes.delete("n");
    a.sync();
    let deleted = world.server.backup();
    world.server.restore(first);
    b.notes.delete("n");
    settle(&[&b, &a]);
    world.server.restore(deleted);
    settle(&[&b, &a]);
    for device in [&a, &b] {
        assert_eq!(device.sync().uploaded, 0);
        assert_eq!(device.notes.get("n"), None);
    }
}

/// The user makes the record again, after both deletions were settled.
#[test]
fn a_deletion_that_was_settled_does_not_delete_a_new_record() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let first = world.server.backup();
    a.notes.delete("n");
    a.sync();
    let deleted = world.server.backup();
    world.server.restore(first);
    b.notes.delete("n");
    settle(&[&b, &a]);
    a.notes.put("n", "one");
    world.server.restore(deleted);
    settle(&[&a, &b]);
    for device in [&a, &b] {
        assert_eq!(device.sync().uploaded, 0);
        assert_eq!(device.notes.get("n").unwrap(), "one");
    }
}

/// The user makes the record again with the content that it had at first, and
/// the server goes back to the first version.
#[test]
fn a_record_that_was_made_again_outlives_its_first_version() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let first = world.server.backup();
    a.notes.delete("n");
    settle(&[&a, &b]);
    a.notes.put("n", "one");
    a.sync();
    world.server.restore(first);
    settle(&[&a, &b]);
    for device in [&a, &b] {
        assert_eq!(device.notes.get("n").unwrap(), "one");
    }
}

/// a dealt with a deletion, and has an edit since. The edit has the content
/// that was deleted, and is no sign that nobody changed it.
#[test]
fn an_edit_with_the_deleted_content_outlives_the_deletion() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let first = world.server.backup();
    a.notes.delete("n");
    a.sync();
    let deleted = world.server.backup();
    world.server.restore(first);
    b.notes.put("n", "one two");
    b.sync();
    a.sync();
    assert_eq!(a.notes.get("n").unwrap(), "one two");
    a.notes.put("n", "one");
    world.server.restore(deleted);
    settle(&[&a, &b]);
    for device in [&a, &b] {
        assert_eq!(device.sync().uploaded, 0);
        assert_eq!(device.notes.get("n").unwrap(), "one");
    }
}

/// Two backups come back one after the other, and nobody runs the command.
#[test]
fn an_old_deletion_does_not_open_the_way_for_an_old_password() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::SendOnly, 100);
    let b = world.device_with("b", "notes", Direction::ReceiveOnly, 100);
    a.notes.put("other", "x");
    a.notes.put("n", "first");
    settle(&[&a, &b]);
    a.notes.delete("n");
    settle(&[&a, &b]);
    let deleted = world.server.backup();
    a.notes.put("n", "password");
    settle(&[&a, &b]);
    let full = world.server.backup();
    a.notes.delete("n");
    settle(&[&a, &b]);
    for backup in [deleted, full] {
        world.server.restore_and_forget_the_command(backup);
        b.sync();
        assert_eq!(b.notes.get("n"), None);
    }
}

/// Two devices ended one conflict in opposite ways. a deleted what b had not
/// seen, and to b it is an edit that wins over its own deletion.
#[test]
fn devices_that_ended_a_conflict_differently_come_to_rest() {
    for deleted_is_back in [false, true] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        a.notes.put("n", "one");
        settle(&[&a, &b]);
        let first = world.server.backup();
        a.notes.put("n", "one two");
        a.sync();
        let edited = world.server.backup();
        world.server.restore(first);
        b.notes.delete("n");
        b.sync();
        let deleted = world.server.backup();
        a.notes.delete("n");
        a.sync();
        world.server.restore(edited);
        b.sync();
        assert_eq!(b.notes.get("n").unwrap(), "one two");
        if deleted_is_back {
            world.server.restore(deleted);
            b.sync();
        }
        settle(&[&a, &b]);
        for device in [&a, &b] {
            assert_eq!(device.sync().uploaded, 0);
            // The edit wins, whichever side came back.
            assert_eq!(device.notes.get("n").unwrap(), "one two");
        }
    }
}

/// b settled a conflict and has a copy with the other side. Then the server lost
/// both, and a device that knew nothing of the conflict wrote b's side again. With
/// another restore the other side is back. This was gap G14 of the threat model.
/// Until then, the user leaves the copy alone, edits it or deletes it.
#[test]
fn a_conflict_that_comes_back_finds_its_copy() {
    for (was_offline, edited) in [false, true]
        .into_iter()
        .flat_map(|it| [(it, None), (it, Some("edited")), (it, Some(""))])
    {
        let world = World::new();
        let (mut a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
        let empty = world.server.backup();
        a.notes.put("n", "one");
        a.sync();
        let one = world.server.backup();
        b.notes.put("n", "two");
        let copies = b.sync().0.conflict_copies;
        let copy = &copies[0].name;
        match edited {
            None => {}
            Some("") => drop(b.notes.delete(copy)),
            Some(text) => b.notes.put(copy, text),
        }
        settle(&[&b, &a]);
        world.server.restore(empty);
        if was_offline {
            c.notes.put("n", "two");
            c.sync();
        } else {
            a.lose_state();
            a.sync();
        }
        b.sync();
        world.server.restore(one);
        b.sync();
        settle(&[&b, &a, &c]);
        let mut texts: Vec<_> = b.notes.all().into_values().collect();
        texts.sort();
        // An edited copy stays, and the other side gets a copy of its own.
        let expected: &[&[u8]] = match edited {
            Some("edited") => &[b"edited", b"one", b"two"],
            _ => &[b"one", b"two"],
        };
        assert_eq!(texts, expected, "{was_offline} {edited:?}");
        for device in [&a, &b, &c] {
            assert_eq!(device.sync().uploaded, 0);
            assert_eq!(device.notes.all(), b.notes.all());
        }
    }
}

/// Two devices have the same conflict, and each makes its own copy. One of them also
/// loses its state file in the middle, and still makes no second one.
#[test]
fn the_same_conflict_makes_one_copy_on_each_device() {
    for steps in 0..15 {
        let world = World::new();
        let (a, mut b, c) = (world.device("a"), world.device("b"), world.device("c"));
        a.notes.put("n", "from a");
        a.sync();
        b.notes.put("n", "from b");
        c.notes.put("n", "from b");
        let _ = b.try_sync(&CancelToken::after(steps));
        b.lose_state();
        c.sync();
        settle(&[&b, &c, &a]);
        let all = a.notes.all();
        let copies = all.values().filter(|text| *text == b"from a").count();
        assert_eq!(all["n"], b"from b", "{steps}");
        assert_eq!(copies, all.len() - 1, "{steps}");
        assert!((1..=2).contains(&copies), "{steps}: {copies}");
        assert_eq!(a.notes.all(), b.notes.all());
        assert_eq!(a.notes.all(), c.notes.all());
    }
}

/// b made a copy that it did not need, because its user typed the same word. The
/// user of a sees the text twice and deletes the copy. In the same moment c has a
/// conflict with that very version.
#[test]
fn a_deleted_copy_of_one_device_leaves_the_copy_of_another() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one two");
    a.sync();
    b.notes.put("n", "two");
    *b.notes.edit_before_apply.lock().unwrap() = Some(("n".into(), "one".into()));
    b.sync();
    b.sync();
    a.sync();
    assert_eq!(a.notes.get("n").unwrap(), "one two");
    let copy = a.notes.all().into_keys().last().unwrap();
    assert_eq!(a.notes.delete(&copy).unwrap(), b"one two");
    c.notes.put("n", "three");
    c.sync();
    settle(&[&a, &b, &c, &a]);
    let texts: Vec<_> = a.notes.all().into_values().collect();
    assert_eq!(texts, [&b"three"[..], b"one two"]);
    assert_eq!(a.notes.all(), c.notes.all());
}

/// The first attempt to write the copy fails. Another device writes something in
/// the middle, so the sync has a second round, and that one settles the conflict.
#[test]
fn a_copy_goes_up_in_the_sync_that_settles_its_conflict() {
    // The user also edits the copy in the middle, and types the same text in the
    // note, so that there is no conflict any more.
    for (edited, note) in [(false, "two"), (true, "two"), (true, "one")] {
        let world = World::new();
        let (a, b) = (Arc::new(world.device("a")), Arc::new(world.device("b")));
        a.notes.put("other", "x");
        settle(&[&a, &b]);
        a.notes.put("n", "one");
        a.sync();
        b.notes.put("n", "two");
        b.notes.put("other", "x b");
        *b.notes.unsaid.lock().unwrap() = Some(true);
        a.notes.put("other", "x a");
        let both = (a.clone(), b.clone());
        *b.link.before_write.lock().unwrap() = Some(Box::new(move || {
            both.0.sync();
            let notes = &both.1.notes;
            *notes.unsaid.lock().unwrap() = None;
            if edited {
                let copy = notes.all().into_keys().find(|name| name.contains("n+"));
                notes.put(&copy.unwrap(), "mine");
            }
            notes.put("n", note);
        }));
        assert_eq!(b.sync().failed.len(), 0);
        let c = world.device("c");
        c.sync();
        assert_eq!(c.notes.get("n").unwrap(), note);
        assert_eq!(c.notes.all(), b.notes.all(), "{edited} {note}");
        let texts: Vec<_> = c.notes.all().into_values().collect();
        assert!(texts.contains(&b"one".to_vec()));
        assert_eq!(texts.contains(&b"mine".to_vec()), edited);
    }
}

/// The device stops right after it wrote the copy. In the next sync the app loses that
/// without a word, after it listed it. Once this device has sent its own text, the other one
/// is nowhere else.
#[test]
fn a_copy_that_goes_after_the_list_is_written_again() {
    for is_later in [false, true] {
        lose_the_copy(is_later);
    }
}

/// In the first call of `merge`, or in the one after it, if there is any.
fn lose_the_copy(is_later: bool) {
    for steps in 0.. {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        a.notes.put("whole", "one");
        b.notes.put("whole", "two");
        a.sync();
        let stopped = b.try_sync(&CancelToken::after(steps));
        let copy = b.notes.all().into_keys().find(|name| name != "whole");
        stopped.unwrap_err();
        let Some(copy) = copy else { continue };
        let (notes, gone) = (b.notes.clone(), copy.clone());
        let again = b.notes.clone();
        let lose = move || notes.lose(&gone);
        *b.notes.before_merge.lock().unwrap() = Some(match is_later {
            true => Box::new(move || {
                *again.before_merge.lock().unwrap() = Some(Box::new(lose));
            }),
            false => Box::new(lose),
        });
        // The first sync alone has to do it.
        b.sync();
        let waits = b.notes.before_merge.lock().unwrap().take();
        assert!(is_later || waits.is_none());
        assert_eq!(b.notes.get(&copy).as_deref(), Some("one"));
        assert_eq!(b.notes.get("whole").as_deref(), Some("two"));
        settle(&[&b, &a]);
        assert_eq!(a.notes.all(), b.notes.all());
        assert_eq!(a.notes.all().len(), 2);
        break;
    }
}

#[test]
fn a_merge_that_fails_keeps_both_and_says_why() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "milk");
    settle(&[&a, &b]);
    a.notes.put("n", "bread milk");
    a.sync();
    b.notes.put("n", "eggs milk");
    *b.notes.fails_to_merge.lock().unwrap() = true;
    for _ in 0..2 {
        let report = b.sync();
        assert_eq!(failed(&report), [("n", "no merge today")]);
        assert_eq!(b.notes.get("n").as_deref(), Some("eggs milk"));
    }
    *b.notes.fails_to_merge.lock().unwrap() = false;
    settle(&[&b, &a]);
    assert_eq!(b.notes.get("n").as_deref(), Some("bread eggs milk"));
    assert_eq!(a.notes.all(), b.notes.all());
}

/// The app of b wrote the copy, and stopped before it said so. If the copy went up
/// now, the user of a would see the same text twice, and could delete the copy
/// just before b replaces the note.
#[test]
fn a_copy_waits_until_its_conflict_is_settled() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    a.sync();
    b.notes.put("n", "two");
    *b.notes.unsaid.lock().unwrap() = Some(true);
    assert_eq!(b.sync().uploaded, 0);
    assert_eq!(b.notes.all().len(), 2);
    a.sync();
    assert_eq!(a.notes.all().len(), 1);
    *b.notes.unsaid.lock().unwrap() = None;
    settle(&[&b, &a]);
    let texts: Vec<_> = a.notes.all().into_values().collect();
    assert_eq!(texts, [b"two", b"one"]);
}

/// A copy goes up too early, because b stopped after it wrote the copy, and then
/// could not read its note. The user of a deletes the copy.
#[test]
fn a_deleted_copy_does_not_take_the_other_side_with_it() {
    for (loses_state, stops) in [(false, false), (true, false), (false, true)] {
        let world = World::new();
        let (a, mut b) = (world.device("a"), world.device("b"));
        a.notes.put("n", "one");
        a.sync();
        b.notes.put("n", "two");
        *b.notes.unsaid.lock().unwrap() = Some(true);
        b.sync();
        *b.notes.unsaid.lock().unwrap() = None;
        *b.notes.unreadable.lock().unwrap() = Some("n".into());
        assert_eq!(b.sync().uploaded, 1);
        *b.notes.unreadable.lock().unwrap() = None;
        if stops {
            *b.notes.stops_at.lock().unwrap() = Some(1);
            assert!(b.try_sync(&CancelToken::new()).is_err());
            *b.notes.stops_at.lock().unwrap() = None;
        }
        a.sync();
        let copy = a.notes.all().into_keys().last().unwrap();
        assert_eq!(a.notes.delete(&copy).unwrap(), b"one");
        a.sync();
        assert_eq!(a.notes.get("n").unwrap(), "one");
        if loses_state {
            b.lose_state();
        }
        settle(&[&b, &a, &b, &a]);
        let texts: Vec<_> = a.notes.all().into_values().collect();
        // Gap G17: b had settled the conflict before it heard of the deletion.
        let expected: &[&[u8]] = if stops { &[b"two"] } else { &[b"two", b"one"] };
        assert_eq!(texts, expected, "{loses_state} {stops}");
        assert_eq!(a.notes.all(), b.notes.all());
    }
}

/// The first names were taken, so the copy has a later one. Then b stops, and the
/// user deletes what had the first names.
#[test]
fn a_copy_with_a_later_name_is_found_again() {
    for (taken, steps) in [1, 4, 9]
        .into_iter()
        .flat_map(|it| (0..15).map(move |at| (it, at)))
    {
        let world = World::new();
        let (a, mut b) = (world.device("a"), world.device("b"));
        a.notes.put("n", "one");
        a.sync();
        b.notes.put("n", "two");
        (0..taken).for_each(|at| b.notes.put(&format!("n+{at}"), "mine"));
        let _ = b.try_sync(&CancelToken::after(steps));
        b.restart();
        (0..taken).for_each(|at| drop(b.notes.delete(&format!("n+{at}"))));
        settle(&[&b, &a]);
        let texts: Vec<_> = a.notes.all().into_values().collect();
        assert_eq!(texts, [b"two", b"one"], "{taken} {steps}");
        assert_eq!(a.notes.all(), b.notes.all());
    }
}

/// The user edits the first copy, so there is a second one. Then b stops, and the
/// user deletes the first.
#[test]
fn a_copy_that_is_there_comes_before_a_deleted_one() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    a.sync();
    b.notes.put("n", "two");
    *b.notes.unsaid.lock().unwrap() = Some(true);
    b.sync();
    *b.notes.unsaid.lock().unwrap() = None;
    *b.notes.unreadable.lock().unwrap() = Some("n".into());
    assert_eq!(b.sync().uploaded, 1);
    b.notes.put("n+0", "mine");
    *b.notes.unreadable.lock().unwrap() = None;
    *b.notes.unsaid.lock().unwrap() = Some(true);
    *b.notes.stops_at.lock().unwrap() = Some(1);
    assert!(b.try_sync(&CancelToken::new()).is_err());
    *b.notes.unsaid.lock().unwrap() = None;
    *b.notes.stops_at.lock().unwrap() = None;
    assert_eq!(b.notes.get("n+1").unwrap(), "one");
    b.notes.delete("n+0");
    settle(&[&b, &a]);
    let names: Vec<_> = a.notes.all().into_keys().collect();
    assert_eq!(names, ["n", "n+1"]);
    assert_eq!(a.notes.all(), b.notes.all());
}

/// The same, and the copy was sent. Then the app loses it, so nothing is there under
/// any of the names.
#[test]
fn a_lost_copy_with_a_later_name_is_not_made_twice() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    a.sync();
    b.notes.put("n", "two");
    b.notes.put("n+0", "mine");
    *b.notes.unsaid.lock().unwrap() = Some(true);
    b.sync();
    *b.notes.unsaid.lock().unwrap() = None;
    *b.notes.unreadable.lock().unwrap() = Some("n".into());
    b.sync();
    b.notes.delete("n+0");
    b.sync();
    *b.notes.unreadable.lock().unwrap() = None;
    b.notes.lose("n+1");
    settle(&[&b, &a]);
    let names: Vec<_> = a.notes.all().into_keys().collect();
    assert_eq!(names, ["n", "n+1"]);
    assert_eq!(a.notes.all(), b.notes.all());
}

/// Another device has used the name, and b gets that record in the same sync.
#[test]
fn a_copy_leaves_a_name_that_is_on_its_way() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    a.sync();
    a.notes.put("n+0", "mine");
    a.sync();
    b.notes.put("n", "two");
    settle(&[&b, &a]);
    let names: Vec<_> = b.notes.all().into_keys().collect();
    assert_eq!(names, ["n", "n+0", "n+1"]);
    assert_eq!(b.notes.get("n+0").unwrap(), "mine");
    assert_eq!(a.notes.all(), b.notes.all());
}

/// An app gives a copy the name of its note, because it cannot read one of them.
#[test]
fn a_copy_with_the_name_of_its_note_is_a_failure() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    *b.notes.copy_name.lock().unwrap() = Some("n".into());
    a.notes.put("n", "from a");
    a.sync();
    b.notes.put("n", "from b");
    for _ in 0..2 {
        assert_eq!(b.sync().failed.len(), 1);
        assert_eq!(b.notes.get("n").unwrap(), "from b");
    }
    a.sync();
    assert_eq!(a.notes.get("n").unwrap(), "from a");
}

/// An app that makes the name from something else than the number.
#[test]
fn a_copy_never_replaces_a_record_with_its_name() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    *b.notes.copy_name.lock().unwrap() = Some("copy".into());
    b.notes.put("copy", "mine");
    a.notes.put("n", "from a");
    a.sync();
    b.notes.put("n", "from b");
    let taken = "the name for the copy is taken";
    assert_eq!(failed(&b.sync()), [("copy", taken)]);
    assert_eq!(b.notes.get("copy").unwrap(), "mine");
    assert_eq!(b.notes.get("n").unwrap(), "from b");
    *b.notes.copy_name.lock().unwrap() = None;
    settle(&[&b, &a]);
    assert_eq!(b.notes.all().len(), 3);
    assert_eq!(a.notes.all(), b.notes.all());
}

/// The app of a has lost the record, and nobody deleted what a had written.
#[test]
fn a_record_that_an_app_lost_does_not_delete_a_restored_edit() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let first = world.server.backup();
    a.notes.put("n", "one two");
    settle(&[&a, &c]);
    let edited = world.server.backup();
    world.server.restore(first);
    b.notes.delete("n");
    b.sync();
    a.notes.lose("n");
    a.sync();
    world.server.restore(edited);
    settle(&[&a, &c, &b]);
    for device in [&a, &b, &c] {
        assert_eq!(device.sync().uploaded, 0);
        assert_eq!(device.notes.get("n").unwrap(), "one two");
    }
}

/// The state file of c has the last copy of what a wrote.
#[test]
fn a_restored_deletion_does_not_take_the_last_copy_of_an_edit() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let first = world.server.backup();
    a.notes.put("n", "one two");
    a.sync();
    let edited = world.server.backup();
    world.server.restore(first);
    b.notes.delete("n");
    settle(&[&b, &c]);
    let deleted = world.server.backup();
    world.server.restore(edited);
    c.sync();
    assert_eq!(c.notes.get("n").unwrap(), "one two");
    c.notes.lose("n");
    world.server.restore(deleted);
    settle(&[&c, &b]);
    for device in [&b, &c] {
        assert_eq!(device.sync().uploaded, 0);
        assert_eq!(device.notes.get("n").unwrap(), "one two");
    }
}

/// b deleted the same text that a had written, and c only heard of it.
#[test]
fn a_deletion_that_came_from_another_device_stays_after_a_restore() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let first = world.server.backup();
    a.notes.put("n", "two");
    settle(&[&a, &c]);
    let edited = world.server.backup();
    world.server.restore(first);
    b.notes.put("n", "two");
    b.sync();
    b.notes.delete("n");
    settle(&[&b, &c]);
    assert_eq!(c.notes.get("n"), None);
    world.server.restore(edited);
    settle(&[&c, &b, &a]);
    for device in [&a, &b, &c] {
        assert_eq!(device.sync().uploaded, 0);
        assert_eq!(device.notes.get("n"), None);
    }
}

/// a knows more than the version that it holds, but nothing about the row that
/// the restore brought back.
#[test]
fn a_repair_after_an_old_conflict_does_not_undo_a_deletion() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let first = world.server.backup();
    a.notes.put("n", "one two");
    settle(&[&a, &c]);
    world.server.restore(first.clone());
    b.notes.put("n", "one two");
    settle(&[&b, &a, &c]);
    c.notes.delete("n");
    c.sync();
    world.server.restore(first);
    settle(&[&a, &c, &b]);
    for device in [&a, &b, &c] {
        assert_eq!(device.sync().uploaded, 0);
        assert_eq!(device.notes.get("n"), None);
    }
}

/// B deleted a record, and an edit of a won. When the app of b loses the file
/// after that, it is no deletion, because the app forgot the old one.
#[test]
fn a_record_that_came_back_is_not_deleted_by_an_old_name() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    a.notes.put("n", "one two");
    a.sync();
    b.notes.delete("n");
    b.sync();
    assert_eq!(b.notes.get("n").unwrap(), "one two");
    b.notes.lose("n");
    settle(&[&b, &a]);
    for device in [&a, &b] {
        assert_eq!(device.notes.get("n").unwrap(), "one two");
    }
}

/// The gap that is called G10 in the threat model: a wrote "two", the restore
/// takes it from the server, b deletes the record, and the app of a loses its
/// file before the edit is on the server again.
#[test]
fn an_edit_is_lost_when_an_app_loses_its_file_after_a_restore() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let first = world.server.backup();
    a.notes.put("n", "one two");
    a.sync();
    world.server.restore(first);
    b.notes.delete("n");
    b.sync();
    a.notes.lose("n");
    settle(&[&a, &b]);
    assert_eq!(a.notes.get("n"), None);

    // Or the sync stops first, up to the step that records the deletion. Once
    // the edit waits to go up, it is safe.
    let lost: Vec<i64> = (0..14)
        .filter(|steps| {
            let world = World::new();
            let (a, b) = (world.device("a"), world.device("b"));
            a.notes.put("n", "one");
            settle(&[&a, &b]);
            let first = world.server.backup();
            a.notes.put("n", "one two");
            a.sync();
            world.server.restore(first);
            b.notes.delete("n");
            b.sync();
            let _ = a.try_sync(&CancelToken::after(*steps));
            a.notes.lose("n");
            settle(&[&a, &b]);
            b.notes.get("n").is_none()
        })
        .collect();
    assert_eq!(lost, [0, 1, 2, 3, 4, 5]);
}

/// The backup is one that the sender had confirmed, and somebody puts it back
/// without the command. The sender had written the same content twice, so the
/// deletion has only seen one of the two versions.
#[test]
fn an_old_backup_does_not_give_a_withdrawn_record_to_a_receiver() {
    // The sender deletes the record or replaces it, and the receiver's app can
    // have one of its own.
    for (replaced, own) in [(false, false), (true, false), (false, true)] {
        let world = World::new();
        let mut a = world.device_with("a", "notes", Direction::SendOnly, 100);
        let b = world.device_with("b", "notes", Direction::ReceiveOnly, 100);
        a.notes.put("other", "x");
        settle(&[&a, &b]);
        let empty = world.server.backup();
        a.notes.put("n", "password");
        settle(&[&a, &b]);
        let full = world.server.backup();
        world.server.restore(empty);
        a.lose_state();
        settle(&[&a, &b]);
        assert_eq!(b.notes.get("n").unwrap(), "password");
        if replaced {
            a.notes.put("n", "replacement");
        } else {
            a.notes.delete("n");
        }
        settle(&[&a, &b]);
        if own {
            b.notes.put("n", "own");
        }
        world.server.restore_and_forget_the_command(full);
        b.sync();
        assert_ne!(
            b.notes.get("n").as_deref(),
            Some("password"),
            "{replaced} {own}"
        );
    }
}

/// Another device moved the counter past the cursor of a, so only the last
/// batch tells a that the server went back.
#[test]
fn a_restore_without_the_command_is_noticed_by_the_last_batch() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("n", "one two");
    a.sync();
    world.server.restore_and_forget_the_command(backup);
    for name in ["x", "y", "z"] {
        b.notes.put(name, "new");
        b.sync();
    }
    settle(&[&a, &b]);
    for device in [&a, &b] {
        assert_eq!(device.notes.get("n").unwrap(), "one two");
        // No copy of the old "one", because a knows that it had seen it.
        assert_eq!(device.notes.all().len(), 4);
    }
    a.notes.put("n", "one two three");
    settle(&[&a, &b]);
    assert_eq!(b.notes.get("n").unwrap(), "one two three");
}

/// The revisions of b pass the one that a lost, in the same generation.
#[test]
fn a_restore_without_the_command_keeps_both_lines_of_edits() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("n", "one two");
    a.sync();
    world.server.restore_and_forget_the_command(backup);
    for content in ["one x", "one x y", "one x y z"] {
        b.notes.put("n", content);
        b.sync();
    }
    settle(&[&a, &b]);
    assert_eq!(a.notes.all(), b.notes.all());
    let all: BTreeSet<_> = a.notes.all().values().flat_map(|c| words(c)).collect();
    for word in ["two", "x", "y", "z"] {
        assert!(all.contains(word), "{word} is missing in {all:?}");
    }
}

#[test]
fn a_copy_whose_name_the_user_takes_gets_another_name() {
    let mut taken = 0;
    for steps in 0..15 {
        let world = World::new();
        let (mut a, b) = (world.device("a"), world.device("b"));
        a.notes.put("whole", "one");
        settle(&[&a, &b]);
        a.notes.put("whole", "from a");
        b.notes.put("whole", "from b");
        b.sync();
        // a stops at some point after it decides to make a copy.
        let _ = a.try_sync(&CancelToken::after(steps));
        a.restart();
        let proposed = a.notes.proposals.lock().unwrap().first().cloned();
        let Some(proposed) = proposed else { continue };
        if a.notes.get(&proposed.copy).is_some() {
            continue;
        }
        taken += 1;
        a.notes.put(&proposed.copy, "mine");
        settle(&[&a, &b]);
        for device in [&a, &b] {
            let all = device.notes.all();
            assert_eq!(device.notes.get(&proposed.copy).unwrap(), "mine");
            assert!(all.values().any(|content| content == b"from b"), "{all:?}");
            assert_eq!(device.notes.get("whole").unwrap(), "from a");
        }
    }
    assert!(taken >= 1);
}

/// An app cannot know every name that was deleted, so it proposes one again.
#[test]
fn a_copy_can_take_the_name_of_a_deleted_one() {
    for deleted_by_a in [false, true] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        *b.notes.copy_name.lock().unwrap() = Some("copy".into());
        a.notes.put("whole", "one");
        settle(&[&a, &b]);
        for word in ["two", "three"] {
            a.notes.put("whole", word);
            b.notes.put("whole", &format!("not {word}"));
            a.sync();
            let report = b.sync().0;
            assert_eq!(
                (failed(&report), names(&report.conflict_copies)),
                (vec![], vec!["copy"])
            );
            settle(&[&a, &b]);
            for device in [&a, &b] {
                assert_eq!(device.notes.get("whole").unwrap(), format!("not {word}"));
                assert_eq!(device.notes.get("copy").unwrap(), word);
            }
            let by = if deleted_by_a { &a } else { &b };
            by.notes.delete("copy").unwrap();
            settle(&[&a, &b]);
            assert_eq!(a.notes.get("copy").or(b.notes.get("copy")), None);
        }
    }
}

/// The device stops after it chose a name for the copy. The user takes the name
/// and that is sent, while the conflict waits. Then the app loses the file.
#[test]
fn a_copy_does_not_replace_a_lost_record_that_took_its_name() {
    let mut taken = 0;
    for steps in 0..15 {
        let world = World::new();
        let (a, mut b) = (world.device("a"), world.device("b"));
        a.notes.put("whole", "one");
        settle(&[&a, &b]);
        a.notes.put("whole", "from a");
        b.notes.put("whole", "from b");
        a.sync();
        let _ = b.try_sync(&CancelToken::after(steps));
        b.restart();
        let proposed = b.notes.proposals.lock().unwrap().first().cloned();
        let Some(proposed) = proposed else { continue };
        if b.notes.get(&proposed.copy).is_some() {
            continue;
        }
        taken += 1;
        b.notes.put(&proposed.copy, "mine");
        *b.notes.unreadable.lock().unwrap() = Some("whole".into());
        b.sync();
        *b.notes.unreadable.lock().unwrap() = None;
        b.notes.lose(&proposed.copy);
        settle(&[&b, &a]);
        for device in [&a, &b] {
            let all = device.notes.all();
            assert_eq!(device.notes.get(&proposed.copy).unwrap(), "mine");
            assert!(all.values().any(|content| content == b"from a"), "{all:?}");
            assert_eq!(device.notes.get("whole").unwrap(), "from b");
        }
    }
    assert!(taken >= 1);
}

/// The app writes the copy and stops before it says so. The copy is sent while the
/// app cannot read the note, and then the app loses it.
#[test]
fn a_lost_copy_is_not_made_twice() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "from a");
    a.sync();
    b.notes.put("n", "from b");
    *b.notes.unsaid.lock().unwrap() = Some(true);
    b.sync();
    *b.notes.unsaid.lock().unwrap() = None;
    *b.notes.unreadable.lock().unwrap() = Some("n".into());
    assert_eq!(b.sync().uploaded, 1);
    *b.notes.unreadable.lock().unwrap() = None;
    let copy = b.notes.all().into_keys().last().unwrap();
    b.notes.lose(&copy);
    settle(&[&b, &a]);
    let names: Vec<_> = b.notes.all().into_keys().collect();
    assert_eq!(names, ["n", &copy]);
    assert_eq!(a.notes.all(), b.notes.all());
}

/// More deletions come in the middle of a sync that has a yes for some.
#[test]
fn a_yes_is_used_up_within_one_sync() {
    let world = World::new();
    let a = Arc::new(world.device("a"));
    let b = world.device_with("b", "notes", Direction::Both, 1);
    for index in 0..9 {
        a.notes.put(&format!("n{index}"), "x");
    }
    settle(&[&a, &b]);
    let delete = |a: &Device, from: usize| {
        for index in from..from + 3 {
            a.notes.delete(&format!("n{index}"));
        }
    };
    delete(&a, 0);
    a.sync();
    let paused = b.sync().0.paused;
    // The window of an app holds it as a text.
    let text = serde_json::to_string(&paused[0]).unwrap();
    let paused = serde_json::from_str(&text).unwrap();
    b.bellhop.approve_deletes(&paused).unwrap();
    b.notes.put("n8", "x and b");
    let other = a.clone();
    *b.link.before_write.lock().unwrap() = Some(Box::new(move || {
        delete(&other, 3);
        // b has to start again, because its base is old.
        other.notes.put("n8", "x and a");
        other.sync();
    }));
    let report = b.sync();
    assert_eq!(b.notes.get("n8").unwrap(), "a and b x");
    assert_eq!((report.paused.len(), report.paused[0].count), (1, 3));
    assert_eq!(b.notes.all().len(), 6);
}

/// The records come back and go once more, all in the middle of one sync. Some can also be back
/// before it, so that the rest needs no yes.
#[test]
fn a_yes_is_none_for_the_same_records_later_in_one_sync() {
    for back_before in [&[][..], &["n1", "n2"], &["n2"], &["n0", "n1", "n2"]] {
        the_same_records_go_twice(back_before);
    }
}

fn the_same_records_go_twice(back_before: &[&str]) {
    let world = World::new();
    let a = Arc::new(world.device("a"));
    let b = world.device_with("b", "notes", Direction::Both, 1);
    let change = |a: &Device, content: Option<&str>, other: &str| {
        for name in ["n0", "n1", "n2"] {
            match content {
                Some(content) => a.notes.put(name, content),
                None => drop(a.notes.delete(name)),
            }
        }
        // b has to start again when it sends its own edit.
        a.notes.put("n8", other);
        a.sync();
    };
    for index in 3..8 {
        a.notes.put(&format!("n{index}"), "x");
    }
    change(&a, Some("x"), "x");
    b.sync();
    change(&a, None, "x");
    let paused = b.sync().0.paused;
    b.bellhop.approve_deletes(&paused[0]).unwrap();
    back_before
        .iter()
        .for_each(|name| a.notes.put(name, "back"));
    a.sync();
    b.notes.put("n8", "x and b");
    let (one, two, link) = (a.clone(), a, b.link.clone());
    *b.link.before_write.lock().unwrap() = Some(Box::new(move || {
        change(&one, Some("new"), "x one");
        *link.before_write.lock().unwrap() = Some(Box::new(move || change(&two, None, "x two")));
    }));
    let report = b.sync();
    assert_eq!((report.paused.len(), report.paused[0].count), (1, 3));
    assert_eq!(b.notes.get("n0").unwrap(), "new");
}

/// Your user makes the records again after the yes has deleted them, and another device deletes
/// them once more. In between, this sync gets no other row that would end the yes.
#[test]
fn a_yes_is_none_for_records_that_your_user_made_again() {
    let mut limits = MemoryLimits::default();
    limits.request.batch_writes = 1;
    let world = World::seeded_with(&mut Rng::new(1), limits);
    let a = world.device("a");
    let b = world.device_with("b", "notes", Direction::Both, 1);
    let names = ["n0", "n1", "n2"];
    (names.iter().chain(&["n3", "n4", "n5"])).for_each(|name| a.notes.put(name, "x"));
    settle(&[&a, &b]);
    names.iter().for_each(|name| drop(a.notes.delete(name)));
    a.sync();
    let paused = b.sync().0.paused;
    b.bellhop.approve_deletes(&paused[0]).unwrap();
    b.notes.put("m", "x");

    // Each change of the keys refuses the write under way, and the sync starts again.
    let change_keys = |name: &'static str| {
        let owner = world.owner.clone();
        move || {
            let id = owner.devices().unwrap()[0].id;
            owner.rename_device(id, name, &CancelToken::new()).unwrap();
        }
    };
    let (notes, first, second) = (b.notes.clone(), change_keys("one"), change_keys("two"));
    let delete_again = move || {
        a.sync();
        names.iter().for_each(|name| drop(a.notes.delete(name)));
        a.sync();
        second();
    };
    let make_again = move || {
        names.iter().for_each(|name| notes.put(name, "new"));
        first();
    };
    // The first write is "m". Then come "m" and the three in any order, so the last one of these
    // four finds at least two of the three at the server.
    let nothing = || Box::new(|| ()) as common::Hook;
    let (first, last) = (Box::new(make_again), Box::new(delete_again));
    let acts: Vec<common::Hook> = vec![first, nothing(), nothing(), nothing(), last];
    before_writes(&b.link, acts.into_iter());
    let report = b.sync();
    assert_eq!(report.paused.len(), 1);
    assert!(report.paused[0].count >= 2);
    assert!(names.iter().all(|name| b.notes.get(name).unwrap() == "new"));
}

/// Does the next one of these before each write.
fn before_writes(link: &Arc<common::Link>, mut acts: std::vec::IntoIter<common::Hook>) {
    let next = link.clone();
    *link.before_write.lock().unwrap() = acts.next().map(|act| {
        let hook: common::Hook = Box::new(move || {
            act();
            before_writes(&next, acts);
        });
        hook
    });
}

/// An app may keep the name of a deleted record for longer than it is gone.
#[test]
fn a_record_that_is_there_is_not_deleted() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    a.notes.deleted.lock().unwrap().insert("n".into());
    settle(&[&a, &b]);
    assert_eq!(b.notes.get("n").unwrap(), "one");
}

/// `docs/app.md` names these numbers, because a look can cost an app much.
#[test]
fn a_sync_looks_through_the_app_once_or_twice() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    let looks = |device: &Device| {
        *device.notes.looks.lock().unwrap() = 0;
        device.sync();
        *device.notes.looks.lock().unwrap()
    };
    a.notes.put("n", "one");
    assert_eq!([looks(&a), looks(&a), looks(&b), looks(&b)], [1, 1, 2, 1]);
}

#[test]
fn a_lost_reply_costs_no_copy() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("whole", "one");
    a.sync_and_fail(&LOSE_WRITE_REPLY);
    b.sync();
    b.notes.put("whole", "two");
    settle(&[&b, &a]);
    for device in [&a, &b] {
        assert_eq!(device.notes.get("whole").unwrap(), "two");
        assert_eq!(device.notes.all().len(), 1);
    }
}

/// Another edit got the number of the version that a knew. Neither a's last
/// batch nor the server's counter shows that the server went back.
#[test]
fn a_restore_without_the_command_that_only_one_record_shows_is_noticed() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    b.notes.put("n", "one two");
    b.sync();
    a.sync();
    world.server.restore_and_forget_the_command(backup);
    c.notes.put("n", "one three");
    c.sync();
    a.notes.put("n", "one two four");
    settle(&[&a, &c]);
    let all = words(a.notes.get("n").unwrap().as_bytes());
    for word in ["one", "two", "three", "four"] {
        let copies = a.notes.all();
        let kept = copies.values().any(|content| words(content).contains(word));
        assert!(kept, "{word} is gone: {all:?}");
    }
    assert_eq!(a.notes.all(), c.notes.all());
}

#[test]
fn a_yes_to_deletions_counts_once_and_for_one_direction() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::Both, 1);
    let b = world.device_with("b", "notes", Direction::Both, 100);
    for index in 0..9 {
        a.notes.put(&format!("n{index}"), "x");
    }
    settle(&[&a, &b]);
    for index in 0..3 {
        a.notes.delete(&format!("n{index}"));
        b.notes.delete(&format!("n{}", index + 3));
    }
    let paused = a.sync().0.paused;
    assert_eq!(paused.len(), 1);
    a.bellhop.approve_deletes(&paused[0]).unwrap();
    b.sync();
    // The deletions of b arrive together with the yes to those of a.
    let report = a.sync();
    assert_eq!(report.paused.len(), 1);
    assert!(!report.paused[0].outgoing);
    assert_eq!(a.notes.all().len(), 6);
    assert_eq!(b.sync().applied, 3);
    a.bellhop.approve_deletes(&report.paused[0]).unwrap();
    a.sync();
    assert_eq!(a.notes.all(), b.notes.all());
    assert_eq!(a.notes.all().len(), 3);
}

/// Answers that a broken or hostile server could give.
#[test]
fn a_server_that_leads_nowhere_is_an_error() {
    type Change = fn(&mut serde_json::Value);
    let changes: [(&str, Change); 4] = [
        ("changes", |page| page["value"]["more"] = true.into()),
        ("changes", |page| page["value"]["next"] = 1000.into()),
        ("changes", |page| page["value"]["next"] = 0.into()),
        ("device", |state| {
            state["value"]["limits"]["batch_writes"] = 0.into()
        }),
    ];
    for (kind, change) in changes {
        let world = World::new();
        let a = world.device("a");
        a.notes.put("n", "one");
        a.sync();
        *a.link.change.lock().unwrap() = Some((kind, change));
        let result = a.try_sync(&CancelToken::new());
        assert!(matches!(result, Err(Cause::BadAnswer)), "{result:?}");
    }
}

#[test]
fn a_request_that_arrives_after_the_next_batch_changes_nothing() {
    let world = World::new();
    let mut a = world.device("a");
    let b = world.device("b");
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    a.notes.put("n", "one two");
    a.sync_and_fail(&DELAY_WRITE);
    a.lose_state();
    a.notes.put("n", "one");
    a.sync();
    // The next batch arrives, and a does not learn of it.
    a.notes.put("n", "one three");
    a.sync_and_fail(&LOSE_WRITE_REPLY);
    b.sync();
    b.notes.put("n", "one three four");
    b.sync();
    b.notes.put("n", "one");
    b.sync();
    // Now the first one arrives. It must not replace the results of the
    // second, or a would take "three" for an edit that still waits.
    let before = world.row("n");
    a.link.deliver_late();
    assert_eq!(world.row("n"), before);
    settle(&[&a, &b]);
    assert_eq!(a.notes.get("n").unwrap(), "one");
    assert_eq!(a.notes.all(), b.notes.all());
}

#[test]
fn a_state_file_lost_right_after_the_first_upload_makes_no_copy() {
    let world = World::new();
    let mut a = world.device("a");
    let b = world.device("b");
    a.notes.put("n", "one");
    a.sync();
    a.lose_state();
    let report = a.sync();
    assert_eq!((report.uploaded, report.conflict_copies.len()), (0, 0));
    settle(&[&a, &b]);
    assert_eq!(b.notes.all().len(), 1);
}

#[test]
fn a_deletion_leaves_no_old_ciphertext_on_the_server() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "secret");
    settle(&[&a, &b]);
    let first = world.row("n").ciphertext;
    b.notes.put("n", "secret two");
    b.sync();
    let second = world.row("n").ciphertext;
    // a merges b's edit, and writes on top of it.
    a.notes.put("n", "secret three");
    a.sync();
    let third = world.row("n").ciphertext;
    settle(&[&b, &a]);
    a.notes.delete("n");
    a.sync();
    assert!(world.row("n").deleted);
    for ciphertext in [first, second, third] {
        assert!(!world.server.holds(&ciphertext.0));
    }
    b.sync();
    assert_eq!(b.notes.get("n"), None);
}

#[test]
fn a_lost_state_file_deletes_only_an_unchanged_copy() {
    let world = World::new();
    let a = world.device("a");
    let mut b = world.device("b");
    a.notes.put("same", "one");
    a.notes.put("edited", "one");
    settle(&[&a, &b]);
    a.notes.delete("same");
    a.notes.delete("edited");
    a.sync();
    b.notes.put("edited", "one two");
    b.lose_state();
    let report = b.sync();
    assert_eq!(names(&report.kept), ["edited"]);
    settle(&[&a, &b]);
    for device in [&a, &b] {
        assert_eq!(device.notes.get("same"), None);
        assert_eq!(device.notes.get("edited").unwrap(), "one two");
    }
}

#[test]
fn a_crash_at_any_step_of_a_conflict_makes_one_copy() {
    let mut finished = false;
    for steps in 0..40 {
        let world = World::new();
        let a = world.device("a");
        let mut b = world.device("b");
        a.notes.put("whole", "one");
        settle(&[&a, &b]);
        a.notes.put("whole", "two");
        a.sync();
        b.notes.put("whole", "three");
        match b.try_sync(&CancelToken::after(steps)) {
            Err(Cause::Cancelled) => {}
            Ok(_) => finished = true,
            Err(error) => panic!("{error}"),
        }
        b.restart();
        settle(&[&b, &a]);
        let contents: Vec<_> = a.notes.all().into_values().collect();
        assert_eq!(
            contents,
            [b"three".to_vec(), b"two".to_vec()],
            "{steps} steps"
        );
        assert_eq!(a.notes.all(), b.notes.all());
    }
    assert!(finished, "the sync has more steps than this test tries");
}

/// The older version comes between the crash and the second look at the row.
#[test]
fn a_restore_after_a_crash_does_not_make_the_copy_twice() {
    for step in 0..12 {
        let world = World::new();
        let (mut a, b) = (world.device("a"), world.device("b"));
        a.notes.put("whole", "one");
        settle(&[&a, &b]);
        let backup = world.server.backup();
        b.notes.put("whole", "from b");
        b.sync();
        a.notes.put("whole", "from a");
        let _ = a.try_sync(&CancelToken::after(step));
        a.restart();
        world.server.restore(backup);
        a.sync_and_fail(&[Fault::None, Fault::None, Fault::LostRequest]);
        settle(&[&b, &a, &b]);
        assert_eq!(a.notes.all().len(), 2, "after step {step}");
        assert_eq!(a.notes.all(), b.notes.all());
    }
}

#[test]
fn an_edit_made_while_a_change_is_applied_is_merged() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    a.notes.put("n", "one two");
    a.sync();
    *b.notes.edit_before_apply.lock().unwrap() = Some(("n".into(), "three".into()));
    settle(&[&b, &a]);
    assert_eq!(a.notes.get("n").unwrap(), "one three two");
    assert_eq!(a.notes.all(), b.notes.all());
}

#[test]
fn many_deletions_wait_for_a_yes_in_both_directions() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::Both, 3);
    let b = world.device_with("b", "notes", Direction::Both, 3);
    for index in 0..10 {
        a.notes.put(&format!("n{index}"), "x");
    }
    settle(&[&a, &b]);
    for index in 0..5 {
        a.notes.delete(&format!("n{index}"));
    }
    a.notes.put("n9", "x y");
    let asks = |report: &Report| {
        let [paused] = &report.paused[..] else {
            panic!("{:?}", report.paused);
        };
        assert_eq!((&*paused.collection, paused.count), ("notes", 5));
        paused.clone()
    };
    let out = asks(&a.sync());
    assert!(out.outgoing);
    b.sync();
    assert_eq!(b.notes.get("n9").unwrap(), "x y");
    assert_eq!(b.notes.all().len(), 10);

    // It is the same after a way through a window as JSON.
    let out = serde_json::from_str(&serde_json::to_string(&out).unwrap()).unwrap();
    a.bellhop.approve_deletes(&out).unwrap();
    assert_eq!(a.sync().paused, []);
    let here = asks(&b.sync());
    assert!(!here.outgoing);
    assert_eq!(b.notes.all().len(), 10);
    b.bellhop.approve_deletes(&here).unwrap();
    assert_eq!(b.sync().paused, []);
    assert_eq!(b.notes.all().len(), 5);
}

/// The question of an older account can still be on the screen when the next one is there.
#[test]
fn a_yes_to_an_older_account_deletes_nothing_in_the_next_one() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::Both, 3);
    for index in 0..10 {
        a.notes.put(&format!("n{index}"), "x");
    }
    a.sync();
    for index in 0..5 {
        a.notes.delete(&format!("n{index}"));
    }
    let paused = a.sync().0.paused;
    assert_eq!(paused.len(), 1);

    let next = World::new();
    let b = next.device_with("b", "notes", Direction::Both, 3);
    for index in 0..10 {
        b.notes.put(&format!("n{index}"), "x");
    }
    b.sync();
    let yes = b.bellhop.approve_deletes(&paused[0]);
    assert!(matches!(yes.why(), Err(Cause::Left)));
    for index in 0..4 {
        b.notes.delete(&format!("n{index}"));
    }
    assert_eq!(b.sync().paused.len(), 1);
}

/// The same user, the same device and the same number.
#[test]
fn a_yes_to_the_account_before_is_none_for_the_same_question_of_the_next_one() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::Both, 3);
    for index in 0..10 {
        a.notes.put(&format!("n{index}"), "x");
    }
    a.sync();
    for index in 0..5 {
        a.notes.delete(&format!("n{index}"));
    }
    let paused = a.sync().0.paused;
    a.bellhop.disconnect().unwrap();

    a.join(&world.owner).unwrap();
    a.sync();
    for index in 0..5 {
        a.notes.delete(&format!("n{index}"));
    }
    let now = a.sync().0.paused;
    assert_eq!((now.len(), now[0].count), (1, paused[0].count));
    let yes = a.bellhop.approve_deletes(&paused[0]);
    assert!(matches!(yes.why(), Err(Cause::Left)));
    assert_eq!(a.sync().0.paused, now);
}

/// The answer comes while a sync finds out that nobody has to be asked any more. Later the same
/// records go, or only some of them.
#[test]
fn a_yes_that_comes_too_late_is_none_for_later_deletions() {
    [4, 5].into_iter().for_each(a_yes_comes_too_late);
}

fn a_yes_comes_too_late(later: usize) {
    let world = World::new();
    let a = Arc::new(world.device_with("a", "notes", Direction::Both, 3));
    for index in 0..10 {
        a.notes.put(&format!("n{index}"), "x");
    }
    a.sync();
    let delete = |count| {
        for index in 0..count {
            a.notes.delete(&format!("n{index}"));
        }
    };
    delete(5);
    let paused = a.sync().0.paused;
    for index in 0..5 {
        a.notes.put(&format!("n{index}"), "x");
    }
    let other = a.clone();
    let late = move || other.bellhop.approve_deletes(&paused[0]).unwrap();
    *a.link.before_state.lock().unwrap() = Some(Box::new(late));
    assert_eq!(a.sync().paused, []);
    delete(later);
    assert_eq!(a.sync().paused.len(), 1);
}

#[test]
fn a_missing_row_or_file_deletes_nothing() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    // The server hides the row, and then b edits the record.
    world.server.tamper(world.keys.account, Vec::clear);
    b.notes.put("n", "one two");
    settle(&[&b, &a]);
    assert_eq!(a.notes.get("n").unwrap(), "one two");
    // The app cannot see the file, and nobody deleted it.
    a.notes.records.lock().unwrap().clear();
    settle(&[&a, &b]);
    assert_eq!(b.notes.get("n").unwrap(), "one two");
    assert_eq!(a.notes.get("n").unwrap(), "one two");
}

#[test]
fn a_receiver_waits_for_the_sender_and_never_uploads() {
    let world = World::new();
    let mac = world.device_with("mac", "accounts", Direction::SendOnly, 1000);
    let mut phone = world.device_with("phone", "accounts", Direction::ReceiveOnly, 1000);
    assert_eq!(phone.sync().waiting, ["accounts"]);
    mac.notes.put("mail", "password");
    mac.notes.put("work", "other");
    mac.sync();
    assert!(phone.sync().waiting.is_empty());
    assert_eq!(phone.notes.all(), mac.notes.all());

    // The phone's own changes never leave it, and the server's copy wins.
    phone.notes.put("mail", "changed on the phone");
    phone.notes.put("extra", "only here");
    mac.notes.put("mail", "new password");
    mac.sync();
    assert_eq!(phone.sync().uploaded, 0);
    assert_eq!(phone.notes.get("mail").unwrap(), "new password");
    mac.sync();
    assert_eq!(mac.notes.get("extra"), None);

    phone.notes.put("mail", "changed again");
    mac.notes.records.lock().unwrap().remove("mail");
    mac.sync();
    phone.lose_state();
    assert_eq!(phone.sync().uploaded, 0);
    assert_eq!(phone.notes.get("mail"), None);
}

#[test]
fn a_withdrawn_password_does_not_come_back_after_a_restore() {
    for (phone_saw_it, state_is_lost) in
        [(true, true), (true, false), (false, true), (false, false)]
    {
        let world = World::new();
        let mac = world.device_with("mac", "accounts", Direction::SendOnly, 1000);
        let mut phone = world.device_with("phone", "accounts", Direction::ReceiveOnly, 1000);
        mac.notes.put("mail", "password");
        mac.notes.put("work", "other");
        mac.sync();
        phone.sync();
        let backup = world.server.backup();
        mac.notes.records.lock().unwrap().remove("mail");
        mac.sync();
        if phone_saw_it {
            phone.sync();
            assert_eq!(phone.notes.get("mail"), None);
        }
        let before = phone.notes.get("mail");
        world.server.restore(backup);
        if state_is_lost {
            phone.lose_state();
        }
        assert_eq!(phone.sync().waiting, ["accounts"]);
        assert_eq!(phone.notes.get("mail"), before);
        // The Mac stops at every possible step before it is done.
        for steps in 0..20 {
            let _ = mac.try_sync(&CancelToken::after(steps));
            phone.sync();
            assert!(
                !phone_saw_it || phone.notes.get("mail").is_none(),
                "{steps} steps"
            );
        }
        mac.sync();
        assert!(phone.sync().waiting.is_empty());
        assert_eq!(phone.notes.get("mail"), None);
        assert_eq!(phone.notes.get("work").unwrap(), "other");
    }
}

/// A yes that nobody gives must not keep the record from everybody else.
#[test]
fn a_record_that_a_restore_took_comes_back_while_its_deletion_waits() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::Both, 1);
    a.sync();
    let backup = world.server.backup();
    for index in 0..9 {
        a.notes.put(&format!("n{index}"), "x");
    }
    a.sync();
    world.server.restore(backup);
    for index in 0..3 {
        a.notes.delete(&format!("n{index}"));
    }
    assert_eq!(a.sync().paused.len(), 1);
    let b = world.device("b");
    b.sync();
    assert_eq!(b.notes.all().len(), 9);
}

#[test]
fn a_receiver_gets_a_missing_record_back() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::SendOnly, 100);
    let b = world.device_with("b", "notes", Direction::ReceiveOnly, 100);
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    b.notes.lose("n");
    assert_eq!(b.sync().applied, 1);
    assert_eq!(b.notes.get("n").unwrap(), "one");
    // What the server has wins over a deletion here, too.
    b.notes.delete("n");
    b.sync();
    assert_eq!(b.notes.get("n").unwrap(), "one");
}

/// The receiver stops while it deletes what the sender took back, and the
/// restore takes both the record and its deletion from the server.
#[test]
fn a_receiver_does_not_bring_back_what_the_sender_took_back() {
    for sender_forgets in [false, true] {
        for steps in 0..12 {
            let world = World::new();
            let mut a = world.device_with("a", "notes", Direction::SendOnly, 100);
            let mut b = world.device_with("b", "notes", Direction::ReceiveOnly, 100);
            a.notes.put("n", "one");
            settle(&[&a, &b]);
            let backup = world.server.backup();
            a.notes.put("secret", "password");
            settle(&[&a, &b]);
            a.notes.delete("secret");
            a.sync();
            let _ = b.try_sync(&CancelToken::after(steps));
            b.restart();
            let gone = b.notes.get("secret").is_none();
            if sender_forgets {
                a.lose_state();
            }
            world.server.restore(backup);
            for device in [&b, &a, &b, &a, &b] {
                device.sync();
                let there = b.notes.get("secret").is_some();
                assert!(!(gone && there), "after step {steps}");
            }
        }
    }
}

/// The device stops after the app deleted the record and before it saves that,
/// and then nobody knows of the deletion any more.
#[test]
fn devices_agree_after_a_deletion_that_nobody_knows_of() {
    for with_the_record in [true, false] {
        for steps in 0..12 {
            let world = World::new();
            let (mut a, mut b) = (world.device("a"), world.device("b"));
            let empty = world.server.backup();
            a.notes.put("n", "one");
            settle(&[&a, &b]);
            let backup = if with_the_record {
                world.server.backup()
            } else {
                empty
            };
            b.notes.delete("n");
            b.sync();
            let _ = a.try_sync(&CancelToken::after(steps));
            a.restart();
            b.lose_state();
            world.server.restore(backup);
            settle(&[&a, &b]);
            assert_eq!(a.notes.all(), b.notes.all(), "after step {steps}");
        }
    }
}

/// The app shows a list, and has to know what to read again, also after a sync that failed.
#[test]
fn the_status_names_what_a_sync_changed_here_also_after_an_error() {
    let mut failed_after_a_change = false;
    for steps in 0..20 {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        for name in ["new", "same", "edited", "deleted"] {
            b.notes.put(name, "one");
        }
        settle(&[&b, &a]);
        b.notes.put("edited", "one two");
        b.notes.put("more", "one");
        b.notes.delete("deleted");
        b.sync();
        a.notes.put("same", "one mine");
        let before = a.notes.all();
        let result = a.try_sync(&CancelToken::after(steps));
        let after = a.notes.all();
        let names = before.keys().chain(after.keys());
        let is_other = |name: &&String| before.get(*name) != after.get(*name);
        let expected: BTreeSet<_> = names.filter(is_other).cloned().collect();
        let status = a.bellhop.status();
        assert!(status.changed.iter().all(|it| it.collection == "notes"));
        let changed: BTreeSet<_> = status.changed.iter().map(|it| it.name.clone()).collect();
        assert_eq!(changed, expected, "after step {steps}");
        failed_after_a_change |= result.is_err() && !changed.is_empty();
        a.sync();
        a.sync();
        assert!(a.bellhop.status().changed.is_empty());
    }
    assert!(failed_after_a_change);
}

/// The rows on one page of the server in memory.
const PAGE: usize = 100;

fn has_all(devices: &[&Device], expected: &[&str]) {
    for device in devices {
        let all: BTreeSet<_> = device.notes.all().values().flat_map(|c| words(c)).collect();
        for word in expected {
            assert!(
                all.contains(*word),
                "{word} is not on {}: {all:?}",
                device.name
            );
        }
        assert_eq!(device.notes.all(), devices[0].notes.all());
    }
}

/// The author of the lost edit and a device that only read it come back in both
/// orders, with and without an edit of their own. Meanwhile a third device made
/// more edits than were lost, so that every number on the server is higher.
#[test]
fn a_forgotten_command_loses_no_edit_in_any_order() {
    for order in [[0, 1], [1, 0]] {
        for waiting in [[false, false], [true, false], [false, true], [true, true]] {
            let world = World::new();
            let devices = [world.device("a"), world.device("b")];
            let c = world.device("c");
            devices[0].notes.put("n", "one");
            settle(&[&devices[0], &devices[1], &c]);
            let backup = world.server.backup();
            devices[0].notes.put("n", "one milk");
            devices[0].sync();
            devices[1].sync();
            world.server.restore_and_forget_the_command(backup);
            for content in ["one tea", "one tea bread", "one tea bread jam"] {
                c.notes.put("n", content);
                c.sync();
            }
            let mut expected = vec!["milk", "tea", "bread", "jam"];
            for (at, word) in ["eggs", "salt"].into_iter().enumerate() {
                if waiting[at] {
                    devices[at].notes.put("n", &format!("one milk {word}"));
                    expected.push(word);
                }
            }
            let [first, second] = order.map(|at| &devices[at]);
            settle(&[first, second, &c]);
            has_all(&[first, second, &c], &expected);
        }
    }
}

/// The author of the lost edit never comes back. The device that read it is the
/// only one that can put it back, and the numbers on the server are higher.
#[test]
fn who_only_read_an_edit_puts_it_back() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    a.notes.put("n", "one milk");
    a.sync();
    b.sync();
    world.server.restore_and_forget_the_command(backup);
    for content in ["one tea", "one tea bread", "one tea bread jam"] {
        c.notes.put("n", content);
        c.sync();
    }
    settle(&[&b, &c]);
    has_all(&[&b, &c], &["milk", "tea", "bread", "jam"]);
}

/// The restored server gives a new edit a number that the reader already had.
#[test]
fn an_edit_under_a_number_that_was_read_before_arrives() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    a.notes.put("n", "one");
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    a.notes.put("m", "milk");
    a.sync();
    b.sync();
    world.server.restore_and_forget_the_command(backup);
    c.notes.put("x", "tea");
    c.sync();
    c.notes.put("y", "bread");
    c.sync();
    settle(&[&b, &c]);
    has_all(&[&b, &c], &["milk", "tea", "bread"]);
}

/// A lying server shows each of two devices another state, and then gives one
/// the other's version, which has more edits.
#[test]
fn a_server_with_two_states_loses_no_edit() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let common = world.server.backup();
    a.notes.put("n", "one milk");
    a.sync();
    let shown_to_a = world.server.backup();
    world.server.restore_and_forget_the_command(common);
    for content in ["one tea", "one tea bread"] {
        b.notes.put("n", content);
        b.sync();
    }
    let mut row = world.row("n");
    row.seq += 10;
    world.server.restore_and_forget_the_command(shown_to_a);
    world.server.tamper(world.keys.account, |rows| {
        rows.retain(|old| old.record != row.record);
        rows.push(row);
    });
    a.sync();
    has_all(&[&a], &["milk", "tea", "bread"]);
}

/// A server that says that it went back brings no old version back, also not on
/// a device that only receives.
#[test]
fn a_pretended_restore_changes_nothing() {
    for direction in [Direction::Both, Direction::ReceiveOnly] {
        for announced in [false, true] {
            let world = World::new();
            let mac = world.device_with("mac", "notes", Direction::SendOnly, 1000);
            let b = world.device_with("b", "notes", direction, 1000);
            mac.notes.put("n", "one");
            mac.notes.put("gone", "x");
            settle(&[&mac, &b]);
            let old = world.server.backup();
            mac.notes.put("n", "one two");
            mac.notes.delete("gone");
            settle(&[&mac, &b]);
            let before = b.notes.all();
            if announced {
                world.server.restore(old);
            } else {
                world.server.restore_and_forget_the_command(old);
            }
            let report = b.sync();
            assert_eq!(b.notes.all(), before, "{report:?}");
            // With a new generation it can be an honest restore.
            assert_eq!(report.refused_versions > 0, !announced, "{report:?}");
        }
    }
}

/// The reply to a write is lost, another device builds on that write, and the
/// server goes back so far that it knows neither the write nor the one before.
/// The next edit must not get the name of the lost one.
#[test]
fn an_edit_after_a_lost_one_is_not_taken_for_it() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("other", "x");
    a.sync();
    a.notes.put("n", "one two");
    a.sync_and_fail(&LOSE_WRITE_REPLY);
    b.sync();
    b.notes.put("n", "one two three");
    b.sync();
    world.server.restore_and_forget_the_command(backup);
    a.notes.put("n", "one two four");
    settle(&[&a, &b]);
    has_all(&[&a, &b], &["one", "two", "three", "four", "x"]);
}

/// Another device puts the rows back in another order.
#[test]
fn a_row_with_another_number_is_read_again() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    let empty = world.server.backup();
    let names: Vec<_> = (0..8).map(|at| format!("n{at}")).collect();
    for name in &names {
        a.notes.put(name, "one");
        a.sync();
    }
    b.sync();
    world.server.restore_and_forget_the_command(empty);
    a.sync();
    for name in &names {
        b.notes.put(name, "one two");
    }
    b.sync();
    settle(&[&a, &b]);
    assert!(a.notes.all().values().all(|note| note == b"one two"));
    assert_eq!(a.notes.all(), b.notes.all());
}

/// The edit was refused when it was sent again, but another device had seen it.
/// The one after it must not get the same name.
#[test]
fn an_edit_after_a_refused_retry_is_not_taken_for_it() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    let empty = world.server.backup();
    b.notes.put("n", "one");
    settle(&[&b, &a]);
    a.notes.put("n", "one two");
    a.sync_and_fail(&LOSE_WRITE_REPLY);
    b.sync();
    b.notes.put("n", "one two three");
    b.sync();
    world.server.restore_and_forget_the_command(empty);
    a.notes.put("n", "one two four");
    settle(&[&a, &b]);
    has_all(&[&a, &b], &["one", "two", "three", "four"]);
}

/// The state file of a device comes back from an old copy, and with it the
/// names of versions that others have seen since.
#[test]
fn an_edit_with_an_old_state_file_is_not_taken_for_a_known_one() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let copy = state_file(&a.config).with_extension("copy");
    std::fs::copy(state_file(&a.config), &copy).unwrap();
    a.restart();
    a.notes.put("n", "one two");
    a.sync();
    let backup = world.server.backup();
    a.notes.put("n", "one two three");
    a.sync();
    b.sync();
    b.notes.put("n", "one two three four");
    b.sync();
    std::fs::copy(&copy, state_file(&a.config)).unwrap();
    a.restart();
    world.server.restore_and_forget_the_command(backup);
    a.notes.put("n", "one two five");
    a.sync();
    let merged = a.notes.get("n").unwrap();
    a.notes.put("n", &format!("{merged} six"));
    settle(&[&a, &b]);
    has_all(&[&a, &b], &["one", "two", "three", "four", "five", "six"]);
}

/// A device stops in the middle of a full listing, and the server goes back.
#[test]
fn a_listing_of_two_states_starts_again() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    let empty = world.server.backup();
    for at in 0..PAGE + 5 {
        a.notes.put(&format!("old{at}"), "one");
    }
    a.sync();
    b.lose_state();
    b.sync_and_fail(&[Fault::None, Fault::None, Fault::LostReply]);
    drop(a);
    world.server.restore_and_forget_the_command(empty);
    let c = world.device("c");
    for at in 0..PAGE + 5 {
        c.notes.put(&format!("new{at}"), "one");
    }
    c.sync();
    b.sync();
    assert!(b.notes.get("new0").is_some());
    settle(&[&b, &c]);
    assert_eq!(b.notes.all(), c.notes.all());
}

/// The server, or something on the way, damages one answer and not the next.
#[test]
fn a_row_that_was_damaged_once_is_read_again() {
    fn damage(page: &mut serde_json::Value) {
        for row in page["value"]["rows"].as_array_mut().unwrap() {
            row["ciphertext"] = "AgAA".into();
        }
    }
    fn give_another_epoch(page: &mut serde_json::Value) {
        for row in page["value"]["rows"].as_array_mut().unwrap() {
            row["key_epoch"] = 99.into();
        }
    }
    for change in [damage, give_another_epoch] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        a.notes.put("n", "one");
        settle(&[&a, &b]);
        a.notes.put("n", "one two");
        a.notes.put("m", "new");
        a.sync();
        *b.link.change.lock().unwrap() = Some(("changes", change));
        assert_eq!(b.sync().refused_versions, 2);
        *b.link.change.lock().unwrap() = None;
        b.notes.put("n", "one three");
        settle(&[&b, &a]);
        has_all(&[&a, &b], &["one", "two", "three", "new"]);

        // A receiver waits for the row in which its sender confirms the rest.
        let mac = world.device_with("mac", "accounts", Direction::SendOnly, 1000);
        let phone = world.device_with("phone", "accounts", Direction::ReceiveOnly, 1000);
        mac.notes.put("n", "one");
        mac.sync();
        *phone.link.change.lock().unwrap() = Some(("changes", change));
        assert_eq!(phone.sync().waiting, ["accounts"]);
        *phone.link.change.lock().unwrap() = None;
        phone.sync();
        assert_eq!(phone.notes.get("n").unwrap(), "one");
    }
}

/// a puts its version back, and never hears whether that worked. This is no edit
/// that wins over the deletion.
#[test]
fn a_repair_whose_answer_was_lost_is_no_edit() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "zero");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    world.server.restore(backup.clone());
    a.sync_and_fail(&[Fault::None, Fault::None, Fault::LostReply]);
    world.server.restore(backup);
    b.notes.delete("n");
    b.sync();
    settle(&[&a, &b]);
    assert_eq!((a.notes.get("n"), b.notes.get("n")), (None, None));
}

/// a's edit reached b, and a does not know. Whatever the user of a then does counts
/// from that edit on, and not from the version before it.
#[test]
fn an_edit_whose_answer_was_lost_is_still_the_last_one() {
    let two = Some("two");
    for (then, expected) in [
        ("nothing", two),
        ("lose", two),
        ("one", Some("one")),
        ("delete", None),
    ] {
        for (older_backup, forgotten) in [(false, false), (true, false), (false, true)] {
            for b_first in [false, true] {
                let world = World::new();
                let (a, b) = (world.device("a"), world.device("b"));
                a.notes.put("n", "zero");
                settle(&[&a, &b]);
                let older = world.server.backup();
                a.notes.put("n", "one");
                settle(&[&a, &b]);
                let newer = world.server.backup();
                a.notes.put("n", "two");
                a.sync_and_fail(&[Fault::None, Fault::None, Fault::LostReply]);
                b.sync();
                let backup = if older_backup { older } else { newer };
                if forgotten {
                    world.server.restore_and_forget_the_command(backup);
                } else {
                    world.server.restore(backup);
                }
                match then {
                    "nothing" => {}
                    "lose" => a.notes.lose("n"),
                    "delete" => drop(a.notes.delete("n")),
                    text => a.notes.put("n", text),
                }
                if b_first {
                    b.sync();
                }
                settle(&[&a, &b]);
                let both = (a.notes.get("n"), b.notes.get("n"));
                let expected = expected.map(str::to_owned);
                let case = format!("{then}, {older_backup}, {forgotten}, {b_first}");
                assert_eq!(both, (expected.clone(), expected), "{case}");
                assert_eq!(
                    a.notes.all().len() + b.notes.all().len(),
                    2 * usize::from(then != "delete"),
                    "{case}"
                );
            }
        }
    }
}

/// Only the text in a deletion tells a device without its state file that its user
/// has not edited the note.
#[test]
fn a_deletion_whose_answer_was_lost_still_deletes() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.delete("n");
    a.sync_and_fail(&[Fault::None, Fault::None, Fault::LostReply]);
    world.server.restore(backup);
    b.lose_state();
    a.sync();
    b.sync();
    assert_eq!((a.notes.get("n"), b.notes.get("n")), (None, None));
}

/// The sender's word that everything is there is no record of its app.
#[test]
fn a_confirmation_whose_answer_was_lost_is_no_deletion() {
    let world = World::new();
    let mac = world.device_with("mac", "notes", Direction::SendOnly, 1);
    let backup = world.server.backup();
    for name in ["n", "o"] {
        mac.notes.put(name, "one");
    }
    mac.sync();
    world.server.restore(backup.clone());
    mac.sync_and_fail(&[Fault::None, Fault::None, Fault::None, Fault::LostReply]);
    world.server.restore(backup);
    mac.notes.lose("n");
    let report = mac.sync();
    assert_eq!(report.paused, []);
    let phone = world.device_with("phone", "notes", Direction::ReceiveOnly, 1000);
    assert!(phone.sync().waiting.is_empty());
    assert_eq!(phone.notes.all(), mac.notes.all());
}

/// The backup is damaged. The sender has the same version, and each sync still
/// says that the server's row is not in order.
#[test]
fn a_damaged_row_is_reported_until_it_is_whole() {
    let world = World::new();
    let mac = world.device_with("mac", "notes", Direction::SendOnly, 1000);
    mac.notes.put("n", "one");
    mac.sync();
    let whole = world.row("n").ciphertext;
    let put = |ciphertext: Bytes| {
        let record = world.row("n").record;
        world.server.tamper(world.keys.account, |rows| {
            let row = rows.iter_mut().find(|row| row.record == record);
            row.unwrap().ciphertext = ciphertext;
        });
    };
    put(Bytes(vec![7; 100]));
    world.server.restore(world.server.backup());
    let phone = world.device_with("phone", "notes", Direction::ReceiveOnly, 1000);
    for _ in 0..3 {
        assert_eq!(mac.sync().refused_versions, 1);
        assert_eq!(phone.sync().waiting, ["notes"]);
    }
    put(whole);
    assert_eq!(mac.sync().refused_versions, 0);
    phone.sync();
    assert_eq!(phone.notes.get("n").unwrap(), "one");
}

/// The sender never heard that the server took its edit, and then deleted the
/// record. A server that kept the edit cannot bring the record back with it.
#[test]
fn an_edit_whose_answer_was_lost_cannot_undo_what_came_after() {
    for direction in [Direction::Both, Direction::ReceiveOnly] {
        // Whether the backup has the record, the sender knows of an answer for
        // it, and the sender writes to it again between two restores.
        for (saved, settled, again) in [
            (true, true, true),
            (false, false, true),
            (false, true, false),
        ] {
            let world = World::new();
            let mac = world.device_with("mac", "notes", Direction::SendOnly, 1000);
            let b = world.device_with("b", "notes", direction, 1000);
            settle(&[&mac, &b]);
            let mut backup = world.server.backup();
            if settled {
                mac.notes.put("n", "one");
                settle(&[&mac, &b]);
            }
            if saved {
                backup = world.server.backup();
            }
            mac.notes.put("n", "one two");
            mac.sync_and_fail(&LOSE_WRITE_REPLY);
            let mut kept = world.row("n");
            world.server.restore(backup.clone());
            if again {
                mac.notes.put("n", "one");
                mac.sync();
                world.server.restore(backup);
                mac.sync();
            }
            mac.notes.delete("n");
            settle(&[&mac, &b]);
            assert_eq!(b.notes.get("n"), None);
            world.server.tamper(world.keys.account, |rows| {
                let newest = rows.iter().max_by_key(|row| row.seq).unwrap();
                (kept.seq, kept.generation) = (newest.seq + 1, newest.generation);
                rows.retain(|row| row.record != kept.record);
                rows.push(kept.clone());
            });
            b.sync();
            assert_eq!(b.notes.get("n"), None, "{saved} {settled} {again}");
        }
    }
}

/// The sender has lost its state file, and cannot read the row of a record that
/// it once deleted. It must not tell a receiver that all is settled.
#[test]
fn a_sender_that_cannot_read_a_row_confirms_nothing() {
    let world = World::new();
    let mut mac = world.device_with("mac", "notes", Direction::SendOnly, 1000);
    mac.notes.put("password", "old");
    mac.sync();
    mac.notes.put("n", "one");
    mac.sync();
    let backup = world.server.backup();
    mac.notes.delete("password");
    mac.sync();
    world.server.restore(backup);
    mac.lose_state();
    *mac.link.change.lock().unwrap() = Some(("changes", |page| {
        for row in page["value"]["rows"].as_array_mut().unwrap() {
            if row["seq"] == 1 {
                row["key_epoch"] = 99.into();
            }
        }
    }));
    assert_eq!(mac.sync().refused_versions, 1);
    let phone = world.device_with("phone", "notes", Direction::ReceiveOnly, 1000);
    assert_eq!(phone.sync().waiting, ["notes"]);
    *mac.link.change.lock().unwrap() = None;
    settle(&[&mac, &phone]);
    assert_eq!(phone.notes.get("n").unwrap(), "one");
    assert_eq!(phone.notes.get("password"), None);
}

/// The device stops after it has written the copy of a conflict, and then cannot
/// read the row once. The next time it must find the copy that it made.
#[test]
fn a_damaged_answer_makes_no_second_copy() {
    for steps in 1..12 {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        a.notes.put("whole", "one");
        settle(&[&a, &b]);
        a.notes.put("whole", "two");
        a.sync();
        b.notes.put("whole", "three");
        let _ = b.try_sync(&CancelToken::after(steps));
        *b.link.change.lock().unwrap() = Some(("changes", |page| {
            for row in page["value"]["rows"].as_array_mut().unwrap() {
                row["key_epoch"] = 99.into();
            }
        }));
        // A restore makes the device read everything again.
        world.server.restore(world.server.backup());
        let _ = b.try_sync(&CancelToken::new());
        *b.link.change.lock().unwrap() = None;
        settle(&[&b, &a]);
        assert_eq!(b.notes.all().len(), 2, "{steps}: {:?}", b.notes.all());
        assert_eq!(a.notes.all(), b.notes.all());
    }
}

/// The numbers of the rows on a page are above the one that was asked for. A
/// row with the number 0 would count as one that was reported already.
#[test]
fn a_page_with_a_row_from_before_the_cursor_is_refused() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    a.sync();
    *b.link.change.lock().unwrap() = Some(("changes", |page| {
        page["value"]["rows"][0]["seq"] = 0.into();
        page["value"]["next"] = 0.into();
        page["value"]["more"] = false.into();
    }));
    let result = b.try_sync(&CancelToken::new());
    assert!(matches!(result, Err(Cause::BadAnswer)), "{result:?}");
}

/// What somebody with the key of the account can do together with the server: they write
/// a version of `name` that the devices take for the newest one. A removed device can do it
/// to the devices that have not heard of its removal.
fn write_a_false_version(world: &World, by: &Device, name: &str, change: impl Fn(&mut Payload)) {
    let keys = by.keys();
    let target = world.row(name);
    world.server.tamper(world.keys.account, |rows| {
        let newest = rows.iter().map(|row| row.seq).max().unwrap();
        let row = rows.iter_mut().find(|row| row.record == target.record);
        let row = row.unwrap();
        let mut payload = Payload::open(&keys, &Place::from(&*row), &row.ciphertext).unwrap();
        payload.history.0.push((Author([9; 16]), 1));
        change(&mut payload);
        (row.seq, row.write_id) = (newest + 1, WriteId([9; 16]));
        row.ciphertext = payload.seal(&keys, &Place::from(&*row), 64).unwrap();
    });
}

/// The history of a version can claim that it has seen more of a device than the
/// device wrote. Its next edits must not look older because of that.
#[test]
fn an_edit_wins_over_a_version_that_claims_to_have_seen_it() {
    for revision in [2, 1 << 47, u64::MAX] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        b.notes.put("whole", "one");
        settle(&[&b, &a]);
        write_a_false_version(&world, &a, "whole", |payload| {
            payload.history.0[0].1 = revision;
            payload.body = Body::Content(b"false".to_vec());
        });
        settle(&[&a, &b]);
        for text in ["two", "three"] {
            b.notes.put("whole", text);
            settle(&[&b, &a]);
            assert_eq!(a.notes.get("whole").unwrap(), text, "{revision}");
            assert_eq!(a.notes.all().len(), 1, "{revision}: {:?}", a.notes.all());
            assert_eq!(a.notes.all(), b.notes.all());
        }
    }
}

/// Gap G13 of the threat model. A device is another author after each restore,
/// so a server that pretends one before each edit fills up a history. Then a
/// device that never knew the first version takes it for a conflict.
#[test]
fn a_full_history_lets_an_old_version_back() {
    for (edits, comes_back) in [(MOST_AUTHORS - 2, false), (MOST_AUTHORS, true)] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        a.notes.put("whole", "one");
        a.sync();
        let first = world.row("whole");
        for at in 0..edits {
            world.server.restore(world.server.backup());
            a.notes.put("whole", &format!("edit {at}"));
            a.sync();
        }
        a.notes.delete("whole");
        settle(&[&a, &b]);
        world.server.tamper(world.keys.account, |rows| {
            let newest = rows.iter().map(|row| row.seq).max().unwrap();
            rows.retain(|row| row.record != first.record);
            rows.push(Row {
                seq: newest + 1,
                ..first
            });
        });
        b.sync();
        assert_eq!(b.notes.get("whole").is_some(), comes_back, "{edits}");
    }
}

/// Gap G13 as well. The device knew the deletion before it wrote the same text
/// again, but the history of that edit has no room for it any more.
#[test]
fn a_full_history_lets_an_old_deletion_take_an_edit() {
    for (edits, lost) in [(MOST_AUTHORS - 2, false), (MOST_AUTHORS, true)] {
        let world = World::new();
        let a = world.device("a");
        a.notes.put("whole", "one");
        a.sync();
        a.notes.delete("whole");
        a.sync();
        let deleted = world.server.backup();
        for at in 1..=edits {
            world.server.restore(world.server.backup());
            let text = format!("edit {at}");
            a.notes
                .put("whole", if at == edits { "one" } else { &text });
            a.sync();
        }
        world.server.restore(deleted);
        a.sync();
        assert_eq!(a.notes.get("whole").is_none(), lost, "{edits}");
    }
}

/// Adds authors that nobody knows. What was there comes first, so it is the first
/// to be left out.
fn fill(payload: &mut Payload, entries: usize, id: u8) {
    let more = (payload.history.0.len()..entries).map(|at| {
        let mut author = [id; 16];
        author[1..9].copy_from_slice(&at.to_be_bytes());
        (Author(author), 1)
    });
    let more: Vec<_> = more.collect();
    let thief = payload.history.0.len() - 1;
    payload.history.0.splice(thief..thief, more);
}

/// Every later version takes over the history, so a long one would make a record
/// too large to be written.
#[test]
fn a_long_history_does_not_freeze_a_record() {
    for (entries, refused) in [(MOST_AUTHORS, 0), (MOST_AUTHORS + 1, 1), (40_000, 1)] {
        for id in [0, 0xff] {
            let world = World::new();
            let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
            a.notes.put("whole", "one");
            settle(&[&a, &b, &c]);
            let first = world.row("whole");
            write_a_false_version(&world, &a, "whole", |payload| fill(payload, entries, id));
            let report = b.try_sync(&CancelToken::new()).unwrap();
            assert_eq!(report.refused_versions, refused, "{entries}");
            if refused > 0 {
                continue;
            }
            settle(&[&a, &b, &c]);
            // The devices take turns, and none calls the other's edit a conflict.
            for (at, one) in [&b, &c, &a, &b, &c].into_iter().enumerate() {
                one.notes.put("whole", &format!("edit {at}"));
                settle(&[one, &a, &b, &c]);
                for device in [&a, &b, &c] {
                    let notes = device.notes.all();
                    assert_eq!(notes.len(), 1, "{id} {at}: {notes:?}");
                    assert_eq!(notes["whole"], format!("edit {at}").into_bytes());
                    assert_eq!(device.sync().uploaded, 0);
                }
            }
            // The first version does not bring a deleted record back, neither
            // at the device that deleted it nor at the others.
            b.notes.delete("whole");
            b.sync();
            world.server.tamper(world.keys.account, |rows| {
                let newest = rows.iter().map(|row| row.seq).max().unwrap();
                rows.retain(|row| row.record != first.record);
                rows.push(Row {
                    seq: newest + 1,
                    ..first
                });
            });
            settle(&[&b, &c, &a]);
            for device in [&a, &b, &c] {
                assert_eq!(device.notes.get("whole"), None, "{id}: {}", device.name);
            }
        }
    }
}

/// A device that sends a shortened history still knows the whole one.
#[test]
fn a_device_remembers_what_it_leaves_out() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("whole", "one");
    settle(&[&a, &b]);
    let first = world.row("whole");
    write_a_false_version(&world, &a, "whole", |payload| {
        fill(payload, MOST_AUTHORS, 0)
    });
    b.sync();
    b.notes.delete("whole");
    b.sync();
    world.server.tamper(world.keys.account, |rows| {
        let newest = rows.iter().map(|row| row.seq).max().unwrap();
        rows.retain(|row| row.record != first.record);
        rows.push(Row {
            seq: newest + 1,
            ..first
        });
    });
    b.sync();
    assert_eq!(b.notes.get("whole"), None);
}

/// How often a device began to read every row again since the last look.
fn listings(device: &Device) -> usize {
    let sent = std::mem::take(&mut *device.link.sent.lock().unwrap());
    let begins = |call: &&Call| matches!(call, Call::Changes { after: 0, .. });
    sent.iter().filter(begins).count()
}

/// Its own limit counts, because a lying server can name any. The first one comes whole,
/// and the second one is above a page of this device.
#[test]
fn a_record_that_is_too_large_here_holds_up_no_other() {
    for size in [20_000, 1_000_000] {
        let world = World::new();
        let (a, mut b) = (world.device("a"), world.device("b"));
        a.notes.put("large", "one");
        settle(&[&a, &b]);
        (b.config.max_record_bytes, b.config.max_answer_bytes) = (10_000, 100_000);
        b.restart();
        a.notes.put("large", &format!("one {}", "x".repeat(size)));
        a.notes.put("small", "two");
        a.sync();
        let write_id = world.row("large").write_id;

        listings(&b);
        for _ in 0..2 {
            let report = b.sync();
            for call in &*b.link.sent.lock().unwrap() {
                if let Call::Changes { bytes, .. } = call {
                    assert!(bytes.div_ceil(3) * 4 < b.config.max_answer_bytes as u64);
                }
            }
            assert_eq!((report.too_large, report.refused_versions), (1, 0));
            assert!(!report.problems().is_empty());
            // An edit of it waits, and goes over nothing.
            b.notes.put("large", "one mine");
        }
        b.restart();
        assert_eq!(b.sync().too_large, 1);
        assert_eq!(listings(&b), 0, "only new rows");
        assert_eq!(b.notes.get("small").unwrap(), "two");
        assert_eq!(world.row("large").write_id, write_id);
        let file = std::fs::metadata(state_file(&b.config)).unwrap().len();
        assert!(file < 500_000, "the state file has {file} bytes");
        b.notes.put("own", &"y".repeat(20_000));
        assert_eq!(names(&b.sync().no_room), ["own"]);
        b.notes.put("own", "short");

        // A newer version of the app takes more.
        (b.config.max_record_bytes, b.config.max_answer_bytes) = (1 << 21, 10_000_000);
        b.restart();
        assert_eq!(b.sync().too_large, 0);
        assert_eq!(listings(&b), 1);
        settle(&[&a, &b]);
        assert_eq!(listings(&b), 0);
        has_all(&[&a, &b], &["one", "mine", &"x".repeat(size), "two"]);
    }
}

/// The app is updated after a sync whose last request never arrived.
#[test]
fn an_app_that_takes_more_goes_on_after_its_last_batch() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    b.config.max_record_bytes = 10_000;
    b.restart();
    a.notes.put("large", &"x".repeat(20_000));
    a.sync();
    assert_eq!(b.sync().too_large, 1);
    b.notes.put("mine", "one");
    b.sync_and_fail(&[Fault::None, Fault::None, Fault::LostRequest]);
    b.config.max_record_bytes = 1 << 20;
    b.restart();
    listings(&b);
    for (text, expected) in [("two", 1), ("three", 0), ("four", 0)] {
        b.notes.put("mine", text);
        assert_eq!(b.sync().too_large, 0);
        assert_eq!(listings(&b), expected, "{text}");
    }
    settle(&[&a, &b]);
    has_all(&[&a, &b], &["four", &"x".repeat(20_000)]);
}

/// Until another device makes it smaller.
#[test]
fn a_record_that_was_too_large_comes_when_it_is_smaller() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    b.config.max_record_bytes = 10_000;
    b.restart();
    a.notes.put("n", &"x".repeat(20_000));
    a.sync();
    assert_eq!(b.sync().too_large, 1);
    a.notes.put("n", "short");
    a.sync();
    for _ in 0..2 {
        assert_eq!(b.sync().too_large, 0);
        assert_eq!(b.notes.get("n").unwrap(), "short");
    }
}

/// The backup is from before that record.
#[test]
fn a_restore_takes_a_record_away_that_was_too_large() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    b.config.max_record_bytes = 10_000;
    b.restart();
    a.notes.put("small", "one");
    settle(&[&a, &b]);
    let backup = world.server.backup();
    a.notes.put("large", &"x".repeat(20_000));
    a.sync();
    assert_eq!(b.sync().too_large, 1);
    world.server.restore(backup);
    listings(&b);
    // Only the restore asks for everything, and not each sync after it.
    for expected in [1, 0] {
        assert_eq!(b.sync().too_large, 0);
        assert_eq!(listings(&b), expected);
    }
}

/// The network or a busy server ends each sync after one page.
#[test]
fn a_listing_with_a_record_that_is_too_large_goes_on_where_it_was() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    a.notes.put("large", &"x".repeat(20_000));
    a.sync();
    for record in 0..250 {
        a.notes.put(&format!("n{record}"), "one");
    }
    a.sync();
    b.config.max_record_bytes = 10_000;
    b.restart();
    let one_page = [Fault::None, Fault::None, Fault::LostRequest];
    for _ in 0..2 {
        b.link.faults.lock().unwrap().extend(one_page);
        assert!(b.try_sync(&CancelToken::new()).is_err());
    }
    b.link.faults.lock().unwrap().extend(one_page);
    let report = b.sync();
    b.link.faults.lock().unwrap().clear();
    assert_eq!((report.applied, report.too_large), (250, 1));
}

/// Both at once would leave open which one of them counts.
#[test]
fn a_row_is_there_or_left_out() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    a.sync();
    *b.link.change.lock().unwrap() = Some(("changes", |page| {
        page["value"]["rows"][0]["left_out"] = "A".repeat(43).into();
    }));
    let error = b.try_sync(&CancelToken::new()).unwrap_err();
    assert!(matches!(error, Cause::BadAnswer), "{error:?}");
    *b.link.change.lock().unwrap() = None;
    assert_eq!(b.sync().too_large, 0);
    assert_eq!(b.notes.get("n").unwrap(), "one");
}

/// Two devices whose collection has notes and files.
fn with_files(world: &World) -> (Device, Device) {
    let (a, b) = (world.device("a"), world.device("b"));
    for device in [&a, &b] {
        *device.notes.files.lock().unwrap() = true;
    }
    (a, b)
}

/// The first name for the version of the device "a", when another one settles a conflict about files.
fn first_copy(world: &World, by: &Device, name: &str) -> String {
    let row = world.row(name);
    let all = by.bellhop.devices().unwrap();
    let this = all.iter().find(|it| it.is_this_one).unwrap().id;
    let this = DeviceId::from_text(&this.to_string()).unwrap();
    let mut conflict = Conflict::new(name, None, b"", b"");
    conflict.device = "a";
    conflict.copy_number = (by.keys()).copy_number(this, row.record, row.write_id, 0);
    match conflict.keep_both_suffixed() {
        MergeOutcome::KeepBoth { copy, .. } => copy,
        other => panic!("{other:?}"),
    }
}

fn body(world: &World, by: &Device, name: &str) -> Body {
    let row = world.row(name);
    let payload = Payload::open(&by.keys(), &Place::from(&row), &row.ciphertext);
    payload.unwrap().body
}

/// The device got the version while the server did not have the file. It hands on that
/// the file is there now, after a restore and under a new key.
#[test]
fn a_repair_and_a_new_key_keep_the_file_of_a_record() {
    for file in [FileId([0; 16]), FileId([7; 16])] {
        let world = World::new();
        let ((a, mut b), c) = (with_files(&world), world.device("c"));
        let before = world.server.backup();
        a.notes.put_file("n", file, "one");
        settle(&[&a, &b]);
        let write_id = world.row("n").write_id;
        assert_eq!(world.row("n").file_id, None);
        world.server.set_files(&[file]);
        a.sync();
        assert_eq!(b.sync().refused_versions, 0);
        b.restart();
        let is_there = || {
            assert_eq!(body(&world, &b, "n"), Body::File(a.notes.file("n")));
            let row = world.row("n");
            assert_eq!((row.write_id, row.file_id), (write_id, Some(file)));
            row
        };

        world.server.restore(before);
        assert_eq!(b.sync().uploaded, 1);
        let restored = is_there();
        let gone = c.bellhop.devices().unwrap();
        let gone = gone.iter().find(|device| device.is_this_one).unwrap().id;
        b.bellhop.remove_device(gone, &CancelToken::new()).unwrap();
        assert_eq!(b.sync().uploaded, 1);
        assert!(is_there().key_epoch > restored.key_epoch);

        b.notes.put_file("n", file, "two");
        settle(&[&b, &a]);
        assert_eq!(world.row("n").file_id, Some(file));
        assert_eq!(a.notes.file("n").content, ContentHash::of(b"two"));
    }
}

/// The server has lost the file, for example after a restore. The record is
/// stored without it, and holds up neither the rest of the batch nor a later edit
/// of its own. A record that is too large is named once, though the sync writes
/// several times.
#[test]
fn a_record_goes_on_without_its_lost_file() {
    for edited in [false, true] {
        let world = World::new();
        let (a, mut b) = with_files(&world);
        b.config.max_record_bytes = 1000;
        b.restart();
        let (file, other) = (FileId([7; 16]), FileId([8; 16]));
        let before = world.server.backup();
        world.server.set_files(&[file, other]);
        a.notes.put_file("n", file, "one");
        a.notes.put_file("m", other, "two");
        settle(&[&a, &b]);
        let record = world.row("n").record;
        assert_eq!(world.row("n").file_id, Some(file));
        world.server.restore(before);
        world.server.set_files(&[other]);
        if edited {
            b.notes.put_file("n", file, "three");
        }
        b.notes.put_file("large", other, &"x".repeat(2000));
        let left = |report: SyncReport| {
            let no_file = "the server does not have this file";
            assert_eq!(failed(&report), [("n", no_file)]);
            assert_eq!(names(&report.no_room), ["large"]);
            report.uploaded
        };

        // The answer is lost, and the program stops.
        b.sync_and_fail(&LOSE_WRITE_REPLY);
        b.restart();
        let uploaded = 2 + usize::from(edited);
        assert_eq!(left(b.sync().0), uploaded);
        let sent = std::mem::take(&mut *b.link.sent.lock().unwrap());
        let sent = sent.into_iter().filter_map(|call| match call {
            Call::Write(batch) => Some(batch.writes),
            _ => None,
        });
        let writes = sent.flatten().filter(|write| write.record == record);
        let named: Vec<_> = writes.map(|write| write.file_id).collect();
        assert_eq!(named[..2], [Some(file), None]);
        assert_eq!(named.len(), uploaded);

        assert_eq!(world.row("n").file_id, None);
        assert_eq!(world.row("m").file_id, Some(other));
        assert_eq!(left(b.sync().0), 0);
        settle(&[&a, &b]);
        let last: &[u8] = if edited { b"three" } else { b"one" };
        assert_eq!(a.notes.file("n").content, ContentHash::of(last));
        assert_eq!(body(&world, &b, "n"), Body::File(a.notes.file("n")));
    }
}

/// Such as an app from before the collection had files. It must not take the key of a
/// file for a note, or show it.
#[test]
fn a_file_in_a_collection_without_files_needs_an_update() {
    let world = World::new();
    let (a, b) = with_files(&world);
    *b.notes.files.lock().unwrap() = false;
    let file = FileId([7; 16]);
    world.server.set_files(&[file]);
    a.notes.put_file("n", file, "one");
    a.sync();
    for _ in 0..2 {
        let report = b.sync();
        assert_eq!(names(&report.needs_update), ["n"]);
        assert_eq!(report.failed, []);
        assert!(!report.problems().is_empty());
        assert_eq!(b.notes.get("n"), None);
    }
    *b.notes.files.lock().unwrap() = true;
    assert_eq!(b.sync().failed, []);
    assert_eq!(b.notes.file("n"), a.notes.file("n"));
}

/// The server keeps a file only while a record names it, so each version has to say what it is.
#[test]
fn a_note_becomes_a_file_and_a_note_again() {
    let world = World::new();
    let (a, b) = with_files(&world);
    let files = [7, 8].map(|id| FileId([id; 16]));
    world.server.set_files(&files);
    a.notes.put("n", "one");
    a.notes.put_file("other", files[1], "picture");
    settle(&[&a, &b]);
    let is_everywhere = |file: Option<FileId>| {
        settle(&[&a, &b]);
        assert_eq!(world.row("n").file_id, file);
        assert_eq!(world.row("other").file_id, Some(files[1]));
        assert_eq!(a.notes.all(), b.notes.all());
        assert_eq!(a.notes.proposals.lock().unwrap().len(), 0);
    };
    is_everywhere(None);
    // The same bytes as the note, but in a file.
    a.notes.put_file("n", files[0], "one");
    is_everywhere(Some(files[0]));
    b.notes.put("n", "one");
    is_everywhere(None);
    a.notes.put_file("n", files[0], "one");
    is_everywhere(Some(files[0]));
    b.notes.put("n", "two");
    is_everywhere(None);
    b.notes.put_file("n", files[0], "three");
    is_everywhere(Some(files[0]));
    a.notes.delete("n");
    is_everywhere(None);
    assert_eq!(b.notes.get("n"), None);
}

/// The app cannot merge a note with a file, so it is not asked, also when it could merge the
/// two notes from before.
#[test]
fn a_note_and_a_file_under_one_name_both_stay() {
    for note_first in [false, true] {
        let world = World::new();
        let (a, b) = with_files(&world);
        let file = FileId([7; 16]);
        world.server.set_files(&[file]);
        a.notes.put("n", "one");
        settle(&[&a, &b]);
        let (note, picture) = if note_first { (&a, &b) } else { (&b, &a) };
        note.notes.put("n", "one two");
        picture.notes.put_file("n", file, "picture");
        a.sync();
        let copies = b.sync().0.conflict_copies;
        settle(&[&a, &b]);
        let all = a.notes.all();
        assert_eq!(all, b.notes.all());
        let [copy] = &copies[..] else {
            panic!("{copies:?}");
        };
        assert_eq!((all.len(), all.contains_key(&copy.name)), (2, true));
        let (text, file_at) = if note_first {
            (&*copy.name, "n")
        } else {
            ("n", &*copy.name)
        };
        assert_eq!(a.notes.get(text).unwrap(), "one two");
        assert_eq!(a.notes.file(file_at).content, ContentHash::of(b"picture"));
        assert_eq!(world.row(file_at).file_id, Some(file));
        assert_eq!(world.row(text).file_id, None);
    }
}

/// The content is the same, so nobody has to decide. The file that the server had first stays.
#[test]
fn the_same_picture_on_two_devices_is_one_file() {
    let world = World::new();
    let (a, b) = with_files(&world);
    let files = [7, 8].map(|id| FileId([id; 16]));
    world.server.set_files(&files);
    a.notes.put_file("n", files[0], "picture");
    b.notes.put_file("n", files[1], "picture");
    a.sync();
    let report = b.sync().0;
    assert_eq!((report.uploaded, report.conflict_copies), (0, vec![]));
    assert_eq!(b.notes.file("n"), a.notes.file("n"));
    assert_eq!(a.sync().uploaded, 0);
    assert_eq!(world.row("n").file_id, Some(files[0]));
}

/// The same picture goes up as another file, such as after the server lost a part. That is no
/// edit, so a deletion and an edit on another device win, whichever is first.
#[test]
fn the_same_picture_in_another_file_is_no_edit() {
    for (is_first, is_edit) in [(false, false), (false, true), (true, false), (true, true)] {
        let world = World::new();
        let (a, b) = with_files(&world);
        let files = [7, 8, 9].map(|id| FileId([id; 16]));
        world.server.set_files(&files);
        a.notes.put_file("n", files[0], "picture");
        settle(&[&a, &b]);
        a.notes.put_file("n", files[1], "picture");
        if is_edit {
            b.notes.put_file("n", files[2], "another");
        } else {
            b.notes.delete("n");
        }
        let there = b.notes.all();
        settle(&if is_first { [&b, &a] } else { [&a, &b] });
        settle(&[&a, &b]);
        assert_eq!((a.notes.all(), b.notes.all()), (there.clone(), there));
    }
}

/// The server never got the file of the first device. The second one has the same picture in
/// a file that is there.
#[test]
fn a_file_that_is_missing_replaces_none_that_is_there() {
    let world = World::new();
    let (a, b) = with_files(&world);
    let [missing, there] = [7, 8].map(|id| FileId([id; 16]));
    world.server.set_files(&[there]);
    a.notes.put_file("n", missing, "picture");
    assert_eq!(a.sync().failed.len(), 1);
    b.notes.put_file("n", there, "picture");
    settle(&[&b, &a, &b]);
    assert_eq!(world.row("n").file_id, Some(there));
    assert_eq!(a.notes.file("n"), b.notes.file("n"));

    // The first device publishes it anew, and the file that both had is still there.
    a.notes.put_file("n", missing, "picture");
    settle(&[&a, &b, &a]);
    assert_eq!(world.row("n").file_id, Some(there));
    assert_eq!(a.notes.file("n").file.id, there);

    // A note has the same bytes, and here they are for sure.
    b.notes.put("n", "picture");
    settle(&[&b, &a]);
    a.notes.put_file("n", missing, "picture");
    settle(&[&a, &b, &a]);
    assert_eq!(a.notes.get("n").unwrap(), "picture");

    // When neither is there, the two do not go back and forth.
    world.server.set_files(&[]);
    a.notes.put_file("m", missing, "other");
    b.notes.put_file("m", there, "other");
    settle(&[&a, &b, &a, &b]);
    assert_eq!((a.sync().uploaded, b.sync().uploaded), (0, 0));
    assert_eq!(a.notes.file("m"), b.notes.file("m"));
}

/// The server keeps the file for some time without a name. So each report has the new one, and
/// your user can act.
#[test]
fn a_new_name_without_room_is_in_each_report() {
    let world = World::new();
    let (a, mut b) = with_files(&world);
    let [moved, old] = [7, 8].map(|id| FileId([id; 16]));
    world.server.set_files(&[moved, old]);
    a.notes.put_file("from", moved, "one");
    a.notes.put_file("to", old, "two");
    settle(&[&a, &b]);
    b.config.max_record_bytes = 1000;
    b.restart();
    b.notes.delete("from");
    b.notes.put_file("to", moved, &"x".repeat(2000));
    for uploaded in [1, 0, 0] {
        let report = b.sync().0;
        let no_room = names(&report.no_room);
        assert_eq!((report.uploaded, no_room), (uploaded, vec!["to"]));
        assert!(world.row("from").deleted);
        assert_eq!(world.row("to").file_id, Some(old));
        b.restart();
    }
    b.config.max_record_bytes = 10_000;
    b.restart();
    assert_eq!(b.sync().uploaded, 1);
    settle(&[&a, &b]);
    assert_eq!(world.row("to").file_id, Some(moved));
    assert_eq!(a.notes.all().into_keys().collect::<Vec<_>>(), ["to"]);
}

/// Another device has put a version under the new name that this one cannot take. The report only
/// counts that, and the file comes back when there is room.
#[test]
fn a_new_name_behind_a_version_that_is_too_large_is_only_counted() {
    let world = World::new();
    let (mut a, b) = with_files(&world);
    let [moved, old] = [7, 8].map(|id| FileId([id; 16]));
    world.server.set_files(&[moved, old]);
    a.notes.put_file("from", moved, "one");
    a.notes.put_file("to", old, "two");
    settle(&[&a, &b]);
    b.notes.put("to", &"x".repeat(2000));
    b.sync();
    a.notes.delete("from");
    a.notes.put_file("to", moved, "one");
    a.config.max_record_bytes = 1000;
    for _ in 0..2 {
        a.restart();
        let report = a.sync().0;
        let named = (report.no_room.len(), report.failed.len());
        assert_eq!((report.too_large, named), (1, (0, 0)));
        assert!(world.row("from").deleted);
    }
    a.config.max_record_bytes = 10_000;
    a.restart();
    settle(&[&a, &b]);
    assert_eq!(a.notes.all(), b.notes.all());
    let mut rows = world.server.rows(world.keys.account).into_iter();
    assert!(rows.any(|row| row.file_id == Some(moved)));
}

#[test]
fn pictures_can_move_on_by_one_name_and_swap_their_names() {
    let world = World::new();
    let (a, b) = with_files(&world);
    let files: Vec<_> = (0..8).map(|id| FileId([id; 16])).collect();
    world.server.set_files(&files);
    let name = |at: usize| format!("{at}");
    let put = |at: usize, file: usize| a.notes.put_file(&name(at), files[file], &name(file));
    (0..8).for_each(|at| put(at, at));
    settle(&[&a, &b]);
    a.notes.delete(&name(0));
    (0..8).for_each(|at| put(at + 1, at));
    assert_eq!(a.sync().uploaded, 9);
    settle(&[&a, &b]);
    {
        let mut records = a.notes.records.lock().unwrap();
        let [one, two] = ["1", "2"].map(|it| records[it].clone());
        records.extend([("1".to_owned(), two), ("2".to_owned(), one)]);
    }
    assert_eq!(a.sync().uploaded, 2);
    settle(&[&a, &b]);
    assert_eq!(b.notes.all(), a.notes.all());
    assert_eq!(world.row("2").file_id, Some(files[0]));
}

/// One of two that swap their names has no room. The other one goes, and takes its file.
#[test]
fn a_swap_can_go_in_two_steps() {
    let world = World::new();
    let (mut a, b) = with_files(&world);
    let [one, two] = [7, 8].map(|id| FileId([id; 16]));
    world.server.set_files(&[one, two]);
    a.notes.put_file("1", one, "one");
    a.notes.put_file("2", two, "two");
    settle(&[&a, &b]);
    a.config.max_record_bytes = 1000;
    a.restart();
    a.notes.put_file("1", two, &"two".repeat(700));
    a.notes.put_file("2", one, "one");
    for uploaded in [1, 0] {
        let report = a.sync().0;
        let no_room = names(&report.no_room);
        assert_eq!((report.uploaded, no_room), (uploaded, vec!["1"]));
        a.restart();
    }
    a.config.max_record_bytes = 10_000;
    a.restart();
    assert_eq!(a.sync().uploaded, 1);
    settle(&[&a, &b]);
    assert_eq!(world.row("1").file_id, Some(two));
    assert_eq!(a.notes.all(), b.notes.all());
}

/// The name for the copy has the same picture already, but in a file that is nowhere.
#[test]
fn a_copy_does_not_rely_on_a_file_that_is_missing() {
    let world = World::new();
    let (a, b) = with_files(&world);
    let [theirs, ours, missing] = [7, 8, 9].map(|id| FileId([id; 16]));
    world.server.set_files(&[theirs, ours]);
    a.notes.put_file("n", theirs, "one");
    a.sync();
    let first = first_copy(&world, &b, "n");
    b.notes.put_file(&first, missing, "one");
    b.notes.put_file("n", ours, "two");
    let copy = b.sync().conflict_copies[0].name.clone();
    assert_ne!(copy, first);
    assert_eq!(world.row(&first).file_id, None);
    assert_eq!(world.row(&copy).file_id, Some(theirs));
}

/// The copy of a file goes up before the edit. Another user sees the file twice and deletes
/// the copy, and then the edit would take the last name of the file.
#[test]
fn a_deleted_copy_leaves_the_file_when_the_edit_still_waits() {
    // The edit has no room at first. It goes after the deletion, before the other device looks
    // for it, between that look and the deletion, or just after a deletion that it has not seen.
    // Deletions are read last, so then its own edit comes back before the deletion.
    for at in 0..4 {
        let world = World::new();
        let (a, mut b) = with_files(&world);
        let [theirs, ours] = [7, 8].map(|id| FileId([id; 16]));
        world.server.set_files(&[theirs, ours]);
        a.notes.put_file("n", theirs, "one");
        b.notes.put_file("n", ours, &"two".repeat(700));
        a.sync();
        b.config.max_record_bytes = 1000;
        b.restart();
        assert_eq!(names(&b.sync().no_room), ["n"]);
        assert_eq!(world.row("n").file_id, Some(theirs));
        a.sync();
        let copy = a.notes.all().into_keys().last().unwrap();
        assert_eq!(a.notes.file(&copy).file.id, theirs);
        a.notes.delete(&copy);
        b.config.max_record_bytes = 10_000;
        b.restart();
        let (a, b) = (Arc::new(a), Arc::new(b));
        match at {
            0 => drop(a.sync()),
            1 => drop(b.sync()),
            _ => {
                let (first, other) = if at == 2 { (&a, &b) } else { (&b, &a) };
                let other = other.clone();
                let meanwhile = move || drop(other.sync());
                *first.link.before_write.lock().unwrap() = Some(Box::new(meanwhile));
            }
        }
        let keeps = if at == 0 || at == 3 { &b } else { &a };
        let kept = [keeps.sync(), keeps.sync()].map(|report| report.0.kept);
        assert_eq!(names(&kept.concat()), [&*copy]);
        settle(&[&a, &b]);
        assert_eq!(a.notes.all(), b.notes.all());
        assert_eq!(world.row("n").file_id, Some(ours));
        assert_eq!(world.row(&copy).file_id, Some(theirs));
        // Now the edit is there, so the copy can go.
        a.notes.delete(&copy);
        settle(&[&a, &b]);
        assert_eq!(b.notes.all().len(), 1);
    }
}

/// Gap G17 of the threat model, for a file. The deletion goes out between two edits, and a sees
/// only the second one.
#[test]
fn a_second_edit_can_take_the_file_of_a_deleted_copy() {
    let world = World::new();
    let (a, b) = with_files(&world);
    let [old, new, newer] = [7, 8, 9].map(|id| FileId([id; 16]));
    world.server.set_files(&[old, new, newer]);
    a.notes.put_file("n", old, "one");
    a.notes.put_file("copy", old, "one");
    settle(&[&a, &b]);
    a.notes.delete("copy");
    let b = Arc::new(b);
    let edit = b.clone();
    *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
        edit.notes.put_file("n", new, "two");
        edit.sync();
    }));
    a.sync();
    b.sync();
    b.notes.put_file("n", newer, "three");
    settle(&[&b, &a, &b]);
    assert_eq!(a.notes.all(), b.notes.all());
    let left: Vec<_> = a.notes.all().into_keys().collect();
    assert_eq!(left, ["n"]);
}

/// The app cannot write the copy just now, because its name is taken. So the edit waits. When
/// your user keeps something else under that name, both names of the file have a new content.
#[test]
fn an_edit_waits_until_the_deleted_copy_is_back() {
    let world = World::new();
    let (a, b) = with_files(&world);
    let [old, new] = [7, 8].map(|id| FileId([id; 16]));
    world.server.set_files(&[old, new]);
    a.notes.put_file("n", old, "one");
    a.notes.put_file("copy", old, "one");
    settle(&[&a, &b]);
    a.notes.delete("copy");
    b.notes.put_file("n", new, "two");
    b.sync();
    *a.notes.edit_before_apply.lock().unwrap() = Some(("copy".into(), "a note".into()));
    let report = a.sync().0;
    assert_eq!(report.kept.len(), 0);
    assert_eq!(a.notes.file("n").file.id, old);
    assert_eq!(a.notes.get("copy").unwrap(), "a note");
    settle(&[&a, &b]);
    assert_eq!(a.notes.all(), b.notes.all());
    assert_eq!(b.notes.get("copy").unwrap(), "a note");
    assert_eq!(b.notes.file("n").file.id, new);
}

/// The copy comes back only when no other name has the file, also not one that had it before.
#[test]
fn a_deleted_copy_comes_back_only_for_the_last_name_of_its_file() {
    for (album_changed, edit_first) in [(false, true), (false, false), (true, true)] {
        let world = World::new();
        let (a, b) = with_files(&world);
        let [old, new, other] = [7, 8, 9].map(|id| FileId([id; 16]));
        world.server.set_files(&[old, new, other]);
        for name in ["n", "copy", "album"] {
            a.notes.put_file(name, old, "one");
        }
        settle(&[&a, &b]);
        a.notes.delete("copy");
        if album_changed {
            a.notes.put_file("album", other, "three");
        }
        b.notes.put_file("n", new, "two");
        let both = if edit_first { [&b, &a] } else { [&a, &b] };
        let kept = both.map(|device| device.sync().0.kept).concat();
        settle(&[&b, &a]);
        assert_eq!(a.notes.all(), b.notes.all());
        if album_changed {
            assert_eq!(names(&kept), ["copy"]);
            assert_eq!(world.row("copy").file_id, Some(old));
        } else {
            assert_eq!(kept.len(), 0);
            let left: Vec<_> = b.notes.all().into_keys().collect();
            assert_eq!(left, ["album", "n"]);
        }
    }
}

/// It can be the new name of a file, so each report has it.
#[test]
fn a_new_name_that_cannot_be_read_is_in_each_report() {
    for at in 0..4 {
        let [is_new, says_the_app] = [1, 2].map(|bit| at & bit > 0);
        let world = World::new();
        let (a, _) = with_files(&world);
        let files = [7, 8].map(|id| FileId([id; 16]));
        world.server.set_files(&files);
        a.notes.put_file("old", files[0], "one");
        if !is_new {
            a.notes.put_file("new", files[1], "two");
        }
        a.sync();
        a.notes.delete("old");
        a.notes.put_file("new", files[0], "one");
        let blocked = if says_the_app {
            &a.notes.blocked
        } else {
            &a.notes.unreadable
        };
        *blocked.lock().unwrap() = Some("new".into());
        for uploaded in [1, 0] {
            let report = a.sync().0;
            let failed = &*report.failed[0].record.name;
            assert_eq!((report.uploaded, failed), (uploaded, "new"));
        }
        *blocked.lock().unwrap() = None;
        assert_eq!(a.sync().uploaded, 1);
        assert_eq!(world.row("new").file_id, Some(files[0]));
    }
}

/// The server decides about each write alone. When it takes the edit and refuses the copy, no
/// record names the file of the other device, and `purge` deletes it after some time.
#[test]
fn a_full_account_names_the_copy_of_a_file_in_each_report() {
    for ours_is_file in [true, false] {
        let mut limits = MemoryLimits::default();
        limits.quota.bytes = 24_000;
        let world = World::seeded_with(&mut Rng::new(1), limits);
        let (a, mut b) = with_files(&world);
        let [theirs, ours] = [7, 8].map(|id| FileId([id; 16]));
        world.server.set_files(&[theirs, ours]);
        a.notes.put("room", "x");
        a.notes.put_file("whole", theirs, "one");
        settle(&[&a, &b]);
        a.notes.put_file("whole", theirs, &"theirs ".repeat(700));
        a.sync();
        a.notes.put("room", &"x".repeat(16_000));
        a.sync();
        if ours_is_file {
            b.notes.put_file("whole", ours, &"ours ".repeat(700));
        } else {
            b.notes.put("whole", &"ours ".repeat(700));
        }
        let mut copy = String::new();
        for uploaded in [1, 0, 0] {
            let report = b.sync().0;
            assert_eq!((report.uploaded, report.no_room.len()), (uploaded, 1));
            copy.clone_from(&report.no_room[0].name);
            assert_eq!(b.notes.file(&copy).file.id, theirs);
            b.restart();
        }
        a.notes.put("room", "x");
        a.sync();
        assert_eq!(b.sync().uploaded, 1);
        assert_eq!(world.row(&copy).file_id, Some(theirs));
        assert_eq!(world.row("whole").file_id, ours_is_file.then_some(ours));
        settle(&[&a, &b]);
        assert_eq!(a.notes.all(), b.notes.all());
        let files = world.server.rows(world.keys.account).into_iter();
        let files: BTreeSet<_> = files.filter_map(|row| row.file_id).collect();
        assert!(files.contains(&theirs));
    }
}

/// The app has a setting for the direction, and the user changes it during a sync.
#[test]
fn a_direction_that_changes_during_a_sync_keeps_the_file_of_this_device() {
    for times in 0..12 {
        let world = World::new();
        let (a, b) = with_files(&world);
        let [first, theirs, ours] = [7, 8, 9].map(|id| FileId([id; 16]));
        world.server.set_files(&[first, theirs, ours]);
        a.notes.put_file("whole", first, "one");
        a.sync();
        b.sync();
        a.notes.put_file("whole", theirs, "two");
        a.sync();
        b.notes.put_file("whole", ours, "three");
        let edit = b.notes.file("whole");
        *b.notes.only_sends.lock().unwrap() = times;
        b.sync();
        assert_eq!(b.notes.file("whole"), edit, "after {times} times");
    }
}

/// Another app wrote the same bytes under the name of the copy, but not as a file. A
/// copy with that name would never reach the server.
#[test]
fn a_copy_leaves_a_name_that_has_no_file() {
    let world = World::new();
    let ((a, b), c) = (with_files(&world), world.device("c"));
    let (theirs, ours) = (FileId([7; 16]), FileId([8; 16]));
    world.server.set_files(&[theirs, ours]);
    a.notes.put_file("whole", theirs, "one");
    a.sync();
    let first = first_copy(&world, &b, "whole");
    c.notes.put(&first, "one");
    // It does not take the other record, which is about a file.
    assert_eq!(names(&c.sync().needs_update), ["whole"]);
    b.notes.put_file("whole", ours, "two");
    let copy = b.sync().conflict_copies[0].name.clone();
    assert_ne!(copy, first);
    assert_eq!(world.row(&copy).file_id, Some(theirs));
    assert_eq!(world.row("whole").file_id, Some(ours));
}

/// The same name in two collections stands for two records.
#[test]
fn a_report_names_each_record_that_has_no_room() {
    let world = World::new();
    let mut a = world.device("a");
    a.config.max_record_bytes = 1000;
    a.restart();
    let other = world.stranger("a", "passwords", Direction::Both);
    for notes in [&a.notes, &*other.notes] {
        notes.put("n", &"x".repeat(2000));
    }
    let cancel = CancelToken::new();
    let report = a
        .bellhop
        .sync_if_on(&[&*a.notes, &*other.notes], &cancel)
        .unwrap()
        .unwrap();
    let records = report.no_room.iter().map(|it| (&*it.collection, &*it.name));
    assert_eq!(
        records.collect::<Vec<_>>(),
        [("notes", "n"), ("passwords", "n")]
    );
}

/// Gap G17 of the threat model. b has settled the conflict, but its own text is too
/// large to send, and the copy is not. The user of a sees the same text twice and
/// deletes the copy. Then the user of b shortens the note.
#[test]
fn a_note_that_cannot_be_sent_can_lose_the_other_side() {
    // Without its state file, b finds the copy again and relies on it.
    for loses_state in [false, true] {
        let world = World::new();
        let (a, mut b) = (world.device("a"), world.device("b"));
        b.config.max_record_bytes = 1000;
        b.restart();
        a.notes.put("n", "one");
        a.sync();
        b.notes.put("n", &"x".repeat(2000));
        let report = b.sync();
        assert_eq!((report.no_room.len(), report.uploaded), (1, 1));
        a.sync();
        let copy = a.notes.all().into_keys().last().unwrap();
        assert_eq!(a.notes.get("n").unwrap(), "one");
        assert_eq!(a.notes.delete(&copy).unwrap(), b"one");
        if loses_state {
            b.lose_state();
        } else {
            a.sync();
        }
        b.notes.put("n", "two");
        settle(&[&b, &a, &b]);
        let texts: Vec<_> = a.notes.all().into_values().collect();
        assert_eq!(texts, [b"two"], "{loses_state}");
        assert_eq!(a.notes.all(), b.notes.all());
    }
}

/// The edit is gone, so its name must reach the user, whatever stops before a report.
#[test]
fn a_replaced_record_is_named_by_a_later_report() {
    const NAME: &str = "a private title";
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    *b.notes.keeps_remote.lock().unwrap() = true;
    a.notes.put(NAME, "one");
    settle(&[&a, &b]);
    let conflict = |b: &Device, text: &str| {
        a.notes.put(NAME, &format!("{text} from a"));
        b.notes.put(NAME, &format!("{text} from b"));
        a.sync();
    };
    conflict(&b, "two");
    b.notes.put("m", "goes up after it");
    b.sync_and_fail(&LOSE_WRITE_REPLY);
    assert_eq!(b.notes.get(NAME).unwrap(), "two from a");
    let state = state_file(&b.config);
    for file in [state.with_extension("db-wal"), state] {
        let bytes = std::fs::read(file).unwrap_or_default();
        assert!(!bytes.windows(NAME.len()).any(|it| it == NAME.as_bytes()));
    }
    let stopped_in_the_merge = |b: &Device| {
        let cancel = CancelToken::default();
        let stop = cancel.clone();
        *b.notes.before_merge.lock().unwrap() = Some(Box::new(move || stop.cancel()));
        assert!(matches!(b.try_sync(&cancel), Err(Cause::Cancelled)));
    };
    // The user stops the next one before the write, and that takes nothing back.
    conflict(&b, "three");
    stopped_in_the_merge(&b);
    b.notes.put(NAME, "three from a");
    b.restart();
    assert_eq!(names(&b.sync().replaced), [NAME]);
    assert_eq!(b.sync().replaced, []);

    // The app has written, although it says that it failed. The second time, the user goes
    // back to the older text at once.
    for (text, goes_back) in [("four", false), ("six", true)] {
        let older = a.notes.get(NAME).unwrap();
        conflict(&b, text);
        b.notes.put("m", &format!("{text} goes up"));
        *b.notes.unsaid.lock().unwrap() = Some(true);
        let notes = b.notes.clone();
        *b.notes.after_unsaid.lock().unwrap() =
            goes_back.then(|| Box::new(move || notes.put(NAME, &older)) as _);
        b.sync_and_fail(&LOSE_WRITE_REPLY);
        *b.notes.unsaid.lock().unwrap() = None;
        b.restart();
        assert_eq!(names(&b.sync().replaced), [NAME]);
    }

    // Nothing was replaced.
    conflict(&b, "five");
    stopped_in_the_merge(&b);
    assert_eq!(b.notes.get(NAME).unwrap(), "five from b");
    b.notes.put(NAME, "five from a");
    assert_eq!(b.sync().replaced, []);
}

/// The first version of a record leaves no other trace here than the note of its name.
#[test]
fn a_replaced_record_is_named_without_its_version() {
    let world = World::new();
    let (a, mut b) = (world.device("a"), world.device("b"));
    b.config.max_record_bytes = 1000;
    b.restart();
    *b.notes.keeps_remote.lock().unwrap() = true;
    a.notes.put("n", "one from a");
    b.notes.put("n", "one from b");
    b.notes.put("m", "goes up after it");
    a.sync();
    *b.notes.unsaid.lock().unwrap() = Some(true);
    b.sync_and_fail(&LOSE_WRITE_REPLY);
    *b.notes.unsaid.lock().unwrap() = None;
    assert_eq!(b.notes.get("n").unwrap(), "one from a");
    a.notes.put("n", &"x".repeat(2000));
    a.sync();
    let report = b.sync().0;
    assert_eq!((report.too_large, names(&report.replaced)), (1, vec!["n"]));
    assert_eq!(b.sync().replaced, []);
}

/// One name without the other would be in no report.
#[test]
fn a_report_has_all_replaced_names_or_none() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    *b.notes.keeps_remote.lock().unwrap() = true;
    for device in [&a, &b] {
        device.notes.put("m", &device.name);
        device.notes.put("n", &device.name);
    }
    a.sync();
    let change = |sql: &str| {
        let state = rusqlite::Connection::open(state_file(&b.config)).unwrap();
        state.execute_batch(sql).unwrap();
    };
    change(
        "CREATE TRIGGER stop BEFORE DELETE ON replaced
         WHEN (SELECT count(*) FROM replaced) = 1
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    assert!(b.try_sync(&CancelToken::default()).is_err());
    change("DROP TRIGGER stop");
    let mut replaced = b.sync().0.replaced;
    replaced.sort_by(|one, other| one.name.cmp(&other.name));
    assert_eq!(names(&replaced), ["m", "n"]);
}

/// Three of four are few, but they are most of the collection.
#[test]
fn a_large_part_of_a_collection_waits_for_a_yes() {
    let world = World::new();
    let mut a = world.device("a");
    a.config.delete_pause_percent = 50;
    a.restart();
    for name in ["k", "l", "m", "n"] {
        a.notes.put(name, "x");
    }
    a.sync();
    for name in ["k", "l", "m"] {
        a.notes.delete(name);
    }
    assert_eq!(a.sync().paused[0].count, 3);
    assert!(world.row("k").file_id.is_none() && !world.row("k").deleted);
    a.notes.put("m", "x");
    assert_eq!(a.sync().paused, []);
    assert!(world.row("k").deleted && world.row("l").deleted);
}

/// The yes was for three.
#[test]
fn one_more_deletion_after_the_yes_asks_again() {
    let world = World::new();
    let a = world.device_with("a", "notes", Direction::Both, 2);
    for index in 0..9 {
        a.notes.put(&format!("n{index}"), "x");
    }
    a.sync();
    for index in 0..3 {
        a.notes.delete(&format!("n{index}"));
    }
    let paused = a.sync().0.paused;
    a.bellhop.approve_deletes(&paused[0]).unwrap();
    a.notes.delete("n3");
    let again = a.sync().0.paused;
    assert_eq!(again[0].count, 4);
    assert!(!world.row("n0").deleted);
    a.bellhop.approve_deletes(&again[0]).unwrap();
    assert_eq!(a.sync().paused, []);
    assert!(world.row("n0").deleted && world.row("n3").deleted);
}

/// Your user has seen which records they said yes for. The number alone would let others go.
#[test]
fn a_yes_deletes_only_the_records_that_your_user_saw() {
    for (outgoing, others, syncs_before) in [
        (true, 1, false),
        (true, 1, true),
        (true, 0, false),
        (false, 1, false),
        (false, 1, true),
        (false, 0, false),
    ] {
        let world = World::new();
        let limit = |is_here| if is_here { 2 } else { 1000 };
        let a = world.device_with("a", "notes", Direction::Both, limit(outgoing));
        let b = world.device_with("b", "notes", Direction::Both, limit(!outgoing));
        for index in 0..12 {
            a.notes.put(&format!("n{index}"), "x");
        }
        settle(&[&a, &b]);
        let asked = if outgoing { &a } else { &b };
        for index in 0..4 {
            a.notes.delete(&format!("n{index}"));
        }
        a.sync();
        let seen = asked.sync().0.paused;
        assert_eq!((seen.len(), seen[0].count), (1, 4));

        // One of them comes back. Another one goes in its place, or none.
        a.notes.put("n0", "x y");
        for index in 4..4 + others {
            a.notes.delete(&format!("n{index}"));
        }
        if !outgoing {
            a.sync();
        }
        if syncs_before {
            asked.sync();
        }
        asked.bellhop.approve_deletes(&seen[0]).unwrap();
        let again = asked.sync().0.paused;
        assert_eq!((again.len(), again[0].count), (1, 3 + others));
        assert_ne!(again, seen);
        let is_there = |name: &str| match outgoing {
            true => !world.row(name).deleted,
            false => b.notes.get(name).is_some(),
        };
        assert!((0..5).all(|index| is_there(&format!("n{index}"))));
        asked.bellhop.approve_deletes(&again[0]).unwrap();
        assert_eq!(asked.sync().paused, []);
        assert!(!is_there("n1") && is_there("n0") && is_there("n4") == (others == 0));
    }
}

/// Another device changes the keys between two requests, so the sync begins again with the
/// deletions that are left.
#[test]
fn a_yes_goes_on_when_a_sync_starts_again() {
    let mut limits = MemoryLimits::default();
    limits.request.batch_writes = 1;
    let world = World::seeded_with(&mut Rng::new(1), limits);
    let a = world.device_with("a", "notes", Direction::Both, 1);
    for index in 0..9 {
        a.notes.put(&format!("n{index}"), "x");
    }
    a.sync();
    for index in 0..4 {
        a.notes.delete(&format!("n{index}"));
    }
    let paused = a.sync().0.paused;
    a.bellhop.approve_deletes(&paused[0]).unwrap();
    let (link, owner) = (a.link.clone(), world.owner.clone());
    let change_keys = move || {
        let id = owner.devices().unwrap()[0].id;
        owner
            .rename_device(id, "other", &CancelToken::new())
            .unwrap();
    };
    *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
        *link.before_write.lock().unwrap() = Some(Box::new(change_keys));
    }));
    let report = a.sync();
    assert_eq!((&report.paused[..], report.uploaded), (&[][..], 4));
}

/// A window of the app can sync only a part of its collections. The versions of the others are not
/// even read then, because all of them together can be large.
#[test]
fn a_sync_without_the_collection_keeps_the_replaced_names() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    *b.notes.keeps_remote.lock().unwrap() = true;
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    a.notes.put("n", "two from a");
    b.notes.put("n", "two from b");
    b.notes.put("m", "goes up after it");
    a.sync();
    b.sync_and_fail(&LOSE_WRITE_REPLY);
    let change = |sql: &str| {
        let state = rusqlite::Connection::open(state_file(&b.config)).unwrap();
        assert_eq!(state.execute(sql, []).unwrap(), 1);
    };
    change("UPDATE replaced SET by_row = 'unread' || by_row");
    let none: [&dyn bellhop_sync::RecordStore; 0] = [];
    let report = b.bellhop.sync_if_on(&none, &CancelToken::new());
    assert_eq!(report.unwrap().unwrap().replaced, []);
    change("UPDATE replaced SET by_row = substr(by_row, 7)");
    assert_eq!(names(&b.sync().replaced), ["n"]);
}

/// Only the device that wrote the damaged version can put another one there, and that takes an
/// edit. Until then both texts stay where they are.
#[test]
fn an_edit_waits_behind_a_damaged_version() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    let record = world.row("n").record;
    a.notes.put("n", "one two");
    a.sync();
    world.server.tamper(world.keys.account, |rows| {
        let row = rows.iter_mut().find(|row| row.record == record);
        row.unwrap().ciphertext = Bytes(vec![7; 100]);
    });
    assert_eq!(b.sync().refused_versions, 1);
    b.notes.put("n", "one three");
    b.sync();
    settle(&[&a, &b]);
    assert_eq!(b.sync().refused_versions, 1);
    let texts = || [&a, &b].map(|it| it.notes.get("n").unwrap());
    assert_eq!(texts(), ["one two", "one three"]);
    a.notes.put("n", "one two four");
    settle(&[&a, &b]);
    assert_eq!(texts(), ["four one three two"; 2]);
    assert_eq!(b.sync().refused_versions, 0);
}

/// Somebody types into the record all the time.
#[test]
fn an_edit_before_each_try_waits_for_the_next_sync() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    a.notes.put("n", "one two");
    a.sync();
    let notes = b.notes.clone();
    let types = move |count| notes.put("n", &format!("one w{count}"));
    *b.notes.always.lock().unwrap() = Some(Box::new(types));
    b.sync();
    assert_eq!(b.notes.get("n").unwrap(), "one w3");
    *b.notes.always.lock().unwrap() = None;
    settle(&[&a, &b]);
    for side in [&a, &b] {
        assert_eq!(side.notes.get("n").unwrap(), "one two w3");
    }
}

/// Both devices say that they have the picture in a file that the server cannot look for.
#[test]
fn a_server_that_takes_no_files_any_more_ends_no_sync() {
    let limits = MemoryLimits {
        file_bytes: None,
        ..MemoryLimits::default()
    };
    let world = World::seeded_with(&mut Rng::new(1), limits);
    let (a, b) = with_files(&world);
    a.notes.put_file("n", FileId([7; 16]), "picture");
    b.notes.put_file("n", FileId([8; 16]), "picture");
    a.notes.put("m", "milk");
    settle(&[&a, &b, &a]);
    assert_eq!(a.notes.file("n"), b.notes.file("n"));
    assert_eq!(b.notes.get("m").unwrap(), "milk");
    assert!(a.sync().failed[0].is_lost_file());
}
