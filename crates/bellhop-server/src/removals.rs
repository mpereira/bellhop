//! The log of removed devices, deleted accounts and raised epochs.
//!
//! It lives on the server's own disk. A backup of the database does not know
//! about later removals, and `bellhop-server restored` applies them from here.

use std::fs::OpenOptions;
use std::io::{self, Write};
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

/// Appends the entries and waits until they are on the disk.
pub fn append(path: &Path, removals: &[Removal]) -> io::Result<()> {
    let mut lines = String::new();
    for removal in removals {
        lines += &serde_json::to_string(removal)?;
        lines.push('\n');
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(lines.as_bytes())?;
    file.sync_all()
}

pub fn read(path: &Path) -> io::Result<Vec<Removal>> {
    std::fs::read_to_string(path)?
        .lines()
        .map(|line| serde_json::from_str(line).map_err(io::Error::from))
        .collect()
}
