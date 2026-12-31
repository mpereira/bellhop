//! What an app calls each day: a timer, the page with the devices, and the end of sync.

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use bellhop_protocol::wire::Call;
use bellhop_sync::{
    Account, Bellhop, CallError, CancelToken, DeleteAccountOutcome, Direction, Error, ErrorAction,
    MergeOutcome, Recovery, RecoveryWords, Refusal, Remote, SecretStore, Seen, SetupStage,
    SyncReport, SyncState,
};
use common::{Device, Fault, Hook, SERVER, World, joined, settle, state_file};

fn tick(device: &Device) -> Option<SyncReport> {
    let cancel = CancelToken::default();
    device
        .bellhop
        .sync_if_on(&[&*device.notes], &cancel)
        .unwrap()
}

fn delete(device: &Device, account: &Account) -> Result<DeleteAccountOutcome, Error> {
    device
        .bellhop
        .delete_account(account, &CancelToken::default())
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
    let devices = device.account().devices();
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
    a.start();
    let before = looks(&a);
    assert!(a.bellhop.is_on());
    for _ in 0..3 {
        assert!(tick(&a).is_some());
    }
    assert_eq!(looks(&a), before + 1);

    a.bellhop.disconnect().unwrap();
    let before = (looks(&a), sent(&a));
    assert!(tick(&a).is_none());
    a.start();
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
        let devices = bellhop.refresh_devices(&CancelToken::default()).unwrap();
        tell.send((devices.len(), bellhop.is_on())).unwrap();
    }));
    a.sync();
    assert_eq!(told.recv().unwrap(), (3, true));

    // Nothing but the list was asked for.
    let before = sent(&b);
    b.bellhop.refresh_devices(&CancelToken::default()).unwrap();
    assert_eq!(b.link.sent.lock().unwrap()[before..], [Call::DeviceState]);
    b.bellhop.disconnect().unwrap();
    let off = b.bellhop.refresh_devices(&CancelToken::default());
    assert!(matches!(off, Err(Error::Left)));
    assert!(matches!(b.bellhop.start_pairing(), Err(Error::Left)));
}

/// The server has the older keys, so the list comes only after new ones.
#[test]
fn the_devices_come_after_a_restore_of_the_server() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    settle(&[&a, &b, &c]);
    let backup = world.server.backup();
    a.account().remove_device(id(&c)).unwrap();
    world.server.restore(backup);
    let devices = a.bellhop.refresh_devices(&CancelToken::default()).unwrap();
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
        delete(&a, a.account()).unwrap(),
        DeleteAccountOutcome::Deleted
    );
    assert!(!a.bellhop.is_on() && !a.has_account());
    assert!(!state_file(&a.config).exists());
    assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);
    assert_eq!(a.notes.get("n").unwrap(), "one");
    // The other device only hears that it is not in the account.
    let result = b.try_sync(&CancelToken::default());
    assert!(matches!(
        result,
        Err(Error::Call(CallError::Refused(Refusal::Unauthorized)))
    ));
    assert_eq!(
        delete(&b, b.account()).unwrap(),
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
        assert!(delete(&a, a.account()).unwrap_err().can_retry());
        assert!(a.bellhop.is_on());
        assert_eq!(delete(&a, a.account()).unwrap(), ended);
        assert!(!a.bellhop.is_on() && !a.has_account());

        // The keychain says no, and the same call goes on.
        let world = World::new();
        let a = world.device("a");
        a.store.faults.lock().unwrap().push_back(fault);
        let result = delete(&a, a.account());
        assert!(matches!(result, Err(Error::SecretStore(_))));
        assert_eq!(
            delete(&a, a.account()).unwrap(),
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
        let mut a = world.device("a");
        let first = a.account.take().unwrap();
        let (bellhop, invite) = (a.bellhop.clone(), world.server.invite());
        let (owner, this) = (world.owner.clone(), first.devices());
        let this = this.iter().find(|it| it.is_this_one).unwrap().id;
        *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
            if is_removed {
                owner.remove_device(this).unwrap();
            }
            bellhop.disconnect().unwrap();
            bellhop
                .create_account(&invite, &RecoveryWords::random())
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
        assert!(matches!(delete(&a, &first), Err(Error::Left)));
        assert_eq!(sent(&a), before);
        assert!(tick(&a).is_some());
    }
}

/// An app with two of them would else delete one account, and turn the other one off.
#[test]
fn an_account_of_another_bellhop_is_not_deleted() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    assert!(matches!(delete(&a, b.account()), Err(Error::Left)));
    assert!(tick(&a).is_some() && tick(&b).is_some());
}

#[test]
fn a_removed_device_hears_gone_or_removed() {
    let world = World::new();
    let (a, b) = (world.device("a"), world.device("b"));
    a.account().remove_device(id(&b)).unwrap();
    assert_eq!(
        delete(&b, b.account()).unwrap(),
        DeleteAccountOutcome::GoneOrRemoved
    );
    assert!(!b.bellhop.is_on());
    // The account is still there for the others.
    a.sync();
}

#[test]
fn each_problem_alone_needs_attention() {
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
    assert!(!paused.paused.is_empty() && paused.needs_attention());

    let problems: [fn(&mut SyncReport); 5] = [
        |it| it.failed.push(("n".into(), "why".into())),
        |it| it.no_room.push("n".into()),
        |it| it.no_file.push("n".into()),
        |it| it.refused_versions = 1,
        |it| it.too_large = 1,
    ];
    for problem in problems {
        let mut report = SyncReport::default();
        problem(&mut report);
        assert!(report.needs_attention(), "{report:?}");
    }
}

#[test]
fn a_sync_that_only_worked_needs_none() {
    let mut report = SyncReport::default();
    assert!(!report.needs_attention());
    report.uploaded = 1;
    report.conflict_copies.push("n".into());
    report.undecided.push("n".into());
    report.under_old_key = 1;
    report.unfinished = true;
    assert!(!report.needs_attention());
}

/// The name of the copy for a version from this device.
fn copy(name: &str, device: &str, number: u128) -> String {
    let content = b"theirs".to_vec();
    let remote = Remote {
        content: &content,
        device,
        stays: None,
        copy_number: number,
    };
    let MergeOutcome::KeepBoth { copy, content } = MergeOutcome::keep_both_suffixed(name, remote)
    else {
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

    let content = b"theirs".to_vec();
    let remote = Remote {
        content: &content,
        device: "Phone",
        stays: None,
        copy_number: NUMBER,
    };
    let MergeOutcome::KeepBoth { copy, .. } = MergeOutcome::keep_both_uuid(remote) else {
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
    let pairing = world.owner.start_pairing().unwrap();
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
        phone.start();
        assert!((0..3).all(|_| tick(&phone).is_none()));
        assert_eq!(looks(&phone), before + 1);
    }
    phone.bellhop.poll_setup().unwrap();
    pairing.poll().unwrap().unwrap();
    pairing.confirm(&CancelToken::default()).unwrap();
    joined(phone.bellhop.poll_setup().unwrap());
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
            let words = RecoveryWords::random();
            a.bellhop
                .create_account(&world.server.invite(), &words)
                .is_ok()
        }),
        ("join", |world, a| {
            let pairing = world.owner.start_pairing().unwrap();
            let join = || {
                a.bellhop.join_account(&pairing.code())?;
                a.bellhop.poll_setup()?;
                pairing.poll()?.unwrap();
                a.bellhop.poll_setup()?;
                pairing.confirm(&CancelToken::default())?;
                a.bellhop.poll_setup().map(joined)
            };
            join().is_ok()
        }),
        ("finish", |world, a| {
            let recovery = a.bellhop.start_recovery(&world.words).unwrap();
            recovery.finish_keeping(&[]).is_ok()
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
                    a.start();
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
    a.start();
    assert!(!a.bellhop.is_on() && !files[0].exists());
}

/// The keychain outlives an app, and nobody asked the user yet.
#[test]
fn a_leftover_account_waits_for_your_user() {
    let world = World::new();
    let mut a = world.device("a");
    a.sync();
    for account_first in [true, false] {
        a.start();
        std::fs::remove_dir_all(&a.config.data_dir).unwrap();
        a.start();
        let before = sent(&a);
        for _ in 0..2 {
            assert!(!a.bellhop.is_on());
            assert!(tick(&a).is_none());
            assert!(a.bellhop.refresh_devices(&CancelToken::default()).is_err());
            assert_eq!(a.bellhop.setup_stage().unwrap(), on());
        }
        assert_eq!(sent(&a), before);
        assert!(!a.config.data_dir.exists());
        if account_first {
            a.bellhop.account().unwrap().unwrap();
            assert!(a.bellhop.is_on() && tick(&a).is_some());
        }
    }
    a.bellhop.disconnect().unwrap();
    assert!(!a.has_account());
}

#[test]
fn nothing_replaces_an_account_whose_file_is_lost() {
    let world = World::new();
    let mut a = world.device("a");
    a.start();
    std::fs::remove_dir_all(&a.config.data_dir).unwrap();
    a.start();
    let item = a.store.loads.load(Ordering::Relaxed);
    let words = RecoveryWords::random();
    let made = a.bellhop.create_account(&world.server.invite(), &words);
    assert!(matches!(made, Err(Error::HasAccount)));
    let joined = a
        .bellhop
        .join_account(&world.owner.start_pairing().unwrap().code());
    assert!(matches!(joined, Err(Error::HasAccount)));
    let recovery = a.look(&world.words).unwrap();
    assert!(matches!(
        recovery.finish_keeping(&[]),
        Err(Error::HasAccount)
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
            assert!(delete(&a, a.account()).is_err());
        } else {
            a.store.delete().unwrap();
        }
        assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);
        assert!(!a.bellhop.is_on() && tick(&a).is_none());
        let result = a.try_sync(&CancelToken::default());
        assert!(matches!(result, Err(Error::Left)));
        a.start();
        assert!(!a.bellhop.is_on() && tick(&a).is_none());
        assert!(!state_file(&a.config).exists());
        let words = RecoveryWords::random();
        a.bellhop
            .create_account(&world.server.invite(), &words)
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
        let account = a.account.clone().unwrap();
        let is_over = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !is_over.load(Ordering::Relaxed) {
                    a.bellhop.account().unwrap();
                }
            });
            // It waits for the keychain while the look has it.
            let saves = account.clone();
            *a.store.after_load.lock().unwrap() = Some(Box::new(move || {
                std::thread::spawn(move || saves.acknowledge_devices(&[]));
            }));
            a.store.delete().unwrap();
            let stage = a.bellhop.setup_stage().unwrap();
            let (is_on, result) = (a.bellhop.is_on(), account.look());
            is_over.store(true, Ordering::Relaxed);
            assert_eq!(stage, SetupStage::Off);
            assert!(!is_on && matches!(result, Err(Error::Left)));
        });
        assert!(matches!(account.acknowledge_devices(&[]), Err(Error::Left)));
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
    let account = a.bellhop.account().unwrap().unwrap();
    assert!(!a.bellhop.is_on() && account.look().is_err());
    assert!(tick(&a).is_none());
}

/// The list of an account that has ended must not stand on the page of the next one.
#[test]
fn a_late_list_of_the_devices_is_refused() {
    let world = World::new();
    let a = world.device("a");
    let (turn_off, wait) = a.turn_off();
    *a.link.before_state.lock().unwrap() = Some(turn_off);
    let list = a.bellhop.refresh_devices(&CancelToken::default());
    assert!(matches!(list, Err(Error::Left)));
    wait();
}

/// The button "Cancel" on each page of the setup.
#[test]
fn cancel_ends_no_account() {
    let world = World::new();
    // Nothing has begun.
    let mut a = world.stranger("a", "notes", Direction::Both);
    assert_eq!(a.bellhop.cancel_setup().unwrap(), SetupStage::Off);

    // No yes from the server yet.
    *a.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    let words = RecoveryWords::random();
    assert!(
        a.bellhop
            .create_account(&world.server.invite(), &words)
            .is_err()
    );
    assert_eq!(a.bellhop.cancel_setup().unwrap(), SetupStage::Off);
    assert!(a.store.load().unwrap().is_none() && !state_file(&a.config).exists());
    assert!(matches!(a.bellhop.poll_setup(), Err(Error::Left)));

    // Nobody has said yes on the other device.
    let pairing = world.owner.start_pairing().unwrap();
    a.bellhop.join_account(&pairing.code()).unwrap();
    a.bellhop.poll_setup().unwrap();
    pairing.poll().unwrap().unwrap();
    assert_eq!(a.bellhop.cancel_setup().unwrap(), SetupStage::Off);
    assert!(a.store.load().unwrap().is_none());
    assert!(matches!(a.bellhop.poll_setup(), Err(Error::Left)));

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
    let words = RecoveryWords::random();
    let made = a.bellhop.create_account(&world.server.invite(), &words);
    assert!(matches!(made, Err(Error::Left)));
    assert!(!a.has_account() && !a.bellhop.is_on());
    assert!(tick(&a).is_none());
}

/// A device whose app does something the next time that it makes a transport, which is
/// after a call has begun and before it has a number.
fn with_hook(world: &World) -> (Device, Arc<Mutex<Option<Hook>>>) {
    let mut a = world.stranger("a", "notes", Direction::Both);
    let hook = hook_into(&mut a);
    (a, hook)
}

/// Starts the app again. The hook happens when it connects.
fn hook_into(a: &mut Device) -> Arc<Mutex<Option<Hook>>> {
    a.account = None;
    let (hook, link) = (Arc::<Mutex<Option<Hook>>>::default(), a.link.clone());
    let next = hook.clone();
    let connect = move |_: &str| {
        let happens = next.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        Ok(link.clone())
    };
    a.bellhop = Bellhop::open_with(a.config.clone(), connect, a.store.clone()).unwrap();
    hook
}

/// Your user cancels in the first moment, and may throw the words away.
#[test]
fn cancel_also_ends_what_has_only_just_begun() {
    let world = World::new();
    let (a, hook) = with_hook(&world);
    let recovery = Mutex::new(None);
    let code = world.owner.start_pairing().unwrap().code();
    let words = RecoveryWords::random();
    let begin: [&dyn Fn() -> Result<(), Error>; 3] = [
        &|| (a.bellhop.create_account(&world.server.invite(), &words)).map(drop),
        &|| a.bellhop.join_account(&code),
        &|| {
            let recovery: Option<Recovery> = recovery.lock().unwrap().take();
            recovery.unwrap().finish_keeping(&[]).map(drop)
        },
    ];
    for (at, begin) in begin.into_iter().enumerate() {
        for forgets in [false, true] {
            *recovery.lock().unwrap() = Some(a.look(&world.words).unwrap());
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
            assert!(matches!(begin(), Err(Error::Left)), "{at} {forgets}");
            assert_eq!(sent(&a), before);
            assert!(hook.lock().unwrap().is_none());
            assert!(!a.bellhop.is_on() && a.store.load().unwrap().is_none());
        }
    }
    // The next one is meant.
    begin[0]().unwrap();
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
    assert!(matches!(a.look(&world.words), Err(Error::Left)));
    assert!(a.bellhop.pending_recovery().is_none());

    // Wrong words, and by then your user has typed others.
    let (bellhop, words) = (a.bellhop.clone(), world.words.clone());
    *hook.lock().unwrap() = Some(Box::new(move || {
        drop(bellhop.start_recovery(&words).unwrap())
    }));
    let wrong = a.look(&RecoveryWords::random());
    assert!(matches!(wrong, Err(Error::Left)));
    assert!(a.bellhop.pending_recovery().is_some());

    let (bellhop, words) = (a.bellhop.clone(), world.words.clone());
    let (tell, told) = std::sync::mpsc::channel();
    *hook.lock().unwrap() = Some(Box::new(move || {
        tell.send(bellhop.start_recovery(&words).unwrap()).unwrap();
    }));
    assert!(matches!(a.look(&world.words), Err(Error::Left)));
    // It is the second one: a first try there closes the one that `recovery` returns.
    let (second, last) = (told.recv().unwrap(), a.bellhop.pending_recovery().unwrap());
    *a.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    assert!(second.finish_keeping(&[]).is_err());
    let other = second.devices()[0].id;
    assert!(matches!(
        last.finish_keeping(&[other]),
        Err(Error::Outdated(Seen::Recovery))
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
    let finish = || a.bellhop.pending_recovery().unwrap().finish_keeping(&[]);
    for fault in [Fault::LostRequest, Fault::LostReply] {
        *a.link.faults.lock().unwrap() = [Fault::None, Fault::None, fault].into();
        assert!(finish().is_err_and(|error| error.can_retry()));
    }
    a.store.refuse();
    assert!(matches!(finish(), Err(Error::SecretStore(_))));
    let account = finish().unwrap();
    assert_eq!(account.devices().len(), 1);
    assert!(a.bellhop.pending_recovery().is_none());

    // After a cancel there is none, and the old one is over when it was tried.
    for tried in [false, true] {
        let b = world.stranger("b", "notes", Direction::Both);
        let recovery = b.look(&world.words).unwrap();
        if tried {
            *b.link.faults.lock().unwrap() = [Fault::LostRequest].into();
            assert!(recovery.finish_keeping(&[]).is_err());
        }
        assert_eq!(b.bellhop.cancel_setup().unwrap(), SetupStage::Off);
        assert!(b.bellhop.pending_recovery().is_none());
        // The page of before can still have it, and a button there does nothing now.
        let before = sent(&b);
        assert!(matches!(recovery.finish_keeping(&[]), Err(Error::Left)));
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
            .finish_keeping(&all)
            .is_err_and(|error| error.can_retry())
    );
    let before = sent(&a);
    assert!(matches!(
        recovery.finish_keeping(&[id(&b)]),
        Err(Error::Outdated(Seen::Recovery))
    ));
    assert_eq!(sent(&a), before);
    // The order says nothing.
    let turned: Vec<_> = all.iter().rev().copied().collect();
    assert_eq!(recovery.finish_keeping(&turned).unwrap().devices().len(), 3);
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
    a.start();
    for (end, bytes) in kept {
        std::fs::write(side(end), bytes).unwrap();
    }
    a.start();
    assert!(a.bellhop.is_on());
    assert!(tick(&a).is_some());

    a.start();
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, "no database").unwrap();
    a.start();
    for _ in 0..2 {
        let state = a.bellhop.status().state;
        assert_eq!(state, SyncState::Failed(ErrorAction::Fatal));
        assert_eq!(a.bellhop.setup_stage().unwrap(), on());
    }
    assert!(matches!(
        a.bellhop.sync_if_on(&[&*a.notes], &CancelToken::default()),
        Err(Error::State(_))
    ));
    std::fs::write(&file, good).unwrap();
    a.start();
    assert!(a.bellhop.is_on());
    let account: Arc<Account> = a.bellhop.account().unwrap().unwrap();
    assert_eq!(account.server(), SERVER);
}
