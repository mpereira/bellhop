//! Which devices are in the account, its recovery words, and the end of sync. An app
//! has a button for each function here, and a window for what one shows or asks.

use std::fs;
use std::io;
use std::path::Path;

use bellhop_sync::{
    CallError, CancelToken, Device, DeviceId, Error, RecoveryWords, Refusal, Stage, WordsState,
};

use super::{OWN, PATIENCE, Result, bellhop, new, open, wait};

/// Shows the devices, and what to do about the recovery words.
pub fn devices(folder: &Path, show: impl FnOnce(&[Device], WordsState)) -> Result<()> {
    let account = open(folder)?;
    // Without a collection, a sync brings only the newest list and the days. It can also
    // finish a request of an earlier sync that got no answer. Without a network, there
    // is still the list from before.
    if let Err(error) = account.sync(&[], &CancelToken::default()) {
        eprintln!("This list can be old: {error}");
    }
    let devices = account.devices();
    show(&devices, account.words_state());
    let new = devices.iter().filter(|device| device.is_new);
    let new: Vec<_> = new.map(|device| device.id).collect();
    Ok(account.mark_seen(&new)?)
}

/// Takes a device out, by its name, its code or its id. Two can have the same name, and
/// even the same code, and only the id is always good. An app has the id from its list.
///
/// The device could misuse the recovery words, so [`new_words`] comes next.
pub fn remove(folder: &Path, which: &str) -> Result<()> {
    let account = open(folder)?;
    let devices = account.devices();
    let is_meant = |device: &&Device| {
        let names = [device.name.clone(), device.code(), device.id.to_text()];
        names.iter().any(|name| name == which)
    };
    let device = match devices.iter().filter(is_meant).collect::<Vec<_>>()[..] {
        [] => return Err("no device has this name or code".into()),
        [device] => device,
        ref more => {
            let ids: Vec<_> = more.iter().map(|it| it.id.to_text()).collect();
            return Err(
                format!("more than one is called so. Use its id: {}", ids.join(" ")).into(),
            );
        }
    };
    wait(PATIENCE, || account.remove_device(device.id).map(Some))
}

/// Shows new recovery words, and asks for three of them, by their number, until they
/// are right. So nobody loses the old words for some that are on no paper.
pub fn new_words(
    folder: &Path,
    show: impl FnOnce(&str),
    mut ask: impl FnMut(usize) -> Result<String>,
) -> Result<()> {
    let account = open(folder)?;
    let new = account.new_words();
    show(&new.words().to_text());
    let [first, second, third] = new.asked();
    let typed = loop {
        let typed = [ask(first)?, ask(second)?, ask(third)?];
        if new.confirmed_by(&typed) {
            break typed;
        }
    };
    // The answer can be lost after the server has the new ones.
    wait(PATIENCE, || account.replace_words(&new, &typed).map(Some))
        .map_err(|error| format!("Keep the old and the new words until this works: {error}").into())
}

/// Opens the account with its recovery words. `keep` sees the devices, and returns those
/// that the user still has. An error from it stops here, and nothing has changed.
///
/// All others are out then, and the words have to be replaced, as after [`remove`].
pub fn recover(
    folder: &Path,
    server: &str,
    words: &RecoveryWords,
    keep: impl FnOnce(&[Device]) -> Result<Vec<DeviceId>>,
) -> Result<WordsState> {
    let bellhop = new(folder)?;
    if let Stage::On { .. } = bellhop.stage()? {
        return Err("the folder has an account, so turn sync off first".into());
    }
    let recovery = wait(PATIENCE, || bellhop.recover_at(server, words).map(Some))?;
    let keep = keep(recovery.devices())?;
    let account = wait(PATIENCE, || recovery.finish(&keep).map(Some))?;
    Ok(account.words_state())
}

/// Turns sync off in this folder. Its files stay, and so does the account.
pub fn off(folder: &Path) -> Result<()> {
    bellhop(folder)?.forget()?;
    // The example's own lists say what this account knows of the files.
    match fs::remove_dir_all(folder.join(OWN)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Deletes the account and all that the server has of it, for all devices. The files stay
/// in each folder.
pub fn delete_account(folder: &Path) -> Result<()> {
    let account = open(folder)?;
    let is_deleted = wait(PATIENCE, || match account.delete_account() {
        // The server knows no device of an account that is gone, and none that is out. After
        // a lost answer it can be either, so nobody can say that it worked.
        Err(Error::Call(CallError::Refused(Refusal::Unauthorized))) => Ok(Some(false)),
        result => result.map(|()| Some(true)),
    })?;
    if !is_deleted {
        return Err("the account is gone, or this device is out. Turn sync off here".into());
    }
    off(folder)
}
