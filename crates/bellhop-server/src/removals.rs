//! The log of removed devices, deleted accounts and raised epochs.
//!
//! It lives on the server's own disk. A backup of the database does not know
//! about later removals, and `bellhop-server restored` applies them from here.

use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use bellhop_protocol::ids::{AccountId, TokenHash};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Removal {
    Device(TokenHash),
    Account(AccountId),
    /// The account's devices have a key with this number. No other key may get
    /// it after a restore, and nothing may be written under an older one.
    Epoch {
        account: AccountId,
        key_epoch: u32,
    },
}

/// More than the longest line.
const TAIL: u64 = 1000;

/// Appends the lines and waits until they are on the disk. It makes no new log:
/// that one would look whole and not have what the lost one had.
pub fn append(path: &Path, lines: &str) -> io::Result<()> {
    let mut file = (OpenOptions::new().read(true).append(true)).open(path)?;
    // Another process or thread could take a line that is not complete yet for
    // a broken one. The lock ends with the file.
    file.lock()?;
    let start = file.metadata()?.len().saturating_sub(TAIL);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    let whole = finished(&tail);
    file.set_len(start + whole as u64)?;
    if whole > 0 && tail[whole - 1] != b'\n' {
        file.write_all(b"\n")?;
    }
    file.write_all(lines.as_bytes())?;
    file.sync_all()
}

/// The length without a last line that a crash or a full disk broke off. The
/// database still has that one, and nobody was told about it.
fn finished(log: &[u8]) -> usize {
    let last = log.iter().rposition(|byte| *byte == b'\n');
    let last = last.map_or(0, |end| end + 1);
    match serde_json::from_slice::<Removal>(&log[last..]) {
        Ok(_) => log.len(),
        Err(_) => last,
    }
}

pub fn read(path: &Path) -> io::Result<Vec<Removal>> {
    let log = std::fs::read_to_string(path)?;
    log[..finished(log.as_bytes())]
        .lines()
        .map(|line| serde_json::from_str(line).map_err(io::Error::from))
        .collect()
}
