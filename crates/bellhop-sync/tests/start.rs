//! The short example of the readme. It runs here on two devices.

mod common;

use std::sync::{Arc, mpsc};
use std::thread;

use bellhop_protocol::wire::Refusal;
use bellhop_sync::internal::{CallError, Cause};
use bellhop_sync::{
    Bellhop, CancelToken, ConflictPolicy, Direction, Error, Kv, PendingRecoveryWords,
    SetupProgress, Status, SyncGuard,
};
use common::{Fault, SERVER, Why, World, answers};

// The readme has this from here on.

/// The first device lets the next one in, when your user sees the same digits on both.
fn pair(
    bellhop: &Bellhop,
    cancel: &CancelToken,
    show: impl Fn(&str),
    is_same: impl Fn(&str) -> bool,
) -> Result<(), Error> {
    let pairing = bellhop.start_pairing(cancel)?;
    show(&pairing.code());
    let joiner = pairing.wait(cancel)?;
    if is_same(joiner.digits()) {
        joiner.confirm(cancel)?;
    }
    Ok(())
}

/// The next device reads the code from the first one's screen.
fn join(
    bellhop: &Bellhop,
    code: &str,
    cancel: &CancelToken,
    show: impl Fn(&str),
) -> Result<(), Error> {
    bellhop.join_account(code)?;
    loop {
        match bellhop.wait_setup(cancel)? {
            SetupProgress::Waiting | SetupProgress::Retrying => {} // Digits stay on the screen.
            SetupProgress::Compare(digits) => show(&digits),
            SetupProgress::Done => return Ok(()),
        }
    }
}

/// Once at the start of your app. The notes are there with sync and without it: `put`, `get`,
/// `delete` and `keys`. An edit starts a sync by itself. Keep the [`SyncGuard`], because sync
/// stops when it is dropped.
fn start(
    bellhop: &Bellhop,
    show: impl Fn(&Status) + Send + 'static,
) -> Result<(Kv, SyncGuard), Error> {
    let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
    let sync = bellhop.start_sync(vec![Arc::new(notes.clone())], show)?;
    Ok((notes, sync))
}

// The readme has this up to here.

#[test]
fn the_readme_has_exactly_these_lines() {
    // A checkout on Windows can have other line ends.
    let [code, readme] = [include_str!("start.rs"), include_str!("../../../README.md")]
        .map(|text| text.replace('\r', ""));
    let (_, code) = code.split_once("from here on.\n\n").unwrap();
    let (code, _) = code.split_once("\n\n// The readme").unwrap();
    assert!(readme.contains(&format!("```rust\n{code}\n```\n")));
}

/// Two devices, as two threads. The second one loses a request at each step.
#[test]
fn a_note_goes_from_one_device_to_the_next() {
    let world = World::new();
    let laptop = world.stranger("laptop", "notes", Direction::Both);
    let phone = world.stranger("phone", "notes", Direction::Both);
    let (tell, told) = mpsc::channel();
    let show = move |status: &Status| drop(tell.send(status.clone()));
    let (notes, sync) = start(&laptop.bellhop, show).unwrap();
    let words = PendingRecoveryWords::random();
    let invite = world.server.invite();
    laptop
        .bellhop
        .create_account(
            SERVER,
            &invite,
            &words,
            &answers(&words),
            &CancelToken::new(),
        )
        .unwrap();
    notes.put("n", b"milk").unwrap();
    sync.mark_edited();
    let is_sent = |it: Status| it.report.is_some_and(|it| it.uploaded == 1);
    assert!(told.iter().any(is_sent));

    let lost = [Fault::LostRequest, Fault::LostReply, Fault::None];
    *phone.link.faults.lock().unwrap() = lost.repeat(3).into();
    let (screen, laptop_screen) = mpsc::channel::<String>();
    let (digits, phone_screen) = mpsc::channel::<String>();
    let cancel = CancelToken::new();
    thread::scope(|scope| {
        scope.spawn(|| {
            let show = move |code: &str| screen.send(code.into()).unwrap();
            let is_same = move |digits: &str| phone_screen.recv().unwrap() == digits;
            let result = pair(&laptop.bellhop, &cancel, show, is_same);
            // Else the phone would wait until the code is too old.
            if result.is_err() || laptop.devices().len() < 2 {
                cancel.cancel();
            }
            result.unwrap();
        });
        let code = laptop_screen.recv().unwrap();
        let show = |shown: &str| digits.send(shown.into()).unwrap();
        join(&phone.bellhop, &code, &cancel, show).unwrap();
        // The code is good for one device.
        let other = world.stranger("other", "notes", Direction::Both);
        let refused = join(&other.bellhop, &code, &cancel, |_| unreachable!());
        assert!(matches!(
            refused.why(),
            Err(Cause::Call(CallError::Refused(Refusal::PairingClosed)))
        ));
    });
    let (tell, told) = mpsc::channel();
    let show = move |status: &Status| drop(tell.send(status.clone()));
    let (others, _sync) = start(&phone.bellhop, show).unwrap();
    assert!(told.iter().any(|it| it.last_sync.is_some()));
    assert_eq!(others.get("n").unwrap().unwrap(), b"milk");
}
