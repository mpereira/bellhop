//! What can go wrong, and what an app does then.

use std::time::Duration;

use bellhop_protocol::bundle::KeyError;
use bellhop_protocol::envelope::OpenError;
use bellhop_protocol::wire::Refusal;

use crate::state::StateError;
use crate::store::BoxError;
use crate::transport::CallError;

/// What an app does after an error, from [`Error::action`]. The guide says more about each. A
/// new one breaks your build, so that you see where it belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorAction {
    /// The same call again, after [`Error::retry_after`] if there is one.
    RetryLater,
    /// The account is good, so never offer [`Bellhop::disconnect`](crate::Bellhop::disconnect)
    /// here.
    UpdateApp,
    UpdateServer,
    /// [`Bellhop::disconnect`](crate::Bellhop::disconnect), after a yes.
    ResetSync,
    /// [`Bellhop::refresh_devices`](crate::Bellhop::refresh_devices), and show the list.
    RefreshAndRetry,
    PromptUser(PromptReason),
    /// Your user or your app stopped it.
    Ignore,
    /// Show the error, and keep it for a report.
    Fatal,
}

/// What an app says to its user, or asks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptReason {
    Address,
    /// Then [`Bellhop::retry_with_invite`](crate::Bellhop::retry_with_invite), with the same words.
    NewInvite,
    /// These are not the recovery words. Papers stay as they are.
    Words,
    /// These are not the three that were asked for. After a restart of your app there are
    /// others, so show
    /// [`Bellhop::prepare_recovery_words`](crate::Bellhop::prepare_recovery_words) once more.
    Answers,
    WordsInUse,
    /// These cannot be used any more. Read
    /// [`Bellhop::recovery_words_status`](crate::Bellhop::recovery_words_status) first.
    NewWords,
    Name,
    /// The text is no pairing code.
    Code,
    /// The pairing is over.
    NewCode,
    TooManyDevices,
    /// The devices have changed: [`Bellhop::start_recovery`](crate::Bellhop::start_recovery)
    /// once more.
    RecoverAgain,
    /// This device has an account.
    AlreadyOn,
    /// When there is no other device, recover the account.
    OtherDeviceFirst,
    /// The server can lie, so ask before [`Bellhop::disconnect`](crate::Bellhop::disconnect).
    Removed,
    /// The disk is full or the keychain is locked. Then the same call again.
    Storage,
    /// The account has no room for a file.
    NoRoom,
}

/// What the user saw before it changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Seen {
    #[default]
    Devices,
    /// New recovery words, which can also come from before a removal.
    Words,
    /// The devices of an account that is being recovered.
    Recovery,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Your app has to change it.
    #[error("the config cannot work: {0}")]
    Config(&'static str),
    #[error(transparent)]
    Call(#[from] CallError),
    #[error("the server's answer does not follow the protocol")]
    BadAnswer,
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Open(#[from] OpenError),
    #[error(transparent)]
    Keys(#[from] KeyError),
    /// Something sent the other device's message in its place, or changed it. Only a new
    /// code helps.
    #[error("the pairing cannot go on: {0}")]
    Pairing(#[source] KeyError),
    #[error("the keychain item could not be loaded or saved: {0}")]
    SecretStore(#[source] BoxError),
    #[error("the keychain item is broken")]
    Secret,
    /// The user sets sync up again: call [`Bellhop::disconnect`](crate::Bellhop::disconnect)
    /// when they say yes.
    #[error("sync has changed since this device set it up, so it has to be set up again")]
    OldFormat,
    /// The user has gone back to an older version of your app, and has to update it.
    /// Do not call [`Bellhop::disconnect`](crate::Bellhop::disconnect), because the account
    /// is good.
    #[error("a newer version of the app has set up sync, so this app needs an update")]
    NewFormat,
    #[error("this device already has an account")]
    HasAccount,
    #[error("a device cannot remove itself or the recovery words")]
    MustStay,
    #[error("these are not the words that were asked for")]
    OtherWords,
    #[error("the server has no account with these recovery words")]
    UnknownWords,
    #[error("a device needs a name")]
    Name,
    #[error("the devices or the recovery words have changed since the user saw them")]
    Outdated(Seen),
    #[error("no device has read the pairing code yet")]
    NoJoiner,
    /// The server was restored to a point before a device was removed.
    #[error("another device has to sync first, because only it has the newest keys")]
    Behind,
    #[error("the app could not list its records: {0}")]
    Collection(#[source] BoxError),
    #[error("no collection can have the name {0:?}, because it is empty or starts with bellhop/")]
    CollectionName(String),
    #[error("another store that is open or in the same sync has the name {0:?}")]
    CollectionOpen(String),
    #[error("the sync was stopped")]
    Cancelled,
    /// The user turned sync off, and this object is from before that.
    #[error("sync was turned off on this device")]
    Left,
}

impl Error {
    /// What to do now. It is the same for each call that returns the error.
    #[must_use]
    pub fn action(&self) -> ErrorAction {
        use ErrorAction as Do;
        Do::PromptUser(match self {
            Self::Call(CallError::Refused(refusal)) => return refused(*refusal),
            Self::Call(CallError::RateLimited(_) | CallError::Network(_)) => {
                return Do::RetryLater;
            }
            // An app from before must not delete a good account.
            Self::Call(CallError::OtherRefusal(_) | CallError::TooLarge(_))
            | Self::State(StateError::OtherVersion)
            | Self::Keys(KeyError::OtherFormat)
            | Self::NewFormat => return Do::UpdateApp,
            Self::OldFormat | Self::Secret => return Do::ResetSync,
            Self::Outdated(Seen::Devices) => return Do::RefreshAndRetry,
            Self::Left | Self::Cancelled => return Do::Ignore,
            Self::State(error) if error.is_of_the_disk() => PromptReason::Storage,
            Self::State(_)
            | Self::Keys(KeyError::Forged | KeyError::Malformed)
            | Self::Config(_)
            // Only your app knows its own error.
            | Self::Collection(_)
            | Self::CollectionName(_)
            | Self::CollectionOpen(_)
            | Self::MustStay
            | Self::NoJoiner
            | Self::BadAnswer
            | Self::Open(_) => return Do::Fatal,
            Self::Outdated(Seen::Words) => PromptReason::NewWords,
            Self::Outdated(Seen::Recovery) => PromptReason::RecoverAgain,
            Self::Keys(KeyError::Untrusted) => PromptReason::Removed,
            Self::Keys(KeyError::Code) => PromptReason::Code,
            Self::Keys(KeyError::Words) | Self::UnknownWords => PromptReason::Words,
            Self::OtherWords => PromptReason::Answers,
            Self::Call(CallError::Address) => PromptReason::Address,
            Self::SecretStore(_) => PromptReason::Storage,
            Self::Pairing(_) => PromptReason::NewCode,
            Self::Name => PromptReason::Name,
            Self::HasAccount => PromptReason::AlreadyOn,
            Self::Behind => PromptReason::OtherDeviceFirst,
        })
    }

    /// Whether the same call can work later without a change by the user or the app: the
    /// server gave no answer, or it is busy.
    #[must_use]
    pub fn can_retry(&self) -> bool {
        self.action() == ErrorAction::RetryLater
    }

    /// How long the server wants this device to wait before the next call: from one
    /// second to one day, and only when the server said it.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        let Self::Call(CallError::RateLimited(Some(wait))) = self else {
            return None;
        };
        // Whatever the server or a transport of your app says.
        Some((*wait).clamp(Duration::from_secs(1), Duration::from_hours(24)))
    }
}

fn refused(refusal: Refusal) -> ErrorAction {
    ErrorAction::PromptUser(match refusal {
        // The last ones are races, which Bellhop repeats some times by itself.
        Refusal::RateLimited
        | Refusal::Unavailable
        | Refusal::EpochChanged
        | Refusal::DevicesChanged
        | Refusal::GenerationChanged
        | Refusal::BatchOutOfOrder => return ErrorAction::RetryLater,
        Refusal::DeviceTooOld => return ErrorAction::UpdateApp,
        Refusal::ServerTooOld => return ErrorAction::UpdateServer,
        Refusal::Unauthorized => PromptReason::Removed,
        Refusal::PairingClosed => PromptReason::NewCode,
        Refusal::BadInvite => PromptReason::NewInvite,
        Refusal::WordsInUse => PromptReason::WordsInUse,
        Refusal::TooManyDevices => PromptReason::TooManyDevices,
        Refusal::AccountFull => PromptReason::NoRoom,
        Refusal::BadRequest
        | Refusal::TooLarge
        | Refusal::BatchReused
        | Refusal::NoFile
        | Refusal::Unfinished => return ErrorAction::Fatal,
    })
}

impl From<Refusal> for Error {
    fn from(refusal: Refusal) -> Self {
        Self::Call(refusal.into())
    }
}
