//! Keeps a folder in sync, as an example of a collection. An image goes to the
//! server's store for files, and everything else is a record.
//!
//! ```text
//! folder create <folder> <server> <invite>
//! folder pair <folder>
//! folder join <another folder> <code>
//! folder sync <folder>
//! ```
//!
//! **The keys lie in a plain file.** An app must keep them in the system's
//! keychain.

#[path = "folder/images.rs"]
mod images;

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bellhop_files::{FileRecords, Files, HttpCarrier};
use bellhop_sync::{
    Applied, CallError, CancelToken, Collection, CollectionError, Content, ContentHash, Direction,
    HttpConfig, HttpTransport, Joiner, Joining, Merge, PairingCode, RecordName, RecordState,
    RecoveryWords, Refusal, Remote, SecretStore, SecretStoreError, Step, SyncReport, Vault,
    VaultConfig,
};
use images::{Images, is_image};
use serde::{Deserialize, Serialize};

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

/// What `create` and `join` leave for `sync`.
#[derive(Serialize, Deserialize)]
struct Settings {
    server: String,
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
}

fn connect(server: &str) -> Result<HttpTransport> {
    Ok(HttpTransport::new(HttpConfig {
        server: server.to_owned(),
        timeout: Duration::from_secs(60),
        answer_bytes: 100_000_000,
    })?)
}

fn secret(folder: &Path) -> SecretFile {
    SecretFile(folder.join(OWN).join("secret.json"))
}

fn config(folder: &Path) -> Result<VaultConfig> {
    let name = fs::canonicalize(folder)?;
    let name = name.file_name().unwrap_or_default().to_string_lossy();
    Ok(VaultConfig {
        state_file: folder.join(OWN).join("state.sqlite"),
        device_name: name.into_owned(),
        padding_bytes: 256,
        record_bytes: 50_000_000,
        delete_pause_count: 20,
        delete_pause_percent: 50,
    })
}

fn save(folder: &Path, server: &str) -> Result<()> {
    let settings = Settings {
        server: server.to_owned(),
    };
    write_file(
        &folder.join(OWN).join("settings.json"),
        &serde_json::to_vec(&settings)?,
    )
}

/// Opens a folder that `create` or `join` made. Returns it with the server.
fn open(folder: &Path) -> Result<(Vault, String)> {
    let settings = fs::read(folder.join(OWN).join("settings.json"))?;
    let Settings { server } = serde_json::from_slice(&settings)?;
    let vault = Vault::open(config(folder)?, connect(&server)?, secret(folder))?;
    Ok((vault.ok_or("the folder has no account")?, server))
}

/// Makes an account. When the server refuses the invite, it asks for another one
/// and tries again with the same words and keys. A user has written the words
/// down, and two accounts must never have the same ones.
pub fn create(
    folder: &Path,
    server: &str,
    invite: &str,
    words: &RecoveryWords,
    mut another: impl FnMut() -> Result<String>,
) -> Result<()> {
    save(folder, server)?;
    let mut invite = invite.to_owned();
    loop {
        let (config, transport) = (config(folder)?, connect(server)?);
        match Vault::create(config, transport, secret(folder), &invite, words) {
            Err(bellhop_sync::Error::Call(CallError::Refused(Refusal::BadInvite))) => {
                invite = another().or_else(|error| {
                    // Else the folder would count as one with an account.
                    fs::remove_file(secret(folder).0)?;
                    Err(error)
                })?;
            }
            result => return Ok(result.map(drop)?),
        }
    }
}

/// Shows a code, waits for another folder to read it, and asks for a yes.
pub fn pair(
    folder: &Path,
    show: impl FnOnce(&str),
    same: impl FnOnce(&Joiner) -> Result<bool>,
) -> Result<()> {
    let (vault, server) = open(folder)?;
    let pairing = vault.pair(&server)?;
    show(&pairing.code());
    let joiner = wait(PATIENCE, || pairing.poll())?;
    if same(&joiner)? {
        wait(PATIENCE, || pairing.confirm().map(Some))?;
    }
    Ok(())
}

pub fn join(folder: &Path, code: &str, show: impl FnOnce(&str)) -> Result<()> {
    let code = PairingCode::parse(code)?;
    save(folder, &code.server)?;
    let transport = connect(&code.server)?;
    let joining = Joining::new(config(folder)?, transport, secret(folder), code)?;
    // It stays on the screen, so once is enough.
    let mut show = Some(show);
    wait(PATIENCE, || {
        Ok(match joining.step()? {
            Step::Waiting => None,
            Step::Compare(digits) => {
                if let Some(show) = show.take() {
                    show(&digits);
                }
                None
            }
            Step::Joined(_) => Some(()),
        })
    })
}

/// How often a check may stop without a settled image until the sync gives up.
const ROUNDS: u32 = 10;

/// How long the server may give no answer until a pairing or a sync ends.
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
    let (vault, server) = open(folder)?;
    let files = Folder::open(folder)?;
    let images = FileRecords::new(Images::open(folder)?);
    let cancel = CancelToken::default();
    let store = Files {
        vault: &vault,
        carrier: &HttpCarrier::new(&server, Duration::from_secs(60)),
        cancel: &cancel,
    };
    // Without a store, the rest of the folder still syncs.
    let uploaded = images.0.upload(&store);
    let mut report = match &uploaded {
        Ok(_) => vault.sync(&[&files, &images], &cancel),
        Err(_) => vault.sync(&[&files], &cancel),
    }?;
    files.remember()?;
    let mut no_room = uploaded?;
    // Another device can have the same image. Only one of the two files stays.
    let mut in_vain = 0;
    loop {
        let checked = images.check(&store);
        // The server takes only so many requests in a minute. So what is decided
        // settles before the rest, or each run would begin with the same images.
        let is_later = |it: &_| matches!(it, bellhop_files::Error::Sync(it) if it.can_retry());
        if !checked.as_ref().map_or_else(is_later, |settled| *settled) {
            checked?;
            break;
        }
        let first = report;
        let again = || vault.sync(&[&files, &images], &cancel).map(Some);
        report = wait(PATIENCE, again)?;
        files.remember()?;
        // The check of a large image goes on at the part where it stopped, so it can
        // take a few rounds until that image settles too.
        let is_better = report.undecided.len() < first.undecided.len();
        in_vain = if is_better { 0 } else { in_vain + 1 };
        // What all of them did. What is still open is only in the last report.
        report.uploaded += first.uploaded;
        report.applied += first.applied;
        report.merged += first.merged;
        report.refused_versions += first.refused_versions;
        report.conflict_copies.extend(first.conflict_copies);
        report.kept.extend(first.kept);
        if in_vain == ROUNDS {
            checked?;
            break;
        }
    }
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

#[allow(dead_code)] // The tests of the server use the rest of this file.
fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words[..] {
        ["create", folder, server, invite] => {
            // Before the user writes down words that nobody needs.
            if secret(Path::new(folder)).load()?.is_some() {
                return Err("the folder has an account, or began to make one".into());
            }
            let words = RecoveryWords::random();
            println!("Write these words down:\n\n{}\n", *words.to_text());
            create(Path::new(folder), server, invite, &words, || {
                println!("The invite is not valid or was used. Keep the words, and type another.");
                println!("An empty line gives up:");
                let mut invite = String::new();
                io::stdin().read_line(&mut invite)?;
                match invite.trim() {
                    "" => Err("no account was made, so throw the words away".into()),
                    invite => Ok(invite.to_owned()),
                }
            })
        }
        ["pair", folder] => pair(
            Path::new(folder),
            |code| {
                println!(
                    "Run this in a second terminal. If two is a device already, name another folder:\n\n\
                     cargo run -p bellhop-sync --example folder -- join two {code}\n"
                );
            },
            |joiner| {
                println!("{:?} shows {}? [y/N]", joiner.name, joiner.digits);
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                Ok(answer.trim() == "y")
            },
        ),
        ["join", folder, code] => join(Path::new(folder), code, |digits| {
            println!("Answer y on the other side if it shows {digits}");
        }),
        ["sync", folder] => {
            println!("{:#?}", sync(Path::new(folder))?);
            Ok(())
        }
        _ => Err(
            "use: folder create <folder> <server> <invite> | pair <folder> \
                  | join <folder> <code> | sync <folder>"
                .into(),
        ),
    }
}
