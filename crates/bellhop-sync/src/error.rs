//! What can go wrong, and what an app does then.

use std::fmt;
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
    RetryLater(RetryReason),
    /// The account is good, so never offer [`Bellhop::disconnect`](crate::Bellhop::disconnect)
    /// here.
    UpdateApp,
    /// The server is older than your app. Tell your user that whoever runs it has to update
    /// it.
    UpdateServer,
    /// [`Bellhop::disconnect`](crate::Bellhop::disconnect), after a yes.
    ResetSync,
    /// [`Bellhop::refresh_devices`](crate::Bellhop::refresh_devices), and show the list.
    RefreshAndRetry,
    /// Only your user can help. The reason says with what.
    PromptUser(PromptReason),
    /// Your user or your app stopped it.
    Ignore,
    /// Show the error, and keep it for a report.
    Fatal,
}

/// Why the same call can work later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryReason {
    /// No answer came from the server.
    Unreachable,
    /// The server answered that it cannot do it now.
    ServerBusy,
}

/// What an app says to its user, or asks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptReason {
    /// The server's address is not a whole one, or your app may not use it. Your user types it
    /// again.
    Address,
    /// Then [`Bellhop::retry_with_invite`](crate::Bellhop::retry_with_invite), with the words of
    /// the last [`Bellhop::create_account`](crate::Bellhop::create_account).
    NewInvite,
    /// These are not 24 recovery words, such as after a typing mistake.
    Words,
    /// They are, and the server has no account for them. Papers stay as they are.
    UnknownWords,
    /// These are not the three that were asked for, so show the words once more, from
    /// [`Bellhop::prepare_first_recovery_words`](crate::Bellhop::prepare_first_recovery_words) or
    /// [`Bellhop::prepare_recovery_words`](crate::Bellhop::prepare_recovery_words). After a
    /// restart of your app, both have others.
    Answers,
    /// An account has them already. The page with the first words has others when it opens again.
    WordsInUse,
    /// These cannot be used any more. Read
    /// [`Bellhop::recovery_words_status`](crate::Bellhop::recovery_words_status) first.
    NewWords,
    /// Show [`Bellhop::recovery_words_status`](crate::Bellhop::recovery_words_status) first. Then
    /// call `acknowledge_recovery_words`, or `acknowledge_void_words` when the words are void.
    UnreadWords,
    /// The name of the device is empty. Your user types another one.
    Name,
    /// The text is no pairing code.
    Code,
    /// The pairing is over.
    NewCode,
    /// The server allows no more devices in the account. Your user removes one first, with
    /// [`Bellhop::remove_device`](crate::Bellhop::remove_device).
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
    /// The server does not have a file any more, or it is damaged there.
    NoFile,
}

/// What the user saw before it changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Seen {
    /// The list of devices.
    #[default]
    Devices,
    /// New recovery words, which can also come from before a removal.
    Words,
    /// The devices of an account that is being recovered.
    Recovery,
}

/// Every error of Bellhop. [`Error::action`] says what your app does, and the text is for you
/// and not for your user.
///
/// When your own [`SecretStore`](crate::SecretStore), [`RecordStore`](crate::RecordStore),
/// [`FolderStore`](crate::FolderStore) or [`Transport`](crate::Transport) failed, `source()` is
/// that very error, so `downcast_ref` finds it.
pub struct Error(pub(crate) Cause);

impl Error {
    /// What to do now. It is the same for each call that returns the error.
    #[must_use]
    pub fn action(&self) -> ErrorAction {
        self.0.action()
    }

    /// How long the server wants this device to wait before the next call: from one
    /// second to one day, and only when the server said it.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        self.0.retry_after()
    }

    #[cfg(feature = "testing")]
    #[doc(hidden)]
    #[must_use]
    pub fn cause(&self) -> &Cause {
        &self.0
    }

    #[cfg(feature = "testing")]
    #[doc(hidden)]
    #[must_use]
    pub fn into_cause(self) -> Cause {
        self.0
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// It keeps [`Cause`] out of what an app can reach, although `?` makes an [`Error`] of one.
trait IsCause: Into<Cause> {}
impl<C: Into<Cause>> IsCause for C {}

#[doc(hidden)]
impl<C: IsCause> From<C> for Error {
    fn from(cause: C) -> Self {
        Self(cause.into())
    }
}

/// What it was. It can change with each version, so an app sees only [`Error`].
#[derive(Debug, thiserror::Error)]
pub enum Cause {
    /// A value of [`Config`](crate::Config) that cannot work, or a saved address that the app
    /// now refuses.
    #[error("the config cannot work: {0}")]
    Config(&'static str),
    /// No answer from the server, or a refusal.
    #[error(transparent)]
    Call(#[from] CallError),
    /// The server's answer breaks the protocol.
    #[error("the server's answer does not follow the protocol")]
    BadAnswer,
    /// The state file or `data.db` cannot be used.
    #[error(transparent)]
    State(#[from] StateError),
    /// A record from the server cannot be read.
    #[error(transparent)]
    Open(#[from] OpenError),
    /// Keys, a pairing code or recovery words cannot be used.
    #[error(transparent)]
    Keys(#[from] KeyError),
    /// Something sent the other device's message in its place, or changed it. Only a new
    /// code helps.
    #[error("the pairing cannot go on: {0}")]
    Pairing(#[source] KeyError),
    /// The app's own keychain store failed.
    #[error("the keychain item could not be loaded or saved: {0}")]
    SecretStore(#[source] BoxError),
    /// Nobody can read what is in the keychain item.
    #[error("the keychain item is broken")]
    Secret,
    /// The keychain item has the name of an older format.
    #[error("sync has changed since this device set it up, so it has to be set up again")]
    OldFormat,
    /// The user has gone back to an older version of the app. The account is good.
    #[error("a newer version of the app has set up sync, so this app needs an update")]
    NewFormat,
    /// A call that needs a device without an account.
    #[error("this device already has an account")]
    HasAccount,
    /// From [`Bellhop::remove_device`](crate::Bellhop::remove_device).
    #[error("a device cannot remove itself or the recovery words")]
    MustStay,
    /// Another word than the one that was asked for, or no words were shown.
    #[error("these are not the words that were asked for")]
    OtherWords,
    /// From [`Bellhop::prepare_recovery_words`](crate::Bellhop::prepare_recovery_words).
    #[error("the user has not read yet which recovery words count")]
    UnreadWords,
    /// The words are 24 good ones, and nobody has them.
    #[error("the server has no account with these recovery words")]
    UnknownWords,
    /// The name is empty once control characters and spaces are gone.
    #[error("a device needs a name")]
    Name,
    /// The user said yes to something that is not so any more.
    #[error("the devices or the recovery words have changed since the user saw them")]
    Outdated(Seen),
    /// From the text of a [`DeviceId`](crate::DeviceId).
    #[error("this is no id of a device")]
    DeviceId,
    /// The server was restored to a point before a device was removed.
    #[error("another device has to sync first, because only it has the newest keys")]
    Behind,
    /// The app's own [`RecordStore`](crate::RecordStore) failed.
    #[error("the app could not list its records: {0}")]
    Collection(#[source] BoxError),
    /// From opening a store, or from a sync with one.
    #[error("no collection can have the name {0:?}, because it is empty or starts with bellhop/")]
    CollectionName(String),
    /// From opening a store, or from a sync with one.
    #[error("another store that is open or in the same sync has the name {0:?}")]
    CollectionOpen(String),
    /// Somebody cancelled the [`CancelToken`](crate::CancelToken).
    #[error("the sync was stopped")]
    Cancelled,
    /// Or what the caller holds is from an account of before.
    #[error("this device has no account, or not this one any more")]
    Left,
}

impl Cause {
    /// What [`Error::action`] says.
    pub fn action(&self) -> ErrorAction {
        use ErrorAction as Do;
        Do::PromptUser(match self {
            // A folder reads the state file too.
            Self::Collection(error) if let Some(error) = error.downcast_ref() => {
                return of_state(error);
            }
            Self::State(error) => return of_state(error),
            Self::Call(CallError::Refused(refusal)) => return refused(*refusal),
            Self::Call(CallError::Network(_)) => {
                return Do::RetryLater(RetryReason::Unreachable);
            }
            Self::Call(CallError::RateLimited(_)) => {
                return Do::RetryLater(RetryReason::ServerBusy);
            }
            // An app from before must not delete a good account.
            Self::Call(CallError::OtherRefusal(_) | CallError::TooLarge(_))
            | Self::Keys(KeyError::OtherFormat)
            | Self::NewFormat => return Do::UpdateApp,
            Self::OldFormat | Self::Secret => return Do::ResetSync,
            Self::Outdated(Seen::Devices) => return Do::RefreshAndRetry,
            Self::Left | Self::Cancelled => return Do::Ignore,
            Self::Keys(KeyError::Forged | KeyError::Malformed)
            | Self::Config(_)
            // Only the app knows its own error.
            | Self::Collection(_)
            | Self::CollectionName(_)
            | Self::CollectionOpen(_)
            | Self::MustStay
            | Self::DeviceId
            | Self::BadAnswer
            | Self::Open(_) => return Do::Fatal,
            Self::Outdated(Seen::Words) => PromptReason::NewWords,
            Self::Outdated(Seen::Recovery) => PromptReason::RecoverAgain,
            Self::Keys(KeyError::Untrusted) => PromptReason::Removed,
            Self::Keys(KeyError::Code) => PromptReason::Code,
            Self::Keys(KeyError::Words) => PromptReason::Words,
            Self::UnknownWords => PromptReason::UnknownWords,
            Self::OtherWords => PromptReason::Answers,
            Self::UnreadWords => PromptReason::UnreadWords,
            Self::Call(CallError::Address) => PromptReason::Address,
            Self::SecretStore(_) => PromptReason::Storage,
            Self::Pairing(_) => PromptReason::NewCode,
            Self::Name => PromptReason::Name,
            Self::HasAccount => PromptReason::AlreadyOn,
            Self::Behind => PromptReason::OtherDeviceFirst,
        })
    }

    /// The server gave no answer, or it is busy.
    pub fn can_retry(&self) -> bool {
        matches!(self.action(), ErrorAction::RetryLater(_))
    }

    /// What [`Error::retry_after`] says.
    pub fn retry_after(&self) -> Option<Duration> {
        let Self::Call(CallError::RateLimited(Some(wait))) = self else {
            return None;
        };
        // Whatever the server says.
        Some((*wait).clamp(Duration::from_secs(1), Duration::from_hours(24)))
    }
}

fn of_state(error: &StateError) -> ErrorAction {
    match error {
        // An app from before must not delete a good account.
        StateError::NewerVersion => ErrorAction::UpdateApp,
        StateError::OlderVersion => ErrorAction::ResetSync,
        error if error.is_of_the_disk() => ErrorAction::PromptUser(PromptReason::Storage),
        _ => ErrorAction::Fatal,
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
        | Refusal::BatchOutOfOrder => return ErrorAction::RetryLater(RetryReason::ServerBusy),
        Refusal::DeviceTooOld => return ErrorAction::UpdateApp,
        Refusal::ServerTooOld => return ErrorAction::UpdateServer,
        Refusal::Unauthorized => PromptReason::Removed,
        Refusal::PairingClosed => PromptReason::NewCode,
        Refusal::BadInvite => PromptReason::NewInvite,
        Refusal::WordsInUse => PromptReason::WordsInUse,
        Refusal::TooManyDevices => PromptReason::TooManyDevices,
        Refusal::AccountFull => PromptReason::NoRoom,
        Refusal::NoFile => PromptReason::NoFile,
        Refusal::BadRequest | Refusal::TooLarge | Refusal::BatchReused | Refusal::Unfinished => {
            return ErrorAction::Fatal;
        }
    })
}

impl From<Refusal> for Cause {
    fn from(refusal: Refusal) -> Self {
        Self::Call(refusal.into())
    }
}
