//! The short example of the readme. It runs here on two devices.

mod common;

use std::cell::Cell;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use bellhop_sync::{
    Account, Bellhop, CallError, CancelToken, Direction, Error, PairingCode, RecoveryWords,
    Refusal, Step, SyncReport,
};
use common::{Fault, Notes as YourNotes, SERVER, World};

// The readme has this from here on.

/// The first device lets the next one in, when your user sees the same digits on both.
fn pair(
    account: &Account,
    show: impl Fn(&str),
    is_same: impl Fn(&str) -> bool,
) -> Result<(), Error> {
    let pairing = account.pair()?;
    show(&pairing.code());
    let joiner = until(|| pairing.poll())?;
    if is_same(&joiner.digits) {
        until(|| pairing.confirm().map(Some))?;
    }
    Ok(())
}

/// The next device reads the code from the first one's screen.
fn join(bellhop: &Bellhop, code: &str, show: impl Fn(&str)) -> Result<(), Error> {
    bellhop.join(&PairingCode::parse(code)?)?;
    until(|| match bellhop.step()? {
        Step::Waiting => Ok(None),
        Step::Compare(digits) => {
            show(&digits);
            Ok(None)
        }
        Step::On(_) => Ok(Some(())),
    })
}

/// A timer on each device, and after each edit. Without an account it does nothing.
fn sync(bellhop: &Bellhop, notes: &YourNotes) -> Result<Option<SyncReport>, Error> {
    if bellhop.looks_on()
        && let Some(account) = bellhop.account()?
    {
        return account.sync(&[notes], &CancelToken::default()).map(Some);
    }
    Ok(None)
}

/// A lost request ends nothing, so it asks again. Let your user end it, too.
fn until<T>(mut ask: impl FnMut() -> Result<Option<T>, Error>) -> Result<T, Error> {
    loop {
        match ask() {
            Ok(Some(value)) => return Ok(value),
            Err(error) if !error.can_retry() => return Err(error),
            _ => thread::sleep(Duration::from_millis(500)),
        }
    }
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
    let account = laptop.bellhop.create(SERVER, &invite, &words).unwrap();
    laptop.notes.put("n", "milk");
    let report = sync(&laptop.bellhop, &laptop.notes).unwrap().unwrap();
    assert_eq!(report.uploaded, 1);

    let lost = [Fault::LostRequest, Fault::LostReply, Fault::None];
    *phone.link.faults.lock().unwrap() = lost.repeat(3).into();
    let (screen, laptop_screen) = mpsc::channel::<String>();
    let (digits, phone_screen) = mpsc::channel::<String>();
    thread::scope(|scope| {
        scope.spawn(|| {
            let show = move |code: &str| screen.send(code.into()).unwrap();
            let is_same = move |digits: &str| phone_screen.recv().unwrap() == digits;
            pair(&account, show, is_same).unwrap();
        });
        let code = laptop_screen.recv().unwrap();
        // The laptop can have ended, because it needs the digits only once. With other
        // digits it says no, and the phone would ask until the code is too old.
        let asked = Cell::new(0);
        let show = |shown: &str| {
            asked.set(asked.get() + 1);
            assert!(asked.get() < 40, "the digits differ");
            drop(digits.send(shown.into()));
        };
        join(&phone.bellhop, &code, show).unwrap();
        // The code is good for one device.
        let other = world.stranger("other", "notes", Direction::Both);
        let refused = join(&other.bellhop, &code, |_| unreachable!());
        assert!(matches!(
            refused,
            Err(Error::Call(CallError::Refused(Refusal::PairingClosed)))
        ));
    });
    sync(&phone.bellhop, &phone.notes).unwrap();
    assert_eq!(phone.notes.all(), laptop.notes.all());
}
