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

use bellhop_sync::{RecordId, RecoveryWords, SyncReport};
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

/// What a user types who has the words on paper.
fn word(words: &str, at: usize) -> Result<String> {
    Ok(words
        .split(' ')
        .nth(at - 1)
        .ok_or("too few words")?
        .to_owned())
}

fn run(arguments: &[&str]) -> Result<()> {
    let [folder, arguments @ ..] = arguments else {
        return Err("the first argument is the device's folder".into());
    };
    let folder = Path::new(folder);
    match arguments {
        ["create", server, invite] => {
            let words = OnceCell::new();
            folder::create(
                folder,
                server,
                invite,
                |shown| {
                    let text = shown.to_text().to_string();
                    println!("words: {text}");
                    words.set(text).expect("they come once");
                },
                |at| word(words.get().ok_or("no words yet")?, at),
                || Err("no other invite".into()),
            )
        }
        ["pair"] => folder::pair(
            folder,
            |code| println!("code: {code}"),
            |joiner| {
                println!("asks: {}", joiner.digits());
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
                |shown| {
                    words
                        .set(shown.to_text().to_string())
                        .expect("they come once")
                },
                |at| word(words.get().ok_or("no words yet")?, at),
                || {},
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
    let names = |it: &[RecordId]| it.iter().map(|it| it.name.clone()).collect::<Vec<_>>();
    let (no_file, failed): (Vec<_>, Vec<_>) = (report.failed.iter())
        .map(|it| (&*it.record.name, &*it.reason))
        .partition(|it| it.1 == "the server does not have this file");
    json!({
        "uploaded": report.uploaded,
        "applied": report.applied,
        "merged": report.merged,
        "copies": names(&report.conflict_copies),
        "kept": names(&report.kept),
        "paused": report.paused.len(),
        "waiting": report.waiting,
        "failed": failed,
        "no_room": names(&report.no_room),
        "no_file": no_file,
        "refused_versions": report.refused_versions,
        "too_large": report.too_large,
        "unfinished": report.unfinished,
    })
}
