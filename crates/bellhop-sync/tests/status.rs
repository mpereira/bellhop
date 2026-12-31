//! What a window shows.

mod common;

use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use bellhop_protocol::wire::Refusal;
use bellhop_sync::internal::Cause;
use bellhop_sync::{
    Bellhop, BoxError, CancelToken, DeleteAccountOutcome, Direction, Error, ErrorAction,
    PromptReason, RecoveryWords, RetryReason, Status, SyncReport, SyncState, Transport,
    WrittenWords, http,
};
use common::{Device, Fault, SERVER, Why, World, state_file};

const LOCKED: SyncState = SyncState::Failed(ErrorAction::PromptUser(PromptReason::Storage));

fn never() -> CancelToken {
    CancelToken::new()
}

fn state(device: &Device) -> SyncState {
    device.bellhop.status().state
}

fn tick(device: &Device) -> Result<bool, Error> {
    let report = device.bellhop.sync_if_on(&[&*device.notes], &never())?;
    Ok(report.is_some())
}

/// Asks at each place where Bellhop waits for somebody else. A lock that is held there would
/// stop the test.
#[test]
fn the_status_answers_during_a_request() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    a.notes.put("n", "one");
    b.notes.put("m", "one");
    b.sync();
    a.restart();
    let (tell, told) = std::sync::mpsc::channel();
    let ask = |what: &'static str| {
        let (bellhop, tell) = (a.bellhop.clone(), tell.clone());
        Some(Box::new(move || tell.send((what, bellhop.status().state)).unwrap()) as common::Hook)
    };
    *a.store.after_load.lock().unwrap() = ask("keychain");
    *a.link.before_state.lock().unwrap() = ask("state");
    *a.link.before_write.lock().unwrap() = ask("write");
    *a.notes.meanwhile.lock().unwrap() = ask("app");
    assert!(tick(&a).unwrap());
    let said: Vec<_> = told.try_iter().collect();
    let syncing = SyncState::Syncing;
    assert_eq!(
        said,
        [
            ("keychain", SyncState::Idle),
            ("state", syncing),
            ("app", syncing),
            ("write", syncing)
        ]
    );
    let status = a.bellhop.status();
    assert_eq!(status.state, SyncState::Idle);
    assert_eq!(status.server.as_deref(), Some(SERVER));
    assert_eq!(status.report.unwrap().uploaded, 1);
    assert_eq!(
        status.recovery_words,
        Some(a.bellhop.recovery_words_status().unwrap())
    );
}

#[test]
fn the_status_after_a_restart() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    let nothing = Status::default();
    assert_eq!(a.bellhop.status(), nothing);

    // Half done, with a step that is still waiting.
    a.bellhop
        .join_account(
            &world
                .owner
                .start_pairing(&CancelToken::new())
                .unwrap()
                .code(),
        )
        .unwrap();
    for restarts in [false, true] {
        if restarts {
            a.restart();
        }
        assert_eq!(state(&a), SyncState::SettingUp);
        a.bellhop.poll_setup(&CancelToken::new()).unwrap();
        assert!(a.bellhop.current_account().unwrap().is_none() && !tick(&a).unwrap());
        assert_eq!(state(&a), SyncState::SettingUp);
    }
    a.bellhop.cancel_setup().unwrap();
    assert_eq!(a.bellhop.status(), nothing);

    a.join(&world.owner).unwrap();
    a.sync();
    let last = a.bellhop.status().last_sync.unwrap();
    a.restart();
    let before = a.store.loads.load(Ordering::Relaxed);
    let status = a.bellhop.status();
    assert_eq!((status.state, status.report), (SyncState::Idle, None));
    assert_eq!(status.server.as_deref(), Some(SERVER));
    let off = last.duration_since(status.last_sync.unwrap()).unwrap();
    assert!(off < Duration::from_secs(1), "the file has whole seconds");
    assert_eq!(a.store.loads.load(Ordering::Relaxed), before);

    // The app ended between the note and the keychain.
    a.store.refuse();
    a.bellhop.disconnect().unwrap_err();
    a.restart();
    let status = a.bellhop.status();
    assert_eq!(status.state, SyncState::Idle);
    assert!(status.last_sync.is_some() && a.bellhop.is_on());
    assert!(tick(&a).unwrap());
}

/// The keychain has the new account, and the app ends before the file says so. A timer that
/// asks `is_on` first would never look.
#[test]
fn a_start_after_a_crash_looks_by_itself() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    *a.store.faults.lock().unwrap() = [Fault::None, Fault::LostReply].into();
    let made = (a.bellhop).create_account(
        SERVER,
        &world.server.invite(),
        &RecoveryWords::random(),
        &CancelToken::new(),
    );
    assert!(matches!(made.why(), Err(Cause::SecretStore(_))));

    // Nothing is lost while nobody can read the keychain.
    a.store.is_locked.store(true, Ordering::Relaxed);
    a.restart();
    assert_eq!((state(&a), a.bellhop.is_on()), (LOCKED, false));
    assert!(matches!(tick(&a).why(), Err(Cause::SecretStore(_))));
    a.store.is_locked.store(false, Ordering::Relaxed);

    let before = a.store.loads.load(Ordering::Relaxed);
    a.restart();
    assert!(a.bellhop.is_on());
    assert_eq!(state(&a), SyncState::Idle);
    // A system can ask the user about each look.
    assert_eq!(a.store.loads.load(Ordering::Relaxed), before + 1);
    assert!(tick(&a).unwrap());
}

/// Also with a file from before it had the server.
#[test]
fn the_server_is_known_before_the_first_sync() {
    let world = World::new();
    let mut a = world.device("a");
    let db = rusqlite::Connection::open(state_file(&a.config)).unwrap();
    db.execute("DROP TABLE server", []).unwrap();
    a.restart();
    let status = a.bellhop.status();
    assert_eq!((status.state, status.server), (SyncState::Idle, None));
    a.bellhop.current_account().unwrap();
    a.restart();
    a.store.is_locked.store(true, Ordering::Relaxed);
    assert_eq!(a.bellhop.status().server.as_deref(), Some(SERVER));
    a.store.is_locked.store(false, Ordering::Relaxed);
    a.bellhop.disconnect().unwrap();
    a.restart();
    assert_eq!(a.bellhop.status(), Status::default());
}

/// The keychain refuses the first item of a creation, or has it and says no.
#[test]
fn a_beginning_that_was_not_saved_is_looked_for_once() {
    for (fault, expected) in [
        (Fault::LostRequest, SyncState::Off),
        (Fault::LostReply, SyncState::SettingUp),
    ] {
        let world = World::new();
        let a = world.stranger("a", "notes", Direction::Both);
        a.store.faults.lock().unwrap().push_back(fault);
        let made = a.bellhop.create_account(
            SERVER,
            &world.server.invite(),
            &RecoveryWords::random(),
            &CancelToken::new(),
        );
        assert!(matches!(made.why(), Err(Cause::SecretStore(_))));
        assert!(!tick(&a).unwrap());
        assert_eq!(state(&a), expected);
    }
}

#[test]
fn each_error_of_a_sync_shows_its_action() {
    let world = World::new();
    let a = world.device("a");
    a.sync();
    let before = a.bellhop.status();
    for (fault, action) in [
        (
            Fault::LostRequest,
            ErrorAction::RetryLater(RetryReason::Unreachable),
        ),
        (
            Fault::Refused(Refusal::ServerTooOld),
            ErrorAction::UpdateServer,
        ),
        (
            Fault::Refused(Refusal::Unauthorized),
            ErrorAction::PromptUser(PromptReason::Removed),
        ),
    ] {
        *a.link.faults.lock().unwrap() = [fault].into();
        tick(&a).unwrap_err();
        let status = a.bellhop.status();
        assert_eq!(status.state, SyncState::Failed(action));
        // For a report of a bug.
        assert!(status.error.is_some_and(|it| !it.is_empty()));
        assert_eq!(
            (status.last_sync, status.report),
            (before.last_sync, before.report.clone())
        );
        // A look at the settings, and somebody who stops the next sync, hide nothing.
        a.bellhop.setup_stage().unwrap();
        let cancel = never();
        cancel.cancel();
        let stopped = a.bellhop.sync_if_on(&[&*a.notes], &cancel);
        assert!(matches!(stopped.why(), Err(Cause::Cancelled)));
        assert_eq!(state(&a), SyncState::Failed(action));
    }
    let twice = a.bellhop.sync_if_on(&[&*a.notes, &*a.notes], &never());
    assert!(matches!(twice.why(), Err(Cause::CollectionOpen(_))));
    assert_eq!(state(&a), SyncState::Failed(ErrorAction::Fatal));
    assert!(tick(&a).unwrap());
    assert_eq!(state(&a), SyncState::Idle);
    assert_eq!(a.bellhop.status().error, None);
}

/// Before there is an account to open, also with a file that says nothing.
#[test]
fn a_keychain_that_is_locked_stops_the_sync() {
    for is_known in [true, false] {
        let world = World::new();
        let mut a = world.device("a");
        a.sync();
        if !is_known {
            let db = rusqlite::Connection::open(state_file(&a.config)).unwrap();
            db.execute("DROP TABLE status", []).unwrap();
        }
        a.store.is_locked.store(true, Ordering::Relaxed);
        a.restart();
        for _ in 0..2 {
            assert!(matches!(tick(&a).why(), Err(Cause::SecretStore(_))));
            assert_eq!(state(&a), LOCKED);
        }
        a.store.is_locked.store(false, Ordering::Relaxed);
        assert!(tick(&a).unwrap());
        assert_eq!(state(&a), SyncState::Idle);
    }
}

/// An app's own error, which says what the status was.
#[derive(Clone, Debug, Default)]
struct Curious(Arc<OnceLock<Bellhop>>);

impl std::fmt::Display for Curious {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.0.get().map(|bellhop| bellhop.status().state);
        write!(f, "no network, and the state was {state:?}")
    }
}

impl std::error::Error for Curious {}

impl Transport for Curious {
    fn send(
        &self,
        _: http::Request<Vec<u8>>,
        _: Duration,
    ) -> Result<http::Response<Box<dyn Read + Send>>, BoxError> {
        Err(self.clone().into())
    }
}

#[test]
fn an_error_of_the_app_can_ask_for_the_status() {
    let world = World::new();
    let a = world.device("a");
    let error = Curious::default();
    let bellhop = Bellhop::open_with(a.config.clone(), error.clone(), a.store.clone()).unwrap();
    error.0.set(bellhop.clone()).unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = bellhop.sync_if_on(&[], &CancelToken::new());
        tell.send((result.is_err(), bellhop.status().error))
            .unwrap();
    });
    let (fails, said) = told.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!(fails);
    assert!(said.unwrap().contains("Syncing"));
}

#[test]
fn a_look_at_the_settings_hides_no_error() {
    let world = World::new();
    let mut a = world.device("a");
    a.bellhop = world.stranger("other", "notes", Direction::Both).bellhop;
    let db = rusqlite::Connection::open(state_file(&a.config)).unwrap();
    db.pragma_update(None, "user_version", 99).unwrap();
    a.restart();
    assert!(tick(&a).is_err());
    a.bellhop.setup_stage().unwrap();
    assert_eq!(state(&a), SyncState::Failed(ErrorAction::UpdateApp));
}

/// Your user turns sync off while an older sync is on its way, and sets it up again.
#[test]
fn an_old_account_changes_no_status() {
    let world = World::new();
    let a = world.device("a");
    a.notes.put("n", "one");
    a.sync();
    let (bellhop, invite) = (a.bellhop.clone(), world.server.invite());
    let (tell, told) = std::sync::mpsc::channel();
    let (begin, wait) = a.turn_off();
    *a.link.before_state.lock().unwrap() = Some(Box::new(move || {
        begin();
        tell.send(bellhop.status()).unwrap();
    }));
    assert!(!tick(&a).unwrap());
    assert_eq!(told.recv().unwrap(), Status::default());
    wait();
    assert_eq!(a.bellhop.status(), Status::default());

    a.bellhop
        .create_account(
            SERVER,
            &invite,
            &RecoveryWords::random(),
            &CancelToken::new(),
        )
        .unwrap();
    let new = a.bellhop.status();
    assert_eq!(
        (new.state, new.last_sync, &new.report),
        (SyncState::Idle, None, &None)
    );
    let account = a.bellhop.current_account().unwrap().unwrap();
    let ended = a.bellhop.delete_account(&account, &never()).unwrap();
    assert_eq!(
        (ended, a.bellhop.status()),
        (DeleteAccountOutcome::Deleted, Status::default())
    );
}

#[test]
fn a_cancel_during_a_request_is_off() {
    let world = World::new();
    let a = world.stranger("a", "notes", Direction::Both);
    a.bellhop
        .join_account(
            &world
                .owner
                .start_pairing(&CancelToken::new())
                .unwrap()
                .code(),
        )
        .unwrap();
    let bellhop = a.bellhop.clone();
    *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
        bellhop.cancel_setup().unwrap();
        assert_eq!(bellhop.status().state, SyncState::Off);
    }));
    assert!(matches!(
        a.bellhop.poll_setup(&CancelToken::new()).why(),
        Err(Cause::Left)
    ));
    assert_eq!(state(&a), SyncState::Off);
}

/// An edit after the look at the records has not gone out.
#[test]
fn the_last_sync_is_as_old_as_its_beginning() {
    let world = World::new();
    let a = world.device("a");
    let (tell, told) = std::sync::mpsc::channel();
    *a.link.before_state.lock().unwrap() = Some(Box::new(move || {
        std::thread::sleep(Duration::from_millis(5));
        tell.send(SystemTime::now()).unwrap();
    }));
    a.sync();
    let last = a.bellhop.status().last_sync.unwrap();
    assert!(last < told.recv().unwrap());

    // One that did not come to its end moves nothing.
    let again = Fault::Refused(Refusal::GenerationChanged);
    *a.link.faults.lock().unwrap() = vec![again; 100].into();
    let report = a.try_sync(&never()).unwrap();
    assert!(report.unfinished);
    let status = a.bellhop.status();
    assert_eq!(
        (status.state, status.last_sync),
        (SyncState::Idle, Some(last))
    );
    assert!(status.report.unwrap().unfinished);
}

#[test]
fn a_time_in_the_future_is_not_shown() {
    let world = World::new();
    let mut a = world.device("a");
    a.sync();
    let db = rusqlite::Connection::open(state_file(&a.config)).unwrap();
    for wrong in [i64::MAX, i64::MIN, 99_999_999_999] {
        db.execute("UPDATE last_sync SET at = ?1", [wrong]).unwrap();
        a.restart();
        assert_eq!(a.bellhop.status().last_sync, None);
    }
    // And a sync has worked, also when the disk does not take its time.
    a.bellhop.current_account().unwrap();
    db.execute("DROP TABLE last_sync", []).unwrap();
    a.sync();
    assert!(a.bellhop.status().last_sync.is_some());
    // A file from before the time gets it with the first sync.
    a.restart();
    assert_eq!(a.bellhop.status().last_sync, None);
    a.sync();
    a.restart();
    assert!(a.bellhop.status().last_sync.is_some());
}

#[test]
fn the_words_are_never_older_than_the_last_call() {
    let world = World::new();
    let a = world.device("a");
    let new = a.bellhop.prepare_recovery_words().unwrap();
    let typed = common::answers(&new);
    a.bellhop.replace_recovery_words(&typed, &never()).unwrap();
    let words = a.bellhop.status().recovery_words.unwrap();
    assert_eq!(words.written, Some(WrittenWords::KeepNewest));
    a.bellhop.acknowledge_recovery_words(&words).unwrap();
    assert_eq!(a.bellhop.status().recovery_words.unwrap().written, None);
}

#[test]
fn each_problem_has_its_sentence() {
    let world = World::new();
    let a = world.device("a");
    a.notes.put("n", "one");
    *a.notes.unreadable.lock().unwrap() = Some("n".into());
    assert!(tick(&a).unwrap());
    let status = a.bellhop.status();
    let problems = status.problems();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].record.as_deref(), Some("n"));
    let expected = "This does not sync now: cannot read it.";
    assert_eq!(problems[0].sentence, expected);

    // Two collections, each with its own question for your user.
    let mut report = SyncReport::default();
    for collection in ["notes", "images"] {
        let paused = serde_json::json!({
            "collection": collection, "count": 12, "outgoing": true, "account": "",
        });
        report.paused.push(serde_json::from_value(paused).unwrap());
    }
    let problems = report.problems();
    let places = problems
        .iter()
        .map(|it| (it.collection.as_deref(), it.record.as_deref()));
    let places: Vec<_> = places.collect();
    assert_eq!(places, [(Some("notes"), None), (Some("images"), None)]);
    let expected = "Deletions on your other devices that wait for your yes: 12.";
    assert_eq!(problems[0].sentence, expected);
}
