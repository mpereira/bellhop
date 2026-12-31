//! One object for sync on a device: with an account, without one, and at the end.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bellhop_protocol::FORMAT;
use bellhop_protocol::ids::DeviceId;
use bellhop_protocol::pairing::PairingCode;
use bellhop_protocol::wire::Call;
use bellhop_sync::{
    Account, Bellhop, CallError, CancelToken, Direction, Error, KeyError, MemorySecretStore,
    Recovery, RecoveryWords, Refusal, SecretStore, Seen, SetupProgress, SetupStage, StateError,
    SyncState,
};
use common::{Device, Fault, Rng, SERVER, World, answers, joined, state_file};

fn names(account: &Account) -> Vec<String> {
    let mut names: Vec<_> = account.devices().into_iter().map(|d| d.name).collect();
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
fn beginner(world: &World, words: &RecoveryWords) -> Device {
    let device = world.stranger("first", "notes", Direction::Both);
    *device.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    let result = device.bellhop.create_account(&world.server.invite(), words);
    assert!(result.is_err_and(|error| error.can_retry()));
    device
}

#[test]
fn a_store_in_memory_prints_no_secret() {
    let store = MemorySecretStore::default();
    store.save(b"milk").unwrap();
    assert_eq!(format!("{store:?}"), "MemorySecretStore(..)");
}

fn step(device: &Device) -> Arc<Account> {
    joined(device.bellhop.poll_setup().unwrap())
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
    assert!(device.bellhop.account().unwrap().is_none());
}

#[test]
fn it_says_whether_there_is_an_account() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    // Bellhop makes the folder when it needs it, and not before.
    let folder = a.config.data_dir.clone();
    assert_off(&a);
    a.look(&world.words).unwrap();
    assert!(!folder.exists());

    a.join(&world.owner).unwrap();
    assert!(a.bellhop.is_on());
    assert_eq!(a.bellhop.setup_stage().unwrap(), on());
    let account = a.bellhop.account().unwrap().unwrap();
    assert_eq!(account.server(), SERVER);
    // It is the same one, so two of them never use one state file.
    assert!(Arc::ptr_eq(&account, a.account.as_ref().unwrap()));
    let code = account.start_pairing().unwrap().code();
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
    let device = beginner(&world, &RecoveryWords::random());
    let code = world.owner.start_pairing().unwrap().code();
    let (start, rest) = code.split_at(code.find('-').unwrap_or(8));
    for text in ["", "no code", &code[..code.len() - 1], rest, start] {
        let result = device.bellhop.join_account(text);
        let is_said = matches!(
            result,
            Err(Error::Keys(KeyError::Code | KeyError::OtherFormat))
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
        a.start();
        a.store.save(broken).unwrap();
        a.bellhop.disconnect().unwrap();
        assert_off(&a);
        a.join(&world.owner).unwrap();
        a.sync();
    }
    let world = World::new();
    let words = RecoveryWords::random();
    let begun = beginner(&world, &words);
    begun.bellhop.disconnect().unwrap();
    assert_off(&begun);
    assert!(matches!(begun.bellhop.poll_setup(), Err(Error::Left)));
    assert!(matches!(
        begun.bellhop.retry_with_invite("x"),
        Err(Error::Left)
    ));

    let mut a = world.device("a");
    a.start();
    std::fs::write(state_file(&a.config), "no database").unwrap();
    assert!(matches!(a.bellhop.account(), Err(Error::State(_))));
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
    a.start();
    items_of_other_versions(&world, &a);
    a.restart();
    a.sync();
    let mut b = beginner(&world, &RecoveryWords::random());
    items_of_other_versions(&world, &b);
    b.start();
    step(&b);
    let mut c = world.stranger("c", "notes", Direction::Both);
    let pairing = world.owner.start_pairing().unwrap();
    c.joining(&pairing).unwrap();
    c.start(); // A pairing under way does not look into the keychain.
    items_of_other_versions(&world, &c);
    c.start();
    assert_eq!(c.bellhop.setup_stage().unwrap(), joining());
}

fn items_of_other_versions(world: &World, a: &Device) {
    let (good, is_on) = (item(a).unwrap(), a.bellhop.is_on());
    let change = |act: fn(&mut serde_json::Value)| {
        let mut item = serde_json::from_slice(&good).unwrap();
        act(&mut item);
        serde_json::to_vec(&item).unwrap()
    };
    let old: fn(&Error) -> bool = |error| matches!(error, Error::OldFormat);
    let new: fn(&Error) -> bool = |error| matches!(error, Error::NewFormat);
    let secret: fn(&Error) -> bool = |error| matches!(error, Error::Secret);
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
        let words = RecoveryWords::random();
        let pairing = world.owner.start_pairing().unwrap();
        let errors = [
            a.bellhop.setup_stage().err(),
            a.bellhop.account().err(),
            a.bellhop.create_account("invite", &words).err(),
            a.bellhop.poll_setup().err(),
            a.bellhop.retry_with_invite("invite").err(),
            a.joining(&pairing).err(),
        ];
        assert_eq!(sent(a), before);
        // A look changes nothing, so it works.
        let recovery = a.look(&world.words).unwrap();
        let last = recovery.finish_keeping(&[]).err();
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

/// A user turns sync off, and may set it up again with another account. A click on
/// "yes" and all else from before that must not bring the old keychain item back.
#[test]
fn an_old_handle_saves_nothing_and_sends_nothing() {
    for has_other in [false, true] {
        let world = World::new();
        let mut a = world.device("a");
        let phone = world.stranger("phone", "notes", Direction::Both);
        let pairing = a.account().start_pairing().unwrap();
        let joining = phone.joining(&pairing).unwrap();
        joining.poll_setup().unwrap();
        pairing.poll().unwrap().unwrap();
        // The app lets go of the account and gets it again, and the pairing stays.
        a.account = None;
        let account = a.bellhop.account().unwrap().unwrap();
        let waiting = account.start_pairing().unwrap();

        let new = account.prepare_recovery_words().unwrap();
        a.bellhop.disconnect().unwrap();
        assert_off(&a);
        if has_other {
            let (invite, words) = (world.server.invite(), RecoveryWords::random());
            a.account = Some(a.bellhop.create_account(&invite, &words).unwrap());
        }
        let (kept, before) = (item(&a), sent(&a));
        let owner = world.owner.devices()[0].id;
        let late = [
            pairing.confirm(&CancelToken::default()),
            pairing.poll().map(drop),
            waiting.poll().map(drop),
            account.start_pairing().map(drop),
            account.prepare_recovery_words().map(drop),
            account
                .sync(&[&*a.notes], &CancelToken::default())
                .map(drop),
            account.acknowledge_devices(&[owner]),
            account.rename_device(owner, "Mac"),
            account.remove_device(owner),
            account.replace_recovery_words(&answers(&new), &CancelToken::default()),
            a.bellhop
                .delete_account(&account, &CancelToken::default())
                .map(drop),
        ];
        for (at, result) in late.into_iter().enumerate() {
            assert!(matches!(result, Err(Error::Left)), "{at} {result:?}");
        }
        assert_eq!(item(&a), kept);
        assert_eq!(sent(&a), before);
        // The app can still show the list.
        assert_eq!(names(&account), ["a", "owner"]);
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
    let pairing = a.account().start_pairing().unwrap();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let joining = phone.joining(&pairing).unwrap();
    joining.poll_setup().unwrap();
    pairing.poll().unwrap().unwrap();
    let (turn_off, wait) = a.turn_off();
    *a.link.before_write.lock().unwrap() = Some(turn_off);
    assert!(matches!(
        pairing.confirm(&CancelToken::default()),
        Err(Error::Left)
    ));
    wait();
    assert_off(&a);
    let account = joined(joining.poll_setup().unwrap());
    assert_eq!(names(&account), ["a", "owner", "phone"]);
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
    let result = a.try_sync(&CancelToken::default());
    assert!(matches!(result, Err(Error::Left)));
    wait();
    assert_eq!(a.notes.all().len(), 1);
    assert_off(&a);

    // While its own record is on the way.
    c.notes.put("p", "one");
    let (turn_off, wait) = c.turn_off();
    *c.link.before_write.lock().unwrap() = Some(turn_off);
    let result = c.try_sync(&CancelToken::default());
    assert!(matches!(result, Err(Error::Left)));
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
    let (invite, words) = (world.server.invite(), RecoveryWords::random());
    let result = first.bellhop.create_account(&invite, &words);
    assert!(matches!(result, Err(Error::Left)));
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
    assert!(matches!(recovery.finish_keeping(&[]), Err(Error::Left)));
    told.recv().unwrap().unwrap();
    let last = new.link.sent.lock().unwrap().pop();
    assert!(matches!(last, Some(Call::RaiseEpoch(_))), "{last:?}");
    assert_off(&new);

    // The first message of a pairing.
    let world = World::new();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = world.owner.start_pairing().unwrap();
    let steps = phone.joining(&pairing).unwrap();
    let (turn_off, wait) = phone.turn_off();
    *phone.link.before_write.lock().unwrap() = Some(turn_off);
    let _ = steps.poll_setup();
    wait();
    let before = sent(&phone);
    assert!(pairing.poll().unwrap().is_some());
    assert!(matches!(steps.poll_setup(), Err(Error::Left)));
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
                tell.send(bellhop.create_account(&invite, &RecoveryWords::random()))
            });
            // It waits for the keychain by then, and has the turn after it.
            std::thread::sleep(Duration::from_millis(200));
        }));
        a.store.faults.lock().unwrap().push_back(fault);
        assert_eq!(a.bellhop.disconnect().is_ok(), fault == Fault::None);
        a.account = Some(told.recv().unwrap().unwrap());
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
    assert!(matches!(a.bellhop.disconnect(), Err(Error::SecretStore(_))));
    // What was open has ended, and the account is on.
    let result = a.try_sync(&CancelToken::default());
    assert!(matches!(result, Err(Error::Left)));
    assert_eq!(a.bellhop.setup_stage().unwrap(), on());
    a.account = a.bellhop.account().unwrap();
    a.sync();

    // The keychain has deleted it, and says no all the same.
    let b = world.device("b");
    b.sync();
    b.store.faults.lock().unwrap().push_back(Fault::LostReply);
    assert!(matches!(b.bellhop.disconnect(), Err(Error::SecretStore(_))));
    assert_eq!(b.bellhop.setup_stage().unwrap(), SetupStage::Off);
    assert!(matches!(
        b.try_sync(&CancelToken::default()),
        Err(Error::Left)
    ));
    b.bellhop.disconnect().unwrap();
    assert_off(&b);

    // The item is gone, and the app ends before the file is.
    for by_account in [false, true] {
        a.start();
        a.store.delete().unwrap();
        a.start();
        assert!(a.bellhop.is_on());
        if by_account {
            assert!(a.bellhop.account().unwrap().is_none());
        } else {
            assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);
        }
        assert_off(&a);
        a.join(&world.owner).unwrap();
    }

    // Somebody deleted the folder of the app, and the keychain is as it was.
    a.notes.put("n", "one");
    a.sync();
    a.start();
    std::fs::remove_file(state_file(&a.config)).unwrap();
    a.start();
    assert!(!a.bellhop.is_on());
    assert_eq!(a.bellhop.setup_stage().unwrap(), on());
    a.restart();
    assert!(a.bellhop.is_on());
    assert_eq!(a.sync().uploaded, 0);

    // A folder where the file should be cannot be deleted like one.
    a.start();
    std::fs::remove_file(state_file(&a.config)).unwrap();
    std::fs::create_dir(state_file(&a.config)).unwrap();
    let result = a.bellhop.disconnect();
    assert!(matches!(result, Err(Error::State(StateError::File(_)))));
    assert_eq!(a.bellhop.setup_stage().unwrap(), SetupStage::Off);
    std::fs::remove_dir(state_file(&a.config)).unwrap();
    a.bellhop.disconnect().unwrap();
    assert_off(&a);
}

/// It sees the list first, then gives up its old account, and then finishes.
#[test]
fn a_removed_device_forgets_its_account_between_the_look_and_the_end() {
    for has_changed in [false, true] {
        let world = World::new();
        let (a, mut b) = (world.device("a"), world.device("b"));
        let id = b
            .account()
            .devices()
            .iter()
            .find(|it| it.is_this_one)
            .unwrap()
            .id;
        a.account().remove_device(id).unwrap();
        let recovery = b.look(&world.words).unwrap();
        let keep: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
        assert!(matches!(
            recovery.finish_keeping(&keep),
            Err(Error::HasAccount)
        ));
        b.leave();
        if has_changed {
            let _c = world.device("c");
            assert!(matches!(
                recovery.finish_keeping(&keep),
                Err(Error::Outdated(Seen::Recovery))
            ));
            assert_off(&b);
            continue;
        }
        assert_eq!(
            names(&recovery.finish_keeping(&keep).unwrap()),
            ["a", "b", "owner"]
        );
        // What it began has ended, and this device would be there twice.
        b.bellhop.disconnect().unwrap();
        assert!(matches!(recovery.finish_keeping(&keep), Err(Error::Left)));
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
    let words = RecoveryWords::random();
    a.bellhop
        .create_account(&world.server.invite(), &words)
        .unwrap();
}

#[test]
fn a_bad_address_ends_nothing() {
    let world = World::new();
    let a = world.device("a");
    let refuses = |_: &str| Err::<Arc<common::Link>, _>(CallError::Address);
    let bellhop = Bellhop::open_with(a.config.clone(), refuses, a.store.clone()).unwrap();
    let words = RecoveryWords::random();
    let is_address = |error| matches!(error, Some(Error::Call(CallError::Address)));
    assert!(is_address(
        bellhop.start_recovery_at("no address", &words).err()
    ));
    a.bellhop.disconnect().unwrap();
    assert!(is_address(
        bellhop
            .create_account_at("no address", "invite", &words)
            .err()
    ));
    assert!(!state_file(&a.config).exists());
    // A lost request is no bad address: the account may be there.
    *a.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    let result = a.bellhop.create_account(&world.server.invite(), &words);
    assert!(result.is_err_and(|error| error.can_retry()));
    assert!(state_file(&a.config).exists());
    // And that beginning outlives a code with a bad address, and bad words.
    let code = world.owner.start_pairing().unwrap().code();
    let result = bellhop.join_account(&code);
    assert!(matches!(result, Err(Error::Keys(KeyError::Code))));
    assert!(is_address(
        bellhop
            .create_account_at("no address", "invite", &words)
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
        assert!(recovery.finish_keeping(&[]).is_err(), "{at} {fault:?}");
        device.bellhop.disconnect().unwrap();
        let before = sent(&device);
        assert!(matches!(recovery.finish_keeping(&[]), Err(Error::Left)));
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
        let mut new = world.stranger("new", "notes", Direction::Both);
        let lose = || new.store.faults.lock().unwrap().push_back(Fault::LostReply);
        let again: Box<dyn Fn() -> Result<Arc<Account>, Error>> = if recovers {
            let recovery = new.look(&world.words).unwrap();
            lose();
            Box::new(move || recovery.finish_keeping(&[]))
        } else {
            let pairing = world.owner.start_pairing().unwrap();
            let code = pairing.code();
            new.bellhop.join_account(&code).unwrap();
            let joining = new.bellhop.clone();
            assert!(matches!(
                joining.poll_setup().unwrap(),
                SetupProgress::Waiting
            ));
            pairing.poll().unwrap().unwrap();
            assert!(matches!(
                joining.poll_setup().unwrap(),
                SetupProgress::Compare(_)
            ));
            pairing.confirm(&CancelToken::default()).unwrap();
            lose();
            Box::new(move || joining.poll_setup().map(joined))
        };
        assert!(matches!(again(), Err(Error::SecretStore(_))));
        new.account = new.bellhop.account().unwrap();
        new.notes.put("n", "one");
        assert_eq!(new.sync().uploaded, 1);
        for _ in 0..2 {
            assert!(Arc::ptr_eq(
                &again().unwrap(),
                new.account.as_ref().unwrap()
            ));
        }
        // It still knows what it has sent.
        assert_eq!(new.sync().uploaded, 0);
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
        let (invite, words) = (world.server.invite(), RecoveryWords::random());
        let mut stop = vec![Fault::None; at];
        stop.push(fault);
        if what == "network" {
            *first.link.faults.lock().unwrap() = stop.into();
        } else {
            *first.store.faults.lock().unwrap() = stop.into();
        }
        let stopped = format!("{what} {at} {fault:?}");
        let result = first.bellhop.create_account(&invite, &words);
        assert!(result.is_err(), "{stopped}");
        first.start();
        let has_begun = (what, at, fault) != ("keychain", 0, Fault::LostRequest);
        if has_begun {
            let is_on = (what, at, fault) == ("keychain", 1, Fault::LostReply);
            let stage = if is_on { on() } else { creating(SERVER) };
            assert_eq!(first.bellhop.setup_stage().unwrap(), stage, "{stopped}");
            assert_eq!(first.bellhop.account().unwrap().is_some(), is_on);
            assert!(state_file(&first.config).exists());
            assert_eq!(first.bellhop.is_on(), is_on);
        } else {
            assert_eq!(sent(&first), 0);
            // The start has asked because of the file, and that removed it.
            assert!(!state_file(&first.config).exists());
            assert!(first.bellhop.account().unwrap().is_none());
            assert_off(&first);
            first.bellhop.create_account(&invite, &words).unwrap();
        }
        let account = step(&first);
        assert_eq!(first.bellhop.setup_stage().unwrap(), on());
        assert!(Arc::ptr_eq(&account, &step(&first)));
        first.account = Some(account);
        first.sync();
        // One account, and one invite that was used.
        assert_eq!(listed(&first.look(&words).unwrap()), ["first"]);
        let other = world.stranger("other", "notes", Direction::Both);
        let again = other
            .bellhop
            .create_account(&invite, &RecoveryWords::random());
        assert!(matches!(
            again,
            Err(Error::Call(CallError::Refused(Refusal::BadInvite)))
        ));
    }
}

/// The user has the words on paper already, and gets another invite next week.
#[test]
fn a_refused_invite_does_not_cost_the_words() {
    let world = World::new();
    let mut first = world.stranger("first", "notes", Direction::Both);
    let words = RecoveryWords::random();
    let is_refused = |result: Result<_, Error>| {
        matches!(
            result.map(drop),
            Err(Error::Call(CallError::Refused(Refusal::BadInvite)))
        )
    };
    assert!(is_refused(first.bellhop.create_account("guess", &words)));
    let begun = first.bundle_of("creating").keys;
    first.start();
    assert!(is_refused(first.bellhop.poll_setup().map(joined)));
    assert!(is_refused(first.bellhop.retry_with_invite("guess")));
    // With the words it is the same beginning too.
    assert!(is_refused(first.bellhop.create_account("guess", &words)));
    first.start();
    // This one never gets to the server, and nobody types it again.
    *first.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    let result = first.bellhop.retry_with_invite(&world.server.invite());
    assert!(result.is_err_and(|error| error.can_retry()));
    first.account = Some(step(&first));
    assert!(first.keys() == begun);
    assert_eq!(listed(&first.look(&words).unwrap()), ["first"]);
    // The words are on nobody's disk.
    let item = String::from_utf8(item(&first).unwrap()).unwrap();
    assert!(!item.contains(&words.token().to_text()));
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
        let words = RecoveryWords::random();
        let mut device = world.stranger("first", "notes", Direction::Both);
        *device.link.faults.lock().unwrap() = [lost].into();
        let result = device
            .bellhop
            .create_account(&world.server.invite(), &words);
        assert!(result.is_err());
        let invite = world.server.invite();
        match next {
            0 => {
                let other = RecoveryWords::random();
                let account = device.bellhop.create_account(&invite, &other);
                device.account = Some(account.unwrap());
            }
            1 => {
                let elsewhere = "https://other.example";
                let begun = device.bundle_of("creating").keys;
                *device.link.faults.lock().unwrap() = [Fault::LostRequest].into();
                assert!(
                    device
                        .bellhop
                        .create_account_at(elsewhere, &invite, &words)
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
                let result = device.bellhop.create_account(&invite, &words);
                let is_in_use = matches!(
                    result.map(drop),
                    Err(Error::Call(CallError::Refused(Refusal::WordsInUse)))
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
    let mut device = beginner(&world, &RecoveryWords::random());
    let recovery = device.look(&world.words).unwrap();
    // The keychain refuses, so nothing has begun.
    device.store.refuse();
    let before = sent(&device);
    assert!(matches!(
        recovery.finish_keeping(&[]),
        Err(Error::SecretStore(_))
    ));
    assert_eq!(sent(&device), before);
    assert_eq!(device.bellhop.setup_stage().unwrap(), creating(SERVER));

    let faults = [Fault::None, Fault::None, Fault::LostReply];
    *device.link.faults.lock().unwrap() = faults.into();
    assert!(
        recovery
            .finish_keeping(&[])
            .is_err_and(|error| error.can_retry())
    );
    device.start();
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
        let mut device = world.stranger("first", "notes", Direction::Both);
        *device.link.faults.lock().unwrap() = [lost].into();
        let (invite, words) = (world.server.invite(), RecoveryWords::random());
        assert!(device.bellhop.create_account(&invite, &words).is_err());
        device.join(&world.owner).unwrap();
        assert_eq!(names(device.account()), ["first", "owner"]);
        assert!(matches!(
            device.bellhop.retry_with_invite(&invite),
            Ok(_) | Err(Error::Left)
        ));
        assert_eq!(names(device.account()), ["first", "owner"]);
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
        let pairing = world.owner.start_pairing().unwrap();
        let code = pairing.code();
        let (mut stops, mut digits) = (0, None);
        if phone.bellhop.join_account(&code).is_err() {
            stops += 1;
            assert_eq!(sent(&phone), 0);
            phone.start();
            let stage = phone.bellhop.setup_stage().unwrap();
            assert_eq!(stage == SetupStage::Off, fault == Fault::LostRequest);
            // The user scans the code once more.
            phone.bellhop.join_account(&code).unwrap();
        }
        assert!(state_file(&phone.config).exists() && !phone.bellhop.is_on());
        let account = loop {
            match phone.bellhop.poll_setup() {
                Ok(SetupProgress::Waiting) => drop(pairing.poll().unwrap().unwrap()),
                Ok(SetupProgress::Compare(shown)) => {
                    let joiner = pairing.poll().unwrap().unwrap();
                    assert_eq!(joiner.digits, shown, "{stopped}");
                    digits = Some(shown);
                    pairing.confirm(&CancelToken::default()).unwrap();
                }
                Ok(SetupProgress::Done(account)) => break account,
                Ok(SetupProgress::Retrying) => unreachable!("only a wait says it"),
                Err(error) => {
                    stops += 1;
                    assert!(
                        error.can_retry() || matches!(error, Error::SecretStore(_)),
                        "{stopped}: {error}"
                    );
                    phone.start();
                    let is_on = (what, at, fault) == ("keychain", 1, Fault::LostReply);
                    let stage = if is_on { on() } else { joining() };
                    assert_eq!(phone.bellhop.setup_stage().unwrap(), stage, "{stopped}");
                    assert_eq!(phone.bellhop.account().unwrap().is_some(), is_on);
                }
            }
        };
        assert_eq!(stops, 1, "{stopped}");
        assert!(digits.is_some());
        assert_eq!(names(&account), ["owner", "phone"], "{stopped}");
        phone.account = Some(account);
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
    let pairing = world.owner.start_pairing().unwrap();
    thief.joining(&pairing).unwrap().poll_setup().unwrap();
    phone.joining(&pairing).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            phone.bellhop.poll_setup().err(),
            Some(Error::Call(CallError::Refused(Refusal::PairingClosed)))
        ));
        assert_eq!(phone.bellhop.setup_stage().unwrap(), joining());
        phone.start();
    }
    phone.join(&world.owner).unwrap();
    assert_eq!(names(phone.account()), ["owner", "phone"]);
}

/// A system can ask the user about each look into the keychain, and the app asks for
/// a step twice a second.
#[test]
fn a_pairing_that_waits_leaves_the_keychain_alone() {
    let world = World::new();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = world.owner.start_pairing().unwrap();
    let steps = phone.joining(&pairing).unwrap();
    steps.poll_setup().unwrap();
    let before = phone.store.loads.load(Ordering::Relaxed);
    for _ in 0..5 {
        assert!(matches!(
            steps.poll_setup().unwrap(),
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
        let pairing = world.owner.start_pairing().unwrap();
        let steps = phone.joining(&pairing).unwrap();
        steps.poll_setup().unwrap();
        assert!(matches!(steps.retry_with_invite("x"), Err(Error::Left)));
        match next {
            0 => {
                let words = RecoveryWords::random();
                let account = steps.create_account(&world.server.invite(), &words);
                phone.account = Some(account.unwrap());
            }
            1 => phone.join(&world.owner).unwrap(),
            2 => phone.recover(&world.words).unwrap(),
            _ => {
                steps.disconnect().unwrap();
                assert_off(&phone);
                assert!(matches!(steps.poll_setup(), Err(Error::Left)));
                continue;
            }
        }
        phone.sync();
        phone.restart();
        assert!(Arc::ptr_eq(&step(&phone), phone.account.as_ref().unwrap()));
    }
}

#[test]
fn a_page_of_a_proxy_is_no_yes() {
    let world = World::new();
    let mut first = world.stranger("first", "notes", Direction::Both);
    let (invite, words) = (world.server.invite(), RecoveryWords::random());
    *first.link.faults.lock().unwrap() = [Fault::Page].into();
    let result = first.bellhop.create_account(&invite, &words);
    assert!(result.is_err_and(|error| error.can_retry()));
    assert_eq!(first.bellhop.setup_stage().unwrap(), creating(SERVER));
    first.account = Some(step(&first));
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
        let (invite, first) = (world.server.invite(), RecoveryWords::random());
        assert!(device.bellhop.create_account(&invite, &first).is_err());
        let first = device.bundle_of("creating").keys;

        let words = RecoveryWords::random();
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
            device.start();
            assert_eq!(device.bellhop.setup_stage().unwrap(), creating(SERVER));
            device.bellhop.disconnect().unwrap();
        } else {
            let result = device.bellhop.create_account(&invite, &words);
            assert!(result.is_err(), "{fails}");
        }
        if fails == "disk" {
            std::fs::remove_file(&folder).unwrap();
            std::fs::rename(&aside, &folder).unwrap();
        }
        device.start();
        assert_eq!(device.bellhop.setup_stage().unwrap(), SetupStage::Off);
        assert!(matches!(device.bellhop.poll_setup(), Err(Error::Left)));
        assert_eq!(sent(&device), before);
        let account = device.bellhop.create_account(&invite, &words);
        device.account = Some(account.unwrap());
        assert!(device.keys() != first);
        assert_eq!(listed(&device.look(&words).unwrap()), ["first"]);
    }
}

/// An app's own function can fail at any call.
#[test]
fn a_beginning_connects_once() {
    let world = World::new();
    let device = beginner(&world, &RecoveryWords::random());
    let calls = Arc::new(AtomicUsize::new(0));
    let (link, counted) = (device.link.clone(), calls.clone());
    let connect = move |_: &str| {
        counted.fetch_add(1, Ordering::Relaxed);
        Ok(link.clone())
    };
    let bellhop = Bellhop::open_with(device.config.clone(), connect, device.store.clone()).unwrap();
    let code = world.owner.start_pairing().unwrap().code();
    bellhop.join_account(&code).unwrap();
    for _ in 0..3 {
        assert!(matches!(
            bellhop.poll_setup().unwrap(),
            SetupProgress::Waiting
        ));
    }
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    // After a restart it is one more.
    let (link, counted) = (device.link.clone(), calls.clone());
    let connect = move |_: &str| {
        counted.fetch_add(1, Ordering::Relaxed);
        Ok(link.clone())
    };
    let bellhop = Bellhop::open_with(device.config.clone(), connect, device.store.clone()).unwrap();
    for _ in 0..3 {
        assert!(matches!(
            bellhop.poll_setup().unwrap(),
            SetupProgress::Waiting
        ));
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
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
                    let words = RecoveryWords::random();
                    let made = bellhop.create_account(&world.server.invite(), &words);
                    is_empty = false;
                    ("create", made.map(|account| accounts.push(account)))
                }
                1 => ("another invite", {
                    let made = bellhop.retry_with_invite(&world.server.invite());
                    made.map(|account| accounts.push(account))
                }),
                2 => {
                    let pairing = world.owner.start_pairing().unwrap();
                    let code = pairing.code();
                    pairings.push(pairing);
                    is_empty = false;
                    ("join", bellhop.join_account(&code))
                }
                3 | 4 => (
                    "step",
                    bellhop.poll_setup().map(|step| {
                        if let SetupProgress::Done(account) = step {
                            accounts.push(account);
                        }
                    }),
                ),
                5 | 6 => {
                    for pairing in &pairings {
                        if matches!(pairing.poll(), Ok(Some(_))) {
                            let _ = pairing.confirm(&CancelToken::default());
                        }
                    }
                    ("a yes on the old device", Ok(()))
                }
                7 => (
                    "recover",
                    device.look(&world.words).map(|it| recoveries.push(it)),
                ),
                8 if !recoveries.is_empty() => {
                    let at = rng.below(recoveries.len());
                    let keep: Vec<_> = recoveries[at].devices().iter().map(|it| it.id).collect();
                    let made = recoveries[at].finish_keeping(&keep);
                    // One that began before a `disconnect` has ended with it.
                    is_empty &= matches!(made, Err(Error::Left));
                    ("finish", made.map(|account| accounts.push(account)))
                }
                9 => {
                    // Nothing outlives the app.
                    accounts.clear();
                    recoveries.clear();
                    device.start();
                    ("restart", Ok(()))
                }
                10 => {
                    for account in &accounts {
                        let _ = account.sync(&[&*device.notes], &CancelToken::default());
                        let _ = account.rename_device(DeviceId([1; 16]), "Mac");
                    }
                    ("syncs", bellhop.account().map(drop))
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
                    let step = step.map(|step| {
                        if let SetupProgress::Done(account) = step {
                            accounts.push(account);
                        }
                    });
                    ("wait", step)
                }
                13 => {
                    let cancel = CancelToken::default();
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
