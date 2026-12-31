//! What an app does after each error, and that it helps.

mod common;

use bellhop_sync::ErrorAction::{
    Fatal, Ignore, PromptUser, RefreshAndRetry, ResetSync, RetryLater, UpdateApp, UpdateServer,
};
use bellhop_sync::{
    Bellhop, CallError, CancelToken, Direction, Error, ErrorAction, KeyError, PromptReason,
    RecoveryWords, Refusal, Seen, SetupStage, StateError,
};
use common::{Device, Fault, World, answers, state_file};
use std::sync::Arc;

fn never() -> CancelToken {
    CancelToken::default()
}

fn action<T>(result: Result<T, Error>) -> ErrorAction {
    result.err().expect("it does not work").action()
}

fn faults(device: &Device, faults: &[Fault]) {
    device.link.faults.lock().unwrap().extend(faults);
}

fn names(device: &Device) -> Vec<String> {
    let devices = device.account().devices();
    devices.into_iter().map(|device| device.name).collect()
}

#[test]
fn each_error_has_its_action() {
    let sqlite = |code| {
        let error = rusqlite::ffi::Error::new(code);
        Error::State(rusqlite::Error::SqliteFailure(error, None).into())
    };
    let network = CallError::Network("no way there".into());
    for (error, expected) in [
        (network.into(), RetryLater),
        (CallError::RateLimited(None).into(), RetryLater),
        (CallError::OtherRefusal("new".into()).into(), UpdateApp),
        (CallError::TooLarge(10).into(), UpdateApp),
        (CallError::Address.into(), PromptUser(PromptReason::Address)),
        (Error::State(StateError::OtherVersion), UpdateApp),
        (Error::State(StateError::Damaged), Fatal),
        (
            sqlite(rusqlite::ffi::SQLITE_FULL),
            PromptUser(PromptReason::Storage),
        ),
        (sqlite(rusqlite::ffi::SQLITE_CORRUPT), Fatal),
        (Error::Keys(KeyError::OtherFormat), UpdateApp),
        (
            Error::Keys(KeyError::Untrusted),
            PromptUser(PromptReason::Removed),
        ),
        (Error::Keys(KeyError::Forged), Fatal),
        (
            Error::Pairing(KeyError::Forged),
            PromptUser(PromptReason::NewCode),
        ),
        (Error::NewFormat, UpdateApp),
        (Error::OldFormat, ResetSync),
        (Error::Secret, ResetSync),
        (Error::Behind, PromptUser(PromptReason::OtherDeviceFirst)),
        (Error::Left, Ignore),
        (Error::Cancelled, Ignore),
        (Error::BadAnswer, Fatal),
        (Error::Collection("a name is not Unicode".into()), Fatal),
        (Error::OtherWords, PromptUser(PromptReason::Answers)),
        (Error::UnknownWords, PromptUser(PromptReason::Words)),
        (Error::Config("no"), Fatal),
    ] {
        assert_eq!(error.action(), expected, "{error}");
    }
    for (refusal, expected) in [
        (Refusal::Unavailable, RetryLater),
        (Refusal::EpochChanged, RetryLater),
        (Refusal::DeviceTooOld, UpdateApp),
        (Refusal::ServerTooOld, UpdateServer),
        (Refusal::BadInvite, PromptUser(PromptReason::NewInvite)),
        (Refusal::WordsInUse, PromptUser(PromptReason::WordsInUse)),
        (Refusal::AccountFull, PromptUser(PromptReason::NoRoom)),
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
    let mut b = world.stranger("b", "notes", Direction::Both);
    let pairing = a.account().start_pairing().unwrap();
    let joining = b.joining(&pairing).unwrap();
    drop(joining.poll_setup().unwrap());
    *a.link.change.lock().unwrap() = Some(("pairing", |it| it["value"]["join"] = "AAAA".into()));
    let new_code = PromptUser(PromptReason::NewCode);
    assert_eq!(action(pairing.poll()), new_code);
    *a.link.change.lock().unwrap() = None;
    pairing.poll().unwrap().unwrap();
    let changes: [common::Change; 2] = [
        ("pairing", |it| it["value"]["answer"] = "AAAA".into()),
        ("pairing", |it| it["value"]["finish"] = "AAAA".into()),
    ];
    for change in changes {
        *b.link.change.lock().unwrap() = Some(change);
        assert_eq!(action(joining.poll_setup()), new_code);
    }
    *b.link.change.lock().unwrap() = None;
    b.join(a.account()).unwrap();
    b.sync();
}

/// The page of a hotel comes in the place of an answer. The server has the device already.
#[test]
fn an_answer_that_nobody_can_read_ends_no_pairing() {
    let world = World::new();
    let a = world.device("a");
    let b = world.stranger("b", "notes", Direction::Both);
    let pairing = a.account().start_pairing().unwrap();
    let joining = b.joining(&pairing).unwrap();
    drop(joining.poll_setup().unwrap());
    pairing.poll().unwrap().unwrap();
    faults(&a, &[Fault::None, Fault::None, Fault::PageAfter]);
    pairing.confirm(&never()).unwrap();
    faults(&b, &[Fault::PageAfter]);
    assert_eq!(action(joining.poll_setup()), RetryLater);
    common::joined(joining.poll_setup().unwrap());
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
                let devices = a.account().devices();
                let this = devices.iter().find(|device| device.is_this_one).unwrap();
                world.owner.remove_device(this.id).unwrap();
            },
            PromptUser(PromptReason::Removed),
        ),
    ];
    for (at, (happens, expected)) in breaks.into_iter().enumerate() {
        let world = World::new();
        let a = world.device("a");
        let b = world.stranger("b", "notes", Direction::Both);
        let pairing = a.account().start_pairing().unwrap();
        let joining = b.joining(&pairing).unwrap();
        drop(joining.poll_setup().unwrap());
        pairing.poll().unwrap().unwrap();
        happens(&world, &a);
        assert_eq!(action(pairing.confirm(&never())), expected, "{at}");
        if expected == PromptUser(PromptReason::Storage) {
            // The same code still works.
            pairing.confirm(&never()).unwrap();
            common::joined(joining.poll_setup().unwrap());
        }
    }
}

/// Your user turns sync off and sets it up again, while a call for the first account is on
/// its way. Whoever then reads "removed" would delete the new one.
#[test]
fn a_late_removal_says_nothing_about_the_next_account() {
    for is_listed in [false, true] {
        let world = World::new();
        let mut a = world.device("a");
        let first = a.account.take().unwrap();
        let (bellhop, invite) = (a.bellhop.clone(), world.server.invite());
        let (owner, this) = (world.owner.clone(), first.devices());
        let this = this.iter().find(|it| it.is_this_one).unwrap().id;
        *a.link.before_state.lock().unwrap() = Some(Box::new(move || {
            if !is_listed {
                owner.remove_device(this).unwrap();
            }
            bellhop.disconnect().unwrap();
            bellhop
                .create_account(&invite, &RecoveryWords::random())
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
    let (invite, words) = (world.server.invite(), RecoveryWords::random());
    let lie = Fault::Refused(Refusal::Unauthorized);
    faults(&a, &[lie]);
    assert_eq!(action(a.bellhop.create_account(&invite, &words)), Fatal);
    assert!(matches!(
        a.bellhop.setup_stage().unwrap(),
        SetupStage::Creating { .. }
    ));
    common::joined(a.bellhop.poll_setup().unwrap());

    let b = world.stranger("b", "notes", Direction::Both);
    let joining = b.joining(&world.owner.start_pairing().unwrap()).unwrap();
    faults(&b, &[lie]);
    assert_eq!(action(joining.poll_setup()), Fatal);
    drop(joining.poll_setup().unwrap());
}

#[test]
fn what_changed_meanwhile_is_shown_again() {
    let world = World::new();
    let (a, b, c) = (world.device("a"), world.device("b"), world.device("c"));
    let gone = c.account().devices();
    let gone = gone.iter().find(|device| device.is_this_one).unwrap().id;
    let laptop = world.stranger("laptop", "notes", Direction::Both);
    let recovery = laptop.look(&world.words).unwrap();
    b.account().remove_device(gone).unwrap();
    assert_eq!(
        action(a.account().rename_device(gone, "phone")),
        RefreshAndRetry
    );
    a.bellhop.refresh_devices(&never()).unwrap();
    assert_eq!(names(&a), ["owner", "a", "b"]);

    assert_eq!(
        action(recovery.finish_keeping(&[])),
        PromptUser(PromptReason::RecoverAgain)
    );
    let recovery = laptop.look(&world.words).unwrap();
    let keep: Vec<_> = recovery.devices().iter().map(|device| device.id).collect();
    recovery.finish_keeping(&keep).unwrap();

    let new = a.bellhop.prepare_recovery_words().unwrap();
    let others = b.bellhop.prepare_recovery_words().unwrap();
    b.bellhop
        .replace_recovery_words(&answers(&others), &never())
        .unwrap();
    let result = a.bellhop.replace_recovery_words(&answers(&new), &never());
    assert!(matches!(result, Err(Error::Outdated(Seen::Words))));
    assert_eq!(action(result), PromptUser(PromptReason::NewWords));
    let new = a.bellhop.prepare_recovery_words().unwrap();
    a.bellhop
        .replace_recovery_words(&answers(&new), &never())
        .unwrap();
}

/// Neither is a reason to delete the account from this device.
#[test]
fn a_state_file_that_cannot_be_used_offers_no_reset() {
    for (is_newer, expected) in [(true, UpdateApp), (false, Fatal)] {
        let world = World::new();
        let mut a = world.device("a");
        a.sync();
        a.account = None;
        a.bellhop = world.stranger("other", "notes", Direction::Both).bellhop;
        let file = state_file(&a.config);
        if is_newer {
            let db = rusqlite::Connection::open(&file).unwrap();
            db.pragma_update(None, "user_version", 99).unwrap();
        } else {
            std::fs::write(&file, [7; 8192]).unwrap();
        }
        let bellhop = common::open(&a.config, &a.link, &a.store);
        assert_eq!(action(bellhop.account()), expected);
        assert!(matches!(
            bellhop.setup_stage(),
            Ok(SetupStage::On { .. }) | Err(_)
        ));
    }
}

/// An update of the app brought another transport, which does not take the address any more.
#[test]
fn an_address_is_asked_for_only_where_somebody_types_one() {
    let world = World::new();
    let a = world.device("a");
    let refuses = |_: &str| Err::<Arc<common::Link>, _>(CallError::Address);
    let bellhop = Bellhop::open_with(a.config.clone(), refuses, a.store.clone()).unwrap();
    assert_eq!(action(bellhop.account()), Fatal);
    assert_eq!(
        action(bellhop.start_recovery_at("no address", &world.words)),
        PromptUser(PromptReason::Address)
    );
    let b = world.stranger("b", "notes", Direction::Both);
    let bellhop = Bellhop::open_with(b.config.clone(), refuses, b.store.clone()).unwrap();
    let code = world.owner.start_pairing().unwrap().code();
    assert_eq!(
        action(bellhop.join_account(&code)),
        PromptUser(PromptReason::Code)
    );
}
