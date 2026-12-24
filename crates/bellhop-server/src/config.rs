//! The config file. Every value must be there: a server with a guessed limit
//! is a surprise for whoever runs it.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, ensure};
use bellhop_protocol::accept::Quota;
use bellhop_protocol::wire::Limits;
use serde::Deserialize;
use sqlx::postgres::PgConnectOptions;

use crate::files::{Files, FilesConfig};

/// What may follow the `?` of `database_url`, in the words of Postgres.
const PARAMETERS: [&str; 12] = [
    "application_name",
    "dbname",
    "host",
    "hostaddr",
    "options",
    "password",
    "port",
    "sslcert",
    "sslkey",
    "sslmode",
    "sslrootcert",
    "user",
];

/// It holds secrets, so it has no `Debug`.
#[derive(Clone, Deserialize)]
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
        let config: Self = toml::from_str(&text)
            .map_err(|error| without_values(&error, &text))
            .with_context(|| format!("{} is not valid", path.display()))?;
        check_address(&config.database_url)?;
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

/// The library's own errors and warnings quote the address. So only what it
/// knows gets that far, and its errors stay here.
fn check_address(url: &str) -> anyhow::Result<()> {
    let (_, parameters) = url.split_once('?').unwrap_or_default();
    let mut names = parameters
        .split('&')
        .filter(|it| !it.is_empty())
        .map(|it| it.split('=').next().unwrap_or(it));
    let known = names.all(|name| PARAMETERS.contains(&name));
    ensure!(
        known && !url.contains('#') && url.parse::<PgConnectOptions>().is_ok(),
        "database_url is not the address of a database. In the password, write / as %2F, \
         ? as %3F and # as %23. After a ?, it can have {}",
        PARAMETERS.join(", ")
    );
    Ok(())
}

/// What is wrong, and where. The error itself quotes the line, and a password can
/// be in it.
fn without_values(error: &toml::de::Error, text: &str) -> anyhow::Error {
    let start = error.span().map_or(0, |span| span.start);
    let line = text[..start].matches('\n').count() + 1;
    match error.message() {
        missing if missing.starts_with("missing field") => anyhow!("{missing}"),
        unknown if unknown.starts_with("unknown field") => anyhow!("line {line}: {unknown}"),
        _ => anyhow!("line {line} is not `name = value`, or has a value of the wrong kind"),
    }
}
