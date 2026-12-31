//! A pairing that waits by itself, on both sides.

mod common;

use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use bellhop_protocol::wire::{Call, Refusal};
use bellhop_sync::internal::{CallError, Cause};
use bellhop_sync::{
    Bellhop, CancelToken, Direction, Error, Pairing, PendingRecoveryWords, SecretStore,
    SetupProgress, SetupStage,
};
use common::{Device, Fault, Hook, SERVER, Why, World, answers, joined, shown, state_file};

fn never() -> CancelToken {
    CancelToken::new()
}

fn names(bellhop: &Bellhop) -> Vec<String> {
    let devices = bellhop.devices().unwrap().into_iter();
    let mut names: Vec<_> = devices.map(|device| device.name).collect();
    names.sort();
    names
}

fn is_closed<T>(result: Result<T, Error>) -> bool {
    matches!(
        result.why(),
        Err(Cause::Call(CallError::Refused(Refusal::PairingClosed)))
    )
}

/// A phone that has read the code of the owner.
fn begin(world: &World) -> (Device, Pairing) {
    let phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = world.owner.start_pairing(&CancelToken::new()).unwrap();
    phone.bellhop.join_account(&pairing.code()).unwrap();
    (phone, pairing)
}

/// So that a test fails and does not wait for ever.
fn at_last() -> CancelToken {
    let cancel = never();
    let stops = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        stops.cancel();
    });
    cancel
}

/// The next new thing.
fn wait(phone: &Device) -> SetupProgress {
    phone.bellhop.wait_setup(&at_last()).unwrap()
}

/// Nothing new comes, so only your user ends the wait.
fn assert_nothing_new(phone: &Device) {
    let result = phone.bellhop.wait_setup(&phone.stops_a_wait());
    assert!(matches!(result.why(), Err(Cause::Cancelled)));
}

#[test]
fn a_wait_returns_each_thing_once() {
    let world = World::new();
    let (phone, pairing) = begin(&world);
    assert!(shown(wait(&phone)).is_none());
    assert_nothing_new(&phone);
    let joiner = pairing.wait(&never()).unwrap();
    assert_eq!(joiner.name(), "phone");
    assert_eq!(shown(wait(&phone)), Some(joiner.digits().to_owned()));
    assert_nothing_new(&phone);
    // Another call on the old device says the same.
    assert_eq!(pairing.wait(&never()).unwrap().digits(), joiner.digits());
    joiner.confirm(&never()).unwrap();
    joined(wait(&phone));
    assert_eq!(names(&phone.bellhop), ["owner", "phone"]);
    joined(wait(&phone));
}

#[test]
fn a_wait_shows_the_digits_again_after_a_restart() {
    let world = World::new();
    let (mut phone, pairing) = begin(&world);
    wait(&phone);
    let digits = pairing.wait(&never()).unwrap().digits().to_owned();
    for _ in 0..2 {
        assert_eq!(shown(wait(&phone)).as_ref(), Some(&digits));
        phone.restart();
    }
    pairing.wait(&never()).unwrap().confirm(&never()).unwrap();
    joined(wait(&phone));
}

#[test]
fn a_wait_says_offline_once_and_then_the_digits_again() {
    let world = World::new();
    let (phone, pairing) = begin(&world);
    wait(&phone);
    let digits = pairing.wait(&never()).unwrap().digits().to_owned();
    wait(&phone);
    let lost = [Fault::LostRequest, Fault::LostReply];
    *phone.link.faults.lock().unwrap() = lost.into();
    assert!(matches!(wait(&phone), SetupProgress::Retrying));
    assert_eq!(shown(wait(&phone)), Some(digits));
    assert!(phone.link.faults.lock().unwrap().is_empty());
}

/// Your user closes the page and opens it again, or scans the code once more.
#[test]
fn a_page_that_opens_again_shows_the_digits_again() {
    let world = World::new();
    let (phone, pairing) = begin(&world);
    wait(&phone);
    let digits = pairing.wait(&never()).unwrap().digits().to_owned();
    for _ in 0..2 {
        assert_eq!(shown(wait(&phone)).as_ref(), Some(&digits));
        assert_nothing_new(&phone);
    }
    // The page closes while the digits are on their way.
    assert_nothing_new(&phone);
    assert_eq!(shown(wait(&phone)).as_ref(), Some(&digits));
    // Nobody has said that the page is closed.
    phone.bellhop.join_account(&pairing.code()).unwrap();
    assert_eq!(shown(wait(&phone)), Some(digits));
}

/// The new page asks before the old one has heard that it is closed.
#[test]
fn a_page_that_opens_early_shows_the_digits_too() {
    let world = World::new();
    let (phone, pairing) = begin(&world);
    wait(&phone);
    let digits = pairing.wait(&never()).unwrap().digits().to_owned();
    wait(&phone);
    let before_request = |act: Hook| *phone.link.before_pairing.lock().unwrap() = Some(act);
    let ((begun, has_begun), (go_on, may_go_on)) = (mpsc::channel(), mpsc::channel());
    let ((ended, has_ended), old) = (mpsc::channel(), never());
    before_request(Box::new(move || {
        begun.send(()).unwrap();
        // With an end, or a request that holds a lock would hang the test.
        may_go_on.recv_timeout(Duration::from_secs(5)).unwrap();
    }));
    let (bellhop, cancel) = (phone.bellhop.clone(), old.clone());
    std::thread::spawn(move || {
        let result = bellhop.wait_setup(&cancel);
        ended
            .send(matches!(result.why(), Err(Cause::Cancelled)))
            .unwrap();
    });
    has_begun.recv().unwrap();
    // The old page hears of it while the request of the new one is on its way.
    before_request(Box::new(move || {
        old.cancel();
        go_on.send(()).unwrap();
        assert!(has_ended.recv_timeout(Duration::from_secs(5)).unwrap());
    }));
    assert_eq!(shown(wait(&phone)), Some(digits));
}

/// Each answer is something new then, and the pause has to hold all the same.
#[test]
fn a_bad_network_gets_no_more_requests() {
    let world = World::new();
    let (phone, _pairing) = begin(&world);
    wait(&phone);
    let faults = [Fault::LostRequest, Fault::None, Fault::LostRequest];
    *phone.link.faults.lock().unwrap() = faults.into();
    let start = Instant::now();
    assert!(matches!(wait(&phone), SetupProgress::Retrying));
    assert!(matches!(wait(&phone), SetupProgress::Waiting));
    assert!(matches!(wait(&phone), SetupProgress::Retrying));
    assert!(start.elapsed() > Duration::from_millis(1400));
}

#[test]
fn a_pairing_waits_as_long_as_a_busy_server_says() {
    let world = World::new();
    let a = world.device("a");
    let phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
    phone.bellhop.join_account(&pairing.code()).unwrap();
    wait(&phone);
    let busy = |device: &Device, seconds| {
        *device.link.faults.lock().unwrap() = [Fault::Busy(seconds)].into();
        Instant::now()
    };
    let start = busy(&phone, 2);
    assert!(matches!(wait(&phone), SetupProgress::Retrying));
    assert!(matches!(wait(&phone), SetupProgress::Waiting));
    assert!(start.elapsed() > Duration::from_secs(2));
    let start = busy(&a, 2);
    pairing.wait(&never()).unwrap();
    assert!(start.elapsed() > Duration::from_secs(2));

    // Nobody sleeps on when sync is off.
    busy(&phone, 100);
    let start = busy(&a, 100);
    assert!(matches!(wait(&phone), SetupProgress::Retrying));
    std::thread::scope(|scope| {
        let old = scope.spawn(|| pairing.wait(&at_last()));
        let new = scope.spawn(|| phone.bellhop.wait_setup(&at_last()));
        while !a.link.faults.lock().unwrap().is_empty() {
            std::thread::yield_now();
        }
        // Until both sleep, or there is no sleep that could go on.
        std::thread::sleep(Duration::from_millis(500));
        a.bellhop.disconnect().unwrap();
        phone.bellhop.cancel_setup().unwrap();
        assert!(matches!(old.join().unwrap().why(), Err(Cause::Left)));
        assert!(matches!(new.join().unwrap().why(), Err(Cause::Left)));
    });
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_busy_server_ends_a_wait_when_the_code_would_be_too_old() {
    let world = World::new();
    let a = world.device("a");
    let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
    let seconds = pairing.valid_for();
    *a.link.faults.lock().unwrap() = [Fault::Busy(seconds.as_secs())].into();
    let error = pairing.wait(&at_last()).unwrap_err();
    assert_eq!(error.retry_after(), Some(seconds));
}

/// After a restart your app calls the same function, whatever was begun.
#[test]
fn a_creation_goes_on_in_the_same_wait() {
    let world = World::new();
    let first = world.stranger("first", "notes", Direction::Both);
    let lost = [Fault::LostReply, Fault::LostRequest, Fault::LostRequest];
    *first.link.faults.lock().unwrap() = lost.into();
    let (invite, words) = (world.server.invite(), PendingRecoveryWords::random());
    assert!(
        first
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
    assert!(matches!(wait(&first), SetupProgress::Retrying));
    joined(wait(&first));
    assert_eq!(names(&first.bellhop), ["first"]);
}

#[test]
fn without_a_beginning_there_is_nothing_to_wait_for() {
    let world = World::new();
    let phone = world.stranger("phone", "notes", Direction::Both);
    let result = phone.bellhop.wait_setup(&never());
    assert!(matches!(result.why(), Err(Cause::Left)));
}

/// What another thread does while a request is on its way. The request waits for it, so it
/// would hang when the request held a lock.
fn meanwhile(phone: &Device, act: impl FnOnce(&Bellhop) + Send + 'static) {
    let bellhop = phone.bellhop.clone();
    let hook: Hook = Box::new(move || {
        let (tell, told) = mpsc::channel();
        std::thread::spawn(move || {
            act(&bellhop);
            tell.send(()).unwrap();
        });
        let result = told.recv_timeout(Duration::from_secs(20));
        result.expect("a request holds up another call");
    });
    *phone.link.before_pairing.lock().unwrap() = Some(hook);
}

/// Also when the answer has the keys.
#[test]
fn sync_turns_off_while_a_request_of_a_pairing_hangs() {
    for has_keys in [false, true] {
        for waits in [false, true] {
            let world = World::new();
            let (phone, pairing) = begin(&world);
            wait(&phone);
            let joiner = pairing.wait(&never()).unwrap();
            wait(&phone);
            if has_keys {
                joiner.confirm(&never()).unwrap();
            }
            meanwhile(&phone, |bellhop| bellhop.disconnect().unwrap());
            let result = if waits {
                phone.bellhop.wait_setup(&never())
            } else {
                phone.bellhop.poll_setup(&CancelToken::new())
            };
            assert!(matches!(result.why(), Err(Cause::Left)));
            assert!(!phone.has_account() && !state_file(&phone.config).exists());
            assert!(!phone.bellhop.is_on());
            assert_eq!(phone.bellhop.setup_stage().unwrap(), SetupStage::Off);
        }
    }
}

/// The page of the first code must not show what belongs to the second one, whether that
/// came during a request or between two of them.
#[test]
fn a_wait_ends_with_its_own_code() {
    for between in [false, true] {
        let world = World::new();
        let (phone, _first) = begin(&world);
        wait(&phone);
        // An account has one open code, so the second one comes no earlier.
        let (owner, (tell, told)) = (world.owner.clone(), mpsc::channel());
        let joins = move |bellhop: &Bellhop| {
            let second = owner.start_pairing(&CancelToken::new()).unwrap();
            // In one step, or the wait could end before the second one is there.
            bellhop.join_account(&second.code()).unwrap();
            tell.send(second).unwrap();
        };
        if between {
            meanwhile(&phone, move |bellhop| {
                let bellhop = bellhop.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(100));
                    joins(&bellhop);
                });
            });
        } else {
            meanwhile(&phone, joins);
        }
        let result = phone.bellhop.wait_setup(&never());
        assert!(matches!(result.why(), Err(Cause::Left)));
        // The second one has sent nothing yet, and works.
        let second = told.recv().unwrap();
        assert!(second.poll(&CancelToken::new()).unwrap().is_none());
        assert!(shown(wait(&phone)).is_none());
        second.wait(&never()).unwrap().confirm(&never()).unwrap();
        joined(wait(&phone));
    }
}

/// Two windows, or a timer next to a page.
#[test]
fn two_threads_that_wait_get_one_account() {
    for _ in 0..20 {
        let world = World::new();
        let (phone, pairing) = begin(&world);
        wait(&phone);
        let joiner = pairing.wait(&never()).unwrap();
        joiner.confirm(&never()).unwrap();
        let get = || {
            joined(wait(&phone));
            // The server forgets the pairing with the first sync.
            phone.sync();
            phone.bellhop.current_account().unwrap().unwrap()
        };
        let accounts = std::thread::scope(|scope| {
            [scope.spawn(get), scope.spawn(get)].map(|thread| thread.join().unwrap())
        });
        assert_eq!(accounts[0], accounts[1]);
    }
}

/// The other thread joins and syncs while this one's request is on its way. The server
/// then says that there is no such pairing.
#[test]
fn a_late_look_at_a_finished_pairing_finds_the_account() {
    let world = World::new();
    let (phone, pairing) = begin(&world);
    wait(&phone);
    let joiner = pairing.wait(&never()).unwrap();
    joiner.confirm(&never()).unwrap();
    meanwhile(&phone, |bellhop| {
        joined(bellhop.poll_setup(&CancelToken::new()).unwrap());
        assert!(bellhop.sync_if_on(&[], &never()).unwrap().is_some());
    });
    joined(phone.bellhop.poll_setup(&CancelToken::new()).unwrap());
    assert_eq!(names(&phone.bellhop), ["owner", "phone"]);
}

#[test]
fn a_timer_during_a_pairing_changes_nothing() {
    let world = World::new();
    let (phone, pairing) = begin(&world);
    wait(&phone);
    let looks = || phone.store.loads.load(Ordering::Relaxed);
    let before = looks();
    for _ in 0..3 {
        assert!(phone.bellhop.current_account().unwrap().is_none());
        let synced = phone.bellhop.sync_if_on(&[&*phone.notes], &never());
        assert!(synced.unwrap().is_none());
        // Also a button for an account from before goes on with none.
        phone.bellhop.resume_account().unwrap_err();
        assert!(shown(phone.bellhop.poll_setup(&CancelToken::new()).unwrap()).is_none());
    }
    assert_eq!(looks(), before);
    let digits = pairing.wait(&never()).unwrap().digits().to_owned();
    assert_eq!(shown(wait(&phone)), Some(digits));
}

#[test]
fn a_cancel_ends_a_wait_before_its_next_request() {
    let world = World::new();
    let (phone, pairing) = begin(&world);
    let sent = || phone.link.sent.lock().unwrap().len();
    let cancelled = never();
    cancelled.cancel();
    let result = phone.bellhop.wait_setup(&cancelled);
    assert!(matches!(result.why(), Err(Cause::Cancelled)));
    assert!(matches!(
        pairing.wait(&cancelled).why(),
        Err(Cause::Cancelled)
    ));
    assert_eq!(sent(), 0);

    // Between the two requests of the first step. The code stays free for another device.
    assert_nothing_new(&phone);
    assert_eq!(sent(), 1);
    assert!(pairing.poll(&CancelToken::new()).unwrap().is_none());

    // During the pause, and not after it.
    wait(&phone);
    let (cancel, start) = (never(), Instant::now());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        });
        let result = phone.bellhop.wait_setup(&cancel);
        assert!(matches!(result.why(), Err(Cause::Cancelled)));
    });
    assert!(start.elapsed() < Duration::from_millis(400));
}

/// A yes saves the new device in the keychain first, which can ask your user.
#[test]
fn a_cancelled_yes_saves_nothing() {
    let world = World::new();
    let a = world.device("a");
    let phone = world.stranger("phone", "notes", Direction::Both);
    let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
    phone.bellhop.join_account(&pairing.code()).unwrap();
    wait(&phone);
    let joiner = pairing.wait(&never()).unwrap();
    let (cancel, before) = (never(), a.store.load().unwrap());
    cancel.cancel();
    let result = joiner.confirm(&cancel);
    assert!(matches!(result.why(), Err(Cause::Cancelled)));
    assert_eq!(a.store.load().unwrap(), before);
}

/// A pairing whose time is over at once for this device, and not for the server.
fn already_over(device: &Device) -> Pairing {
    *device.link.change.lock().unwrap() =
        Some(("opened", |answer| answer["value"]["seconds"] = 0.into()));
    let pairing = device.bellhop.start_pairing(&never()).unwrap();
    *device.link.change.lock().unwrap() = None;
    pairing
}

#[test]
fn a_code_that_is_too_old_ends_the_wait() {
    // The server lets go of it.
    let world = World::new();
    let (phone, pairing) = begin(&world);
    wait(&phone);
    world.server.advance_clock(pairing.valid_for());
    assert!(is_closed(pairing.wait(&never())));
    assert!(is_closed(phone.bellhop.wait_setup(&never())));

    // Nobody has read it, and the clock of this device is faster.
    let a = world.device("a");
    let pairing = already_over(&a);
    assert!(is_closed(pairing.wait(&never())));

    // There is no answer at all.
    let pairing = already_over(&a);
    *a.link.faults.lock().unwrap() = [Fault::LostRequest].into();
    let result = pairing.wait(&never());
    assert!(matches!(
        result.why(),
        Err(Cause::Call(CallError::Network(_)))
    ));
}

/// Your user can take long to compare the digits. The server decides.
#[test]
fn a_late_yes_is_still_asked_for() {
    let world = World::new();
    let (a, phone) = (
        world.device("a"),
        world.stranger("phone", "notes", Direction::Both),
    );
    let pairing = already_over(&a);
    phone.bellhop.join_account(&pairing.code()).unwrap();
    wait(&phone);
    let joiner = pairing.wait(&never()).unwrap();
    joiner.confirm(&never()).unwrap();
    joined(wait(&phone));
}

#[test]
fn a_confirmation_without_an_answer_is_a_yes_when_the_device_is_in() {
    for fault in [Fault::LostRequest, Fault::LostReply, Fault::Late] {
        for at in 0..3 {
            let world = World::new();
            let a = world.device("a");
            let phone = world.stranger("phone", "notes", Direction::Both);
            let pairing = a.bellhop.start_pairing(&CancelToken::new()).unwrap();
            phone.bellhop.join_account(&pairing.code()).unwrap();
            wait(&phone);
            let joiner = pairing.wait(&never()).unwrap();
            let mut faults = vec![Fault::None; at];
            faults.push(fault);
            *a.link.faults.lock().unwrap() = faults.into();
            // The late request arrives just before the second one.
            let link = a.link.clone();
            *a.link.before_write.lock().unwrap() = Some(Box::new(move || {
                let late = link.clone();
                *link.before_write.lock().unwrap() = Some(Box::new(move || late.deliver_late()));
            }));
            joiner.confirm(&never()).unwrap();
            assert_eq!(names(&a.bellhop), ["a", "owner", "phone"]);
            joined(wait(&phone));
            assert_eq!(names(&phone.bellhop), ["a", "owner", "phone"]);
        }
    }
}

/// Your user says no, and the pairing ends with its time.
#[test]
fn a_pairing_that_nobody_confirms_lets_nobody_in() {
    let world = World::new();
    let (phone, pairing) = begin(&world);
    wait(&phone);
    let joiner = pairing.wait(&never()).unwrap();
    wait(&phone);
    world.server.advance_clock(pairing.valid_for());
    assert!(is_closed(phone.bellhop.wait_setup(&never())));
    assert!(is_closed(joiner.confirm(&never())));
    assert_eq!(names(&world.owner), ["owner"]);
    let joins = |call: &Call| matches!(call, Call::JoinPairing(..));
    let sent = phone.link.sent.lock().unwrap();
    assert_eq!(sent.iter().filter(|call| joins(call)).count(), 1);
    drop(common::send(&world.server, None, &sent[0]).unwrap_err());
}
