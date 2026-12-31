//! The log of deleted accounts, and of removed devices with the new epoch.
//!
//! It lives on the server's own disk. A backup of the database does not know
//! about later removals, and `bellhop-server restored` applies them from here.
//! The server also sees from here that its database was restored.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, chown};
use std::path::{Path, PathBuf};

use anyhow::Context;
use bellhop_protocol::ids::{AccountId, TokenHash};
use bellhop_protocol::wire::NewDevice;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Removal {
    Account(AccountId),
    /// These devices are about to go, and the account gets the key of this epoch.
    /// The entry for that comes when the database has done it, and a crash can
    /// come first.
    Asked {
        account: AccountId,
        key_epoch: u32,
        gone: Vec<TokenHash>,
    },
    /// The account's devices have the key of this epoch. No other key may get
    /// it after a restore, and nothing may be written under an older one.
    ///
    /// It is one line with the devices that are gone and with the recovery words
    /// that have this key. A backup from before the words were replaced has only
    /// the old ones, and must not lose those without getting the new ones.
    Epoch {
        account: AccountId,
        key_epoch: u32,
        gone: Vec<TokenHash>,
        words: Vec<NewDevice>,
    },
}

impl Removal {
    pub fn line(&self) -> io::Result<String> {
        Ok(serde_json::to_string(self)? + "\n")
    }
}

/// Appends the lines and waits until they are on the disk. It makes no new log:
/// that one would look whole and not have what the lost one had.
pub fn append(path: &Path, lines: &str) -> io::Result<()> {
    let mut file = lock(path)?;
    mend_last_line(&mut file, path)?;
    file.write_all(lines.as_bytes())?;
    file.sync_all()
}

/// The server can have stopped while it wrote the last line. A whole one gets its end, and any
/// other one goes.
fn mend_last_line(file: &mut File, path: &Path) -> io::Result<()> {
    let mut last = *b"\n";
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
    }
    if last != *b"\n" {
        let mut log = BufReader::new(File::open(path)?);
        let (mut start, mut line) = (0, Vec::new());
        while log.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
            start += line.len() as u64;
            line.clear();
        }
        if parse(&line)?.is_some() {
            file.write_all(b"\n")?;
        } else {
            file.set_len(start)?;
        }
    }
    Ok(())
}

/// Opens the log for one writer. Another process or thread could take a line that
/// is not complete yet for a broken one. The lock ends with the file.
fn lock(path: &Path) -> io::Result<File> {
    loop {
        let file = (OpenOptions::new().read(true).append(true)).open(path)?;
        file.lock()?;
        // `compact` can have put another file there since.
        if file.metadata()?.ino() == fs::metadata(path)?.ino() {
            return Ok(file);
        }
    }
}

/// Makes the log smaller, without anything that a restore has no use for: words
/// that are not the newest, and the devices of deleted accounts.
pub fn compact(path: &Path) -> io::Result<()> {
    // The file itself, and not a link to it.
    let path = path.canonicalize()?;
    let old = lock(&path)?;
    let mut removals = read(&path)?;
    let deleted = removals.iter().filter_map(|removal| match removal {
        Removal::Account(account) => Some(*account),
        _ => None,
    });
    let deleted: HashSet<_> = deleted.collect();
    removals.retain(|it| match it {
        Removal::Asked { account, .. } | Removal::Epoch { account, .. } => {
            !deleted.contains(account)
        }
        Removal::Account(_) => true,
    });
    let lines = removals.iter().map(Removal::line);
    replace(&path, &lines.collect::<io::Result<String>>()?, &old)?;
    File::open(path.parent().unwrap_or(&path))?.sync_all()
}

/// Puts another file in the place of this one, or none. A crash or a full disk
/// leaves the old one. `serve` must be able to write it, also when somebody else
/// runs `purge`, so it gets the owner of the log.
fn replace(path: &Path, text: &str, log: &File) -> io::Result<()> {
    let beside = beside(path, ".new");
    let write = || {
        let mut new = File::create(&beside)?;
        let was = log.metadata()?;
        new.set_permissions(was.permissions())?;
        chown(&beside, Some(was.uid()), Some(was.gid()))?;
        new.write_all(text.as_bytes())?;
        new.sync_all()?;
        fs::rename(&beside, path)
    };
    // On a full disk, a half of it would take the room that the next line needs.
    write().inspect_err(|_| drop(fs::remove_file(&beside)))
}

fn beside(path: &Path, end: &str) -> PathBuf {
    let mut beside = path.as_os_str().to_owned();
    beside.push(end);
    beside.into()
}

/// The last mark, from a file next to the log. The database has had it, so one
/// with a lower mark comes from a backup.
pub fn mark(log: &Path) -> anyhow::Result<i64> {
    let path = beside(log, ".mark");
    let read = match fs::read_to_string(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        read => read.map_err(anyhow::Error::from),
    };
    read.and_then(|mark| Ok(mark.trim_end().parse()?))
        .with_context(|| format!("cannot read {}", path.display()))
}

pub fn set_mark(log: &Path, number: i64) -> anyhow::Result<()> {
    let path = beside(log, ".mark");
    // `serve` and `purge` can start together.
    let alone = lock(log)?;
    let number = number.max(mark(log)?);
    replace(&path, &format!("{number}\n"), &alone)
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Reads a line, or nothing from a last one that a crash or a full disk broke
/// off. The database still has that one, and nobody was told about it.
fn parse(line: &[u8]) -> io::Result<Option<Removal>> {
    match serde_json::from_slice(line) {
        Err(_) if !line.ends_with(b"\n") => Ok(None),
        removal => Ok(Some(removal?)),
    }
}

/// Reads all entries, but the recovery words only from the newest one of each
/// account. The earlier ones are not in use any more, and there can be many.
/// Entries that waited for the log together can be there in any order. The devices
/// that somebody asked to remove are left out once the account has had a change
/// with that number. It has removed them, or they have stayed after all.
pub fn read(path: &Path) -> io::Result<Vec<Removal>> {
    let mut log = BufReader::new(File::open(path)?);
    let mut removals = Vec::new();
    let mut newest: HashMap<_, (u32, usize)> = HashMap::new();
    let mut line = Vec::new();
    while log.read_until(b'\n', &mut line)? > 0 {
        let Some(mut removal) = parse(&line)? else {
            break;
        };
        line.clear();
        if let Removal::Epoch {
            account,
            key_epoch,
            words,
            ..
        } = &mut removal
        {
            let this = (*key_epoch, removals.len());
            let best = newest.entry(*account).or_insert(this);
            if this.0 < best.0 {
                words.clear();
            } else if this != *best {
                if let Removal::Epoch { words, .. } = &mut removals[best.1] {
                    words.clear();
                }
                *best = this;
            }
        }
        removals.push(removal);
    }
    removals.retain(|removal| match removal {
        Removal::Asked {
            account, key_epoch, ..
        } => newest.get(account).is_none_or(|it| it.0 < *key_epoch),
        _ => true,
    });
    Ok(removals)
}

#[cfg(test)]
mod tests {
    use bellhop_protocol::ids::{Bytes, DeviceId};

    use super::*;

    /// Else none of them would start again.
    #[test]
    fn programs_that_start_together_leave_the_highest_mark() {
        let folder = tempfile::tempdir().unwrap();
        let log = &folder.path().join("removals");
        File::create(log).unwrap();
        std::thread::scope(|scope| {
            for first in 1..=4 {
                scope.spawn(move || {
                    for step in 0..25 {
                        set_mark(log, first + 4 * step).unwrap();
                    }
                });
            }
        });
        assert_eq!(mark(log).unwrap(), 100);
    }

    /// Else a restore could need more memory than the server has, or bring back
    /// words that were replaced.
    #[test]
    fn only_the_newest_words_of_an_account_come_back() {
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("removals");
        let (a, b) = (AccountId::random(), AccountId::random());
        let epoch = |account, key_epoch, words: usize| Removal::Epoch {
            account,
            key_epoch,
            gone: Vec::new(),
            words: vec![
                NewDevice {
                    id: DeviceId([1; 16]),
                    token: TokenHash([2; 32]),
                    recovery: true,
                    bundle: Bytes(vec![3; 9]),
                };
                words
            ],
        };
        let entries = [(a, 1), (b, 1), (a, 3), (a, 3), (a, 2)].map(|(id, at)| epoch(id, at, 1));
        let lines = entries.map(|one| serde_json::to_string(&one).unwrap() + "\n");
        std::fs::write(&log, lines.concat()).unwrap();
        let newest = [(a, 1, 0), (b, 1, 1), (a, 3, 0), (a, 3, 1), (a, 2, 0)];
        let newest = newest.map(|(id, at, words)| epoch(id, at, words));
        assert_eq!(read(&log).unwrap(), newest);
    }
}
