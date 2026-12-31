//! The config file. Every value must be there: a server with a guessed limit
//! is a surprise for whoever runs it.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail, ensure};
use axum::http::HeaderName;
use bellhop_protocol::accept::Quota;
use bellhop_protocol::wire::Limits;
use serde::Deserialize;
use serde::de::DeserializeOwned;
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
    /// The values of each `${secret:name}`, by name.
    pub secrets_file: Option<PathBuf>,
    pub listen: SocketAddr,
    pub database_url: String,
    pub database_connections: u32,
    /// Removed devices and deleted accounts, outside the database, so that a
    /// restore cannot bring them back.
    pub removal_log: PathBuf,
    pub batch_writes: usize,
    pub batch_bytes: usize,
    pub record_bytes: usize,
    /// How much of a request that is too large the server still reads.
    pub refused_request_bytes: usize,
    pub page_rows: usize,
    pub page_bytes: usize,
    pub account_records: u64,
    pub account_bytes: u64,
    pub account_devices: usize,
    pub account_requests_per_minute: u32,
    /// Changes of the devices and keys. Each one adds a line to the removal log.
    pub account_changes_per_day: u32,
    /// For all requests together that name no known device.
    pub anonymous_requests_per_minute: u32,
    /// For those from one address.
    pub address_requests_per_minute: u32,
    /// The header in which the web server in front puts the address of a client,
    /// or `connection` without one.
    pub client_address: String,
    /// Whether the server's own log says who asks.
    pub log_clients: bool,
    pub pairing_seconds: u32,
    pub invite_days: u32,
    /// It may be missing. The server then takes no files.
    pub files: Option<FilesConfig>,
}

impl Config {
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        refuse_other_ways_in()?;
        let mut config: Self = read_toml(path)?;
        config.fill_in_secrets()?;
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
            config.account_devices > 1,
            "account_devices must be above 1, because the recovery words count too"
        );
        ensure!(
            config.database_connections > 0,
            "database_connections must be above 0"
        );
        // The recovery words can fill an account to twice its devices. Some 1,700
        // bytes are for each one, and 100 for each change of the devices.
        let devices = config.account_devices.saturating_mul(2);
        let keys = devices.saturating_mul(2000).saturating_add(10_000);
        ensure!(
            config.record_bytes >= keys
                && config.record_bytes.max(config.batch_bytes)
                    >= keys.saturating_mul(devices.saturating_add(1)),
            "the keys of {} devices need record_bytes of {keys}, and batch_bytes of {}. Raise \
             them, or lower account_devices",
            config.account_devices,
            keys.saturating_mul(devices.saturating_add(1))
        );
        ensure!(
            config.address_requests_per_minute < config.anonymous_requests_per_minute,
            "address_requests_per_minute must be below anonymous_requests_per_minute, or one \
             address can use up the requests of all"
        );
        config.address_header()?;
        if let Some(files) = &config.files {
            Files::new(files).context("[files]")?;
        }
        Ok(config)
    }

    /// Puts each secret where its `${secret:name}` is. A name without a secret is
    /// an error, and a secret without a place too.
    fn fill_in_secrets(&mut self) -> anyhow::Result<()> {
        let secrets: BTreeMap<String, String> = match &self.secrets_file {
            Some(path) => read_toml(path)?,
            None => BTreeMap::new(),
        };
        let mut places = vec![("database_url", &mut self.database_url)];
        if let Some(files) = &mut self.files {
            places.extend([
                ("endpoint", &mut files.endpoint),
                ("region", &mut files.region),
                ("bucket", &mut files.bucket),
                ("access_key", &mut files.access_key),
                ("secret_key", &mut files.secret_key),
            ]);
        }
        let mut unused: Vec<_> = secrets.keys().collect();
        for (place, value) in places {
            if !value.contains("${secret:") {
                continue;
            }
            let name = value
                .strip_prefix("${secret:")
                .and_then(|it| it.strip_suffix('}'))
                .filter(|name| !name.contains('}'))
                .with_context(|| format!("{place}: `${{secret:…}}` has to be the whole value"))?;
            let secret = secrets.get(name).with_context(|| {
                format!("{place}: there is no `secrets_file` with a line `{name} = \"…\"`")
            })?;
            unused.retain(|it| *it != name);
            value.clone_from(secret);
        }
        match unused.first() {
            Some(name) => bail!("nothing in the config uses `{name}` of the secrets file"),
            None => Ok(()),
        }
    }

    pub fn address_header(&self) -> anyhow::Result<Option<HeaderName>> {
        match self.client_address.as_str() {
            "connection" => Ok(None),
            name => Ok(Some(name.parse().context(
                "client_address is not `connection` and not the name of a header",
            )?)),
        }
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

/// The library takes what `database_url` leaves out from variables such as
/// `PGHOST`, and `PGHOSTADDR` counts even before it. All of Postgres' variables
/// start the same way, so this needs no list that an update makes wrong.
fn refuse_other_ways_in() -> anyhow::Result<()> {
    let names = std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned());
    match names.filter(|name| name.starts_with("PG")).min() {
        Some(name) => {
            bail!(
                "the variable {name} is set. Unset it, because only `database_url` may choose the database"
            )
        }
        None => Ok(()),
    }
}

fn read_toml<T: DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    toml::from_str(&text)
        .map_err(|error| without_values(&error, &text))
        .with_context(|| format!("{} is not valid", path.display()))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Else an account could grow until no device can be added, removed or
    /// recovered, because one request has the keys for all of them. And one address
    /// could use up the requests of all strangers.
    #[test]
    fn a_config_has_limits_that_fit_together() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("bellhop.toml");
        let example = include_str!("../bellhop.example.toml");
        let strangers = "anonymous_requests_per_minute = ";
        for (from, to, names) in [
            (
                "record_bytes = 2_000_000",
                "record_bytes = 80_000",
                "lower account_devices",
            ),
            ("account_devices = 20", "account_devices = 1", "above 1"),
            (
                "account_devices = 20",
                "account_devices = 30",
                "lower account_devices",
            ),
            (
                &format!("{strangers}6_000"),
                &format!("{strangers}600"),
                "one address",
            ),
        ] {
            assert!(example.contains(from));
            std::fs::write(&file, example.replace(from, to)).unwrap();
            let error = Config::read(&file).err().unwrap().to_string();
            assert!(error.contains(names), "{error}");
        }
    }
}
