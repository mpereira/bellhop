//! The config file. Every value must be there: a server with a guessed limit
//! is a surprise for whoever runs it.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};
use bellhop_protocol::accept::Quota;
use bellhop_protocol::wire::Limits;
use serde::Deserialize;

use crate::files::{Files, FilesConfig};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub database_url: String,
    pub database_connections: u32,
    /// Removed devices and deleted accounts, outside the database, so that a
    /// restore cannot bring them back.
    pub removal_log: PathBuf,
    pub batch_writes: usize,
    pub batch_bytes: usize,
    pub record_bytes: usize,
    pub page_rows: usize,
    pub page_bytes: usize,
    pub account_records: u64,
    pub account_bytes: u64,
    pub account_devices: usize,
    pub account_requests_per_minute: u32,
    /// For all requests together that name no known device.
    pub anonymous_requests_per_minute: u32,
    pub pairing_seconds: u32,
    pub invite_days: u32,
    /// The only part that may be missing. The server then takes no files.
    pub files: Option<FilesConfig>,
}

impl Config {
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let config: Self =
            toml::from_str(&text).with_context(|| format!("{} is not valid", path.display()))?;
        let counts = [
            config.batch_writes,
            config.batch_bytes,
            config.record_bytes,
            config.page_rows,
            config.page_bytes,
        ];
        ensure!(counts.iter().all(|n| *n > 0), "every limit must be above 0");
        ensure!(
            config.database_connections > 0,
            "database_connections must be above 0"
        );
        if let Some(files) = &config.files {
            Files::new(files).context("[files]")?;
        }
        Ok(config)
    }

    #[must_use]
    pub fn limits(&self) -> Limits {
        Limits {
            batch_writes: self.batch_writes,
            batch_bytes: self.batch_bytes,
            record_bytes: self.record_bytes,
        }
    }

    #[must_use]
    pub fn quota(&self) -> Quota {
        Quota {
            records: self.account_records,
            bytes: self.account_bytes,
        }
    }

    /// The largest body: a full batch in base64, with the ids of its writes.
    #[must_use]
    pub fn body_bytes(&self) -> usize {
        self.batch_bytes.max(self.record_bytes) / 3 * 4 + self.batch_writes * 1024 + 65_536
    }
}
