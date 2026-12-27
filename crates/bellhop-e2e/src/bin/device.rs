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

use std::cell::OnceCell;
use std::error::Error;
use std::io;
use std::path::Path;
use std::process::ExitCode;

use bellhop_sync::{RecoveryWords, SyncReport};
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
        ["devices"] => folder::devices(folder, |devices, _| {
            let names: Vec<_> = devices.iter().map(|device| &*device.name).collect();
            println!("devices: {}", names.join(" "));
        }),
        ["remove", name] => folder::remove(folder, name),
        ["new-words"] => {
            let words = OnceCell::new();
            folder::new_words(
                folder,
                |shown| words.set(shown.to_owned()).expect("they come once"),
                |at| {
                    let words = words.get().and_then(|words| words.split(' ').nth(at - 1));
                    Ok(words.ok_or("no words yet")?.to_owned())
                },
            )?;
            println!("words: {}", words.get().ok_or("no words yet")?);
            Ok(())
        }
        ["recover", server, words, kept @ ..] => {
            folder::recover(folder, server, &RecoveryWords::parse(words)?, |devices| {
                let kept = devices.iter().filter(|it| kept.contains(&&*it.name));
                Ok(kept.map(|device| device.id).collect())
            })?;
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
        "too_large": report.too_large,
        "unfinished": report.unfinished,
    })
}
