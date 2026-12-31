//! One object for sync on a device: with an account, without one, and at the end.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use bellhop_protocol::FORMAT;
use bellhop_protocol::bundle::KeyError;
use bellhop_protocol::pairing::PairingCode;
use bellhop_protocol::wire::Call;
use bellhop_protocol::wire::Refusal;
use bellhop_sync::internal::{CallError, Cause, Seen, StateError};
use bellhop_sync::{
    Bellhop, CancelToken, CurrentAccount, Direction, Error, ErrorAction, MemorySecretStore,
    PausedDeletes, PendingRecoveryWords, PromptReason, Recovery, SecretStore, SetupProgress,
    SetupStage, SyncState,
};
use common::{Device, Fault, Retry, Rng, SERVER, Why, World, answers, joined, state_file};

fn names(bellhop: &Bellhop) -> Vec<String> {
    let devices = bellhop.devices().unwrap();
    let mut names: Vec<_> = devices.into_iter().map(|d| d.name).collect();
    names.sort();
    names
}

fn listed(recovery: &Recovery) -> Vec<&str> {
    recovery.devices().iter().map(|it| &*it.name).collect()
}

fn on() -> SetupStage {
    SetupStage::On {
        server: SERVER.into(),
    }
}

fn creating(server: &str) -> SetupStage {
    SetupStage::Creating {
        server: server.into(),
    }
}

/// A device that has begun to make an account, and got no answer.
fn beginner(world: &World, words: &PendingRecoveryWords) -> Device {
    let device = world.stranger("first", "notes", Direction::Both);
    *device.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    let result = device.bellhop.create_account(
        SERVER,
        &world.server.invite(),
        words,
        &answers(words),
        &CancelToken::new(),
    );
    assert!(result.is_err_and(|error| error.can_retry()));
    device
}

#[test]
fn a_store_in_memory_prints_no_secret() {
    let store = MemorySecretStore::default();
    store.save(b"milk").unwrap();
    assert_eq!(format!("{store:?}"), "MemorySecretStore(..)");
}

fn step(device: &Device) {
    joined(device.bellhop.poll_setup(&CancelToken::new()).unwrap())
}

fn sent(device: &Device) -> usize {
    device.link.sent.lock().unwrap().len()
}

fn item(device: &Device) -> Option<Vec<u8>> {
    device.store.load().unwrap()
}

fn assert_off(device: &Device) {
    assert_eq!(item(device), None);
    assert!(!state_file(&device.config).exists() && !device.bellhop.is_on());
    assert_eq!(device.bellhop.setup_stage().unwrap(), SetupStage::Off);
    assert!(device.bellhop.current_account().unwrap().is_none());
}

#[test]
fn it_says_whether_there_is_an_account() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    // Bellhop makes the folder when it needs it, and not before.
    let folder = a.config.data_dir.clone();
    assert_off(&a);
    a.look(&world.words).unwrap();
    assert!(!folder.exists());

    a.join(&world.owner).unwrap();
    assert!(a.bellhop.is_on());
    assert_eq!(a.bellhop.setup_stage().unwrap(), on());
    // It is the same one until your user turns sync off.
    let account = a.bellhop.current_account().unwrap().unwrap();
    let again = a.bellhop.current_account().unwrap().unwrap();
    assert_eq!(account, again);
    assert!(!format!("{account:?}").is_empty());
    let code = a.bellhop.start_pairing(&CancelToken::new()).unwrap().code();
    assert_eq!(PairingCode::parse(&code).unwrap().server, SERVER);
}

/// An app opens it at each start, also when nobody uses sync.
#[test]
fn opening_makes_no_file_and_reads_no_secret() {
    let world = World::new();
    let device = world.stranger("a", "notes", Direction::Both);
    assert!(!device.bellhop.is_on());
    assert_eq!(device.store.loads.load(Ordering::Relaxed), 0);
    assert!(!device.config.data_dir.exists());
}

/// A wrong or old code says so, and what has begun goes on.
#[test]
fn a_text_that_is_no_code_ends_nothing() {
    let world = World::new();
    let device = beginner(&world, &PendingRecoveryWords::random());
    let code = world
        .owner
        .start_pairing(&CancelToken::new())
        .unwrap()
        .code();
    let (start, rest) = code.split_at(code.find('-').unwrap_or(8));
    for text in ["", "no code", &code[..code.len() - 1], rest, start] {
        let result = device.bellhop.join_account(text);
        let is_said = matches!(
            result.why(),
            Err(Cause::Keys(KeyError::Code | KeyError::OtherFormat))
        );
        assert!(is_said, "{text}");
    }
    assert_eq!(device.bellhop.setup_stage().unwrap(), creating(SERVER));
}

/// Any item and any state file, also those that nobody can read.
#[test]
fn sync_can_always_be_turned_off() {
    for broken in [&b"{"[..], b"{}", br#"{"format":"v9","stage":"other"}"#] {
        let world = World::new();
        let mut a = world.device("a");
        a.restart();
        a.store.save(broken).unwrap();
        a.bellhop.disconnect().unwrap();
        assert_off(&a);
        a.join(&world.owner).unwrap();
        a.sync();
    }
    let world = World::new();
    let words = PendingRecoveryWords::random();
    let begun = beginner(&world, &words);
    begun.bellhop.disconnect().unwrap();
    assert_off(&begun);
    assert!(matches!(
        begun.bellhop.poll_setup(&CancelToken::new()).why(),
        Err(Cause::Left)
    ));
    assert!(matches!(
        begun
            .bellhop
            .retry_with_invite(SERVER, "x", &CancelToken::new())
            .why(),
        Err(Cause::Left)
    ));

    let mut a = world.device("a");
    a.restart();
    std::fs::write(state_file(&a.config), "no database").unwrap();
    assert!(matches!(
        a.bellhop.current_account().why(),
        Err(Cause::State(_))
    ));
    a.bellhop.disconnect().unwrap();
    assert_off(&a);
    // Once more, with nothing there.
    a.bellhop.disconnect().unwrap();
    assert_off(&a);
}

/// Another version of the app saved the item. Nothing but the user's yes ends it.
#[test]
fn an_item_of_another_version_stays_as_it_is() {
    let world = World::new();
    let mut a = world.device("a");
    a.restart();
    items_of_other_versions(&world, &a);
    a.restart();
    a.sync();
    let mut b = beginner(&world, &PendingRecoveryWords::random());
    items_of_other_versions(&world, &b);
    b.restart();
    step(&b);
    let mut c = world.stranger("c", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    c.joining(&pairing).unwrap();
    c.restart(); // A pairing under way does not look into the keychain.
    items_of_other_versions(&world, &c);
    c.restart();
    assert_eq!(c.bellhop.setup_stage().unwrap(), joining());
}

fn items_of_other_versions(world: &World, a: &Device) {
    let (good, is_on) = (item(a).unwrap(), a.bellhop.is_on());
    let change = |act: fn(&mut serde_json::Value)| {
        let mut item = serde_json::from_slice(&good).unwrap();
        act(&mut item);
        serde_json::to_vec(&item).unwrap()
    };
    let old: fn(&Error) -> bool = |error| matches!(error.cause(), Cause::OldFormat);
    let new: fn(&Error) -> bool = |error| matches!(error.cause(), Cause::NewFormat);
    let secret: fn(&Error) -> bool = |error| matches!(error.cause(), Cause::Secret);
    for (bytes, is_right) in [
        (
            change(|it| drop(it.as_object_mut().unwrap().remove("format"))),
            old,
        ),
        (change(|it| it["format"] = "v1alpha2".into()), new),
        (change(|it| it["stage"] = "later".into()), secret),
        (b"no json".to_vec(), secret),
    ] {
        a.store.save(&bytes).unwrap();
        let (file, before) = (std::fs::read(state_file(&a.config)).unwrap(), sent(a));
        let words = PendingRecoveryWords::random();
        let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
        let errors = [
            a.bellhop.setup_stage().err(),
            a.bellhop.resume_account().err(),
            a.bellhop
                .create_account(
                    SERVER,
                    "invite",
                    &words,
                    &answers(&words),
                    &CancelToken::new(),
                )
                .err(),
            a.bellhop.poll_setup(&CancelToken::new()).err(),
            a.bellhop
                .retry_with_invite(SERVER, "invite", &CancelToken::new())
                .err(),
            a.joining(&pairing).err(),
        ];
        assert_eq!(sent(a), before);
        // A look changes nothing, so it works.
        let recovery = a.look(&world.words).unwrap();
        let last = recovery.finish_keeping(&[], &CancelToken::new()).err();
        for error in errors.into_iter().chain([last]) {
            assert!(error.as_ref().is_some_and(is_right), "{error:?}");
        }
        assert_eq!(a.bellhop.is_on(), is_on);
        assert_eq!(item(a).unwrap(), bytes);
        assert_eq!(std::fs::read(state_file(&a.config)).unwrap(), file);
    }
    assert_eq!(names(&world.owner), ["a", "owner"]);
    a.store.save(&good).unwrap();
    assert!(String::from_utf8(good).unwrap().contains(FORMAT));
}

fn paused(account: &CurrentAccount) -> PausedDeletes {
    let paused = serde_json::json!({
        "collection": "notes", "count": 1, "outgoing": true, "account": account,
    });
    serde_json::from_value(paused).unwrap()
}

/// A user turns sync off, and may set it up again with another account. A click on
/// "yes" and all else from before that must not bring the old keychain item back.
#[test]
fn an_old_handle_saves_nothing_and_sends_nothing() {
    for has_other in [false, true] {
        let world = World::new();
        let a = world.device("a");
        a.notes.put("n", "one");
        a.sync();
        let phone = world.stranger("phone", "notes", Direction::Both);
        let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
        let joining = phone.joining(&pairing).unwrap();
        joining.poll_setup(&CancelToken::new()).unwrap();
        let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
        let waiting = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
        let account = a.bellhop.current_account().unwrap().unwrap();
        let paused = paused(&account);

        let new = a
            .bellhop
            .prepare_recovery_words(&CancelToken::new())
            .unwrap();
        a.bellhop.disconnect().unwrap();
        assert_off(&a);
        if has_other {
            let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
            a.bellhop
                .create_account(
                    SERVER,
                    &invite,
                    &words,
                    &answers(&words),
                    &CancelToken::new(),
                )
                .unwrap();
        }
        let (kept, before) = (item(&a), sent(&a));
        let owner = world.owner.devices().unwrap()[0].id;
        let never = CancelToken::new();
        // First, because a wait that goes on would have no end.
        let polled = waiting.poll(&never).map(drop).why();
        assert!(matches!(polled, Err(Cause::Left)), "{polled:?}");
        let mut late = vec![
            joiner.confirm(&never),
            pairing.poll(&never).map(drop),
            waiting.wait(&never).map(drop),
            a.bellhop.approve_deletes(&paused),
            a.bellhop.delete_account(&account, &never).map(drop),
        ];
        if !has_other {
            let words = answers(&new);
            late.extend([
                a.bellhop.start_pairing(&never).map(drop),
                a.bellhop
                    .prepare_recovery_words(&CancelToken::new())
                    .map(drop),
                a.bellhop.replace_recovery_words(&words, &never),
                a.bellhop.devices().map(drop),
                a.bellhop.refresh_devices(&never).map(drop),
                a.bellhop.acknowledge_devices(&[owner]),
                a.bellhop.rename_device(owner, "Mac", &never),
                a.bellhop.remove_device(owner, &never).map(drop),
                a.bellhop.resume_account(),
            ]);
        }
        for (at, result) in late.into_iter().enumerate() {
            let result = result.why();
            assert!(matches!(result, Err(Cause::Left)), "{at} {result:?}");
        }
        assert_eq!(item(&a), kept);
        assert_eq!(sent(&a), before);
        assert_eq!(names(&world.owner), ["a", "owner"]);
        if has_other {
            a.sync();
        }
    }
}

/// The yes is on its way when the user turns sync off. It counts at the server, and
/// changes nothing here.
#[test]
fn a_late_answer_does_not_bring_the_keychain_item_back() {
    let world = World::new();
    let a = world.device("a");
    let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let joining = phone.joining(&pairing).unwrap();
    joining.poll_setup(&CancelToken::new()).unwrap();
    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
    let (turn_off, wait) = a.turn_off();
    *a.link.before_write.lock().unwrap() = Some(turn_off);
    assert!(matches!(
        joiner.confirm(&CancelToken::new()).why(),
        Err(Cause::Left)
    ));
    wait();
    assert_off(&a);
    joined(joining.poll_setup(&CancelToken::new()).unwrap());
    assert_eq!(names(&phone.bellhop), ["a", "owner", "phone"]);
}

/// With both, the app's records stay as they are from then on.
#[test]
fn a_sync_stops_when_the_user_turns_sync_off() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    for name in ["m", "n", "o"] {
        b.notes.put(name, "one");
    }
    b.sync();
    c.sync();
    // While it writes the first record that came. The state file is in use until then.
    let (turn_off, wait) = a.turn_off();
    let file = state_file(&a.config).clone();
    *a.notes.meanwhile.lock().unwrap() = Some(Box::new(move || {
        turn_off();
        std::thread::sleep(Duration::from_millis(200));
        assert!(file.exists());
    }));
    let result = a.try_sync(&CancelToken::new());
    assert!(matches!(result, Err(Cause::Left)));
    wait();
    assert_eq!(a.notes.all().len(), 1);
    assert_off(&a);

    // While its own record is on the way.
    c.notes.put("p", "one");
    let (turn_off, wait) = c.turn_off();
    *c.link.before_write.lock().unwrap() = Some(turn_off);
    let result = c.try_sync(&CancelToken::new());
    assert!(matches!(result, Err(Cause::Left)));
    let last = c.link.sent.lock().unwrap().pop();
    assert!(matches!(last, Some(Call::Write(_))));
    wait();
    assert_off(&c);
}

/// The server has the new account or the new device, and here is nothing of it.
#[test]
fn a_beginning_stops_when_the_user_turns_sync_off() {
    let world = World::new();
    let first = world.stranger("first", "notes", Direction::Both);
    let (turn_off, wait) = first.turn_off();
    *first.link.before_write.lock().unwrap() = Some(turn_off);
    let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
    let result = first.bellhop.create_account(
        SERVER,
        &invite,
        &words,
        &answers(&words),
        &CancelToken::new(),
    );
    assert!(matches!(result.why(), Err(Cause::Left)));
    wait();
    assert_off(&first);

    let new = world.stranger("new", "notes", Direction::Both);
    let recovery = new.look(&world.words).unwrap();
    // Here the item is not there yet, so the other thread is not waited for.
    let bellhop = new.bellhop.clone();
    let (tell, told) = std::sync::mpsc::channel();
    *new.link.before_write.lock().unwrap() = Some(Box::new(move || {
        std::thread::spawn(move || tell.send(bellhop.disconnect()));
        std::thread::sleep(Duration::from_millis(200));
    }));
    assert!(matches!(
        recovery.finish_keeping(&[], &CancelToken::new()).why(),
        Err(Cause::Left)
    ));
    told.recv().unwrap().unwrap();
    let last = new.link.sent.lock().unwrap().pop();
    assert!(matches!(last, Some(Call::RaiseEpoch(_))), "{last:?}");
    assert_off(&new);

    // The first message of a pairing.
    let world = World::new();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    let steps = phone.joining(&pairing).unwrap();
    let (turn_off, wait) = phone.turn_off();
    *phone.link.before_write.lock().unwrap() = Some(turn_off);
    let _ = steps.poll_setup(&CancelToken::new());
    wait();
    let before = sent(&phone);
    assert!(pairing.poll(&CancelToken::new()).unwrap().is_some());
    assert!(matches!(
        steps.poll_setup(&CancelToken::new()).why(),
        Err(Cause::Left)
    ));
    assert_eq!(sent(&phone), before);
    assert_off(&phone);
}

/// Two threads: the user turns sync off, and at once begins again. The keychain can say no
/// to the first one and have done it.
#[test]
fn turning_sync_off_leaves_a_new_account_alone() {
    for fault in [Fault::None, Fault::LostReply] {
        let world = World::new();
        let mut a = world.device("a");
        let (bellhop, invite) = (a.bellhop.clone(), world.server.invite());
        let (tell, told) = std::sync::mpsc::channel();
        *a.store.meanwhile.lock().unwrap() = Some(Box::new(move || {
            std::thread::spawn(move || {
                let new = PendingRecoveryWords::random();
                tell.send(bellhop.create_account(
                    SERVER,
                    &invite,
                    &new,
                    &answers(&new),
                    &CancelToken::new(),
                ))
            });
            // It waits for the keychain by then, and has the turn after it.
            std::thread::sleep(Duration::from_millis(200));
        }));
        a.store.faults.lock().unwrap().push_back(fault);
        assert_eq!(a.bellhop.disconnect().is_ok(), fault == Fault::None);
        told.recv().unwrap().unwrap();
        assert!(a.bellhop.is_on());
        a.notes.put("n", "one");
        a.sync();
        a.restart();
        assert_eq!(a.sync().uploaded, 0);
    }
}

/// The app can end at any point of it, and the keychain or the disk can refuse.
#[test]
fn turning_sync_off_goes_on_after_every_stop() {
    let world = World::new();
    let mut a = world.device("a");
    a.sync();
    a.store.refuse();
    assert!(matches!(
        a.bellhop.disconnect().why(),
        Err(Cause::SecretStore(_))
    ));
    // The account is still on, and the next sync opens it again.
    assert_eq!(a.bellhop.setup_stage().unwrap(), on());
    a.sync();

    // The keychain has deleted it, and says no all the same.
    let b = world.device("b");
    b.sync();
    b.store.faults.lock().unwrap().push_back(Fault::LostReply);
    assert!(matches!(
        b.bellhop.disconnect().why(),
        Err(Cause::SecretStore(_))
    ));
    assert_eq!(b.bellhop.setup_stage().unwrap(), SetupStage::Off);
    assert!(matches!(b.try_sync(&CancelToken::new()), Err(Cause::Left)));
    b.bellhop.disconnect().unwrap();
    assert_off(&b);

    // The item is gone, and the app ends before the file is.
    for by_account in [false, true] {
        a.restart();
        a.store.delete().unwrap();
        a.restart();
        assert!(a.bellhop.is_on());
        if by_account {
            assert!(a.bellhop.current_account().unwrap().is_none());
        } else {
            assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);
        }
        assert_off(&a);
        a.join(&world.owner).unwrap();
    }

    // A folder where the file should be cannot be deleted like one.
    a.restart();
    std::fs::remove_file(state_file(&a.config)).unwrap();
    std::fs::create_dir(state_file(&a.config)).unwrap();
    let result = a.bellhop.disconnect();
    assert!(matches!(
        result.why(),
        Err(Cause::State(StateError::File(_)))
    ));
    assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);
    std::fs::remove_dir(state_file(&a.config)).unwrap();
    a.bellhop.disconnect().unwrap();
    assert_off(&a);
}

/// A keychain can outlive an app that somebody deletes and installs again, perhaps for another
/// person. Nothing but a yes of the user opens the account.
#[test]
fn an_account_from_before_the_app_was_installed_again_waits_for_a_yes() {
    let left_over = SetupStage::Leftover {
        server: SERVER.into(),
    };
    for goes_on in [true, false] {
        let world = World::new();
        let mut a = world.device("a");
        a.notes.put("n", "one");
        a.sync();
        std::fs::remove_dir_all(&a.config.data_dir).unwrap();
        a.restart();
        let before = sent(&a);
        for restarts in [false, true] {
            if restarts {
                a.restart();
            }
            assert!(!a.bellhop.is_on());
            assert_eq!(a.bellhop.setup_stage().unwrap(), left_over);
            assert!(a.bellhop.current_account().unwrap().is_none());
            let never = CancelToken::new();
            assert!(
                a.bellhop
                    .sync_if_on(&[&*a.notes], &never)
                    .unwrap()
                    .is_none()
            );
            let words = PendingRecoveryWords::random();
            for result in [
                a.bellhop.poll_setup(&never).map(drop),
                a.bellhop.wait_setup(&never).map(drop),
                a.bellhop.devices().map(drop),
            ] {
                assert!(matches!(result.why(), Err(Cause::Left)));
            }
            // No other setup begins before the answer.
            let pairing = world.owner.start_pairing(&never).unwrap();
            for result in [
                a.bellhop
                    .create_account(SERVER, "invite", &words, &answers(&words), &never),
                a.bellhop.join_account(&pairing.code()),
            ] {
                assert!(matches!(result.why(), Err(Cause::HasAccount)));
            }
            // And "Cancel" on a page of the setup is no answer.
            assert_eq!(a.bellhop.cancel_setup().unwrap(), left_over);
        }
        assert_eq!(sent(&a), before);
        assert!(!a.config.data_dir.exists());
        if goes_on {
            a.bellhop.resume_account().unwrap();
            assert_eq!(a.bellhop.setup_stage().unwrap(), on());
            // Once more changes nothing.
            a.bellhop.resume_account().unwrap();
            assert_eq!(a.sync().uploaded, 0);
            a.restart();
            assert!(a.bellhop.is_on());
        } else {
            a.bellhop.disconnect().unwrap();
            assert_off(&a);
            assert!(a.bellhop.resume_account().is_err());
        }
    }
}

/// The old device said yes, or the server made the account, and nobody here heard of it. Who
/// installs the app again can be another person, so nothing goes on by itself.
#[test]
fn a_setup_from_before_the_app_was_installed_again_is_over() {
    let never = CancelToken::new();
    for pairs in [true, false] {
        let world = World::new();
        let mut new = world.stranger("new", "notes", Direction::Both);
        if pairs {
            let pairing = world.owner.start_pairing(&never).unwrap();
            let joining = new.joining(&pairing).unwrap();
            joining.poll_setup(&never).unwrap();
            let joiner = pairing.poll(&never).unwrap().unwrap();
            joining.poll_setup(&never).unwrap();
            joiner.confirm(&never).unwrap();
        } else {
            *new.link.faults.lock().unwrap() = [Fault::LostReply].into();
            let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
            let made =
                (new.bellhop).create_account(SERVER, &invite, &words, &answers(&words), &never);
            assert!(made.is_err_and(|error| error.can_retry()));
        }
        std::fs::remove_dir_all(&new.config.data_dir).unwrap();
        new.restart();
        let before = sent(&new);
        assert_eq!(new.bellhop.setup_stage().unwrap(), SetupStage::Off);
        for result in [
            new.bellhop.wait_setup(&never).map(drop),
            new.bellhop.poll_setup(&never).map(drop),
            new.bellhop.retry_with_invite(SERVER, "invite", &never),
            new.bellhop.resume_account(),
        ] {
            assert!(matches!(result.why(), Err(Cause::Left)));
        }
        assert_eq!(sent(&new), before);
        assert!(!new.bellhop.is_on());
        new.join(&world.owner).unwrap();
        assert_eq!(new.bellhop.setup_stage().unwrap(), on());
    }
}

/// The server has the account, and the disk says nothing for a moment. That is not an earlier
/// installation, so nothing is deleted and nothing new begins.
#[cfg(unix)]
#[test]
fn a_disk_that_does_not_answer_ends_no_setup() {
    let world = World::new();
    let new = world.stranger("new", "notes", Direction::Both);
    let (never, words) = (CancelToken::new(), PendingRecoveryWords::random());
    *new.link.faults.lock().unwrap() = [Fault::LostReply].into();
    let invite = world.server.invite();
    let create = || (new.bellhop).create_account(SERVER, &invite, &words, &answers(&words), &never);
    assert!(create().is_err_and(|error| error.can_retry()));
    let item = new.store.load().unwrap();
    // A link to itself, because rights stop no test that runs as root.
    let folder = &new.config.data_dir;
    let away = folder.with_extension("away");
    std::fs::rename(folder, &away).unwrap();
    std::os::unix::fs::symlink(folder, folder).unwrap();
    let pairing = world.owner.start_pairing(&never).unwrap();
    for result in [
        create(),
        new.bellhop.join_account(&pairing.code()),
        new.bellhop.poll_setup(&never).map(drop),
        new.bellhop.setup_stage().map(drop),
    ] {
        let storage = ErrorAction::PromptUser(PromptReason::Storage);
        assert_eq!(result.unwrap_err().action(), storage);
        assert!(new.store.load().unwrap() == item, "the item is another one");
    }
    std::fs::remove_file(folder).unwrap();
    std::fs::rename(&away, folder).unwrap();
    create().unwrap();
    assert_eq!(new.bellhop.setup_stage().unwrap(), on());
}

/// One window asks for an invite, and in another one the user begins at another server.
#[test]
fn an_invite_goes_only_to_its_own_server() {
    let world = World::new();
    let new = world.stranger("new", "notes", Direction::Both);
    let never = CancelToken::new();
    let words = PendingRecoveryWords::random();
    let made = (new.bellhop).create_account(SERVER, "guess", &words, &answers(&words), &never);
    assert!(made.is_err());
    let before = sent(&new);
    let invite = world.server.invite();
    let other = (new.bellhop).retry_with_invite("https://other.example", &invite, &never);
    assert!(matches!(other.why(), Err(Cause::Left)));
    assert_eq!(sent(&new), before);
    (new.bellhop)
        .retry_with_invite(SERVER, &invite, &never)
        .unwrap();
    // Also when the account is on by then.
    let other = (new.bellhop).retry_with_invite("https://other.example", &invite, &never);
    assert!(matches!(other.why(), Err(Cause::Left)));
}

/// A crash between a file that goes and one that comes would leave a setup without its file, as
/// after a new installation. So the last step of a setup keeps the file.
#[cfg(unix)]
#[test]
fn a_setup_has_its_file_from_beginning_to_end() {
    use std::os::unix::fs::MetadataExt;
    let never = CancelToken::new();
    for pairs in [true, false] {
        let world = World::new();
        let new = world.stranger("new", "notes", Direction::Both);
        // It stays open, or the next file could get the same number.
        let file = || std::fs::File::open(state_file(&new.config)).unwrap();
        let begun = if pairs {
            let pairing = world.owner.start_pairing(&never).unwrap();
            let joining = new.joining(&pairing).unwrap();
            joining.poll_setup(&never).unwrap();
            let joiner = pairing.poll(&never).unwrap().unwrap();
            joiner.confirm(&never).unwrap();
            let begun = file();
            while joining.poll_setup(&never).unwrap() != SetupProgress::Done {}
            begun
        } else {
            let words = PendingRecoveryWords::random();
            let made =
                (new.bellhop).create_account(SERVER, "guess", &words, &answers(&words), &never);
            assert!(made.is_err());
            let (begun, invite) = (file(), world.server.invite());
            let made = (new.bellhop).retry_with_invite(SERVER, &invite, &never);
            made.unwrap();
            begun
        };
        assert_eq!(new.bellhop.setup_stage().unwrap(), on());
        let number = |it: std::fs::File| it.metadata().unwrap().ino();
        assert_eq!(number(file()), number(begun));
    }
}

/// It sees the list first, then gives up its old account, and then finishes.
#[test]
fn a_removed_device_forgets_its_account_between_the_look_and_the_end() {
    for has_changed in [false, true] {
        let world = World::new();
        let (a, b) = (world.device("a"), world.device("b"));
        let id = b
            .bellhop
            .devices()
            .unwrap()
            .iter()
            .find(|it| it.is_this_one)
            .unwrap()
            .id;
        a.bellhop.remove_device(id, &CancelToken::new()).unwrap();
        let recovery = b.look(&world.words).unwrap();
        let keep: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
        assert!(matches!(
            recovery.finish_keeping(&keep, &CancelToken::new()).why(),
            Err(Cause::HasAccount)
        ));
        b.leave();
        if has_changed {
            let _c = world.device("c");
            assert!(matches!(
                recovery.finish_keeping(&keep, &CancelToken::new()).why(),
                Err(Cause::Outdated(Seen::Recovery))
            ));
            assert_off(&b);
            continue;
        }
        recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();
        assert_eq!(names(&b.bellhop), ["a", "b", "owner"]);
        // What it began has ended, and this device would be there twice.
        b.bellhop.disconnect().unwrap();
        assert!(matches!(
            recovery.finish_keeping(&keep, &CancelToken::new()).why(),
            Err(Cause::Left)
        ));
        assert_off(&b);
    }
}

/// While one thread waits for the server, a page with settings can still ask.
#[test]
fn a_beginning_that_waits_keeps_nobody_from_asking() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    let (bellhop, file) = (a.bellhop.clone(), state_file(&a.config));
    *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(bellhop.setup_stage().unwrap(), creating(SERVER));
        assert!(file.exists() && !bellhop.is_on());
    }));
    let words = PendingRecoveryWords::random();
    a.bellhop
        .create_account(
            SERVER,
            &world.server.invite(),
            &words,
            &answers(&words),
            &CancelToken::new(),
        )
        .unwrap();
}

#[test]
fn a_bad_address_ends_nothing() {
    let world = World::new();
    let a = world.device("a");
    let bellhop = a.bellhop.clone();
    let words = PendingRecoveryWords::random();
    let is_address = |error: Option<Error>| {
        let error = error.map(Error::into_cause);
        matches!(error, Some(Cause::Call(CallError::Address)))
    };
    assert!(is_address(
        bellhop
            .start_recovery("no address", words.words(), &CancelToken::new())
            .err()
    ));
    a.bellhop.disconnect().unwrap();
    assert!(is_address(
        bellhop
            .create_account(
                "no address",
                "invite",
                &words,
                &answers(&words),
                &CancelToken::new()
            )
            .err()
    ));
    assert!(!state_file(&a.config).exists());
    // A lost request is no bad address: the account may be there.
    *a.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    let result = a.bellhop.create_account(
        SERVER,
        &world.server.invite(),
        &words,
        &answers(&words),
        &CancelToken::new(),
    );
    assert!(result.is_err_and(|error| error.can_retry()));
    assert!(state_file(&a.config).exists());
    // And that beginning outlives a code with a bad address, and bad words.
    let code = world
        .owner
        .start_pairing(&CancelToken::new())
        .unwrap()
        .code();
    let mut code = PairingCode::parse(&code).unwrap();
    code.server = "no address".into();
    assert!(is_address(bellhop.join_account(&code.to_text()).err()));
    assert!(is_address(
        bellhop
            .create_account(
                "no address",
                "invite",
                &words,
                &answers(&words),
                &CancelToken::new()
            )
            .err()
    ));
    assert_eq!(a.bellhop.setup_stage().unwrap(), creating(SERVER));
    step(&a);
}

/// The server has the device or not, and the answer is lost. Then the user turns
/// sync off, and the app tries the recovery once more.
#[test]
fn a_recovery_that_was_begun_ends_with_sync() {
    let faults = [Fault::LostRequest, Fault::LostReply];
    for (at, fault) in (0..4).flat_map(|at| faults.map(|fault| (at, fault))) {
        let world = World::new();
        let device = world.stranger("new", "notes", Direction::Both);
        let recovery = device.look(&world.words).unwrap();
        let mut stop = vec![Fault::None; at];
        stop.push(fault);
        *device.link.faults.lock().unwrap() = stop.into();
        assert!(
            recovery.finish_keeping(&[], &CancelToken::new()).is_err(),
            "{at} {fault:?}"
        );
        device.bellhop.disconnect().unwrap();
        let before = sent(&device);
        assert!(matches!(
            recovery.finish_keeping(&[], &CancelToken::new()).why(),
            Err(Cause::Left)
        ));
        assert_eq!(sent(&device), before);
        assert_off(&device);
    }
}

/// The keychain has the item and says no all the same. The app's timer opens the
/// account before the user tries again.
#[test]
fn a_second_try_keeps_the_account_that_is_open() {
    for recovers in [false, true] {
        let world = World::new();
        let new = world.stranger("new", "notes", Direction::Both);
        let lose = || new.store.faults.lock().unwrap().push_back(Fault::LostReply);
        let again: Box<dyn Fn() -> Result<(), Error>> = if recovers {
            let recovery = new.look(&world.words).unwrap();
            lose();
            Box::new(move || {
                let words = recovery.finish_keeping(&[], &CancelToken::new());
                words.map(drop)
            })
        } else {
            let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
            let code = pairing.code();
            new.bellhop.join_account(&code).unwrap();
            let joining = new.bellhop.clone();
            assert!(matches!(
                joining.poll_setup(&CancelToken::new()).unwrap(),
                SetupProgress::Waiting
            ));
            let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
            assert!(matches!(
                joining.poll_setup(&CancelToken::new()).unwrap(),
                SetupProgress::Compare(_)
            ));
            joiner.confirm(&CancelToken::new()).unwrap();
            lose();
            Box::new(move || joining.poll_setup(&CancelToken::new()).map(joined))
        };
        assert!(matches!(again().why(), Err(Cause::SecretStore(_))));
        let account = new.bellhop.current_account().unwrap();
        new.notes.put("n", "one");
        assert_eq!(new.sync().uploaded, 1);
        // Your user writes these down, and only the open account knows them.
        let words = new
            .bellhop
            .prepare_recovery_words(&CancelToken::new())
            .unwrap();
        for _ in 0..2 {
            again().unwrap();
            assert_eq!(new.bellhop.current_account().unwrap(), account);
        }
        let shown = new
            .bellhop
            .prepare_recovery_words(&CancelToken::new())
            .unwrap();
        assert_eq!(*shown.words().to_text(), *words.words().to_text());
        // It still knows what it has sent. Without that, a deletion looks like a record that
        // this device never had, and the record comes back.
        new.notes.delete("n");
        assert_eq!(new.sync().uploaded, 1);
        assert!(new.notes.all().is_empty());
        assert!(state_file(&new.config).exists());
    }
}

/// The app ends at each point, and begins again at the next start.
#[test]
fn a_new_account_survives_every_stop() {
    let faults = [Fault::LostRequest, Fault::LostReply];
    let places = [("keychain", 0), ("network", 0), ("keychain", 1)];
    for ((what, at), fault) in places.into_iter().flat_map(|it| faults.map(|f| (it, f))) {
        let world = World::new();
        let mut first = world.stranger("first", "notes", Direction::Both);
        let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
        let mut stop = vec![Fault::None; at];
        stop.push(fault);
        if what == "network" {
            *first.link.faults.lock().unwrap() = stop.into();
        } else {
            *first.store.faults.lock().unwrap() = stop.into();
        }
        let stopped = format!("{what} {at} {fault:?}");
        let result = first.bellhop.create_account(
            SERVER,
            &invite,
            &words,
            &answers(&words),
            &CancelToken::new(),
        );
        assert!(result.is_err(), "{stopped}");
        first.restart();
        let has_begun = (what, at, fault) != ("keychain", 0, Fault::LostRequest);
        if has_begun {
            let is_on = (what, at, fault) == ("keychain", 1, Fault::LostReply);
            let stage = if is_on { on() } else { creating(SERVER) };
            assert_eq!(first.bellhop.setup_stage().unwrap(), stage, "{stopped}");
            assert_eq!(first.bellhop.current_account().unwrap().is_some(), is_on);
            assert!(state_file(&first.config).exists());
            assert_eq!(first.bellhop.is_on(), is_on);
        } else {
            assert_eq!(sent(&first), 0);
            // The start has asked because of the file, and that removed it.
            assert!(!state_file(&first.config).exists());
            assert!(first.bellhop.current_account().unwrap().is_none());
            assert_off(&first);
            first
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
        step(&first);
        assert_eq!(first.bellhop.setup_stage().unwrap(), on());
        step(&first);
        first.sync();
        // One account, and one invite that was used.
        assert_eq!(listed(&first.look(words.words()).unwrap()), ["first"]);
        let other = world.stranger("other", "notes", Direction::Both);
        let new = PendingRecoveryWords::random();
        let again = other.bellhop.create_account(
            SERVER,
            &invite,
            &new,
            &answers(&new),
            &CancelToken::new(),
        );
        assert!(matches!(
            again.why(),
            Err(Cause::Call(CallError::Refused(Refusal::BadInvite)))
        ));
    }
}

/// The user has the words on paper already, and gets another invite next week.
#[test]
fn a_refused_invite_does_not_cost_the_words() {
    let world = World::new();
    let mut first = world.stranger("first", "notes", Direction::Both);
    let words = PendingRecoveryWords::random();
    let is_refused = |result: Result<_, Error>| {
        matches!(
            result.map(drop).why(),
            Err(Cause::Call(CallError::Refused(Refusal::BadInvite)))
        )
    };
    assert!(is_refused(first.bellhop.create_account(
        SERVER,
        "guess",
        &words,
        &answers(&words),
        &CancelToken::new()
    )));
    let begun = first.bundle_of("creating").keys;
    first.restart();
    assert!(is_refused(
        first.bellhop.poll_setup(&CancelToken::new()).map(joined)
    ));
    assert!(is_refused(first.bellhop.retry_with_invite(
        SERVER,
        "guess",
        &CancelToken::new()
    )));
    // With the words it is the same beginning too.
    assert!(is_refused(first.bellhop.create_account(
        SERVER,
        "guess",
        &words,
        &answers(&words),
        &CancelToken::new()
    )));
    first.restart();
    // This one never gets to the server, and nobody types it again.
    *first.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    let result =
        first
            .bellhop
            .retry_with_invite(SERVER, &world.server.invite(), &CancelToken::new());
    assert!(result.is_err_and(|error| error.can_retry()));
    step(&first);
    assert!(first.keys() == begun);
    assert_eq!(listed(&first.look(words.words()).unwrap()), ["first"]);
    // The words are on nobody's disk.
    let item = String::from_utf8(item(&first).unwrap()).unwrap();
    assert!(!item.contains(&common::protocol(words.words()).token().to_text()));
}

/// Whatever the user does next works without a clean-up. The server may have
/// an account that nobody uses.
#[test]
fn a_user_can_give_up_a_new_account() {
    for (lost, next) in [Fault::LostRequest, Fault::LostReply]
        .into_iter()
        .flat_map(|lost| (0..5).map(move |next| (lost, next)))
    {
        let world = World::new();
        let words = PendingRecoveryWords::random();
        let mut device = world.stranger("first", "notes", Direction::Both);
        *device.link.faults.lock().unwrap() = [lost].into();
        let result = device.bellhop.create_account(
            SERVER,
            &world.server.invite(),
            &words,
            &answers(&words),
            &CancelToken::new(),
        );
        assert!(result.is_err());
        let invite = world.server.invite();
        match next {
            0 => {
                let other = PendingRecoveryWords::random();
                device
                    .bellhop
                    .create_account(
                        SERVER,
                        &invite,
                        &other,
                        &answers(&other),
                        &CancelToken::new(),
                    )
                    .unwrap();
            }
            1 => {
                let elsewhere = "https://other.example";
                let begun = device.bundle_of("creating").keys;
                *device.link.faults.lock().unwrap() = [Fault::LostRequest].into();
                assert!(
                    device
                        .bellhop
                        .create_account(
                            elsewhere,
                            &invite,
                            &words,
                            &answers(&words),
                            &CancelToken::new()
                        )
                        .is_err()
                );
                assert_eq!(device.bellhop.setup_stage().unwrap(), creating(elsewhere));
                assert!(device.bundle_of("creating").keys != begun);
                continue;
            }
            2 => device.join(&world.owner).unwrap(),
            3 => device.recover(&world.words).unwrap(),
            _ => {
                device.bellhop.disconnect().unwrap();
                let result = device.bellhop.create_account(
                    SERVER,
                    &invite,
                    &words,
                    &answers(&words),
                    &CancelToken::new(),
                );
                let is_in_use = matches!(
                    result.map(drop).why(),
                    Err(Cause::Call(CallError::Refused(Refusal::WordsInUse)))
                );
                assert_eq!(is_in_use, lost == Fault::LostReply);
                continue;
            }
        }
        device.sync();
        device.restart();
        assert_eq!(device.bellhop.setup_stage().unwrap(), on());
    }
}

/// The server has said yes to the recovery, and the app ends before it hears that.
#[test]
fn a_recovery_ends_the_account_that_was_begun() {
    let world = World::new();
    let mut device = beginner(&world, &PendingRecoveryWords::random());
    let recovery = device.look(&world.words).unwrap();
    // The keychain refuses, so nothing has begun.
    device.store.refuse();
    let before = sent(&device);
    assert!(matches!(
        recovery.finish_keeping(&[], &CancelToken::new()).why(),
        Err(Cause::SecretStore(_))
    ));
    assert_eq!(sent(&device), before);
    assert_eq!(device.bellhop.setup_stage().unwrap(), creating(SERVER));

    let faults = [Fault::None, Fault::None, Fault::LostReply];
    *device.link.faults.lock().unwrap() = faults.into();
    assert!(
        recovery
            .finish_keeping(&[], &CancelToken::new())
            .is_err_and(|error| error.can_retry())
    );
    device.restart();
    assert_eq!(device.bellhop.setup_stage().unwrap(), SetupStage::Off);
    assert_off(&device);
    let now = device.look(&world.words).unwrap();
    assert_eq!(now.devices().len(), 1);
}

/// The device has begun to make an account. Then its user finds the old one, and
/// joins it.
#[test]
fn a_pairing_ends_the_account_that_was_begun() {
    for lost in [Fault::LostRequest, Fault::LostReply] {
        let world = World::new();
        let device = world.stranger("first", "notes", Direction::Both);
        *device.link.faults.lock().unwrap() = [lost].into();
        let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
        assert!(
            device
                .bellhop
                .create_account(
                    SERVER,
                    &invite,
                    &words,
                    &answers(&words),
                    &CancelToken::new()
                )
                .is_err()
        );
        device.join(&world.owner).unwrap();
        assert_eq!(names(&device.bellhop), ["first", "owner"]);
        assert!(matches!(
            device
                .bellhop
                .retry_with_invite(SERVER, &invite, &CancelToken::new())
                .why(),
            Ok(_) | Err(Cause::Left)
        ));
        assert_eq!(names(&device.bellhop), ["first", "owner"]);
    }
}

/// The app of the new device ends at each point, and begins again.
#[test]
fn a_pairing_survives_every_stop() {
    let faults = [Fault::LostRequest, Fault::LostReply];
    let keychain = [("keychain", 0), ("keychain", 1)].into_iter();
    let places = keychain.chain((0..4).map(|at| ("network", at)));
    for ((what, at), fault) in places.flat_map(|it| faults.map(|f| (it, f))) {
        let stopped = format!("{what} {at} {fault:?}");
        let world = World::new();
        let mut phone = world.stranger("phone", "notes", Direction::Both);
        let mut stop = vec![Fault::None; at];
        stop.push(fault);
        if what == "network" {
            *phone.link.faults.lock().unwrap() = stop.into();
        } else {
            *phone.store.faults.lock().unwrap() = stop.into();
        }
        let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
        let code = pairing.code();
        let (mut stops, mut digits) = (0, None);
        if phone.bellhop.join_account(&code).is_err() {
            stops += 1;
            assert_eq!(sent(&phone), 0);
            phone.restart();
            let stage = phone.bellhop.setup_stage().unwrap();
            assert_eq!(stage == SetupStage::Off, fault == Fault::LostRequest);
            // The user scans the code once more.
            phone.bellhop.join_account(&code).unwrap();
        }
        assert!(state_file(&phone.config).exists() && !phone.bellhop.is_on());
        loop {
            match phone.bellhop.poll_setup(&CancelToken::new()) {
                Ok(SetupProgress::Waiting) => {
                    drop(pairing.poll(&CancelToken::new()).unwrap().unwrap())
                }
                Ok(SetupProgress::Compare(shown)) => {
                    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
                    assert_eq!(joiner.digits(), shown, "{stopped}");
                    digits = Some(shown);
                    joiner.confirm(&CancelToken::new()).unwrap();
                }
                Ok(SetupProgress::Done) => break,
                Ok(SetupProgress::Retrying) => unreachable!("only a wait says it"),
                Err(error) => {
                    stops += 1;
                    assert!(
                        error.can_retry() || matches!(error.cause(), Cause::SecretStore(_)),
                        "{stopped}: {error}"
                    );
                    phone.restart();
                    let is_on = (what, at, fault) == ("keychain", 1, Fault::LostReply);
                    let stage = if is_on { on() } else { joining() };
                    assert_eq!(phone.bellhop.setup_stage().unwrap(), stage, "{stopped}");
                    assert_eq!(phone.bellhop.current_account().unwrap().is_some(), is_on);
                }
            }
        }
        assert_eq!(stops, 1, "{stopped}");
        assert!(digits.is_some());
        assert_eq!(names(&phone.bellhop), ["owner", "phone"], "{stopped}");
        phone.sync();
        phone.restart();
    }
}

fn joining() -> SetupStage {
    SetupStage::Joining {
        server: SERVER.into(),
    }
}

/// The code is on the screen for everybody in the room.
#[test]
fn a_code_that_another_device_has_read_is_over_and_a_new_one_works() {
    let world = World::new();
    let thief = world.stranger("thief", "notes", Direction::Both);
    let mut phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    thief
        .joining(&pairing)
        .unwrap()
        .poll_setup(&CancelToken::new())
        .unwrap();
    phone.joining(&pairing).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            phone.bellhop.poll_setup(&CancelToken::new()).why(),
            Err(Cause::Call(CallError::Refused(Refusal::PairingClosed)))
        ));
        assert_eq!(phone.bellhop.setup_stage().unwrap(), joining());
        phone.restart();
    }
    phone.join(&world.owner).unwrap();
    assert_eq!(names(&phone.bellhop), ["owner", "phone"]);
}

/// A system can ask the user about each look into the keychain, and the app asks for
/// a step twice a second.
#[test]
fn a_pairing_that_waits_leaves_the_keychain_alone() {
    let world = World::new();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    let steps = phone.joining(&pairing).unwrap();
    steps.poll_setup(&CancelToken::new()).unwrap();
    let before = phone.store.loads.load(Ordering::Relaxed);
    for _ in 0..5 {
        assert!(matches!(
            steps.poll_setup(&CancelToken::new()).unwrap(),
            SetupProgress::Waiting
        ));
    }
    assert_eq!(phone.store.loads.load(Ordering::Relaxed), before);
}

/// Whatever the user does next works without a clean-up.
#[test]
fn a_user_can_give_up_a_pairing() {
    for next in 0..4 {
        let world = World::new();
        let mut phone = world.stranger("phone", "notes", Direction::Both);
        let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
        let steps = phone.joining(&pairing).unwrap();
        steps.poll_setup(&CancelToken::new()).unwrap();
        assert!(matches!(
            steps
                .retry_with_invite(SERVER, "x", &CancelToken::new())
                .why(),
            Err(Cause::Left)
        ));
        match next {
            0 => {
                let words = PendingRecoveryWords::random();
                steps
                    .create_account(
                        SERVER,
                        &world.server.invite(),
                        &words,
                        &answers(&words),
                        &CancelToken::new(),
                    )
                    .unwrap();
            }
            1 => phone.join(&world.owner).unwrap(),
            2 => phone.recover(&world.words).unwrap(),
            _ => {
                steps.disconnect().unwrap();
                assert_off(&phone);
                assert!(matches!(
                    steps.poll_setup(&CancelToken::new()).why(),
                    Err(Cause::Left)
                ));
                continue;
            }
        }
        phone.sync();
        phone.restart();
        step(&phone);
    }
}

#[test]
fn a_page_of_a_proxy_is_no_yes() {
    let world = World::new();
    let first = world.stranger("first", "notes", Direction::Both);
    let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
    *first.link.faults.lock().unwrap() = [Fault::Page].into();
    let result = first.bellhop.create_account(
        SERVER,
        &invite,
        &words,
        &answers(&words),
        &CancelToken::new(),
    );
    assert!(result.is_err_and(|error| error.can_retry()));
    assert_eq!(first.bellhop.setup_stage().unwrap(), creating(SERVER));
    step(&first);
    first.sync();
}

/// The user has thrown the first words away. They must not get an account that only
/// those open.
#[test]
fn other_words_end_the_first_ones_also_when_the_keychain_or_the_disk_fails() {
    for fails in ["delete", "save", "disk"] {
        let world = World::new();
        let mut device = world.stranger("first", "notes", Direction::Both);
        let folder = device.config.data_dir.clone();
        *device.link.faults.lock().unwrap() = [Fault::LostRequest].into();
        let (invite, first) = (world.server.invite(), PendingRecoveryWords::random());
        assert!(
            device
                .bellhop
                .create_account(
                    SERVER,
                    &invite,
                    &first,
                    &answers(&first),
                    &CancelToken::new()
                )
                .is_err()
        );
        let first = device.bundle_of("creating").keys;

        let words = PendingRecoveryWords::random();
        let aside = folder.with_file_name("aside");
        match fails {
            "delete" => device.store.refuse(),
            "save" => {
                let faults = [Fault::None, Fault::LostRequest];
                *device.store.faults.lock().unwrap() = faults.into();
            }
            _ => {
                std::fs::rename(&folder, &aside).unwrap();
                std::os::unix::fs::symlink("nowhere", &folder).unwrap();
            }
        }
        let before = sent(&device);
        if fails == "delete" {
            // So the app shows no other words yet, and the first ones stay good.
            assert!(device.bellhop.disconnect().is_err());
            device.restart();
            assert_eq!(device.bellhop.setup_stage().unwrap(), creating(SERVER));
            device.bellhop.disconnect().unwrap();
        } else {
            let result = device.bellhop.create_account(
                SERVER,
                &invite,
                &words,
                &answers(&words),
                &CancelToken::new(),
            );
            assert!(result.is_err(), "{fails}");
        }
        if fails == "disk" {
            std::fs::remove_file(&folder).unwrap();
            std::fs::rename(&aside, &folder).unwrap();
        }
        device.restart();
        assert_eq!(device.bellhop.setup_stage().unwrap(), SetupStage::Off);
        assert!(matches!(
            device.bellhop.poll_setup(&CancelToken::new()).why(),
            Err(Cause::Left)
        ));
        assert_eq!(sent(&device), before);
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
        assert!(device.keys() != first);
        assert_eq!(listed(&device.look(words.words()).unwrap()), ["first"]);
    }
}

/// Any calls in any order, with restarts, and with requests and saves that are lost.
/// Only `disconnect` ends an account that is on. After it the keychain is empty until the
/// next beginning, whatever is left from before.
#[test]
fn no_order_of_calls_ends_an_account_or_brings_one_back() {
    for seed in 0..300 {
        let mut rng = Rng::new(seed);
        let world = World::new();
        let mut device = world.stranger("new", "notes", Direction::Both);
        let (mut accounts, mut recoveries, mut pairings) = (vec![], vec![], vec![]);
        let (mut story, mut is_empty) = (Vec::new(), true);
        for _ in 0..40 {
            for faults in [&device.link.faults, &device.store.faults] {
                let mut faults = faults.lock().unwrap();
                faults.clear();
                if rng.chance(30) {
                    faults.extend(vec![Fault::None; rng.below(4)]);
                    let lost = [Fault::LostRequest, Fault::LostReply];
                    faults.push_back(lost[rng.below(2)]);
                }
            }
            let on = |device: &Device| {
                let item = item(device)?;
                let item: serde_json::Value = serde_json::from_slice(&item).unwrap();
                Some(item["stage"]["on"]["access"]["id"].as_str()?.to_owned())
            };
            let before = on(&device);
            let bellhop = device.bellhop.clone();
            let (what, result) = match rng.below(15) {
                0 => {
                    let words = PendingRecoveryWords::random();
                    let made = bellhop.create_account(
                        SERVER,
                        &world.server.invite(),
                        &words,
                        &answers(&words),
                        &CancelToken::new(),
                    );
                    is_empty = false;
                    ("create", made)
                }
                1 => ("another invite", {
                    bellhop.retry_with_invite(SERVER, &world.server.invite(), &CancelToken::new())
                }),
                2 => {
                    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
                    let code = pairing.code();
                    pairings.push(pairing);
                    is_empty = false;
                    ("join", bellhop.join_account(&code))
                }
                3 | 4 => ("step", bellhop.poll_setup(&CancelToken::new()).map(drop)),
                5 | 6 => {
                    for pairing in &pairings {
                        if let Ok(Some(joiner)) = pairing.poll(&CancelToken::new()) {
                            let _ = joiner.confirm(&CancelToken::new());
                        }
                    }
                    ("a yes on the old device", Ok(()))
                }
                7 => (
                    "recover",
                    (device.look(&world.words).map(|it| recoveries.push(it))).map_err(Error::from),
                ),
                8 if !recoveries.is_empty() => {
                    let at = rng.below(recoveries.len());
                    let keep: Vec<_> = recoveries[at].devices().iter().map(|it| it.id).collect();
                    let made = recoveries[at].finish_keeping(&keep, &CancelToken::new());
                    // One that began before a `disconnect` has ended with it.
                    let made = made.map(drop).why();
                    is_empty &= matches!(made, Err(Cause::Left));
                    ("finish", made.map_err(Error::from))
                }
                9 => {
                    // Nothing outlives the app.
                    recoveries.clear();
                    device.restart();
                    ("restart", Ok(()))
                }
                10 => {
                    // One that has ended deletes nothing of the next one.
                    let now = bellhop.current_account();
                    if let Ok(now) = &now {
                        for old in accounts.iter().filter(|it| Some(*it) != now.as_ref()) {
                            let before = sent(&device);
                            let deleted = bellhop.delete_account(old, &CancelToken::new());
                            assert!(deleted.is_err() && sent(&device) == before);
                        }
                        accounts.extend(now.clone());
                    }
                    ("deletes an old one", now.map(drop))
                }
                11 => {
                    let ended = bellhop.cancel_setup();
                    is_empty |= ended.as_ref().is_ok_and(|stage| *stage == SetupStage::Off);
                    ("cancel", ended.map(drop))
                }
                12 => {
                    // It stops with its next request, or your user would wait for the test.
                    let step = bellhop.wait_setup(&device.stops_a_wait());
                    device.link.before_pairing.lock().unwrap().take();
                    ("wait", step.map(drop))
                }
                13 => {
                    let cancel = CancelToken::new();
                    let synced = bellhop.sync_if_on(&[&*device.notes], &cancel);
                    ("timer", synced.map(drop))
                }
                _ => {
                    let result = bellhop.disconnect();
                    is_empty |= result.is_ok();
                    ("disconnect", result)
                }
            };
            story.push(format!("{what}: {:?}", result.as_ref().err()));
            let is_new = matches!(
                what,
                "create" | "another invite" | "join" | "step" | "wait" | "finish"
            );
            let after = on(&device);
            // It never says yes without an account, and a timer finds each one.
            let is_on = device.bellhop.is_on();
            let is_right = after.is_some() || !is_on;
            assert!(is_right, "seed {seed}: {story:#?}");
            let state = device.bellhop.status().state;
            let is_off = matches!(state, SyncState::Off | SyncState::SettingUp);
            assert!(!is_on || !is_off, "seed {seed}, {state:?}: {story:#?}");
            assert!(is_on || state != SyncState::Idle, "seed {seed}: {story:#?}");
            let is_sure = what != "timer" || after.is_some() == is_on;
            assert!(is_sure, "seed {seed}: {story:#?}");
            let told = || format!("seed {seed}:\n{}", story.join("\n"));
            if what != "disconnect" && before.is_some() {
                assert_eq!(after, before, "{}", told());
            }
            assert!(after.is_none() || before == after || is_new, "{}", told());
            assert!(!is_empty || item(&device).is_none(), "{}", told());
        }
        // Whatever is left over, the user can begin again.
        device.link.faults.lock().unwrap().clear();
        device.store.faults.lock().unwrap().clear();
        device.bellhop.disconnect().unwrap();
        assert_off(&device);
        device.join(&world.owner).unwrap();
        device.sync();
    }
}
