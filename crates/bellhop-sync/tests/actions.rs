//! What an app does after each error, and that it helps.

mod common;

use bellhop_protocol::bundle::KeyError;
use bellhop_protocol::wire::Refusal;
use bellhop_sync::ErrorAction::{
    Fatal, Ignore, PromptUser, RefreshAndRetry, ResetSync, RetryLater, UpdateApp, UpdateServer,
};
use bellhop_sync::RetryReason::{ServerBusy, Unreachable};
use bellhop_sync::internal::{CallError, Cause, StateError};
use bellhop_sync::testing::MemoryServer;
use bellhop_sync::{
    Bellhop, BoxError, CancelToken, Direction, Error, ErrorAction, PendingRecoveryWords,
    PromptReason, SetupStage, Transport, http,
};
use common::{Device, Fault, SERVER, World, answers, state_file};
use std::io::Read;
use std::time::Duration;

/// Another address than [`SERVER`].
const NEW: &str = "https://new.example";

fn never() -> CancelToken {
    CancelToken::new()
}

fn action<T>(result: Result<T, Error>) -> ErrorAction {
    result.err().expect("it does not work").action()
}

fn faults(device: &Device, faults: &[Fault]) {
    device.link.faults.lock().unwrap().extend(faults);
}

fn names(device: &Device) -> Vec<String> {
    let devices = device.bellhop.devices().unwrap();
    devices.into_iter().map(|device| device.name).collect()
}

#[test]
fn each_error_has_its_action() {
    let sqlite = |code| {
        let error = rusqlite::ffi::Error::new(code);
        Cause::State(rusqlite::Error::SqliteFailure(error, None).into())
    };
    let network = CallError::Network("no way there".into());
    for (error, expected) in [
        (network.into(), RetryLater(Unreachable)),
        (CallError::RateLimited(None).into(), RetryLater(ServerBusy)),
        (CallError::OtherRefusal("new".into()).into(), UpdateApp),
        (CallError::TooLarge(10).into(), UpdateApp),
        (CallError::Address.into(), PromptUser(PromptReason::Address)),
        (Cause::State(StateError::NewerVersion), UpdateApp),
        (Cause::State(StateError::OlderVersion), ResetSync),
        (
            Cause::Collection(Box::new(StateError::NewerVersion)),
            UpdateApp,
        ),
        (Cause::State(StateError::Damaged), Fatal),
        (
            sqlite(rusqlite::ffi::SQLITE_FULL),
            PromptUser(PromptReason::Storage),
        ),
        (sqlite(rusqlite::ffi::SQLITE_CORRUPT), Fatal),
        (Cause::Keys(KeyError::OtherFormat), UpdateApp),
        (
            Cause::Keys(KeyError::Untrusted),
            PromptUser(PromptReason::Removed),
        ),
        (Cause::Keys(KeyError::Forged), Fatal),
        (
            Cause::Pairing(KeyError::Forged),
            PromptUser(PromptReason::NewCode),
        ),
        (Cause::NewFormat, UpdateApp),
        (Cause::OldFormat, ResetSync),
        (Cause::Secret, ResetSync),
        (Cause::Behind, PromptUser(PromptReason::OtherDeviceFirst)),
        (Cause::Left, Ignore),
        (Cause::Cancelled, Ignore),
        (Cause::BadAnswer, Fatal),
        (Cause::Collection("a name is not Unicode".into()), Fatal),
        (Cause::OtherWords, PromptUser(PromptReason::Answers)),
        (Cause::UnknownWords, PromptUser(PromptReason::UnknownWords)),
        (Cause::Config("no"), Fatal),
    ] {
        assert_eq!(error.action(), expected, "{error}");
    }
    for (refusal, expected) in [
        (Refusal::Unavailable, RetryLater(ServerBusy)),
        (Refusal::EpochChanged, RetryLater(ServerBusy)),
        (Refusal::DeviceTooOld, UpdateApp),
        (Refusal::ServerTooOld, UpdateServer),
        (Refusal::BadInvite, PromptUser(PromptReason::NewInvite)),
        (Refusal::WordsInUse, PromptUser(PromptReason::WordsInUse)),
        (Refusal::AccountFull, PromptUser(PromptReason::NoRoom)),
        (Refusal::NoFile, PromptUser(PromptReason::NoFile)),
        (Refusal::TooLarge, Fatal),
    ] {
        assert_eq!(Error::from(refusal).action(), expected, "{refusal}");
    }
}

/// Somebody has changed a message on its way, for the new device or for the old one.
#[test]
fn a_changed_message_of_a_pairing_needs_a_new_code() {
    let world = World::new();
    let a = world.device("a");
    let b = world.stranger("b", "notes", Direction::Both);
    let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
    let joining = b.joining(&pairing).unwrap();
    drop(joining.poll_setup(&CancelToken::new()).unwrap());
    *a.link.change.lock().unwrap() = Some(("pairing", |it| it["value"]["join"] = "AAAA".into()));
    let new_code = PromptUser(PromptReason::NewCode);
    assert_eq!(action(pairing.poll(&CancelToken::new())), new_code);
    *a.link.change.lock().unwrap() = None;
    pairing.poll(&CancelToken::new()).unwrap().unwrap();
    let changes: [common::Change; 2] = [
        ("pairing", |it| it["value"]["answer"] = "AAAA".into()),
        ("pairing", |it| it["value"]["finish"] = "AAAA".into()),
    ];
    for change in changes {
        *b.link.change.lock().unwrap() = Some(change);
        assert_eq!(action(joining.poll_setup(&CancelToken::new())), new_code);
    }
    *b.link.change.lock().unwrap() = None;
    b.join(&a.bellhop).unwrap();
    b.sync();
}

/// The page of a hotel comes in the place of an answer. The server has the device already.
#[test]
fn an_answer_that_nobody_can_read_ends_no_pairing() {
    let world = World::new();
    let a = world.device("a");
    let b = world.stranger("b", "notes", Direction::Both);
    let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
    let joining = b.joining(&pairing).unwrap();
    drop(joining.poll_setup(&CancelToken::new()).unwrap());
    let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
    faults(&a, &[Fault::None, Fault::None, Fault::PageAfter]);
    joiner.confirm(&never()).unwrap();
    faults(&b, &[Fault::PageAfter]);
    assert_eq!(
        action(joining.poll_setup(&CancelToken::new())),
        RetryLater(Unreachable)
    );
    common::joined(joining.poll_setup(&CancelToken::new()).unwrap());
    assert_eq!(names(&a), ["owner", "a", "b"]);
}

#[test]
fn what_a_new_code_cannot_cure_asks_for_none() {
    type Break = fn(&World, &Device);
    let breaks: [(Break, ErrorAction); 4] = [
        (|_, a| a.store.refuse(), PromptUser(PromptReason::Storage)),
        (
            |_, a| {
                *a.link.change.lock().unwrap() = Some(("devices", |answer| {
                    answer["value"].as_array_mut().unwrap().clear();
                }));
            },
            Fatal,
        ),
        (
            |_, a| {
                *a.link.change.lock().unwrap() = Some(("device", |answer| {
                    answer["value"]["bundle"]["key_epoch"] = 9.into();
                    answer["value"]["bundle"]["sealed"] = "AAAA".into();
                    answer["key_epoch"] = 9.into();
                }));
            },
            Fatal,
        ),
        (
            |world, a| {
                let devices = a.bellhop.devices().unwrap();
                let this = devices.iter().find(|device| device.is_this_one).unwrap();
                world
                    .owner
                    .remove_device(this.id, &CancelToken::new())
                    .unwrap();
            },
            PromptUser(PromptReason::Removed),
        ),
    ];
    for (at, (happens, expected)) in breaks.into_iter().enumerate() {
        let world = World::new();
        let a = world.device("a");
        let b = world.stranger("b", "notes", Direction::Both);
        let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
        let joining = b.joining(&pairing).unwrap();
        drop(joining.poll_setup(&CancelToken::new()).unwrap());
        let joiner = pairing.poll(&CancelToken::new()).unwrap().unwrap();
        happens(&world, &a);
        assert_eq!(action(joiner.confirm(&never())), expected, "{at}");
        if expected == PromptUser(PromptReason::Storage) {
            // The same code still works.
            joiner.confirm(&never()).unwrap();
            common::joined(joining.poll_setup(&CancelToken::new()).unwrap());
        }
    }
}

/// Your user turns sync off and sets it up again, while a call for the first account is on
/// its way. Whoever then reads "removed" would delete the new one.
#[test]
fn a_late_removal_says_nothing_about_the_next_account() {
    for is_listed in [false, true] {
        let world = World::new();
        let a = world.device("a");
        let (bellhop, invite) = (a.bellhop.clone(), world.server.invite());
        let (owner, this) = (world.owner.clone(), a.devices());
        let this = this.iter().find(|it| it.is_this_one).unwrap().id;
        *a.link.before_state.lock().unwrap() = Some(Box::new(move || {
            if !is_listed {
                owner.remove_device(this, &CancelToken::new()).unwrap();
            }
            bellhop.disconnect().unwrap();
            let new = PendingRecoveryWords::random();
            bellhop
                .create_account(SERVER, &invite, &new, &answers(&new), &CancelToken::new())
                .unwrap();
        }));
        assert_eq!(action(a.bellhop.refresh_devices(&never())), Ignore);
        assert_eq!(a.bellhop.refresh_devices(&never()).unwrap().len(), 1);
    }
}

/// The server lies. An app that offers `disconnect` now would lose the account that is made.
#[test]
fn nobody_is_removed_from_an_account_that_is_not_there_yet() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
    let lie = Fault::Refused(Refusal::Unauthorized);
    faults(&a, &[lie]);
    assert_eq!(
        action(a.bellhop.create_account(
            SERVER,
            &invite,
            &words,
            &answers(&words),
            &CancelToken::new()
        )),
        Fatal
    );
    assert!(matches!(
        a.bellhop.setup_stage().unwrap(),
        SetupStage::Creating { .. }
    ));
    common::joined(a.bellhop.poll_setup(&CancelToken::new()).unwrap());

    let b = world.stranger("b", "notes", Direction::Both);
    let joining = b
        .joining(&world.owner.start_pairing(&CancelToken::new()).unwrap())
        .unwrap();
    faults(&b, &[lie]);
    assert_eq!(action(joining.poll_setup(&CancelToken::new())), Fatal);
    drop(joining.poll_setup(&CancelToken::new()).unwrap());
}

#[test]
fn what_changed_meanwhile_is_shown_again() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    let gone = c.bellhop.devices().unwrap();
    let gone = gone.iter().find(|device| device.is_this_one).unwrap().id;
    let laptop = world.stranger("laptop", "notes", Direction::Both);
    let recovery = laptop.look(&world.words).unwrap();
    b.bellhop.remove_device(gone, &CancelToken::new()).unwrap();
    assert_eq!(
        action(a.bellhop.rename_device(gone, "phone", &CancelToken::new())),
        RefreshAndRetry
    );
    a.bellhop.refresh_devices(&never()).unwrap();
    assert_eq!(names(&a), ["owner", "a", "b"]);

    assert_eq!(
        action(recovery.finish_keeping(&[], &CancelToken::new())),
        PromptUser(PromptReason::RecoverAgain)
    );
    let recovery = laptop.look(&world.words).unwrap();
    let keep: Vec<_> = recovery.devices().iter().map(|device| device.id).collect();
    recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();

    let new = a
        .bellhop
        .prepare_recovery_words(&CancelToken::new())
        .unwrap();
    let others = b
        .bellhop
        .prepare_recovery_words(&CancelToken::new())
        .unwrap();
    b.bellhop
        .replace_recovery_words(&answers(&others), &never())
        .unwrap();
    let result = a.bellhop.replace_recovery_words(&answers(&new), &never());
    assert_eq!(action(result), PromptUser(PromptReason::NewWords));
    let result = a.bellhop.prepare_recovery_words(&never()).map(drop);
    assert_eq!(action(result), PromptUser(PromptReason::UnreadWords));
    let seen = a.bellhop.recovery_words_status().unwrap();
    a.bellhop.acknowledge_void_words(&seen).unwrap();
    let new = a
        .bellhop
        .prepare_recovery_words(&CancelToken::new())
        .unwrap();
    a.bellhop
        .replace_recovery_words(&answers(&new), &never())
        .unwrap();
}

/// Only an older one has to be made again. The others are no reason to delete the account from
/// this device.
#[test]
fn a_state_file_that_cannot_be_used_says_what_helps() {
    for (version, expected) in [(Some(99), UpdateApp), (Some(7), ResetSync), (None, Fatal)] {
        let world = World::new();
        let mut a = world.device("a");
        a.sync();
        a.bellhop = world.stranger("other", "notes", Direction::Both).bellhop;
        let file = state_file(&a.config);
        if let Some(version) = version {
            let db = rusqlite::Connection::open(&file).unwrap();
            db.pragma_update(None, "user_version", version).unwrap();
        } else {
            std::fs::write(&file, [7; 8192]).unwrap();
        }
        let before = std::fs::read(&file).unwrap();
        let bellhop = common::open(&a.config, &a.link, &a.store);
        assert_eq!(action(bellhop.current_account()), expected);
        assert!(matches!(
            bellhop.setup_stage(),
            Ok(SetupStage::On { .. }) | Err(_)
        ));
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }
}

/// Takes only this address.
struct Only(&'static str, MemoryServer);

impl Transport for Only {
    fn send(
        &self,
        request: http::Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<http::Response<Box<dyn Read + Send>>, BoxError> {
        assert!(request.uri().to_string().starts_with(self.0));
        self.1.send(request, timeout)
    }

    fn accepts(&self, address: &str) -> bool {
        address == self.0
    }
}

/// An update of the app brought another transport, which does not take the address any more.
#[test]
fn an_address_is_asked_for_only_where_somebody_types_one() {
    let world = World::new();
    let again = |device: &Device, address| {
        let transport = Only(address, (*world.server).clone());
        Bellhop::open_with(device.config.clone(), transport, device.store.clone()).unwrap()
    };
    let bellhop = again(&world.device("a"), NEW);
    // Nobody can type another address for an account that is on.
    assert_eq!(action(bellhop.current_account()), Fatal);
    assert_eq!(action(bellhop.sync_if_on(&[], &never())), Fatal);
    assert_eq!(
        action(bellhop.start_recovery(SERVER, &world.words, &CancelToken::new())),
        PromptUser(PromptReason::Address)
    );
    let b = world.stranger("b", "notes", Direction::Both);
    let bellhop = again(&b, NEW);
    let code = world
        .owner
        .start_pairing(&CancelToken::new())
        .unwrap()
        .code();
    assert_eq!(
        action(bellhop.join_account(&code)),
        PromptUser(PromptReason::Address)
    );
    // And the text of somebody else is no code.
    let no_code = bellhop.join_account("https://example.com");
    assert_eq!(action(no_code), PromptUser(PromptReason::Code));

    // A setup that was begun before the update can begin once more somewhere else.
    b.bellhop.join_account(&code).unwrap();
    let c = world.stranger("c", "notes", Direction::Both);
    faults(&c, &[Fault::LostRequest]);
    let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
    let begun = c
        .bellhop
        .create_account(SERVER, &invite, &words, &answers(&words), &never());
    assert_eq!(action(begun), RetryLater(Unreachable));
    for device in [&b, &c] {
        let bellhop = again(device, NEW);
        let address = PromptUser(PromptReason::Address);
        assert_eq!(action(bellhop.poll_setup(&never())), address);
        assert_eq!(action(bellhop.wait_setup(&never())), address);
        assert!(!matches!(bellhop.setup_stage(), Ok(SetupStage::Off)));
        let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
        let other = bellhop.create_account(NEW, &invite, &words, &answers(&words), &never());
        assert!(other.is_ok());
    }
}
