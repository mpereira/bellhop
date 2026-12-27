//! What an app decides about sync.

use std::path::PathBuf;
use std::time::Duration;

use crate::account::Error;

/// Start with [`Config::standard`], and set what your app needs otherwise:
///
/// ```
/// use bellhop_sync::Config;
///
/// let config = Config {
///     device_name: "Kitchen tablet".into(),
///     ..Config::standard("https://sync.example.com", "data/sync")
/// };
/// ```
#[derive(Clone, Debug)]
pub struct Config {
    /// The address for [`Bellhop::create`](crate::Bellhop::create) and
    /// [`Bellhop::recover`](crate::Bellhop::recover), such as
    /// `https://sync.example.com`. A pairing code brings its own.
    pub server: String,
    /// A folder of its own, in the app's data folder. Bellhop makes it, and makes and
    /// deletes the state file in it.
    pub folder: PathBuf,
    /// The first name of this device, such as "iPhone". After that,
    /// [`Account::rename_device`](crate::Account::rename_device) changes it. The other
    /// devices show it, also next to what this one wrote.
    pub device_name: String,
    /// For one request with its answer.
    pub request_timeout: Duration,
    /// Larger answers are an error. A page of changes must fit.
    pub answer_bytes: u64,
    /// Sizes are rounded up to a multiple of this before the encryption.
    pub padding_bytes: usize,
    /// The largest encrypted record that this device takes from the server or
    /// makes. A server that lies can name any limit, so the app has its own. All
    /// devices of an account need the same one.
    pub record_bytes: usize,
    /// A sync that would delete more records than this asks first.
    pub delete_pause_count: usize,
    /// A sync that would delete more than this part of a collection asks first.
    pub delete_pause_percent: u8,
}

impl Config {
    /// Values that fit the example config of the server. They are the only ones that
    /// the library has, and `docs/app.md` says what each one does.
    ///
    /// The server can stay empty when your user types it: see
    /// [`Bellhop::create_at`](crate::Bellhop::create_at).
    #[must_use]
    pub fn standard(server: &str, folder: impl Into<PathBuf>) -> Self {
        let device_name = match std::env::consts::OS {
            "macos" => "Mac",
            "ios" => "iPhone or iPad",
            "android" => "Android device",
            "windows" => "Windows PC",
            "linux" => "Linux computer",
            _ => "Device",
        };
        Self {
            server: server.into(),
            folder: folder.into(),
            device_name: device_name.into(),
            request_timeout: Duration::from_secs(60),
            answer_bytes: 20_000_000,
            padding_bytes: 256,
            record_bytes: 2_000_000,
            delete_pause_count: 20,
            delete_pause_percent: 50,
        }
    }

    pub(crate) fn state_file(&self) -> PathBuf {
        self.folder.join("state.db")
    }

    /// Finds values that could never work together, before anything depends on them.
    pub(crate) fn check(&self) -> Result<(), Error> {
        // The layout, the nonce and the tag of an encrypted record.
        const AROUND: usize = 41;
        // An answer is JSON, where three bytes take four. That of a pairing has two
        // messages, each as large as a record.
        let answer = usize::try_from(self.answer_bytes / 4 * 3).unwrap_or(usize::MAX);
        let pairing = self.record_bytes.saturating_mul(2).saturating_add(1 << 16);
        let wrong = if self.padding_bytes == 0 {
            "padding_bytes is 0"
        } else if self.padding_bytes.saturating_add(AROUND) > self.record_bytes {
            "record_bytes has no room for a record of padding_bytes"
        } else if pairing > answer {
            "answer_bytes has no room for a pairing with two times record_bytes"
        } else if self.delete_pause_percent > 100 {
            "delete_pause_percent is above 100"
        } else {
            return Ok(());
        };
        Err(Error::Config(wrong))
    }
}
