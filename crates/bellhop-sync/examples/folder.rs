//! Keeps a folder of text files in sync, as an example of a collection.
//!
//! ```text
//! folder create <folder> <server> <invite>
//! folder join <folder> <other folder>
//! folder sync <folder>
//! ```
//!
//! `join` copies the keys from another folder on this computer. Pairing over
//! the network comes with the next version. **The keys lie in a plain file.**
//! An app belongs to its user's keychain and must keep them there.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use bellhop_protocol::ids::{AccountId, Bytes, DeviceId, Token};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::wire::{AddDevice, Call, NewAccount, NewDevice};
use bellhop_sync::{
    Applied, CancelToken, Collection, CollectionError, ContentHash, Direction, HttpConfig,
    HttpTransport, Keys, Merge, Plaintext, RecordName, Remote, SyncReport, Transport, Vault,
    VaultConfig,
};
use serde::{Deserialize, Serialize};

type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

/// Holds the example's own files. Names that start with a dot do not sync.
const OWN: &str = ".bellhop";

/// The files of a folder. A file's name is its path in the folder.
pub struct Folder {
    path: PathBuf,
    /// The names after the last sync. One that is gone since was deleted.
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
        write_file(
            &self.path.join(OWN).join("known.json"),
            &serde_json::to_vec(&*known)?,
        )
    }

    fn names(&self) -> Result<Vec<String>> {
        // An unmounted folder is an error, and not a folder without files.
        fs::metadata(self.path.join(OWN))?;
        let mut names = Vec::new();
        let mut folders = vec![self.path.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                let path = entry.path();
                let kind = entry.file_type()?;
                if entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                if kind.is_dir() {
                    folders.push(path);
                } else if kind.is_file() {
                    let name = path.strip_prefix(&self.path)?.to_str();
                    names.push(name.ok_or("a file name is not Unicode")?.to_owned());
                }
            }
        }
        Ok(names)
    }

    /// The name came from another device, and must not lead out of the folder.
    fn file(&self, name: &str) -> Result<PathBuf> {
        let safe = Path::new(name).components().all(|part| match part {
            Component::Normal(part) => !part.to_string_lossy().starts_with('.'),
            _ => false,
        });
        if safe && !name.is_empty() {
            Ok(self.path.join(name))
        } else {
            Err(format!("{name:?} is not a name for a file here").into())
        }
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

    fn list(&self) -> Result<Vec<(RecordName, ContentHash)>, CollectionError> {
        let mut files = Vec::new();
        for name in self.names()? {
            if let Some(content) = read_file(&self.path.join(&name))? {
                files.push((name, ContentHash::of(&content)));
            }
        }
        Ok(files)
    }

    fn deleted(&self) -> Result<Vec<RecordName>, CollectionError> {
        let there: BTreeSet<_> = self.names()?.into_iter().collect();
        let known = self.known.lock().map_err(|_| "a thread panicked")?;
        Ok(known.difference(&there).cloned().collect())
    }

    fn read(&self, name: &str) -> Result<Option<Plaintext>, CollectionError> {
        Ok(read_file(&self.file(name)?)?)
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Plaintext>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        let file = self.file(name)?;
        // Another program can still write between this look and the change. An
        // app that owns its storage does both in one transaction.
        let now = read_file(&file)?.map(|content| ContentHash::of(&content));
        if now != expected {
            return Ok(Applied::ChangedLocally);
        }
        match content {
            Some(content) => write_file(&file, content)?,
            None if now.is_some() => fs::remove_file(&file)?,
            None => {}
        }
        Ok(Applied::Applied)
    }

    fn merge(
        &self,
        name: &str,
        _base: Option<&Plaintext>,
        _local: &Plaintext,
        remote: Remote<'_>,
    ) -> Merge {
        let path = Path::new(name);
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let end = path
            .extension()
            .map(|end| format!(".{}", end.to_string_lossy()))
            .unwrap_or_default();
        let device = remote.device.replace(['/', '\\'], "-");
        let mut number = 1;
        loop {
            let more = if number == 1 {
                String::new()
            } else {
                format!(" {number}")
            };
            let copy = path.with_file_name(format!("{stem} (from {device}{more}){end}"));
            if !self.path.join(&copy).exists() {
                return Merge::KeepBoth {
                    copy: copy.to_string_lossy().into_owned(),
                };
            }
            number += 1;
        }
    }
}

/// What `create` and `join` leave for `sync`.
#[derive(Serialize, Deserialize)]
struct Settings {
    server: String,
    token: String,
    account: AccountId,
    id_key: [u8; 32],
    vault_key: [u8; 32],
}

fn connect(server: &str) -> Result<HttpTransport> {
    Ok(HttpTransport::new(HttpConfig {
        server: server.to_owned(),
        timeout: Duration::from_secs(60),
        answer_bytes: 100_000_000,
    })?)
}

fn settings(folder: &Path) -> Result<Settings> {
    let path = folder.join(OWN).join("settings.json");
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn save(folder: &Path, settings: &Settings) -> Result<()> {
    let own = folder.join(OWN);
    if own.exists() {
        return Err(format!("{} exists already", own.display()).into());
    }
    write_file(&own.join("settings.json"), &serde_json::to_vec(settings)?)
}

fn device(token: &Token) -> NewDevice {
    NewDevice {
        id: DeviceId::random(),
        token: token.hash(),
        bundle: Bytes::default(),
    }
}

pub fn create(folder: &Path, server: &str, invite: &str) -> Result<()> {
    let token = Token::random();
    let settings = Settings {
        server: server.to_owned(),
        token: token.to_text(),
        account: AccountId::random(),
        id_key: Secret::random().0,
        vault_key: Secret::random().0,
    };
    save(folder, &settings)?;
    let new = NewAccount {
        invite: invite.to_owned(),
        account: settings.account,
        devices: vec![device(&token)],
    };
    connect(server)?.send(None, &Call::CreateAccount(new))?;
    Ok(())
}

pub fn join(folder: &Path, other: &Path) -> Result<()> {
    let theirs = settings(other)?;
    let token = Token::random();
    let add = AddDevice {
        device: device(&token),
        key_epoch: 1,
    };
    let known = Token::from_text(&theirs.token).ok_or("the other folder's token is broken")?;
    connect(&theirs.server)?.send(Some(&known), &Call::AddDevice(add))?;
    save(
        folder,
        &Settings {
            token: token.to_text(),
            ..theirs
        },
    )
}

pub fn sync(folder: &Path) -> Result<SyncReport> {
    let settings = settings(folder)?;
    let keys = Keys {
        account: settings.account,
        id_key: Secret(settings.id_key),
        vault: [(1, Secret(settings.vault_key))].into(),
    };
    let config = VaultConfig {
        state_file: folder.join(OWN).join("state.sqlite"),
        device_name: folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        padding_bytes: 256,
        delete_pause_count: 20,
        delete_pause_percent: 50,
    };
    let token = Token::from_text(&settings.token).ok_or("the token is broken")?;
    let vault = Vault::open(config, connect(&settings.server)?, keys, token)?;
    let files = Folder::open(folder)?;
    let report = vault.sync(&[&files], &CancelToken::default())?;
    files.remember()?;
    Ok(report)
}

#[allow(dead_code)] // The tests of the server use the rest of this file.
fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words[..] {
        ["create", folder, server, invite] => create(Path::new(folder), server, invite),
        ["join", folder, other] => join(Path::new(folder), Path::new(other)),
        ["sync", folder] => {
            println!("{:#?}", sync(&fs::canonicalize(folder)?)?);
            Ok(())
        }
        _ => Err("use: folder create <folder> <server> <invite> \
                  | join <folder> <other folder> | sync <folder>"
            .into()),
    }
}
