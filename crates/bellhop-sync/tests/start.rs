//! The short example of the readme. It runs here on two devices.

mod common;

use std::sync::mpsc;
use std::thread;

use bellhop_sync::{
    Account, Bellhop, CallError, CancelToken, Direction, Error, RecoveryWords, Refusal, Step,
    SyncReport,
};
use common::{Fault, Notes as YourNotes, World};

// The readme has this from here on.

/// The first device lets the next one in, when your user sees the same digits on both.
fn pair(
    account: &Account,
    cancel: &CancelToken,
    show: impl Fn(&str),
    is_same: impl Fn(&str) -> bool,
) -> Result<(), Error> {
    let pairing = account.pair()?;
    show(&pairing.code());
    let joiner = pairing.wait(cancel)?;
    if is_same(&joiner.digits) {
        pairing.confirm(cancel)?;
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
    bellhop.join(code)?;
    loop {
        match bellhop.wait_step(cancel)? {
            Step::Waiting | Step::Offline => {} // Digits stay on the screen.
            Step::Compare(digits) => show(&digits),
            Step::On(_) => return Ok(()),
        }
    }
}

/// A timer on each device, and after each edit. Without an account it does nothing.
fn sync(bellhop: &Bellhop, notes: &YourNotes) -> Result<Option<SyncReport>, Error> {
    bellhop.sync_if_on(&[notes], &CancelToken::default())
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
    // Before there is an account, the timer does nothing.
    assert!(sync(&laptop.bellhop, &laptop.notes).unwrap().is_none());
    let words = RecoveryWords::random();
    let invite = world.server.invite();
    let account = laptop.bellhop.create(&invite, &words).unwrap();
    laptop.notes.put("n", "milk");
    let report = sync(&laptop.bellhop, &laptop.notes).unwrap().unwrap();
    assert_eq!(report.uploaded, 1);

    let lost = [Fault::LostRequest, Fault::LostReply, Fault::None];
    *phone.link.faults.lock().unwrap() = lost.repeat(3).into();
    let (screen, laptop_screen) = mpsc::channel::<String>();
    let (digits, phone_screen) = mpsc::channel::<String>();
    let cancel = CancelToken::default();
    thread::scope(|scope| {
        scope.spawn(|| {
            let show = move |code: &str| screen.send(code.into()).unwrap();
            let is_same = move |digits: &str| phone_screen.recv().unwrap() == digits;
            let result = pair(&account, &cancel, show, is_same);
            // Else the phone would wait until the code is too old.
            if result.is_err() || account.devices().len() < 2 {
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
            refused,
            Err(Error::Call(CallError::Refused(Refusal::PairingClosed)))
        ));
    });
    sync(&phone.bellhop, &phone.notes).unwrap();
    assert_eq!(phone.notes.all(), laptop.notes.all());
}
