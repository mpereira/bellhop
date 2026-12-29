//! One value for the window of an app.

use std::sync::Arc;
use std::time::{Instant, SystemTime};

use crate::devices::RecoveryWordsStatus;
use crate::engine::SyncReport;
use crate::error::ErrorAction;

/// What sync does on this device, from [`Bellhop::status`](crate::Bellhop::status).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Status {
    pub state: SyncState,
    /// When the last sync began that came to its end. An edit since then has not gone out, so
    /// show it as a time, and never as "all synced".
    pub last_sync: Option<SystemTime>,
    /// The address of the account's server, also before the first sync after a start.
    pub server: Option<String>,
    /// Of the last sync without an error, since the start of your app.
    pub report: Option<Arc<SyncReport>>,
    /// Once the account is open, from the first sync after a start.
    pub recovery_words: Option<RecoveryWordsStatus>,
    /// The server wants no call before this.
    pub(crate) busy_until: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncState {
    #[default]
    Off,
    /// A creation or a pairing has begun: [`Bellhop::wait_setup`](crate::Bellhop::wait_setup)
    /// goes on, and [`Bellhop::cancel_setup`](crate::Bellhop::cancel_setup) ends it.
    SettingUp,
    Idle,
    Syncing,
    /// The last sync ended with an error. It has a sentence for your user, as text.
    Failed(ErrorAction),
}

/// Something that did not sync, or that waits for your user.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Problem {
    /// The record, or the collection whose deletions wait.
    pub name: Option<String>,
    pub sentence: String,
}

impl Status {
    /// [`SyncReport::problems`] of the last report.
    #[must_use]
    pub fn problems(&self) -> Vec<Problem> {
        (self.report.as_ref()).map_or_else(Vec::new, |report| report.problems())
    }
}

impl SyncReport {
    /// One sentence for each thing that your user or your app has to do something about. The
    /// other fields need nobody.
    #[must_use]
    pub fn problems(&self) -> Vec<Problem> {
        let of = |name: &String, sentence: &str| Problem {
            name: Some(name.clone()),
            sentence: sentence.to_owned(),
        };
        let some = |name: Option<&String>, sentence: &str, count: usize| Problem {
            name: name.cloned(),
            sentence: format!("{sentence}: {count}."),
        };
        let mut all = Vec::new();
        all.extend(self.paused.iter().map(|paused| {
            let sentence = match paused.outgoing {
                true => "Deletions on your other devices that wait for your yes",
                false => "Deletions on this device that wait for your yes",
            };
            some(Some(&paused.collection), sentence, paused.count)
        }));
        let failed = |error| format!("This could not be read or saved here: {error}.");
        all.extend((self.failed.iter()).map(|(it, error)| of(it, &failed(error))));
        let no_room = "This is too large, or your account is full.";
        all.extend(self.no_room.iter().map(|it| of(it, no_room)));
        let no_file = "The server does not have this file.";
        all.extend(self.no_file.iter().map(|it| of(it, no_file)));
        for (count, sentence) in [
            (
                self.too_large,
                "Records that need a newer version of this app",
            ),
            (
                self.refused_versions,
                "Versions from the server that cannot be right",
            ),
        ] {
            all.extend((count > 0).then(|| some(None, sentence, count)));
        }
        all
    }

    /// Whether [`SyncReport::problems`] has any.
    #[must_use]
    pub fn needs_attention(&self) -> bool {
        !self.problems().is_empty()
    }
}
