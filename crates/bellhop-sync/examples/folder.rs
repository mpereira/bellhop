//! Keeps a folder in sync, as an example of a collection. An image goes to the
//! server's store for files, and everything else is a record.
//!
//! ```text
//! folder create <folder> <server> <invite>
//! folder pair <folder>
//! folder join <another folder> <code>
//! folder sync <folder>
//!
//! folder devices <folder>                  the list, and when each one last synced
//! folder remove <folder> <name or code>    takes a device out
//! folder new-words <folder>                replaces the recovery words
//! folder recover <new folder> <server>     asks for the recovery words
//! folder off <folder>                      turns sync off here
//! folder delete-account <folder>           for all devices
//! ```
//!
//! **The keys lie in a plain file.** An app must keep them in the system's
//! keychain.

#[path = "folder/devices.rs"]
mod devices;
#[path = "folder/images.rs"]
mod images;

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use bellhop_files::{FileRecords, Files, HttpCarrier};
use bellhop_sync::{
    Account, Applied, Bellhop, CallError, CancelToken, Collection, CollectionError, Config,
    Content, ContentHash, Device, Direction, HttpConfig, Joiner, Merge, PairingCode, RecordName,
    RecordState, RecoveryWords, Refusal, Remote, SecretStore, SecretStoreError, Stage, Step,
    SyncReport, WordsState,
};
pub use devices::{delete_account, devices, new_words, off, recover, remove};
use images::{Images, is_image};

type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

/// Holds the example's own files. Names that start with a dot do not sync.
const OWN: &str = ".bellhop";

/// The files of a folder without its images. A file's name is its path in the folder.
pub struct Folder {
    path: PathBuf,
    /// The names after the last sync. One that is gone since counts as deleted,
    /// because a folder cannot tell a file that was lost from one that was deleted.
    known: Mutex<BTreeSet<String>>,
}

impl Folder {
    pub fn open(path: &Path) -> Result<Self> {
        let known = match fs::read(path.join(OWN).join("known.json")) {
            Ok(text) => serde_json::from_slice(&text)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeSet::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path: path.to_owned(),
            known: Mutex::new(known),
        })
    }

    /// Remembers what is there now. Call it after a sync that succeeded.
    pub fn remember(&self) -> Result<()> {
        let names: BTreeSet<_> = self.names()?.into_iter().collect();
        let mut known = self.known.lock().map_err(|_| "a thread panicked")?;
        // A name whose deletion is not done yet must stay.
        known.retain(|name| !names.contains(name));
        let waiting = std::mem::take(&mut *known);
        *known = names;
        known.extend(waiting);
        self.save(&known)
    }

    fn save(&self, known: &BTreeSet<String>) -> Result<()> {
        write_file(
            &self.path.join(OWN).join("known.json"),
            &serde_json::to_vec(known)?,
        )
    }

    /// A deleted file exists again. An app must forget the old deletion then, or a
    /// file that it loses later is deleted on all devices.
    fn forget_deletion(&self, name: &str) -> Result<()> {
        let mut known = self.known.lock().map_err(|_| "a thread panicked")?;
        let mut without = known.clone();
        if without.remove(name) {
            self.save(&without)?;
            *known = without;
        }
        Ok(())
    }

    fn names(&self) -> Result<Vec<String>> {
        let mut names = names_in(&self.path)?;
        names.retain(|name| !is_image(name));
        Ok(names)
    }
}

fn names_in(path: &Path) -> Result<Vec<String>> {
    // An unmounted folder is an error, and not a folder without files.
    fs::metadata(path.join(OWN))?;
    let mut names = Vec::new();
    let mut folders = vec![path.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                let file = entry.path();
                let name = file.strip_prefix(path)?.to_str();
                names.push(name.ok_or("a file name is not Unicode")?.to_owned());
            }
        }
    }
    Ok(names)
}

/// The name came from another device, and must not lead out of the folder.
fn file_in(folder: &Path, name: &str) -> Result<PathBuf> {
    let safe = Path::new(name).components().all(|part| match part {
        Component::Normal(part) => !part.to_string_lossy().starts_with('.'),
        _ => false,
    });
    if safe && !name.is_empty() {
        Ok(folder.join(name))
    } else {
        Err(format!("{name:?} is not a name for a file here").into())
    }
}

/// A name for the other version, when two devices changed one file.
fn copy_name(name: &str, from: &str) -> String {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let end = path
        .extension()
        .map(|end| format!(".{}", end.to_string_lossy()))
        .unwrap_or_default();
    let from = from.replace(['/', '\\'], "-");
    let copy = path.with_file_name(format!("{stem} (from {from}){end}"));
    copy.to_string_lossy().into_owned()
}

/// Both versions stay. The number is in the name, so that the same conflict finds
/// its copy again.
fn keep_both(name: &str, remote: Remote<'_>) -> Merge {
    let from = format!("{} {:06x}", remote.device, remote.number >> 104);
    Merge::KeepBoth {
        copy: copy_name(name, &from),
        content: remote.content.clone(),
    }
}

fn read_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Replaces a file in one step, so that a crash leaves the old or the new one.
fn write_file(path: &Path, content: &[u8]) -> Result<()> {
    let folder = path.parent().ok_or("the file has no folder")?;
    fs::create_dir_all(folder)?;
    let file = path.file_name().ok_or("the file has no name")?;
    let new = folder.join(format!(".{}.new", file.to_string_lossy()));
    let mut out = fs::File::create(&new)?;
    out.write_all(content)?;
    out.sync_all()?;
    fs::rename(&new, path)?;
    Ok(fs::File::open(folder)?.sync_all()?)
}

impl Collection for Folder {
    fn name(&self) -> &str {
        "files"
    }

    fn direction(&self) -> Direction {
        Direction::Both
    }

    fn list(&self) -> Result<Vec<(RecordName, RecordState)>, CollectionError> {
        let mut deleted = self.known.lock().map_err(|_| "a thread panicked")?.clone();
        let mut files = Vec::new();
        for name in self.names()? {
            // One that has just gone away is an error too. The next sync looks again,
            // and finds a deleted file, or a folder that is back.
            let content = fs::read(self.path.join(&name))?;
            deleted.remove(&name);
            files.push((name, RecordState::There(ContentHash::of(&content))));
        }
        // A folder that somebody moves meanwhile is not one with deleted files.
        fs::metadata(self.path.join(OWN))?;
        files.extend(deleted.into_iter().map(|name| (name, RecordState::Deleted)));
        Ok(files)
    }

    fn read(&self, name: &str) -> Result<Option<Content>, CollectionError> {
        Ok(read_file(&file_in(&self.path, name)?)?)
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        let file = file_in(&self.path, name)?;
        // Another program can still write between this look and the change. An
        // app that owns its storage does both in one transaction.
        let now = read_file(&file)?.map(|content| ContentHash::of(&content));
        if now != expected {
            return Ok(Applied::ChangedLocally);
        }
        match content {
            Some(content) => {
                // First, so that a crash in between brings the file back.
                if now.is_none() {
                    self.forget_deletion(name)?;
                }
                write_file(&file, content)?;
            }
            None if now.is_some() => fs::remove_file(&file)?,
            None => {}
        }
        Ok(Applied::Applied)
    }

    fn merge(
        &self,
        name: &str,
        _base: Option<&Content>,
        _local: &Content,
        remote: Remote<'_>,
    ) -> Merge {
        keep_both(name, remote)
    }
}

/// The device's secret in a plain file. An app uses the keychain instead.
struct SecretFile(PathBuf);

impl SecretStore for SecretFile {
    fn load(&self) -> Result<Option<Vec<u8>>, SecretStoreError> {
        Ok(read_file(&self.0)?)
    }

    fn save(&self, secret: &[u8]) -> Result<(), SecretStoreError> {
        write_file(&self.0, secret)
    }

    fn delete(&self) -> Result<(), SecretStoreError> {
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

fn bellhop(folder: &Path) -> Result<Bellhop> {
    let name = fs::canonicalize(folder)?;
    let name = name.file_name().unwrap_or_default().to_string_lossy();
    let config = Config {
        state_file: folder.join(OWN).join("state.sqlite"),
        device_name: name.into_owned(),
        padding_bytes: 256,
        record_bytes: 50_000_000,
        delete_pause_count: 20,
        delete_pause_percent: 50,
    };
    let http = HttpConfig {
        timeout: Duration::from_secs(60),
        answer_bytes: 100_000_000,
    };
    let secret = SecretFile(folder.join(OWN).join("secret.json"));
    Ok(Bellhop::open(config, http.connect(), secret))
}

/// The same for a folder that need not be there yet.
fn new(folder: &Path) -> Result<Bellhop> {
    fs::create_dir_all(folder)?;
    bellhop(folder)
}

/// Opens a folder that `create` or `join` made. It also goes on with one of them that
/// got no answer.
fn open(folder: &Path) -> Result<Arc<Account>> {
    let bellhop = bellhop(folder)?;
    if bellhop.stage()? == Stage::Off {
        return Err("the folder has no account".into());
    }
    match bellhop.step()? {
        Step::On(account) => Ok(account),
        _ => Err("nobody has said yes in the other folder yet".into()),
    }
}

/// Makes an account. When the server refuses the invite, it asks for another one
/// and tries again with the same words and keys. A user has written the words
/// down, and two accounts must never have the same ones.
pub fn create(
    folder: &Path,
    server: &str,
    invite: &str,
    words: &RecoveryWords,
    another: impl FnMut() -> Result<String>,
) -> Result<()> {
    let bellhop = new(folder)?;
    let result = bellhop.create(server, invite, words);
    until_accepted(&bellhop, result, another)
}

/// Goes on with an account that this folder began to make, with a new invite.
pub fn create_again(
    folder: &Path,
    invite: &str,
    another: impl FnMut() -> Result<String>,
) -> Result<()> {
    let bellhop = bellhop(folder)?;
    let result = bellhop.another_invite(invite);
    until_accepted(&bellhop, result, another)
}

fn until_accepted(
    bellhop: &Bellhop,
    mut result: Result<Arc<Account>, bellhop_sync::Error>,
    mut another: impl FnMut() -> Result<String>,
) -> Result<()> {
    while let Err(bellhop_sync::Error::Call(CallError::Refused(Refusal::BadInvite))) = result {
        let invite = another().or_else(|error| {
            // Else the folder would count as one with an account.
            bellhop.forget()?;
            Err(error)
        })?;
        result = bellhop.another_invite(&invite);
    }
    Ok(result.map(drop)?)
}

/// Shows a code, waits for another folder to read it, and asks for a yes.
pub fn pair(
    folder: &Path,
    show: impl FnOnce(&str),
    same: impl FnOnce(&Joiner) -> Result<bool>,
) -> Result<()> {
    let pairing = open(folder)?.pair()?;
    show(&pairing.code());
    let joiner = wait(PATIENCE, || pairing.poll())?;
    if same(&joiner)? {
        wait(PATIENCE, || pairing.confirm().map(Some))?;
    }
    Ok(())
}

pub fn join(folder: &Path, code: &str, show: impl FnOnce(&str)) -> Result<()> {
    let bellhop = new(folder)?;
    bellhop.join(&PairingCode::parse(code)?)?;
    // It stays on the screen, so once is enough.
    let mut show = Some(show);
    wait(PATIENCE, || {
        Ok(match bellhop.step()? {
            Step::Waiting => None,
            Step::Compare(digits) => {
                if let Some(show) = show.take() {
                    show(&digits);
                }
                None
            }
            Step::On(_) => Some(()),
        })
    })
}

/// How long the server may give no answer until a pairing ends.
const PATIENCE: Duration = Duration::from_secs(120);

/// Asks every half second until there is something. The code stays valid for some
/// minutes, so a request without an answer must not end the pairing. Another error
/// does, such as the one that says that the code is too old.
pub fn wait<T>(
    patience: Duration,
    mut ask: impl FnMut() -> Result<Option<T>, bellhop_sync::Error>,
) -> Result<T> {
    let mut offline = None;
    loop {
        match ask() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => offline = None,
            Err(error) => {
                let is_new = offline.is_none();
                let since = offline.get_or_insert_with(Instant::now);
                if !error.can_retry() || since.elapsed() >= patience {
                    return Err(error.into());
                }
                if is_new {
                    eprintln!("Trying again: {error}");
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

pub fn sync(folder: &Path) -> Result<SyncReport> {
    let account = open(folder)?;
    let files = Folder::open(folder)?;
    let carrier = HttpCarrier::new(account.server(), Duration::from_secs(60));
    let images = FileRecords::new(Images::open(folder)?, &carrier);
    let cancel = CancelToken::default();
    let store = Files {
        account: &account,
        carrier: &carrier,
        cancel: &cancel,
    };
    // Without a store, the rest of the folder still syncs.
    let uploaded = images.0.upload(&store);
    let report = match &uploaded {
        Ok(_) => account.sync(&[&files, &images], &cancel),
        Err(_) => account.sync(&[&files], &cancel),
    }?;
    files.remember()?;
    let mut no_room = uploaded?;
    let mut still = Vec::new();
    for name in no_room {
        // Or its record has come from another device, which had room.
        if images.0.is_waiting(&name)? {
            still.push(name);
        }
    }
    no_room = still;
    no_room.extend(images.0.give_back(&store, &report.no_file)?);
    let missing = images.0.download(&store)?;
    let mut problems = Vec::new();
    if !no_room.is_empty() {
        problems.push(format!("no room on the server for {no_room:?}"));
    }
    if !missing.is_empty() {
        problems.push(format!("the server does not have {missing:?}"));
    }
    if !problems.is_empty() {
        return Err(problems.join(", and ").into());
    }
    Ok(report)
}

/// Asks the user at the terminal.
fn ask(question: &str) -> Result<String> {
    println!("{question}");
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer)? == 0 {
        return Err("nobody answers".into());
    }
    Ok(answer.trim().to_owned())
}

fn create_and_ask(folder: &Path, server: &str, invite: &str) -> Result<()> {
    let another = || {
        println!("The invite is not valid or was used. Keep the words, and type another.");
        match ask("An empty line gives up:")?.as_str() {
            "" => Err("no account was made, so throw the words away".into()),
            invite => Ok(invite.to_owned()),
        }
    };
    let bellhop = new(folder)?;
    match bellhop.stage()? {
        Stage::Creating { server: at } if at == server => {
            println!("The words that you wrote down before are the right ones.");
            create_again(folder, invite, another)
        }
        // Before the user writes down words that nobody needs.
        Stage::On { .. } => Err("the folder has an account".into()),
        _ => {
            // Before other words, so that nothing goes on with the first ones.
            bellhop.forget()?;
            let words = RecoveryWords::random();
            println!("Write these words down:\n\n{}\n", *words.to_text());
            create(folder, server, invite, &words, another)
        }
    }
}

fn show_devices(devices: &[Device], words: WordsState) {
    for device in devices {
        let days = |day: SystemTime| day.elapsed().map_or(0, |ago| ago.as_secs() / 86_400);
        let synced = match device.last_synced.map(days) {
            _ if device.is_this_one => "this one".to_owned(),
            None => "never synced, as far as this one knows".to_owned(),
            Some(0) => "last synced today".to_owned(),
            Some(days) => format!("last synced {days} days ago"),
        };
        let new = if device.is_new { ", new" } else { "" };
        println!("{}  {}  {synced}{new}", device.code(), device.name);
    }
    match words {
        WordsState::Current => {}
        WordsState::Exposed | WordsState::Missing => println!("Now run new-words."),
        WordsState::Replaced(_) => {
            println!("Another device has new recovery words. If you do not, run new-words.");
        }
    }
}

fn new_words_and_ask(folder: &Path) -> Result<()> {
    let show = |words: &str| println!("Write these new words down:\n\n{words}\n");
    new_words(folder, show, |at| ask(&format!("Type word {at}:")))?;
    println!("The new words work. Destroy the paper with the old ones.");
    Ok(())
}

fn recover_and_ask(folder: &Path, server: &str) -> Result<()> {
    let words = RecoveryWords::parse(&ask("Type the 24 recovery words on one line:")?)?;
    let state = recover(folder, server, &words, |devices| {
        let mut keep = Vec::new();
        for device in devices {
            let (name, code) = (&device.name, device.code());
            let question = format!("Do you still have {name:?} ({code})? [y, n, or ? if unknown]");
            match ask(&question)?.as_str() {
                "y" => keep.push(device.id),
                "n" => {}
                // Replaced words can lead to an account that somebody else made.
                _ => return Err("stopped, and nothing has changed".into()),
            }
        }
        Ok(keep)
    })?;
    match state {
        WordsState::Current => Ok(()),
        _ => new_words_and_ask(folder),
    }
}

const USE: &str = "use: folder create <folder> <server> <invite> | pair <folder> \
    | join <folder> <code> | sync <folder> | devices <folder> \
    | remove <folder> <name or code> | new-words <folder> \
    | recover <folder> <server> | off <folder> | delete-account <folder>";

/// Lets one command at a time into a folder, until this is dropped. Else one that waits
/// for its user could bring an account back that another one has turned off. An app
/// has one [`Bellhop`] instead, which takes care of that.
pub fn alone(folder: &Path) -> Result<fs::File> {
    let own = fs::File::open(folder)
        .map_err(|error| format!("the folder {}: {error}", folder.display()))?;
    own.try_lock()
        .map_err(|_| "another command is at work in this folder")?;
    Ok(own)
}

#[allow(dead_code)] // The tests of the server use the rest of this file.
fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let Some(folder) = words.get(1).map(Path::new) else {
        return Err(USE.into());
    };
    if let ["create", _, _, _] | ["join", _, _] | ["recover", _, _] = words[..] {
        fs::create_dir_all(folder)?;
    }
    let _alone = alone(folder)?;
    match words[..] {
        ["create", _, server, invite] => create_and_ask(folder, server, invite),
        ["pair", _] => pair(
            folder,
            |code| {
                println!(
                    "Run this in a second terminal. If two is a device already, name another folder:\n\n\
                     cargo run -p bellhop-sync --example folder -- join two {code}\n"
                );
            },
            |joiner| Ok(ask(&format!("{:?} shows {}? [y/N]", joiner.name, joiner.digits))? == "y"),
        ),
        ["join", _, code] => join(folder, code, |digits| {
            println!("Answer y on the other side if it shows {digits}");
        }),
        ["sync", _] => {
            println!("{:#?}", sync(folder)?);
            Ok(())
        }
        ["devices", _] => devices(folder, show_devices),
        ["remove", _, device] => {
            remove(folder, device)?;
            println!("{device} is out. It could misuse the recovery words, so you need new ones.");
            new_words_and_ask(folder)
        }
        ["new-words", _] => new_words_and_ask(folder),
        ["recover", _, server] => recover_and_ask(folder, server),
        ["off", _] => {
            off(folder)?;
            println!(
                "Sync is off, and the files stay. The others show this device until you remove it."
            );
            Ok(())
        }
        ["delete-account", _] => {
            if ask("This ends sync on all devices. Each one keeps its files. Type delete:")?
                != "delete"
            {
                return Err("nothing was deleted".into());
            }
            delete_account(folder)
        }
        _ => Err(USE.into()),
    }
}
