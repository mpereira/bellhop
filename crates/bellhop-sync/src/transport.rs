//! How requests leave the device.

use std::time::Duration;

use bellhop_protocol::ids::Token;
use bellhop_protocol::wire::{Call, Refusal};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CallError {
    #[error(transparent)]
    Refused(Refusal),
    /// And how long the server wants the device to wait, when it says that.
    #[error("{}", Refusal::RateLimited)]
    RateLimited(Option<Duration>),
    /// A newer server can have reasons that this version does not know. It did not do
    /// what it was asked.
    #[error("the server refused the request: {0}")]
    OtherRefusal(String),
    /// The server may or may not have acted on the request.
    #[error("no answer from the server: {0}")]
    Network(String),
    /// Trying again brings the same answer, so the limit has to be higher.
    #[error("the server's answer is larger than {0} bytes, the most that the app allows")]
    TooLarge(u64),
    #[error("the server's address must be a whole one that starts with https://")]
    Address,
}

impl From<Refusal> for CallError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::RateLimited => Self::RateLimited(None),
            refusal => Self::Refused(refusal),
        }
    }
}

/// Sends one call and returns the JSON of the answer.
pub trait Transport: Send + Sync {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError>;
}

impl<T: Transport + ?Sized> Transport for std::sync::Arc<T> {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        (**self).send(token, call)
    }
}
