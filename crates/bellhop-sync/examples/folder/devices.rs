//! Which devices are in the account, its recovery words, and the end of sync. An app
//! has a button for each function here, and a window for what one shows or asks.

use std::fs;
use std::io;
use std::path::Path;

use bellhop_sync::{
    CancelToken, DeleteAccountOutcome, Device, DeviceId, ErrorAction, PendingRecoveryWords,
    PromptReason, RecoveryWords, RecoveryWordsStatus, SetupStage, WordsState, WrittenWords,
};

use super::{OWN, PATIENCE, Result, bellhop, new, open, wait};

/// Shows the devices, and what to do about the recovery words.
pub fn devices(folder: &Path, show: impl FnOnce(&[Device], RecoveryWordsStatus)) -> Result<()> {
    let bellhop = bellhop(folder)?;
    // Without a network, there is still the list from before.
    if let Err(error) = bellhop.refresh_devices(&CancelToken::new()) {
        eprintln!("This list can be old: {error}");
    }
    let devices = bellhop.devices()?;
    let words = bellhop.recovery_words_status()?;
    show(&devices, words.clone());
    let new = devices.iter().filter(|device| device.is_new);
    bellhop.acknowledge_devices(&new.map(|device| device.id).collect::<Vec<_>>())?;
    // Your user has read which paper counts now, and can write down others.
    match words.written {
        Some(WrittenWords::KeepNewest) => bellhop.acknowledge_recovery_words(&words)?,
        Some(WrittenWords::DiscardAll) => bellhop.acknowledge_void_words(&words)?,
        _ => {}
    }
    Ok(())
}

/// Takes a device out, by its name, its code or its id. Two can have the same name, and
/// even the same code, and only the id is always good. An app has the id from its list.
///
/// The device could misuse the recovery words, so [`new_words`] comes next.
pub fn remove(folder: &Path, which: &str) -> Result<()> {
    let bellhop = open(folder)?;
    let devices = bellhop.devices()?;
    let is_meant = |device: &&Device| {
        let names = [
            device.name.clone(),
            device.short_id(),
            device.id.to_string(),
        ];
        names.iter().any(|name| name == which)
    };
    let device = match devices.iter().filter(is_meant).collect::<Vec<_>>()[..] {
        [] => return Err("no device has this name or code".into()),
        [device] => device,
        ref more => {
            let ids: Vec<_> = more.iter().map(|it| it.id.to_string()).collect();
            return Err(
                format!("more than one is called so. Use its id: {}", ids.join(" ")).into(),
            );
        }
    };
    wait(PATIENCE, || {
        let removed = bellhop.remove_device(device.id, &CancelToken::new());
        removed.map(|_| Some(()))
    })
}

/// Asks for three of the words, by their number, until they are right. So no account relies on
/// words that are on no paper.
pub fn typed_back(
    new: &PendingRecoveryWords,
    mut ask: impl FnMut(usize) -> Result<String>,
) -> Result<[String; 3]> {
    let [first, second, third] = new.asked();
    loop {
        let typed = [ask(first)?, ask(second)?, ask(third)?];
        if new.confirmed_by(&typed) {
            return Ok(typed);
        }
    }
}

/// Shows new recovery words, and puts them in the place of the old ones once three of them are
/// typed back. `say` tells your user that these work now, and those from before do not.
pub fn new_words(
    folder: &Path,
    show: impl FnOnce(&RecoveryWords),
    ask: impl FnMut(usize) -> Result<String>,
    say: impl FnOnce(),
) -> Result<()> {
    let bellhop = open(folder)?;
    let new = match bellhop.prepare_recovery_words(&CancelToken::new()) {
        Err(error) if error.action() == ErrorAction::PromptUser(PromptReason::UnreadWords) => {
            return Err("run devices first. It says which of your papers counts".into());
        }
        new => new?,
    };
    show(new.words());
    let typed = typed_back(&new, ask)?;
    // The answer can be lost after the server has the new ones.
    let cancel = CancelToken::new();
    wait(PATIENCE, || {
        bellhop.replace_recovery_words(&typed, &cancel).map(Some)
    })
    .map_err(|error| format!("Keep the old and the new words until this works: {error}"))?;
    // When it stops in between, `devices` says it.
    say();
    Ok(bellhop.acknowledge_recovery_words(&bellhop.recovery_words_status()?)?)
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
    if let SetupStage::On { .. } | SetupStage::Leftover { .. } = bellhop.setup_stage()? {
        return Err("the folder has an account, so turn sync off first".into());
    }
    let cancel = CancelToken::new();
    let recovery = wait(PATIENCE, || {
        bellhop.start_recovery(server, words, &cancel).map(Some)
    })?;
    let keep = keep(recovery.devices())?;
    let words = wait(PATIENCE, || {
        recovery.finish_keeping(&keep, &cancel).map(Some)
    })?;
    Ok(words.state)
}

/// Turns sync off in this folder. Its files stay, and so does the account.
pub fn off(folder: &Path) -> Result<()> {
    bellhop(folder)?.disconnect()?;
    // The example's own lists say what this account knows of the files. An app that uses
    // `bellhop.kv()` must not do this: `data.db` in there is the user's only copy.
    match fs::remove_dir_all(folder.join(OWN)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Deletes the account and all that the server has of it, for all devices. The files stay
/// in each folder.
pub fn delete_account(folder: &Path) -> Result<DeleteAccountOutcome> {
    let bellhop = bellhop(folder)?;
    let account = (bellhop.current_account()?).ok_or("the folder has no account")?;
    let cancel = CancelToken::new();
    let ended = wait(PATIENCE, || {
        bellhop.delete_account(&account, &cancel).map(Some)
    })?;
    off(folder)?;
    Ok(ended)
}
