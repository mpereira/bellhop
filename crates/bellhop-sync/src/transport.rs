//! How requests leave the device.

use bellhop_protocol::ids::Token;
use bellhop_protocol::wire::{Call, Refusal};

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// The server may or may not have acted on the request.
    #[error("no answer from the server: {0}")]
    Network(String),
    #[error("the server's address must start with https://")]
    Address,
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
