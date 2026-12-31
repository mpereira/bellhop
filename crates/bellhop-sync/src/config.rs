//! What an app decides about sync.

use std::path::PathBuf;
use std::time::Duration;

use crate::devices::tidy;
use crate::error::Error;

/// Start with [`Config::new`], and set what your app needs otherwise:
///
/// ```
/// use bellhop_sync::Config;
///
/// let config = Config {
///     device_name: "Kitchen tablet".into(),
///     ..Config::new("https://sync.example.com", "data/sync")
/// };
/// ```
#[derive(Clone, Debug)]
pub struct Config {
    /// The address for [`Bellhop::create_account`](crate::Bellhop::create_account) and
    /// [`Bellhop::start_recovery`](crate::Bellhop::start_recovery), such as
    /// `https://sync.example.com`. A pairing code brings its own.
    pub server: String,
    /// A folder of its own, in the app's data folder. Bellhop makes it, and makes and
    /// deletes the state file in it. With [`Bellhop::kv`](crate::Bellhop::kv)
    /// it also has `data.db`, **your user's only copy** of these records. So put the folder
    /// into the app's backup, and never into a folder for caches.
    pub data_dir: PathBuf,
    /// The first name of this device, such as "iPhone". After that,
    /// [`Account::rename_device`](crate::Account::rename_device) changes it. The other
    /// devices show it, also next to what this one wrote.
    pub device_name: String,
    /// For one request with its answer.
    pub request_timeout: Duration,
    /// Larger answers are an error. The device asks for pages of changes that fit.
    pub max_answer_bytes: u64,
    /// Sizes are rounded up to a multiple of this before the encryption.
    pub padding_bytes: usize,
    /// The largest encrypted record that this device takes from the server or
    /// makes. A server that lies can name any limit, so the app has its own. For what
    /// the device sends, the smaller one counts.
    pub max_record_bytes: usize,
    /// A sync that would delete more records than this asks first.
    pub delete_pause_count: usize,
    /// A sync that would delete more than this part of a collection asks first.
    pub delete_pause_percent: u8,
    /// How long [`Bellhop::start_sync`](crate::Bellhop::start_sync) waits after an
    /// edit, so that several edits go together.
    pub edit_delay: Duration,
    /// How often it looks for changes of other devices while your user is at the app.
    pub foreground_interval: Duration,
    /// The same while your user is not there, and after an error.
    pub background_interval: Duration,
}

impl Config {
    /// Values that fit the example config of the server. They are the only ones that
    /// the library has, and `docs/app.md` says what each one does.
    ///
    /// The server can stay empty when your user types it: see
    /// [`Bellhop::create_account_at`](crate::Bellhop::create_account_at).
    #[must_use]
    pub fn new(server: &str, folder: impl Into<PathBuf>) -> Self {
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
            data_dir: folder.into(),
            device_name: device_name.into(),
            request_timeout: Duration::from_secs(60),
            max_answer_bytes: 24_000_000,
            padding_bytes: 256,
            max_record_bytes: 8_000_000,
            delete_pause_count: 20,
            delete_pause_percent: 50,
            edit_delay: Duration::from_secs(2),
            foreground_interval: Duration::from_secs(5),
            background_interval: Duration::from_mins(1),
        }
    }

    pub(crate) fn state_file(&self) -> PathBuf {
        self.data_dir.join("state.db")
    }

    pub(crate) fn data_file(&self) -> PathBuf {
        self.data_dir.join("data.db")
    }

    /// What the rows of a page may take, so that the page fits: JSON makes four bytes of
    /// three, and has a little around the rows. [`Config::check`] leaves room for the
    /// largest record.
    pub(crate) fn page_bytes(&self) -> u64 {
        self.max_answer_bytes.saturating_sub(1000) / 4 * 3
    }

    /// Finds values that could never work together, before anything depends on them.
    pub(crate) fn check(&self) -> Result<(), Error> {
        // What a record has beside its name, its content and that of the device, and what
        // is around it: the layout, the nonce and the tag.
        const SMALLEST: usize = 42;
        const AROUND: usize = 41;
        let device = tidy(&self.device_name).map_or(0, |name| name.len());
        let padded = (SMALLEST + device).checked_next_multiple_of(self.padding_bytes.max(1));
        let record = padded.and_then(|padded| padded.checked_add(AROUND));
        // An answer is JSON, where three bytes take four. That of a pairing has two
        // messages, each as large as a record.
        let answer = usize::try_from(self.max_answer_bytes / 4 * 3).unwrap_or(usize::MAX);
        let pairing = self.max_record_bytes.saturating_mul(2).saturating_add(1500);
        let wrong = if device == 0 {
            "device_name is empty"
        } else if self.padding_bytes == 0 {
            "padding_bytes is 0"
        } else if record.is_none_or(|record| record > self.max_record_bytes) {
            "max_record_bytes has no room for a record with its padding"
        } else if pairing > answer {
            "max_answer_bytes has no room for a pairing with two times max_record_bytes"
        } else if self.delete_pause_percent > 100 {
            "delete_pause_percent is above 100"
        } else if self
            .foreground_interval
            .min(self.background_interval)
            .is_zero()
        {
            "foreground_interval or background_interval is 0"
        } else {
            return Ok(());
        };
        Err(Error::Config(wrong))
    }
}

#[cfg(test)]
mod tests {
    use bellhop_protocol::wire::ROW;

    use super::*;

    /// Or the server would leave out a record that this device takes.
    #[test]
    fn a_page_has_room_for_the_largest_record() {
        for record_bytes in [100, 1000, 8_000_000] {
            let mut config = Config {
                device_name: "Me".into(),
                padding_bytes: 1,
                max_record_bytes: record_bytes,
                max_answer_bytes: 0,
                ..Config::new("", "")
            };
            while config.check().is_err() {
                config.max_answer_bytes += 100;
            }
            let page = config.page_bytes();
            assert!(page >= record_bytes as u64 + ROW, "{page}");
        }
    }
}
