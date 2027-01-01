//! What an app calls each day: a timer, the page with the devices, and the end of sync.

mod common;

use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bellhop_protocol::wire::Call;
use bellhop_protocol::wire::Refusal;
use bellhop_sync::internal::{CallError, Cause, Seen};
use bellhop_sync::{
    Bellhop, BoxError, CancelToken, Conflict, CurrentAccount, DeleteAccountOutcome, Direction,
    Error, ErrorAction, MergeOutcome, RecordId, SecretStore, SetupStage, SyncReport, SyncState,
    Transport, http,
};
use common::{
    Device, Fault, Hook, Link, Retry, SERVER, Why, World, answers, first_words, joined, settle,
    state_file, unknown_words,
};

fn tick(device: &Device) -> Option<SyncReport> {
    let cancel = CancelToken::new();
    device
        .bellhop
        .sync_if_on(&[&*device.notes], &cancel)
        .unwrap()
}

fn current(device: &Device) -> CurrentAccount {
    device.bellhop.current_account().unwrap().unwrap()
}

fn delete(device: &Device, account: &CurrentAccount) -> Result<DeleteAccountOutcome, Error> {
    device.bellhop.delete_account(account, &CancelToken::new())
}

fn looks(device: &Device) -> usize {
    device.store.loads.load(Ordering::Relaxed)
}

fn sent(device: &Device) -> usize {
    device.link.sent.lock().unwrap().len()
}

fn on() -> SetupStage {
    SetupStage::On {
        server: SERVER.into(),
    }
}

fn id(device: &Device) -> bellhop_sync::DeviceId {
    let devices = device.bellhop.devices().unwrap();
    devices.iter().find(|it| it.is_this_one).unwrap().id
}

#[test]
fn a_timer_leaves_the_keychain_alone_while_sync_is_off() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    for _ in 0..3 {
        assert!(tick(&a).is_none());
        assert!(!a.bellhop.is_on());
    }
    assert_eq!((looks(&a), sent(&a)), (0, 0));
    assert!(!a.config.data_dir.exists());

    // While it is on, one look after each start is enough.
    a.join(&world.owner).unwrap();
    a.restart();
    let before = looks(&a);
    assert!(a.bellhop.is_on());
    for _ in 0..3 {
        assert!(tick(&a).is_some());
    }
    assert_eq!(looks(&a), before + 1);

    a.bellhop.disconnect().unwrap();
    let before = (looks(&a), sent(&a));
    assert!(tick(&a).is_none());
    a.restart();
    assert!(tick(&a).is_none());
    assert_eq!((looks(&a), sent(&a)), before);
}

/// Your user turns sync off in the middle of one, and no error is shown for that.
#[test]
fn a_timer_says_nothing_when_sync_goes_off_meanwhile() {
    let world = World::new();
    let a = world.device("a");
    a.notes.put("n", "one");
    let (turn_off, wait) = a.turn_off();
    *a.link.before_write.lock().unwrap() = Some(turn_off);
    assert!(tick(&a).is_none());
    wait();
    assert!(!a.bellhop.is_on());
}

#[test]
fn the_devices_come_while_a_sync_sends_records() {
    let world = World::new();
    let a = world.device("a");
    let b = world.device("b");
    a.notes.put("n", "one");
    let bellhop = a.bellhop.clone();
    let (tell, told) = std::sync::mpsc::channel();
    *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
        let devices = bellhop.refresh_devices(&CancelToken::new()).unwrap();
        tell.send((devices.len(), bellhop.is_on())).unwrap();
    }));
    a.sync();
    assert_eq!(told.recv().unwrap(), (3, true));

    // Nothing but the list was asked for.
    let before = sent(&b);
    b.bellhop.refresh_devices(&CancelToken::new()).unwrap();
    assert_eq!(b.link.sent.lock().unwrap()[before..], [Call::DeviceState]);
    b.bellhop.disconnect().unwrap();
    let off = b.bellhop.refresh_devices(&CancelToken::new());
    assert!(matches!(off.why(), Err(Cause::Left)));
    assert!(matches!(
        b.bellhop.start_pairing(&CancelToken::new()).why(),
        Err(Cause::Left)
    ));
}

/// The server has the older keys, so the list comes only after new ones.
#[test]
fn the_devices_come_after_a_restore_of_the_server() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    a.bellhop
        .remove_device(id(&c), &CancelToken::new())
        .unwrap();
    world.server.restore(backup);
    let devices = a.bellhop.refresh_devices(&CancelToken::new()).unwrap();
    let mut names: Vec<_> = devices.into_iter().map(|it| it.name).collect();
    names.sort();
    assert_eq!(names, ["a", "b", "owner"]);
}

#[test]
fn a_deleted_account_turns_sync_off() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    settle(&[&a, &b]);
    assert_eq!(
        delete(&a, &current(&a)).unwrap(),
        DeleteAccountOutcome::Deleted
    );
    assert!(!a.bellhop.is_on() && !a.has_account());
    assert!(!state_file(&a.config).exists());
    assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);
    assert_eq!(a.notes.get("n").unwrap(), "one");
    // The other device only hears that it is not in the account.
    let result = b.try_sync(&CancelToken::new());
    assert!(matches!(
        result,
        Err(Cause::Call(CallError::Refused(Refusal::Unauthorized)))
    ));
    assert_eq!(
        delete(&b, &current(&b)).unwrap(),
        DeleteAccountOutcome::GoneOrRemoved
    );
    assert!(!b.bellhop.is_on());
}

#[test]
fn a_lost_answer_to_the_deletion_ends_well() {
    for (fault, ended) in [
        (Fault::LostRequest, DeleteAccountOutcome::Deleted),
        (Fault::LostReply, DeleteAccountOutcome::GoneOrRemoved),
    ] {
        let world = World::new();
        let a = world.device("a");
        *a.link.faults.lock().unwrap() = [fault].into();
        assert!(delete(&a, &current(&a)).unwrap_err().can_retry());
        assert!(a.bellhop.is_on());
        assert_eq!(delete(&a, &current(&a)).unwrap(), ended);
        assert!(!a.bellhop.is_on() && !a.has_account());

        // The keychain says no, and the same call goes on.
        let world = World::new();
        let a = world.device("a");
        a.store.faults.lock().unwrap().push_back(fault);
        let result = delete(&a, &current(&a));
        assert!(matches!(result.why(), Err(Cause::SecretStore(_))));
        assert_eq!(
            delete(&a, &current(&a)).unwrap(),
            DeleteAccountOutcome::GoneOrRemoved
        );
        assert!(!a.bellhop.is_on() && !a.has_account());
    }
}

/// While the deletion is on its way, or before your user presses the button again, this
/// device gets another account.
#[test]
fn a_late_answer_to_a_deletion_leaves_the_next_account_alone() {
    for is_removed in [false, true] {
        let world = World::new();
        let a = world.device("a");
        let first = current(&a);
        let (bellhop, invite) = (a.bellhop.clone(), world.server.invite());
        let (owner, this) = (world.owner.clone(), a.devices());
        let this = this.iter().find(|it| it.is_this_one).unwrap().id;
        *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
            if is_removed {
                owner.remove_device(this, &CancelToken::new()).unwrap();
            }
            bellhop.disconnect().unwrap();
            let new = first_words(&bellhop);
            bellhop
                .create_account(SERVER, &invite, &answers(&new), &CancelToken::new())
                .unwrap();
        }));
        let expected = if is_removed {
            DeleteAccountOutcome::GoneOrRemoved
        } else {
            DeleteAccountOutcome::Deleted
        };
        assert_eq!(delete(&a, &first).unwrap(), expected);
        assert!(a.bellhop.is_on() && a.has_account());
        a.notes.put("n", "one");
        assert_eq!(tick(&a).unwrap().uploaded, 1);

        let before = sent(&a);
        assert!(matches!(delete(&a, &first).why(), Err(Cause::Left)));
        assert_eq!(sent(&a), before);
        assert!(tick(&a).is_some());
    }
}

/// An app with two of them would else delete one account, and turn the other one off.
#[test]
fn an_account_of_another_bellhop_is_not_deleted() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    assert!(matches!(delete(&a, &current(&b)).why(), Err(Cause::Left)));
    assert!(tick(&a).is_some() && tick(&b).is_some());
}

#[test]
fn a_removed_device_hears_gone_or_removed() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.bellhop
        .remove_device(id(&b), &CancelToken::new())
        .unwrap();
    assert_eq!(
        delete(&b, &current(&b)).unwrap(),
        DeleteAccountOutcome::GoneOrRemoved
    );
    assert!(!b.bellhop.is_on());
    // The account is still there for the others.
    a.sync();
}

fn n() -> RecordId {
    let [collection, name] = ["notes", "n"].map(str::to_owned);
    RecordId { collection, name }
}

#[test]
fn each_problem_is_named_alone() {
    let world = World::new();
    let mut a = world.device_with("a", "notes", Direction::Both, 1);
    a.config.delete_pause_percent = 50;
    a.restart();
    a.notes.put("n", "one");
    a.notes.put("m", "one");
    a.sync();
    a.notes.delete("n");
    a.notes.delete("m");
    let paused = a.sync().0;
    assert!(!paused.paused.is_empty() && !paused.problems().is_empty());

    let problems: [fn(&mut SyncReport); 4] = [
        |it| it.needs_update.push(n()),
        |it| it.no_room.push(n()),
        |it| it.refused_versions = 1,
        |it| it.too_large = 1,
    ];
    for problem in problems {
        let mut report = SyncReport::default();
        problem(&mut report);
        assert_eq!(report.problems().len(), 1, "{report:?}");
    }
}

#[test]
fn a_sync_that_only_worked_needs_none() {
    let mut report = SyncReport::default();
    assert_eq!(report.problems(), []);
    report.uploaded = 1;
    report.conflict_copies.push(n());
    report.under_old_key = 1;
    report.unfinished = true;
    assert_eq!(report.problems(), []);
}

/// The name of the copy for a version from this device.
fn copy(name: &str, device: &str, number: u128) -> String {
    let mut conflict = Conflict::new(name, None, b"ours", b"theirs");
    (conflict.device, conflict.copy_number) = (device, number);
    let MergeOutcome::KeepBoth { copy, content } = conflict.keep_both_suffixed() else {
        panic!("one version is lost");
    };
    assert_eq!(content, b"theirs");
    copy
}

const NUMBER: u128 = 0x3f9a_1c00_1122_3344_5566_7788_99aa_bbcc;

#[test]
fn the_same_conflict_gives_the_same_name() {
    let name = |name| copy(name, "Phone", NUMBER);
    assert_eq!(name("plan.md"), "plan (from Phone 3f9a1c).md");
    assert_eq!(name("a.b/plan"), "a.b/plan (from Phone 3f9a1c)");
    assert_eq!(name("a/plan.v2.md"), "a/plan.v2 (from Phone 3f9a1c).md");
    assert_eq!(name("a/.env"), "a/.env (from Phone 3f9a1c)");
    assert_eq!(name("plan.md"), name("plan.md"));
    // A folder on Windows.
    assert_eq!(name("a.b\\plan"), "a.b\\plan (from Phone 3f9a1c)");
    assert_ne!(name("plan.md"), copy("plan.md", "Phone", 1 << 104));

    let mut conflict = Conflict::new("n", None, b"ours", b"theirs");
    conflict.copy_number = NUMBER;
    let MergeOutcome::KeepBoth { copy, .. } = conflict.keep_both_uuid() else {
        panic!("one version is lost");
    };
    assert_eq!(copy, "3f9a1c00-1122-3344-5566-778899aabbcc");
}

/// A changed app can send any name, and this one becomes a part of a path.
#[test]
fn a_device_name_with_a_slash_makes_no_folder() {
    assert_eq!(
        copy("a/plan.md", "../..\\x\n\0", NUMBER),
        "a/plan (from ..-..-x 3f9a1c).md"
    );
    // What Windows allows in no name.
    assert_eq!(
        copy("plan.md", "a<b>c:d\"e|f?g*", NUMBER),
        "plan (from a-b-c-d-e-f-g- 3f9a1c).md"
    );
    let long = copy("plan.md", &"ü".repeat(500), NUMBER);
    assert_eq!(long.matches('ü').count(), 64);
}

#[test]
fn a_half_finished_pairing_is_not_on() {
    let world = World::new();
    let mut phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    phone.bellhop.join_account(&pairing.code()).unwrap();
    for _ in 0..2 {
        assert!(!phone.bellhop.is_on());
        assert!(tick(&phone).is_none());
        assert!(matches!(
            phone.bellhop.setup_stage().unwrap(),
            SetupStage::Joining { .. }
        ));
        // One look, because the file only says that something had begun.
        let before = looks(&phone);
        phone.restart();
        assert!((0..3).all(|_| tick(&phone).is_none()));
        assert_eq!(looks(&phone), before + 1);
    }
    phone.bellhop.poll_setup(&CancelToken::new()).unwrap();
    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
    joiner.confirm(&CancelToken::new()).unwrap();
    joined(phone.bellhop.poll_setup(&CancelToken::new()).unwrap());
    assert!(phone.bellhop.is_on());
}

/// An icon asks all the time, also while a sync waits for the server or for your app.
#[test]
fn is_on_answers_during_a_sync() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    b.notes.put("n", "one");
    b.sync();
    a.notes.put("m", "one");
    let (tell, told) = std::sync::mpsc::channel();
    let ask = |bellhop: Bellhop, tell: std::sync::mpsc::Sender<bool>| {
        Box::new(move || tell.send(bellhop.is_on()).unwrap())
    };
    *a.notes.meanwhile.lock().unwrap() = Some(ask(a.bellhop.clone(), tell.clone()));
    *a.link.before_write.lock().unwrap() = Some(ask(a.bellhop.clone(), tell));
    a.sync();
    assert_eq!(told.try_iter().collect::<Vec<_>>(), [true, true]);
}

/// Begins or ends something, and says whether it worked.
type Act = fn(&World, &Device) -> bool;

/// The keychain says no at each change, and has done it or not. With a restart after it
/// and without one.
#[test]
fn is_on_is_right_after_every_stop() {
    let begin: [(&str, Act); 4] = [
        ("create", |world, a| {
            let create = || {
                let words = a.bellhop.prepare_first_recovery_words()?;
                let (invite, typed) = (world.server.invite(), answers(&words));
                (a.bellhop).create_account(SERVER, &invite, &typed, &CancelToken::new())
            };
            create().is_ok()
        }),
        ("join", |world, a| {
            let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
            let join = || {
                a.bellhop.join_account(&pairing.code())?;
                a.bellhop.poll_setup(&CancelToken::new())?;
                let joiner = pairing.poll(&CancelToken::new())?.unwrap();
                a.bellhop.poll_setup(&CancelToken::new())?;
                joiner.confirm(&CancelToken::new())?;
                a.bellhop.poll_setup(&CancelToken::new()).map(joined)
            };
            join().is_ok()
        }),
        ("finish", |world, a| {
            let recovery = a
                .bellhop
                .start_recovery(SERVER, &world.words, &CancelToken::new())
                .unwrap();
            recovery.finish_keeping(&[], &CancelToken::new()).is_ok()
        }),
        ("disconnect", |_, a| a.bellhop.disconnect().is_ok()),
    ];
    let faults = [Fault::LostRequest, Fault::LostReply];
    for ((what, act), fault) in begin.into_iter().flat_map(|it| faults.map(|f| (it, f))) {
        for restarts in [false, true] {
            for at in 0.. {
                let world = World::new();
                let mut a = if what == "disconnect" {
                    world.device("a")
                } else {
                    world.stranger("a", "notes", Direction::Both)
                };
                let mut stop = vec![Fault::None; at];
                stop.push(fault);
                *a.store.faults.lock().unwrap() = stop.into();
                let worked = act(&world, &a);
                let is_over = !a.store.faults.lock().unwrap().is_empty();
                a.store.faults.lock().unwrap().clear();
                if restarts {
                    a.restart();
                }
                let story = format!("{what} {fault:?} at {at}, restarts: {restarts}");
                assert_eq!(worked, is_over, "{story}");
                assert!(!a.bellhop.is_on() || a.has_account(), "{story}");
                let synced = tick(&a).is_some();
                assert_eq!(synced, a.has_account(), "{story}");
                assert_eq!(a.bellhop.is_on(), synced, "{story}");
                assert_eq!(a.bellhop.setup_stage().unwrap() == on(), synced, "{story}");
                if is_over {
                    break;
                }
            }
        }
    }
}

/// The app ends right after the keychain, so the file is still there.
#[test]
fn a_stop_while_sync_goes_off_is_never_on() {
    let world = World::new();
    let mut a = world.device("a");
    let files = ["", "-wal"].map(|end| {
        let mut path = state_file(&a.config).into_os_string();
        path.push(end);
        std::path::PathBuf::from(path)
    });
    let (tell, told) = std::sync::mpsc::channel();
    let kept = files.clone();
    *a.store.meanwhile.lock().unwrap() = Some(Box::new(move || {
        tell.send(kept.map(|it| std::fs::read(it).unwrap()))
            .unwrap();
    }));
    a.bellhop.disconnect().unwrap();
    for (file, bytes) in files.iter().zip(told.recv().unwrap()) {
        std::fs::write(file, bytes).unwrap();
    }
    a.restart();
    assert!(!a.bellhop.is_on() && !files[0].exists());
}

#[test]
fn nothing_replaces_an_account_whose_file_is_lost() {
    let world = World::new();
    let mut a = world.device("a");
    a.restart();
    std::fs::remove_dir_all(&a.config.data_dir).unwrap();
    a.restart();
    let item = a.store.loads.load(Ordering::Relaxed);
    let made = a.bellhop.create_account(
        SERVER,
        &world.server.invite(),
        &[""; 3],
        &CancelToken::new(),
    );
    assert!(matches!(made.why(), Err(Cause::HasAccount)));
    let joined = a.bellhop.join_account(
        &world
            .owner
            .start_pairing(&CancelToken::new())
            .unwrap()
            .code(),
    );
    assert!(matches!(joined.why(), Err(Cause::HasAccount)));
    let recovery = a.look(&world.words).unwrap();
    assert!(matches!(
        recovery.finish_keeping(&[], &CancelToken::new()).why(),
        Err(Cause::HasAccount)
    ));
    assert!(a.has_account() && looks(&a) > item);
}

/// The keychain has deleted the item and says no, or somebody else has deleted it, while the
/// account is open.
#[test]
fn an_open_account_without_its_item_ends_with_the_next_look() {
    for deletes in [false, true] {
        let world = World::new();
        let mut a = world.device("a");
        a.sync();
        if deletes {
            a.store.faults.lock().unwrap().push_back(Fault::LostReply);
            assert!(delete(&a, &current(&a)).is_err());
        } else {
            a.store.delete().unwrap();
        }
        assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);
        assert!(!a.bellhop.is_on() && tick(&a).is_none());
        let result = a.try_sync(&CancelToken::new());
        assert!(matches!(result, Err(Cause::Left)));
        a.restart();
        assert!(!a.bellhop.is_on() && tick(&a).is_none());
        assert!(!state_file(&a.config).exists());
        let words = first_words(&a.bellhop);
        a.bellhop
            .create_account(
                SERVER,
                &world.server.invite(),
                &answers(&words),
                &CancelToken::new(),
            )
            .unwrap();
        assert!(tick(&a).is_some());
    }
}

/// The same while other threads use the account: one opens it, and one saves its item.
#[test]
fn a_look_that_finds_no_item_ends_the_account_for_every_thread() {
    for _ in 0..50 {
        let world = World::new();
        let a = world.device("a");
        let (account, bellhop) = (current(&a), a.bellhop.clone());
        let is_over = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !is_over.load(Ordering::Relaxed) {
                    a.bellhop.current_account().unwrap();
                }
            });
            // It waits for the keychain while the look has it.
            *a.store.after_load.lock().unwrap() = Some(Box::new(move || {
                std::thread::spawn(move || bellhop.acknowledge_devices(&[]));
            }));
            a.store.delete().unwrap();
            let stage = a.bellhop.setup_stage().unwrap();
            let (is_on, result) = (a.bellhop.is_on(), a.bellhop.devices());
            is_over.store(true, Ordering::Relaxed);
            assert_eq!(stage, SetupStage::Off);
            assert!(!is_on && matches!(result.why(), Err(Cause::Left)));
        });
        assert!(matches!(delete(&a, &account).why(), Err(Cause::Left)));
        assert!(!a.has_account() && tick(&a).is_none());
    }
}

/// The same while the account opens after a restart.
#[test]
fn an_account_that_ends_while_it_opens_is_not_on() {
    let world = World::new();
    let mut a = world.device("a");
    let hook = hook_into(&mut a);
    let (bellhop, store) = (a.bellhop.clone(), a.store.clone());
    *hook.lock().unwrap() = Some(Box::new(move || {
        store.delete().unwrap();
        assert_eq!(bellhop.setup_stage().unwrap(), SetupStage::Off);
    }));
    // What opened is over at once.
    drop(a.bellhop.devices());
    assert!(!a.bellhop.is_on() && a.bellhop.devices().is_err());
    assert!(tick(&a).is_none());
}

/// The list of an account that has ended must not stand on the page of the next one.
#[test]
fn a_late_list_of_the_devices_is_refused() {
    let world = World::new();
    let a = world.device("a");
    let (turn_off, wait) = a.turn_off();
    *a.link.before_state.lock().unwrap() = Some(turn_off);
    let list = a.bellhop.refresh_devices(&CancelToken::new());
    assert!(matches!(list.why(), Err(Cause::Left)));
    wait();
}

/// The button "Cancel" on each page of the setup.
#[test]
fn cancel_ends_no_account() {
    let world = World::new();
    // Nothing has begun.
    let a = world.stranger("a", "notes", Direction::Both);
    assert_eq!(a.bellhop.cancel_setup().unwrap(), SetupStage::Off);

    // No yes from the server yet.
    let words = first_words(&a.bellhop);
    *a.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    assert!(
        a.bellhop
            .create_account(
                SERVER,
                &world.server.invite(),
                &answers(&words),
                &CancelToken::new()
            )
            .is_err()
    );
    assert_eq!(a.bellhop.cancel_setup().unwrap(), SetupStage::Off);
    assert!(a.store.load().unwrap().is_none() && !state_file(&a.config).exists());
    assert!(matches!(
        a.bellhop.poll_setup(&CancelToken::new()).why(),
        Err(Cause::Left)
    ));

    // Nobody has said yes on the other device.
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    a.bellhop.join_account(&pairing.code()).unwrap();
    a.bellhop.poll_setup(&CancelToken::new()).unwrap();
    pairing.poll(&CancelToken::new()).unwrap().unwrap();
    assert_eq!(a.bellhop.cancel_setup().unwrap(), SetupStage::Off);
    assert!(a.store.load().unwrap().is_none());
    assert!(matches!(
        a.bellhop.poll_setup(&CancelToken::new()).why(),
        Err(Cause::Left)
    ));

    // The yes was faster.
    a.join(&world.owner).unwrap();
    assert_eq!(a.bellhop.cancel_setup().unwrap(), on());
    assert!(a.bellhop.is_on() && tick(&a).is_some());
}

/// A page that waits for the server has a button too.
#[test]
fn cancel_does_not_wait_for_a_request() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    let bellhop = a.bellhop.clone();
    *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(bellhop.cancel_setup().unwrap(), SetupStage::Off);
    }));
    let words = first_words(&a.bellhop);
    let made = a.bellhop.create_account(
        SERVER,
        &world.server.invite(),
        &answers(&words),
        &CancelToken::new(),
    );
    assert!(matches!(made.why(), Err(Cause::Left)));
    assert!(!a.has_account() && !a.bellhop.is_on());
    assert!(tick(&a).is_none());
}

/// A link that does something the next time that Bellhop asks for an address, which is after
/// a call has begun.
struct Hooked(Arc<Link>, Arc<Mutex<Option<Hook>>>);

impl Transport for Hooked {
    fn send(
        &self,
        request: http::Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<http::Response<Box<dyn Read + Send>>, BoxError> {
        self.0.send(request, timeout)
    }

    fn accepts(&self, _: &str) -> bool {
        let happens = self.1.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        true
    }
}

fn with_hook(world: &World) -> (Device, Arc<Mutex<Option<Hook>>>) {
    let mut a = world.stranger("a", "notes", Direction::Both);
    let hook = hook_into(&mut a);
    (a, hook)
}

/// Starts the app again, with such a link.
fn hook_into(a: &mut Device) -> Arc<Mutex<Option<Hook>>> {
    let hook = Arc::<Mutex<Option<Hook>>>::default();
    let link = Hooked(a.link.clone(), hook.clone());
    a.bellhop = Bellhop::open_with(a.config.clone(), link, a.store.clone()).unwrap();
    hook
}

/// Your user cancels in the first moment, and may throw the words away.
#[test]
fn cancel_also_ends_what_has_only_just_begun() {
    let world = World::new();
    let (a, hook) = with_hook(&world);
    let code = world
        .owner
        .start_pairing(&CancelToken::new())
        .unwrap()
        .code();
    let words = first_words(&a.bellhop);
    let begin: [&dyn Fn() -> Result<(), Error>; 2] = [
        &|| {
            (a.bellhop.create_account(
                SERVER,
                &world.server.invite(),
                &answers(&words),
                &CancelToken::new(),
            ))
            .map(drop)
        },
        &|| a.bellhop.join_account(&code),
    ];
    for (at, begin) in begin.into_iter().enumerate() {
        for forgets in [false, true] {
            let (bellhop, store) = (a.bellhop.clone(), a.store.clone());
            *hook.lock().unwrap() = Some(Box::new(move || {
                if forgets {
                    // The other thread does the rest when this one lets go.
                    let (tell, told) = std::sync::mpsc::channel();
                    *store.meanwhile.lock().unwrap() =
                        Some(Box::new(move || tell.send(()).unwrap()));
                    std::thread::spawn(move || bellhop.disconnect());
                    told.recv().unwrap();
                } else {
                    assert_eq!(bellhop.cancel_setup().unwrap(), SetupStage::Off);
                }
            }));
            let before = sent(&a);
            assert!(matches!(begin().why(), Err(Cause::Left)), "{at} {forgets}");
            assert_eq!(sent(&a), before);
            assert!(hook.lock().unwrap().is_none());
            assert!(!a.bellhop.is_on() && a.store.load().unwrap().is_none());
        }
    }
    // The next one is meant.
    begin[0]().unwrap();
}

/// Your user has begun an account, clicks on "Join" and opens the page with the words again.
#[test]
fn the_page_with_the_first_words_ends_what_has_only_just_begun() {
    let world = World::new();
    let (a, hook) = with_hook(&world);
    let (never, words) = (CancelToken::new(), first_words(&a.bellhop));
    let made = (a.bellhop).create_account(SERVER, "guess", &answers(&words), &never);
    assert!(made.is_err());
    let begun = a.bundle_of("creating").keys;
    let code = world.owner.start_pairing(&never).unwrap().code();
    let bellhop = a.bellhop.clone();
    *hook.lock().unwrap() = Some(Box::new(move || drop(first_words(&bellhop))));
    assert!(matches!(
        a.bellhop.join_account(&code).why(),
        Err(Cause::Left)
    ));
    let invite = world.server.invite();
    (a.bellhop)
        .retry_with_invite(SERVER, &invite, &never)
        .unwrap();
    assert!(a.keys() == begun);
}

/// A slow answer to the first words must not come back under the list of the second ones.
#[test]
fn a_late_look_takes_no_place() {
    let world = World::new();
    let (a, hook) = with_hook(&world);
    let bellhop = a.bellhop.clone();
    *hook.lock().unwrap() = Some(Box::new(move || {
        bellhop.cancel_setup().unwrap();
    }));
    assert!(matches!(a.look(&world.words), Err(Cause::Left)));
    assert!(a.bellhop.pending_recovery().is_none());

    // Wrong words, and by then your user has typed others.
    let (bellhop, words) = (a.bellhop.clone(), world.words.clone());
    *hook.lock().unwrap() = Some(Box::new(move || {
        drop(
            bellhop
                .start_recovery(SERVER, &words, &CancelToken::new())
                .unwrap(),
        )
    }));
    let wrong = a.look(&unknown_words());
    assert!(matches!(wrong, Err(Cause::Left)));
    assert!(a.bellhop.pending_recovery().is_some());

    let (bellhop, words) = (a.bellhop.clone(), world.words.clone());
    let (tell, told) = std::sync::mpsc::channel();
    *hook.lock().unwrap() = Some(Box::new(move || {
        tell.send(
            bellhop
                .start_recovery(SERVER, &words, &CancelToken::new())
                .unwrap(),
        )
        .unwrap();
    }));
    assert!(matches!(a.look(&world.words), Err(Cause::Left)));
    // It is the second one: a first try there closes the one that `recovery` returns.
    let (second, last) = (told.recv().unwrap(), a.bellhop.pending_recovery().unwrap());
    *a.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    assert!(second.finish_keeping(&[], &CancelToken::new()).is_err());
    let other = second.devices()[0].id;
    assert!(matches!(
        last.finish_keeping(&[other], &CancelToken::new()).why(),
        Err(Cause::Outdated(Seen::Recovery))
    ));
}

/// A window that works by commands keeps nothing between the list and the tries.
#[test]
fn a_recovery_is_kept_until_it_works() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    assert!(a.bellhop.pending_recovery().is_none());
    a.look(&world.words).unwrap();
    let names = |bellhop: &Bellhop| bellhop.pending_recovery().unwrap().devices().len();
    assert_eq!(names(&a.bellhop), 1);
    let finish = || {
        a.bellhop
            .pending_recovery()
            .unwrap()
            .finish_keeping(&[], &CancelToken::new())
    };
    for fault in [Fault::LostRequest, Fault::LostReply] {
        *a.link.faults.lock().unwrap() = [Fault::None, Fault::None, fault].into();
        assert!(finish().is_err_and(|error| error.can_retry()));
    }
    a.store.refuse();
    assert!(matches!(finish().why(), Err(Cause::SecretStore(_))));
    finish().unwrap();
    assert_eq!(a.devices().len(), 1);
    assert!(a.bellhop.pending_recovery().is_none());

    // After a cancel there is none, and the old one is over when it was tried.
    for tried in [false, true] {
        let b = world.stranger("b", "notes", Direction::Both);
        let recovery = b.look(&world.words).unwrap();
        if tried {
            *b.link.faults.lock().unwrap() = [Fault::LostRequest].into();
            assert!(recovery.finish_keeping(&[], &CancelToken::new()).is_err());
        }
        assert_eq!(b.bellhop.cancel_setup().unwrap(), SetupStage::Off);
        assert!(b.bellhop.pending_recovery().is_none());
        // The page of before can still have it, and a button there does nothing now.
        let before = sent(&b);
        assert!(matches!(
            recovery.finish_keeping(&[], &CancelToken::new()).why(),
            Err(Cause::Left)
        ));
        assert_eq!(sent(&b), before);
        assert!(!b.has_account());
    }

    // One that was removed looks first, and gives its account up after that.
    let c = world.stranger("c", "notes", Direction::Both);
    c.look(&world.words).unwrap();
    c.bellhop.disconnect().unwrap();
    assert!(c.bellhop.pending_recovery().is_some());
}

/// The first try can have worked, with the first list.
#[test]
fn another_list_after_a_try_is_refused() {
    let world = World::new();
    let b = world.device("b");
    let a = world.stranger("a", "notes", Direction::Both);
    let recovery = a.look(&world.words).unwrap();
    let all: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
    *a.link.faults.lock().unwrap() = [Fault::None, Fault::None, Fault::LostReply].into();
    assert!(
        recovery
            .finish_keeping(&all, &CancelToken::new())
            .is_err_and(|error| error.can_retry())
    );
    let before = sent(&a);
    assert!(matches!(
        recovery
            .finish_keeping(&[id(&b)], &CancelToken::new())
            .why(),
        Err(Cause::Outdated(Seen::Recovery))
    ));
    assert_eq!(sent(&a), before);
    // The order says nothing.
    let turned: Vec<_> = all.iter().rev().copied().collect();
    recovery
        .finish_keeping(&turned, &CancelToken::new())
        .unwrap();
    assert_eq!(a.devices().len(), 3);
    b.sync();
}

/// The note is in a file that anything can happen to, and `open` never fails for it.
#[test]
fn a_reader_of_the_note_never_holds_up_the_start() {
    let world = World::new();
    let mut a = world.device("a");
    a.sync();
    let file = state_file(&a.config);
    let side = |end: &str| {
        let mut path = file.clone().into_os_string();
        path.push(end);
        std::path::PathBuf::from(path)
    };

    // The app is gone at once, so the note is only in the file beside it.
    let kept: Vec<_> = ["", "-wal"]
        .map(|end| (end, std::fs::read(side(end)).unwrap()))
        .into();
    a.restart();
    for (end, bytes) in kept {
        std::fs::write(side(end), bytes).unwrap();
    }
    a.restart();
    assert!(a.bellhop.is_on());
    assert!(tick(&a).is_some());

    a.restart();
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, "no database").unwrap();
    a.restart();
    for _ in 0..2 {
        let state = a.bellhop.status().state;
        assert_eq!(state, SyncState::Failed(ErrorAction::Fatal));
        assert_eq!(a.bellhop.setup_stage().unwrap(), on());
    }
    assert!(matches!(
        a.bellhop
            .sync_if_on(&[&*a.notes], &CancelToken::new())
            .why(),
        Err(Cause::State(_))
    ));
    std::fs::write(&file, good).unwrap();
    a.restart();
    assert!(a.bellhop.is_on());
    assert!(tick(&a).is_some());
}
