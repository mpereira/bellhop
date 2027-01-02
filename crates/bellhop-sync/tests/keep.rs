//! The thread that keeps an app in sync. The times are so long that only what a test does
//! can start a sync, or so short that a sync would come at once. Which one is due when is a
//! table in `src/keep.rs`.

mod common;

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bellhop_protocol::wire::Refusal;
use bellhop_sync::internal::Listed;
use bellhop_sync::{
    ApplyOutcome, Bellhop, BoxError, CancelToken, Conflict, ConflictPolicy, ContentHash, Direction,
    ErrorAction, MergeOutcome, PromptReason, RecordState, RecordStore, RecoveryWords, RetryReason,
    SetupProgress, SetupStage, Status, SyncGuard, SyncState, Transport,
};
use common::{Device, Fault, Link, SERVER, World, answers, first_words, joined};

const SHORT: Duration = Duration::from_millis(5);
const LONG: Duration = Duration::from_hours(1);
/// Longer than anything here takes.
const PATIENCE: Duration = Duration::from_secs(20);
/// Long enough for many syncs that should not come.
const A_WHILE: Duration = Duration::from_millis(150);

/// Opens the app again, with these times.
fn start(device: &mut Device, every: Duration) {
    device.config.edit_delay = SHORT;
    device.config.foreground_interval = every;
    device.config.background_interval = every;
    device.restart();
}

fn keep(device: &Device) -> (SyncGuard, Receiver<Status>) {
    let (tell, told) = channel();
    let changed = move |status: &Status| drop(tell.send(status.clone()));
    let notes = device.notes.clone();
    let syncing = device.bellhop.start_sync(vec![notes], changed);
    (syncing.unwrap(), told)
}

fn wait(told: &Receiver<Status>, is_it: impl Fn(&Status) -> bool) -> Status {
    // Also when other values come without an end.
    let end = Instant::now() + PATIENCE;
    let left = || end.saturating_duration_since(Instant::now());
    let next = || told.recv_timeout(left()).unwrap();
    // A window shows both, and a sync that runs has no error yet.
    let is_right = |it: &Status| assert!(it.state != SyncState::Syncing || it.error.is_none());
    let mut all = std::iter::repeat_with(next).inspect(is_right);
    all.find(is_it).unwrap()
}

fn wait_for(told: &Receiver<Status>, state: SyncState) -> Status {
    wait(told, |it| it.state == state)
}

/// The end of a sync that sent this many records.
fn sent(told: &Receiver<Status>, count: usize) -> Status {
    wait(told, |it| {
        let uploaded = it.report.as_ref().map(|it| it.uploaded);
        it.state == SyncState::Idle && uploaded == Some(count)
    })
}

fn calls(device: &Device) -> usize {
    device.link.sent.lock().unwrap().len()
}

fn looks(device: &Device) -> usize {
    device.store.loads.load(Ordering::Relaxed)
}

/// Blocks a request until it is sent or dropped, and says when it has come.
fn gate() -> (common::Hook, Receiver<()>, std::sync::mpsc::Sender<()>) {
    let ((come, came), (open, opened)) = (channel(), channel());
    let hook = move || {
        come.send(()).unwrap();
        let _ = opened.recv();
    };
    (Box::new(hook), came, open)
}

#[test]
fn no_request_and_no_look_while_sync_is_off() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    start(&mut a, SHORT);
    let looks_before = looks(&a);
    let (syncing, told) = keep(&a);
    syncing.mark_edited();
    syncing.sync_now();
    syncing.set_foreground(false);
    thread::sleep(A_WHILE);
    assert_eq!((calls(&a), looks(&a)), (0, looks_before));
    assert_eq!(told.try_iter().collect::<Vec<_>>(), [Status::default()]);
}

#[test]
fn a_new_account_wakes_it() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    start(&mut a, LONG);
    a.notes.put("n", "one");
    let (_syncing, told) = keep(&a);
    wait_for(&told, SyncState::Off);
    // Also the second one, right after a sync of the first.
    for _ in 0..2 {
        let words = first_words(&a.bellhop);
        a.bellhop
            .create_account(
                SERVER,
                &world.server.invite(),
                &answers(&words),
                &CancelToken::new(),
            )
            .unwrap();
        assert!(sent(&told, 1).last_sync.is_some());
        a.bellhop.disconnect().unwrap();
        wait_for(&told, SyncState::Off);
    }
}

/// The first account goes and another one comes while a sync of the first one runs.
#[test]
fn an_account_that_comes_during_a_sync_gets_its_own() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    a.notes.put("n", "one");
    let (bellhop, invite) = (a.bellhop.clone(), world.server.invite());
    let replace = move || {
        bellhop.disconnect().unwrap();
        let words = first_words(&bellhop);
        assert!(
            bellhop
                .create_account(SERVER, &invite, &answers(&words), &CancelToken::new())
                .is_ok()
        );
    };
    // The thread waits for the end of the sync. The sync waits until its account is over, or it
    // could end before that, and then its end is told.
    let bellhop = a.bellhop.clone();
    *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
        thread::spawn(replace);
        while bellhop.is_on() {
            thread::yield_now();
        }
    }));
    let (_syncing, told) = keep(&a);
    // Nobody hears of the end of the first one.
    let status = sent(&told, 1);
    assert_eq!(
        status.recovery_words,
        Some(a.bellhop.recovery_words_status().unwrap())
    );
}

/// The app ended between the note and the keychain, so only the keychain has the account.
#[test]
fn an_account_that_is_found_shows_its_first_sync() {
    let world = World::new();
    let mut a = world.device("a");
    a.store.refuse();
    a.bellhop.disconnect().unwrap_err();
    // Nobody can look before the thread does.
    a.store.is_locked.store(true, Ordering::Relaxed);
    start(&mut a, LONG);
    a.store.is_locked.store(false, Ordering::Relaxed);
    let (hook, came, open) = gate();
    *a.link.before_state.lock().unwrap() = Some(hook);
    let (_syncing, told) = keep(&a);
    came.recv_timeout(PATIENCE).unwrap();
    let states: Vec<_> = told.try_iter().map(|it| it.state).collect();
    assert_eq!(states[1..], [SyncState::Idle, SyncState::Syncing]);
    drop(open);
    wait(&told, |it| it.last_sync.is_some());
}

/// Only a click comes before the time that the server named. A click without an answer takes
/// nothing back, and a new thread does not either.
#[test]
fn a_busy_server_gets_no_call_before_its_time() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, SHORT);
    let faults = [common::Fault::Busy(300), common::Fault::LostRequest];
    *a.link.faults.lock().unwrap() = faults.into();
    let (syncing, told) = keep(&a);
    let waits = |syncing: &SyncGuard, told: &Receiver<Status>| {
        let before = calls(&a);
        syncing.mark_edited();
        syncing.set_foreground(false);
        thread::sleep(A_WHILE);
        assert_eq!(calls(&a), before);
        // The window shows no sync that does not come.
        assert!(told.try_iter().all(|it| it.state != SyncState::Syncing));
    };
    let retry = |reason| SyncState::Failed(ErrorAction::RetryLater(reason));
    wait_for(&told, retry(RetryReason::ServerBusy));
    waits(&syncing, &told);
    syncing.sync_now();
    wait_for(&told, SyncState::Syncing);
    wait_for(&told, retry(RetryReason::Unreachable));
    waits(&syncing, &told);
    let (syncing, told) = keep(&a);
    waits(&syncing, &told);
    syncing.sync_now();
    wait(&told, |it| it.last_sync.is_some());
    // The answer ends the wait.
    let before = calls(&a);
    while calls(&a) == before {
        thread::sleep(SHORT);
    }
}

/// It waits for the sync of the old thread, which hears of the time only then.
#[test]
fn a_sync_that_waited_for_another_one_hears_of_the_busy_server() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, SHORT);
    let (hook, came, open) = gate();
    *a.link.before_state.lock().unwrap() = Some(hook);
    a.link
        .faults
        .lock()
        .unwrap()
        .push_back(common::Fault::Busy(300));
    let _old = keep(&a);
    came.recv_timeout(PATIENCE).unwrap();
    let (syncing, told) = keep(&a);
    wait_for(&told, SyncState::Syncing);
    thread::sleep(A_WHILE);
    let before = calls(&a);
    drop(open);
    // The window already shows the sync of the old thread, and hears of none twice.
    let next = told.recv_timeout(PATIENCE).unwrap();
    assert_eq!(
        next.state,
        SyncState::Failed(ErrorAction::RetryLater(RetryReason::ServerBusy))
    );
    thread::sleep(A_WHILE);
    assert_eq!(calls(&a), before);
    syncing.sync_now();
    wait(&told, |it| it.last_sync.is_some());
}

/// A look into the keychain can ask the user for a password.
#[test]
fn a_callback_that_turns_sync_off_ends_all_looks() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    let (tell, told) = channel();
    let (bellhop, loads) = (a.bellhop.clone(), a.store.loads.clone());
    let changed = move |status: &Status| {
        if status.state == SyncState::Syncing {
            bellhop.disconnect().unwrap();
            tell.send(loads.load(Ordering::Relaxed)).unwrap();
        }
    };
    let _syncing = (a.bellhop)
        .start_sync(vec![a.notes.clone()], changed)
        .unwrap();
    let before = told.recv_timeout(PATIENCE).unwrap();
    thread::sleep(A_WHILE);
    assert_eq!(looks(&a), before);
}

/// The keychain is locked at the first look, and nothing tells the thread when it opens. The
/// beginning is the same one before and after.
#[test]
fn an_account_whose_setup_was_cut_off_syncs() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    a.bellhop.join_account(&pairing.code()).unwrap();
    a.store.is_locked.store(true, Ordering::Relaxed);
    start(&mut a, LONG);
    a.notes.put("n", "one");
    let (_syncing, told) = keep(&a);
    let locked = SyncState::Failed(ErrorAction::PromptUser(PromptReason::Storage));
    wait_for(&told, locked);
    a.store.is_locked.store(false, Ordering::Relaxed);

    let never = CancelToken::new();
    a.bellhop.wait_setup(&never).unwrap();
    let joiner = pairing.wait(&never).unwrap();
    a.bellhop.wait_setup(&never).unwrap();
    joiner.confirm(&never).unwrap();
    joined(a.bellhop.wait_setup(&never).unwrap());
    sent(&told, 1);
}

/// The keychain is locked in the middle of a setup. A system can ask the user about each look.
#[test]
fn a_look_that_settles_nothing_waits_before_the_next_one() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    a.bellhop.join_account(&pairing.code()).unwrap();
    a.store.is_locked.store(true, Ordering::Relaxed);
    start(&mut a, LONG);
    let before = looks(&a);
    let (syncing, _told) = keep(&a);
    let wait_for_look = |count| {
        let end = Instant::now() + PATIENCE;
        while looks(&a) - before < count {
            assert!(Instant::now() < end, "look {count} never came");
            thread::sleep(SHORT);
        }
    };
    wait_for_look(1);
    thread::sleep(A_WHILE);
    assert_eq!(looks(&a) - before, 1);
    // A click is another look.
    syncing.sync_now();
    wait_for_look(2);
}

/// A new account whose first requests meet these faults. The app has started again since, and the
/// thread is not there yet.
fn cut_off(world: &World, faults: impl IntoIterator<Item = Fault>) -> Device {
    let mut a = world.stranger("a", "notes", Direction::Both);
    a.notes.put("n", "one");
    a.link.faults.lock().unwrap().extend(faults);
    assert!(create(&a, &world.server.invite()).is_err());
    start(&mut a, LONG);
    a
}

fn create(a: &Device, invite: &str) -> Result<(), bellhop_sync::Error> {
    let typed = answers(&first_words(&a.bellhop));
    (a.bellhop).create_account(SERVER, invite, &typed, &CancelToken::new())
}

fn refused() -> SyncState {
    SyncState::Failed(ErrorAction::PromptUser(PromptReason::NewInvite))
}

#[test]
fn a_creation_that_was_cut_off_is_finished() {
    for fault in [Fault::LostRequest, Fault::LostReply] {
        let world = World::new();
        let a = cut_off(&world, [fault, Fault::LostRequest]);
        let (_syncing, told) = keep(&a);
        sent(&told, 1);
        assert!(a.bellhop.is_on());
    }
}

/// Also without a restart, and without a call of the app.
#[test]
fn a_creation_without_an_answer_goes_on() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    start(&mut a, LONG);
    a.notes.put("n", "one");
    let (_syncing, told) = keep(&a);
    a.link.faults.lock().unwrap().push_back(Fault::LostReply);
    create(&a, &world.server.invite()).unwrap_err();
    sent(&told, 1);
}

/// A system can ask the user about each look into the keychain, and each try costs power.
#[test]
fn a_creation_costs_nothing_while_offline() {
    for with_thread in [true, false] {
        let world = World::new();
        let a = cut_off(&world, [Fault::LostRequest; 50]);
        // From here on, each look and each save fails.
        a.store.is_locked.store(true, Ordering::Relaxed);
        a.store.refuse();
        let before = (looks(&a), calls(&a));
        let sync = with_thread.then(|| keep(&a));
        // At once, and after 0.5 and 1.5 seconds. The next one comes after 3.5.
        let end = Instant::now() + Duration::from_millis(2500);
        if with_thread {
            thread::sleep(end - Instant::now());
        } else {
            let cancel = CancelToken::new();
            thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(end - Instant::now());
                    cancel.cancel();
                });
                let first = a.bellhop.wait_setup(&cancel).unwrap();
                assert_eq!(first, SetupProgress::Retrying);
                a.bellhop.wait_setup(&cancel).unwrap_err();
            });
        }
        let tries = calls(&a) - before.1;
        assert!((2..=3).contains(&tries), "{tries}");
        assert_eq!(looks(&a), before.0);
        assert_eq!(a.store.faults.lock().unwrap().len(), 1);
        assert_eq!(a.bellhop.status().state, SyncState::SettingUp);

        // The network is back, and your user comes back to the app.
        a.store.is_locked.store(false, Ordering::Relaxed);
        a.store.faults.lock().unwrap().clear();
        a.link.faults.lock().unwrap().clear();
        if let Some((syncing, told)) = sync {
            syncing.sync_now();
            sent(&told, 1);
        } else {
            joined(a.bellhop.wait_setup(&CancelToken::new()).unwrap());
        }
    }
}

/// Only another invite helps, and the thread asks for none.
#[test]
fn a_refused_invite_ends_the_tries() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    let bad = Fault::Refused(Refusal::BadInvite);
    a.link.faults.lock().unwrap().push_back(bad);
    let (syncing, told) = keep(&a);
    wait_for(&told, refused());
    let before = calls(&a);
    syncing.sync_now();
    syncing.mark_edited();
    // A look at the stage is no new beginning.
    let SetupStage::Creating { server } = a.bellhop.setup_stage().unwrap() else {
        panic!("the setup is over");
    };
    thread::sleep(A_WHILE);
    assert_eq!(calls(&a), before);
    assert_eq!(a.bellhop.status().state, refused());

    // The next invite gets its tries, also when its first request is lost.
    a.link.faults.lock().unwrap().push_back(Fault::LostRequest);
    let invite = world.server.invite();
    let again = (a.bellhop).retry_with_invite(&server, &invite, &CancelToken::new());
    again.unwrap_err();
    wait_for(&told, SyncState::SettingUp);
    sent(&told, 1);
}

/// Your user has cancelled it, and the keychain keeps it. The app shows the error, and nothing
/// goes on behind it.
#[test]
fn a_cancelled_creation_does_not_go_on() {
    let world = World::new();
    let begins = |a: &Device| {
        let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
        a.bellhop.join_account(&pairing.code()).map(drop)
    };
    let cancels = |a: &Device| a.bellhop.cancel_setup().map(drop);
    for ends in [&cancels as &dyn Fn(&Device) -> _, &begins] {
        let a = cut_off(&world, [Fault::LostRequest, Fault::Busy(3600)]);
        let (_syncing, told) = keep(&a);
        let end = Instant::now() + PATIENCE;
        while !a.link.faults.lock().unwrap().is_empty() {
            assert!(Instant::now() < end);
            thread::sleep(SHORT);
        }
        wait_for(&told, SyncState::SettingUp);
        a.store.refuse();
        ends(&a).unwrap_err();
        let before = calls(&a);
        let stage = a.bellhop.setup_stage().unwrap();
        assert!(matches!(stage, SetupStage::Creating { .. }), "{stage:?}");
        thread::sleep(A_WHILE);
        assert_eq!(calls(&a), before);
        assert!(!a.bellhop.is_on());
    }
}

/// The thread asks with the first invite while your user types the second one.
#[test]
fn a_late_refusal_of_an_older_invite_ends_nothing() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    let (hook, came, open) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    let (_syncing, told) = keep(&a);
    came.recv_timeout(PATIENCE).unwrap();
    let invite = world.server.invite();
    a.link.faults.lock().unwrap().push_back(Fault::LostRequest);
    let again = (a.bellhop).retry_with_invite(SERVER, &invite, &CancelToken::new());
    again.unwrap_err();
    let bad = Fault::Refused(Refusal::BadInvite);
    a.link.faults.lock().unwrap().push_back(bad);
    drop(open);
    sent(&told, 1);
}

/// The page has seen that it waits, and asks again only when all is over.
#[test]
fn a_page_that_comes_back_waits_for_nothing_that_is_over() {
    for refusal in [None, Some(Fault::Refused(Refusal::BadInvite))] {
        let world = World::new();
        let a = cut_off(&world, [Fault::LostRequest, Fault::Busy(3600)]);
        let never = CancelToken::new();
        let first = a.bellhop.wait_setup(&never).unwrap();
        assert_eq!(first, SetupProgress::Retrying);
        let fault = refusal.unwrap_or(Fault::None);
        a.link.faults.lock().unwrap().extend([fault; 2]);
        let (syncing, told) = keep(&a);
        syncing.sync_now();
        match refusal {
            None => drop(sent(&told, 1)),
            Some(_) => drop(wait_for(&told, refused())),
        }
        let (tell, came) = channel();
        let (page, cancel) = (a.bellhop.clone(), never.clone());
        thread::spawn(move || tell.send(page.wait_setup(&cancel)));
        let waited = came.recv_timeout(PATIENCE);
        never.cancel();
        match refusal {
            None => joined(waited.unwrap().unwrap()),
            Some(_) => {
                let action = waited.unwrap().unwrap_err().action();
                assert_eq!(SyncState::Failed(action), refused());
            }
        }
    }
}

/// The server told the page to wait for an hour, and refused the same invite meanwhile.
#[test]
fn a_page_hears_of_a_refusal_that_came_during_its_request() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    let (hook, came, open) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    let (never, (tell, steps)) = (CancelToken::new(), channel());
    let (page, cancel) = (a.bellhop.clone(), never.clone());
    thread::spawn(move || [0, 1].map(|_| tell.send(page.wait_setup(&cancel))));
    came.recv_timeout(PATIENCE).unwrap();
    let bad = Fault::Refused(Refusal::BadInvite);
    a.link.faults.lock().unwrap().push_back(bad);
    let (_syncing, told) = keep(&a);
    wait_for(&told, refused());
    a.link
        .faults
        .lock()
        .unwrap()
        .extend([Fault::Busy(3600), bad]);
    drop(open);
    let first = steps.recv_timeout(PATIENCE).unwrap();
    let next = steps.recv_timeout(PATIENCE);
    never.cancel();
    assert_eq!(first.unwrap(), SetupProgress::Retrying);
    let action = next.unwrap().unwrap_err().action();
    assert_eq!(SyncState::Failed(action), refused());
}

/// A page and the thread send the same invite. The refusal comes first, and then the other
/// request is lost.
#[test]
fn a_late_network_error_does_not_send_a_refused_invite_again() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    let (hook, came, open) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    let bellhop = a.bellhop.clone();
    let page = thread::spawn(move || bellhop.poll_setup(&CancelToken::new()));
    came.recv_timeout(PATIENCE).unwrap();
    let bad = Fault::Refused(Refusal::BadInvite);
    a.link.faults.lock().unwrap().push_back(bad);
    let (_syncing, told) = keep(&a);
    wait_for(&told, refused());
    a.link.faults.lock().unwrap().push_back(Fault::LostRequest);
    drop(open);
    page.join().unwrap().unwrap_err();
    let before = calls(&a);
    thread::sleep(Duration::from_millis(700));
    assert_eq!(calls(&a), before);
    assert_eq!(a.bellhop.status().state, refused());
}

/// The network of an app that says which addresses it can use.
struct Picky(Arc<Link>, Arc<AtomicBool>, Mutex<Option<common::Hook>>);

impl Transport for Picky {
    fn send(
        &self,
        request: http::Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<http::Response<Box<dyn Read + Send>>, BoxError> {
        self.0.send(request, timeout)
    }

    fn accepts(&self, _: &str) -> bool {
        let happens = self.2.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        self.1.load(Ordering::Relaxed)
    }
}

/// An update of the app can use other addresses than before.
#[test]
fn an_address_that_the_app_cannot_use_gets_no_tries() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    let address = SyncState::Failed(ErrorAction::PromptUser(PromptReason::Address));
    // Before the thread begins, and between two of its tries.
    for is_running in [false, true] {
        let accepts = Arc::new(AtomicBool::new(is_running));
        let link = Picky(a.link.clone(), accepts.clone(), Mutex::default());
        let bellhop = Bellhop::open_with(a.config.clone(), link, a.store.clone()).unwrap();
        a.link.faults.lock().unwrap().push_back(Fault::LostRequest);
        let (tell, told) = channel();
        let tell = move |status: &Status| drop(tell.send(status.clone()));
        let _syncing = bellhop.start_sync(vec![a.notes.clone()], tell).unwrap();
        if is_running {
            let end = Instant::now() + PATIENCE;
            while !a.link.faults.lock().unwrap().is_empty() {
                assert!(Instant::now() < end);
                thread::sleep(SHORT);
            }
            accepts.store(false, Ordering::Relaxed);
        }
        let before = calls(&a);
        wait_for(&told, address);
        thread::sleep(A_WHILE);
        assert_eq!(calls(&a), before);
        assert_eq!(told.try_iter().count(), 0);
        a.link.faults.lock().unwrap().clear();
    }
}

/// A page asks too, and its request is lost while the thread makes the account.
#[test]
fn a_late_error_of_a_finished_creation_is_none() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    let (hook, came, open) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    let page = {
        let bellhop = a.bellhop.clone();
        thread::spawn(move || bellhop.poll_setup(&CancelToken::new()))
    };
    came.recv_timeout(PATIENCE).unwrap();
    let (_syncing, told) = keep(&a);
    sent(&told, 1);
    a.link.faults.lock().unwrap().push_back(Fault::LostRequest);
    drop(open);
    joined(page.join().unwrap().unwrap());
}

/// The server has the account, and the keychain refuses it for some time. Each try asks both.
#[test]
fn a_creation_that_the_keychain_refuses_waits_for_the_next_look() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    (0..50).for_each(|_| a.store.refuse());
    let (syncing, told) = keep(&a);
    let locked = SyncState::Failed(ErrorAction::PromptUser(PromptReason::Storage));
    wait_for(&told, locked);
    thread::sleep(A_WHILE);
    assert_eq!(a.store.faults.lock().unwrap().len(), 49);
    a.store.faults.lock().unwrap().clear();
    syncing.sync_now();
    sent(&told, 1);
}

/// A page waits for the account while the thread has the next try.
#[test]
fn a_page_that_waits_hears_what_the_thread_did() {
    for refusal in [None, Some(Fault::Refused(Refusal::BadInvite))] {
        let world = World::new();
        let a = cut_off(&world, [Fault::LostRequest, Fault::Busy(3600)]);
        let (syncing, _told) = keep(&a);
        let end = Instant::now() + PATIENCE;
        while !a.link.faults.lock().unwrap().is_empty() {
            assert!(Instant::now() < end);
            thread::sleep(SHORT);
        }
        a.link.faults.lock().unwrap().push_back(Fault::Busy(3600));
        let never = CancelToken::new();
        let first = a.bellhop.wait_setup(&never).unwrap();
        assert_eq!(first, SetupProgress::Retrying);
        // It is the thread that hears this, and then the page asks once itself.
        let faults = refusal.map_or([Fault::None; 2], |it| [it; 2]);
        a.link.faults.lock().unwrap().extend(faults);
        let waited = thread::scope(|scope| {
            let (tell, told) = channel();
            let (page, cancel) = (&a.bellhop, &never);
            scope.spawn(move || tell.send(page.wait_setup(cancel)));
            thread::sleep(A_WHILE);
            syncing.sync_now();
            let waited = told.recv_timeout(PATIENCE);
            never.cancel();
            waited.unwrap()
        });
        match refusal {
            None => joined(waited.unwrap()),
            Some(_) => assert_eq!(SyncState::Failed(waited.unwrap_err().action()), refused()),
        }
    }
}

/// Your user wants the account of the paper, and no new one.
#[test]
fn a_creation_waits_while_your_user_recovers() {
    let world = World::new();
    let words = world.words.clone();
    let a = cut_off(&world, [Fault::LostRequest]);
    let recovery = a.look(&words).unwrap();
    let before = calls(&a);
    let (syncing, told) = keep(&a);
    syncing.sync_now();
    thread::sleep(A_WHILE);
    assert_eq!(calls(&a), before);
    let keep: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
    recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();
    sent(&told, 1);
}

/// The request was on its way when your user typed the words.
#[test]
fn a_creation_under_way_ends_no_recovery() {
    let world = World::new();
    let words = world.words.clone();
    let a = cut_off(&world, [Fault::LostRequest]);
    let (hook, came, open) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    let (_syncing, told) = keep(&a);
    came.recv_timeout(PATIENCE).unwrap();
    let recovery = a.look(&words).unwrap();
    drop(open);
    thread::sleep(A_WHILE);
    assert!(!a.bellhop.is_on());
    let keep: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
    recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();
    sent(&told, 1);
}

/// The same, but your user was faster, and the thread had only not asked yet.
#[test]
fn a_creation_that_begins_late_ends_no_recovery() {
    let world = World::new();
    let words = world.words.clone();
    let a = cut_off(&world, [Fault::LostRequest]);
    let (hook, came, open) = gate();
    let link = Picky(a.link.clone(), Arc::new(true.into()), Mutex::default());
    *link.2.lock().unwrap() = Some(hook);
    let bellhop = Bellhop::open_with(a.config.clone(), link, a.store.clone()).unwrap();
    let _syncing = bellhop.start_sync(vec![a.notes.clone()], |_| {}).unwrap();
    came.recv_timeout(PATIENCE).unwrap();
    let recovery = (bellhop.start_recovery(SERVER, &words, &CancelToken::new())).unwrap();
    drop(open);
    thread::sleep(A_WHILE);
    assert!(!bellhop.is_on());
    let keep: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
    recovery.finish_keeping(&keep, &CancelToken::new()).unwrap();
}

/// Your user asked for this account on the page, so no other call stops it half way.
#[test]
fn a_recovery_does_not_stop_the_first_request_of_a_creation() {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    start(&mut a, LONG);
    let (_syncing, _told) = keep(&a);
    let (hook, creates, create_goes_on) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    let (hook, looks, look_goes_on) = gate();
    thread::scope(|scope| {
        let creation = scope.spawn(|| create(&a, &world.server.invite()));
        creates.recv_timeout(PATIENCE).unwrap();
        *a.link.before_state.lock().unwrap() = Some(hook);
        let look = scope.spawn(|| {
            let words = RecoveryWords::parse(&format!("{}art", "abandon ".repeat(23))).unwrap();
            (a.bellhop
                .start_recovery(SERVER, &words, &CancelToken::new()))
            .map(drop)
        });
        looks.recv_timeout(PATIENCE).unwrap();
        drop(create_goes_on);
        creation.join().unwrap().unwrap();
        drop(look_goes_on);
        look.join().unwrap().unwrap_err();
    });
    assert!(a.bellhop.is_on());
}

/// Wrong words open nothing, and then the new account goes on.
#[test]
fn a_creation_goes_on_after_words_that_open_nothing() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    let (hook, came, open) = gate();
    *a.link.before_state.lock().unwrap() = Some(hook);
    let bellhop = a.bellhop.clone();
    let look = thread::spawn(move || {
        let words = RecoveryWords::parse(&format!("{}art", "abandon ".repeat(23))).unwrap();
        (bellhop.start_recovery(SERVER, &words, &CancelToken::new())).unwrap_err()
    });
    came.recv_timeout(PATIENCE).unwrap();
    let before = calls(&a);
    let (_syncing, told) = keep(&a);
    thread::sleep(A_WHILE);
    assert_eq!(calls(&a), before);
    drop(open);
    look.join().unwrap();
    sent(&told, 1);
}

/// The request can take as long as [`bellhop_sync::Config::request_timeout`], and nobody waits
/// for it: here another device lets this one in.
#[test]
fn nobody_waits_for_the_request_of_a_creation() {
    let world = World::new();
    let a = cut_off(&world, [Fault::LostRequest]);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    let (hook, came, open) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    let (_syncing, _told) = keep(&a);
    came.recv_timeout(PATIENCE).unwrap();
    let (bellhop, code) = (a.bellhop.clone(), pairing.code());
    let (tell, told) = channel();
    thread::spawn(move || tell.send(bellhop.join_account(&code)));
    let joins = told.recv_timeout(PATIENCE);
    drop(open);
    joins.unwrap().unwrap();
    let stage = a.bellhop.setup_stage().unwrap();
    assert!(matches!(stage, SetupStage::Joining { .. }), "{stage:?}");
}

/// The window says so at once, also while the request still waits for its answer, and also when
/// the keychain says no.
#[test]
fn a_cancelled_creation_is_off_at_once() {
    [false, true].into_iter().for_each(a_creation_is_cancelled);
}

fn a_creation_is_cancelled(is_locked: bool) {
    let world = World::new();
    let mut a = world.stranger("a", "notes", Direction::Both);
    start(&mut a, LONG);
    let (_syncing, told) = keep(&a);
    let (hook, came, open) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    thread::scope(|scope| {
        let words = first_words(&a.bellhop);
        let invite = world.server.invite();
        let bellhop = &a.bellhop;
        let creation = scope.spawn(move || {
            bellhop.create_account(SERVER, &invite, &answers(&words), &CancelToken::new())
        });
        came.recv_timeout(PATIENCE).unwrap();
        wait_for(&told, SyncState::SettingUp);
        if is_locked {
            a.store.refuse();
        }
        assert_eq!(a.bellhop.cancel_setup().is_err(), is_locked);
        wait_for(&told, SyncState::Off);
        drop(open);
        assert!(creation.join().unwrap().is_err());
    });
}

#[test]
fn turning_sync_off_ends_the_sync() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, SHORT);
    let (hook, came, open) = gate();
    *a.link.before_state.lock().unwrap() = Some(hook);
    let (_syncing, told) = keep(&a);
    came.recv_timeout(PATIENCE).unwrap();
    thread::scope(|scope| {
        let end = scope.spawn(|| a.bellhop.disconnect());
        while a.bellhop.is_on() {
            thread::sleep(SHORT);
        }
        drop(open);
        end.join().unwrap().unwrap();
    });
    let before = calls(&a);
    wait_for(&told, SyncState::Off);
    thread::sleep(A_WHILE);
    assert_eq!(calls(&a), before);
    assert_eq!(a.bellhop.status(), Status::default());
}

/// A large file whose reading takes until somebody cancels it.
struct Film {
    reads: Mutex<Option<common::Hook>>,
    was_cancelled: AtomicBool,
}

impl RecordStore for Film {
    fn collection_name(&self) -> &str {
        "films"
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        Ok(Vec::new())
    }

    fn list_files(&self) -> Result<Vec<Listed>, BoxError> {
        let waits = RecordState::Blocked("nobody has read it".into());
        Ok(vec![("a.mov".into(), waits, None, Some("a.mov".into()))])
    }

    fn read_file(&self, _: &str, _: &Path, cancel: &CancelToken) -> Result<(), BoxError> {
        let reads = self.reads.lock().unwrap().take();
        reads.into_iter().for_each(|reads| reads());
        let end = Instant::now() + PATIENCE;
        while !cancel.is_cancelled() && Instant::now() < end {
            thread::sleep(SHORT);
        }
        self.was_cancelled
            .store(cancel.is_cancelled(), Ordering::Relaxed);
        Err("it stopped".into())
    }

    fn read(&self, _: &str) -> Result<Option<Vec<u8>>, BoxError> {
        unreachable!()
    }

    fn apply_write(
        &self,
        _: &str,
        _: &[u8],
        _: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        unreachable!()
    }

    fn apply_delete(&self, _: &str, _: ContentHash) -> Result<ApplyOutcome, BoxError> {
        unreachable!()
    }

    fn merge(&self, _: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        unreachable!()
    }
}

/// A large file can take minutes, and nobody needs it any more.
#[test]
fn turning_sync_off_does_not_wait_for_a_large_file() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    let (tell, reads) = channel();
    let film = Arc::new(Film {
        reads: Mutex::new(Some(Box::new(move || tell.send(()).unwrap()))),
        was_cancelled: AtomicBool::default(),
    });
    let _syncing = a.bellhop.start_sync(vec![film.clone()], |_| ()).unwrap();
    reads.recv_timeout(PATIENCE).unwrap();
    a.bellhop.disconnect().unwrap();
    assert!(film.was_cancelled.load(Ordering::Relaxed));
    assert_eq!(a.bellhop.status(), Status::default());
}

/// Also before the account is open.
#[test]
fn a_cancelled_first_sync_comes_again_in_its_time() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    let before = calls(&a);
    let (hook, came, open) = gate();
    let hook = Mutex::new(Some(hook));
    let changed = move |status: &Status| {
        if status.state == SyncState::Syncing {
            let hook = hook.lock().unwrap().take();
            hook.into_iter().for_each(|hook| hook());
        }
    };
    let syncing = a.bellhop.start_sync(vec![a.notes.clone()], changed);
    let syncing = syncing.unwrap();
    came.recv_timeout(PATIENCE).unwrap();
    syncing.cancel_current_sync();
    drop(open);
    thread::sleep(A_WHILE);
    assert_eq!(calls(&a), before);
}

#[test]
fn a_removed_device_does_not_ask_again() {
    let world = World::new();
    let mut a = world.device("a");
    let id = a
        .bellhop
        .devices()
        .unwrap()
        .iter()
        .find(|it| it.is_this_one)
        .unwrap()
        .id;
    start(&mut a, SHORT);
    world.owner.remove_device(id, &CancelToken::new()).unwrap();
    let (syncing, told) = keep(&a);
    let removed = SyncState::Failed(ErrorAction::PromptUser(PromptReason::Removed));
    wait_for(&told, removed);
    let before = calls(&a);
    thread::sleep(A_WHILE);
    assert_eq!(calls(&a), before);
    // A click asks again, and the answer is the same.
    syncing.sync_now();
    wait_for(&told, removed);
    assert!(calls(&a) > before);
}

/// The guide lets an app read only these records again, when nothing else syncs.
#[test]
fn the_end_of_a_sync_that_failed_names_what_it_changed() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    start(&mut a, LONG);
    for device in [&a, &b] {
        device.sync();
    }
    b.notes.put("theirs", "one");
    b.sync();
    // It takes that one in first, and then its own upload gets no answer.
    a.notes.put("mine", "one");
    let link = a.link.clone();
    let fails = move || link.faults.lock().unwrap().push_back(Fault::LostRequest);
    *a.link.before_write.lock().unwrap() = Some(Box::new(fails));
    let (_syncing, told) = keep(&a);
    let end = wait(&told, |it| matches!(it.state, SyncState::Failed(_)));
    let names: Vec<_> = end.changed.iter().map(|it| &*it.name).collect();
    assert_eq!(names, ["theirs"]);
}

#[test]
fn an_edit_during_a_sync_gets_another_one() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    a.notes.put("n", "one");
    let (hook, came, open) = gate();
    *a.link.before_write.lock().unwrap() = Some(hook);
    let (syncing, told) = keep(&a);
    // This sync has made its list already.
    came.recv_timeout(PATIENCE).unwrap();
    for name in ["m", "o"] {
        a.notes.put(name, "one");
        syncing.mark_edited();
    }
    drop(open);
    sent(&told, 1);
    sent(&told, 2);
}

/// The collection tells the sync. A save of the same value is no edit, and neither is what a
/// sync writes. Else two devices would wake each other for ever.
#[test]
fn only_an_edit_of_a_collection_starts_a_sync() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    start(&mut a, LONG);
    let open = |device: &Device| {
        device
            .bellhop
            .kv("list", ConflictPolicy::keep_both())
            .unwrap()
    };
    let (list, others) = (open(&a), open(&b));
    let sync = || {
        drop(
            b.bellhop
                .sync_if_on(&[&others], &CancelToken::new())
                .unwrap(),
        )
    };
    others.put("n", b"one").unwrap();
    sync();
    let (tell, told) = channel();
    let changed = move |status: &Status| drop(tell.send(status.clone()));
    let _syncing = (a.bellhop)
        .start_sync(vec![Arc::new(list.clone())], changed)
        .unwrap();
    // It writes what b has made.
    wait(&told, |it| {
        it.last_sync.is_some() && it.state == SyncState::Idle
    });
    let one = ContentHash::of(b"one");
    list.put("n", b"one").unwrap();
    list.put_if_unchanged("n", b"one", Some(one)).unwrap();
    assert!(!list.put_if_new("n", b"two").unwrap());
    list.delete("m").unwrap();
    thread::sleep(A_WHILE);
    // Also none that came and went before the first line above.
    assert!(told.try_iter().all(|it| it.state != SyncState::Syncing));

    list.put("n", b"two").unwrap();
    sent(&told, 1);
    assert!(list.put_if_new("m", b"one").unwrap());
    sent(&told, 1);
    list.put_if_unchanged("m", b"two", Some(one)).unwrap();
    sent(&told, 1);
    list.delete("m").unwrap();
    sent(&told, 1);
    list.delete_if_unchanged("n", ContentHash::of(b"two"))
        .unwrap();
    sent(&told, 1);
}

/// A user who types starts no sync at each letter. When they leave, the edit goes at once,
/// and one after that waits like each other one.
#[test]
fn leaving_the_app_sends_an_edit() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    a.config.edit_delay = LONG;
    a.restart();
    let (syncing, told) = keep(&a);
    wait(&told, |it| it.last_sync.is_some());
    let edit = |name: &str| {
        let before = calls(&a);
        a.notes.put(name, "one");
        syncing.mark_edited();
        thread::sleep(A_WHILE);
        assert_eq!(calls(&a), before);
    };
    edit("n");
    syncing.set_foreground(false);
    sent(&told, 1);
    edit("m");
    edit("o");
    syncing.set_foreground(false);
    sent(&told, 2);
}

#[test]
fn a_user_who_does_not_stop_to_type_gets_a_sync() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    a.config.edit_delay = A_WHILE;
    a.restart();
    let (syncing, told) = keep(&a);
    wait(&told, |it| it.last_sync.is_some());
    a.notes.put("n", "one");
    let is_sent = |it: Status| it.report.is_some_and(|it| it.uploaded == 1);
    let begin = Instant::now();
    while !told.try_iter().any(is_sent) {
        assert!(begin.elapsed() < Duration::from_secs(20));
        syncing.mark_edited();
        thread::sleep(SHORT);
    }
}

#[test]
fn it_looks_for_changes_of_other_devices() {
    let world = World::new();
    let (mut a, b) = (world.device("a"), world.device("b"));
    start(&mut a, SHORT);
    let (syncing, told) = keep(&a);
    wait(&told, |it| it.last_sync.is_some());
    for (name, in_front) in [("n", true), ("m", false)] {
        syncing.set_foreground(in_front);
        b.notes.put(name, "one");
        b.sync();
        wait(&told, |it| {
            it.report.as_ref().is_some_and(|it| it.applied == 1)
        });
    }
}

#[test]
fn stop_ends_the_sync_and_the_next_one_comes() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    a.notes.put("n", "one");
    let (hook, came, open) = gate();
    *a.link.before_state.lock().unwrap() = Some(hook);
    let (syncing, told) = keep(&a);
    came.recv_timeout(PATIENCE).unwrap();
    wait_for(&told, SyncState::Syncing);
    syncing.cancel_current_sync();
    drop(open);
    let status = wait_for(&told, SyncState::Idle);
    assert_eq!((status.last_sync, status.report), (None, None));
    syncing.sync_now();
    sent(&told, 1);
}

#[test]
fn dropping_it_ends_the_thread() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, SHORT);
    let (syncing, told) = keep(&a);
    wait(&told, |it| it.last_sync.is_some());
    drop(syncing);
    // The thread lets go of `on_status`, and then of the notes.
    while told.recv_timeout(PATIENCE).is_ok() {}
    let begin = Instant::now();
    while Arc::strong_count(&a.notes) > 1 {
        assert!(begin.elapsed() < Duration::from_secs(20));
        thread::sleep(SHORT);
    }
}

/// An app sets its field anew, and then the older one goes.
#[test]
fn the_newest_one_counts() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    let (older, told_older) = keep(&a);
    wait(&told_older, |it| it.last_sync.is_some());
    let (syncing, told) = keep(&a);
    while told_older.recv_timeout(Duration::from_secs(20)).is_ok() {}
    older.cancel_current_sync();
    drop(older);
    wait_for(&told, SyncState::Idle);
    a.notes.put("n", "one");
    syncing.mark_edited();
    sent(&told, 1);
}

#[test]
fn changed_may_turn_sync_off() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, SHORT);
    let (tell, told) = channel();
    let (bellhop, itself) = (a.bellhop.clone(), Arc::new(Mutex::new(None::<SyncGuard>)));
    let mine = itself.clone();
    let changed = move |status: &Status| {
        match (status.state, status.last_sync) {
            (SyncState::Idle, Some(_)) => bellhop.disconnect().unwrap(),
            (SyncState::Off, _) => drop(mine.lock().unwrap().take()),
            _ => {}
        }
        let _ = tell.send(status.state);
    };
    let mut place = itself.lock().unwrap();
    *place = a.bellhop.start_sync(vec![a.notes.clone()], changed).ok();
    drop(place);
    let told: Vec<_> = told.iter().collect();
    assert_eq!(told.last(), Some(&SyncState::Off));
}

/// Also what the app does by itself, next to the thread.
#[test]
fn each_status_comes_once() {
    let world = World::new();
    let mut a = world.device("a");
    start(&mut a, LONG);
    let (_syncing, told) = keep(&a);
    let mut all = vec![wait(&told, |it| it.last_sync.is_some())];
    let mut until = |is_it: &dyn Fn(&Status) -> bool| {
        while !is_it(all.last().unwrap()) {
            all.push(told.recv_timeout(PATIENCE).unwrap());
        }
    };
    a.notes.put("n", "one");
    let own = a.bellhop.sync_if_on(&[&*a.notes], &CancelToken::new());
    assert_eq!(own.unwrap().unwrap().uploaded, 1);
    until(&|it| it.report.as_ref().is_some_and(|it| it.uploaded == 1));
    a.bellhop.disconnect().unwrap();
    until(&|it| it.state == SyncState::Off);
    assert!(all.windows(2).all(|it| it[0] != it[1]), "{all:#?}");
}
