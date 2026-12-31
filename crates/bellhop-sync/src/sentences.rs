//! What an app says to its user, in English. One that speaks another language matches on
//! the action.
//!
//! No sentence tells anybody to delete something, because a server that lies can cause it.

use crate::error::{ErrorAction, PromptReason, RetryReason};

impl ErrorAction {
    /// One English sentence or two for your user.
    #[must_use]
    pub fn sentence(self) -> &'static str {
        match self {
            Self::RetryLater(RetryReason::Unreachable) => {
                "The server gives no answer now. This app tries again by itself."
            }
            Self::RetryLater(RetryReason::ServerBusy) => {
                "The server is busy now. This app tries again by itself."
            }
            Self::UpdateApp => "This app needs an update before it can sync again.",
            Self::UpdateServer => "The server needs an update before it can sync with this app.",
            Self::ResetSync => "Sync has to be set up again on this device. Your data stays here.",
            Self::RefreshAndRetry => "The devices have changed. Look at the list again.",
            Self::PromptUser(reason) => reason.sentence(),
            Self::Ignore => "Sync was stopped.",
            Self::Fatal => "Sync does not work now. Your data is still here.",
        }
    }
}

impl PromptReason {
    /// One English sentence or two for your user.
    #[must_use]
    pub fn sentence(self) -> &'static str {
        match self {
            Self::Address => "There is no server at this address. Check how you typed it.",
            Self::NewInvite => "This invite is not valid. Ask for another one.",
            Self::Words => "These are not 24 recovery words. Compare them with your paper.",
            Self::UnknownWords => "No account has these recovery words. Look for a newer paper.",
            Self::Answers => "These are not the right words. Look at the new ones again.",
            Self::WordsInUse => "These recovery words have an account already. Recover it.",
            Self::NewWords => "The recovery words have changed. Write down new ones.",
            Self::UnreadWords => "Read first which of your papers counts.",
            Self::Name => "This device needs a name.",
            Self::Code => "This is no pairing code. Scan or copy it again.",
            Self::NewCode => "This code is no longer valid. Show a new one.",
            Self::TooManyDevices => "The account has too many devices. Remove one first.",
            Self::RecoverAgain => "The devices have changed. Look at them again.",
            Self::AlreadyOn => "Sync is already on here.",
            Self::OtherDeviceFirst => {
                "Open this app on another device first. If you have none, use your recovery words."
            }
            Self::Removed => {
                "This device was removed from the account, or the account was deleted. \
                 Your data is still here."
            }
            Self::Storage => "The disk is full, or the keychain is locked.",
            Self::NoRoom => "Your account has no room for this file.",
            Self::NoFile => "The server does not have this file any more, or it is damaged.",
        }
    }
}
