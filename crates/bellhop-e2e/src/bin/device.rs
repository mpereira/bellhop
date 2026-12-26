//! One device: the example app of the library, in a process of its own. It does
//! one command and ends, and a line of its output starts with what it is.
//!
//! ```text
//! device <folder> create <server> <invite>
//! device <folder> pair
//! device <folder> join <code>
//! device <folder> sync
//! device <folder> devices
//! device <folder> remove <name>
//! device <folder> new-words
//! device <folder> recover <server> <words> [<name of a device to keep>...]
//! ```

#[allow(dead_code)] // Only its `main` is not used.
#[path = "../../../bellhop-sync/examples/folder.rs"]
mod folder;

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use bellhop_sync::{
    Account, Config, HttpConfig, HttpTransport, Recovery, RecoveryWords, SecretStore,
    SecretStoreError, SyncReport,
};
use serde_json::{Value, json};

type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            println!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[&str]) -> Result<()> {
    let [folder, arguments @ ..] = arguments else {
        return Err("the first argument is the device's folder".into());
    };
    let folder = Path::new(folder);
    match arguments {
        ["create", server, invite] => {
            let words = RecoveryWords::random();
            println!("words: {}", *words.to_text());
            folder::create(folder, server, invite, &words, || {
                Err("no other invite".into())
            })
        }
        ["pair"] => folder::pair(
            folder,
            |code| println!("code: {code}"),
            |joiner| {
                println!("asks: {}", joiner.digits);
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                Ok(answer.trim() == "yes")
            },
        ),
        ["join", code] => folder::join(folder, code, |digits| println!("digits: {digits}")),
        ["sync"] => {
            println!("report: {}", in_json(&folder::sync(folder)?));
            Ok(())
        }
        ["devices"] => {
            let names = open(folder)?.devices().into_iter().map(|it| it.name);
            println!("devices: {}", names.collect::<Vec<_>>().join(" "));
            Ok(())
        }
        ["remove", name] => {
            let account = open(folder)?;
            let mut devices = account.devices().into_iter();
            let device = devices.find(|device| device.name == *name);
            Ok(account.remove_device(device.ok_or("no device has this name")?.id)?)
        }
        ["new-words"] => {
            let account = open(folder)?;
            let new = account.new_words();
            let text = new.words().to_text();
            let words: Vec<_> = text.split(' ').collect();
            account.replace_words(&new, &new.asked().map(|at| words[at - 1]))?;
            println!("words: {}", *text);
            Ok(())
        }
        ["recover", server, words, kept @ ..] => {
            let settings = json!({ "server": server }).to_string();
            fs::create_dir_all(own(folder, ""))?;
            fs::write(own(folder, "settings.json"), settings)?;
            let words = RecoveryWords::parse(words)?;
            let recovery = Recovery::look(connect(server)?, &words)?;
            let kept = (recovery.devices().iter()).filter(|d| kept.contains(&&*d.name));
            let kept: Vec<_> = kept.map(|device| device.id).collect();
            recovery.finish(config(folder), secret(folder), &kept)?;
            Ok(())
        }
        _ => Err("no such command".into()),
    }
}

fn in_json(report: &SyncReport) -> Value {
    json!({
        "uploaded": report.uploaded,
        "applied": report.applied,
        "merged": report.merged,
        "copies": report.conflict_copies,
        "kept": report.kept,
        "paused": report.paused.len(),
        "waiting": report.waiting,
        "failed": report.failed,
        "no_room": report.no_room,
        "no_file": report.no_file,
        "refused_versions": report.refused_versions,
        "unfinished": report.unfinished,
    })
}

// What the example lacks: recovery and the list of devices. These open the files
// that it made, so the names and the settings are the example's.

fn own(folder: &Path, file: &str) -> PathBuf {
    folder.join(".bellhop").join(file)
}

struct Secret(PathBuf);

impl SecretStore for Secret {
    fn load(&self) -> Result<Option<Vec<u8>>, SecretStoreError> {
        Ok(self.0.exists().then(|| fs::read(&self.0)).transpose()?)
    }

    fn save(&self, secret: &[u8]) -> Result<(), SecretStoreError> {
        let new = self.0.with_extension("new");
        fs::write(&new, secret)?;
        Ok(fs::rename(new, &self.0)?)
    }

    fn delete(&self) -> Result<(), SecretStoreError> {
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

fn secret(folder: &Path) -> Secret {
    Secret(own(folder, "secret.json"))
}

fn config(folder: &Path) -> Config {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    Config {
        state_file: own(folder, "state.sqlite"),
        device_name: name.into_owned(),
        padding_bytes: 256,
        // Far above the server's limit in each scenario, so that one decides.
        record_bytes: 50_000_000,
        delete_pause_count: 20,
        delete_pause_percent: 50,
    }
}

fn connect(server: &str) -> Result<HttpTransport> {
    Ok(HttpTransport::new(HttpConfig {
        server: server.to_owned(),
        timeout: Duration::from_secs(60),
        answer_bytes: 100_000_000,
    })?)
}

fn open(folder: &Path) -> Result<Account> {
    let settings: Value = serde_json::from_slice(&fs::read(own(folder, "settings.json"))?)?;
    let server = settings["server"].as_str().ok_or("no server is set")?;
    let account = Account::open(config(folder), connect(server)?, secret(folder))?;
    Ok(account.ok_or("the folder has no account")?)
}
