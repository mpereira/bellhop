//! End-to-end encrypted sync for apps.
//!
//! An app implements [`Collection`] over its own storage and [`SecretStore`]
//! over the system's keychain, and opens one [`Bellhop`]. The first device calls
//! [`Bellhop::create`], the others come in with [`Account::pair`] and [`Bellhop::join`],
//! and all of them call [`Account::sync`]. [`Bellhop::recover`] brings an account
//! back with its recovery words, and [`Bellhop::forget`] turns sync off.
//!
//! **Bellhop is new, so use it at your own risk.** Nobody outside the project
//! has reviewed it yet.

#![deny(unnameable_types)]

mod access;
mod account;
mod bellhop;
mod collection;
mod devices;
mod door;
mod engine;
#[cfg(feature = "http")]
mod http;
mod pairing;
mod recovery;
mod state;
#[cfg(feature = "testing")]
pub mod testing;
mod transport;

pub use access::{SecretStore, SecretStoreError};
pub use account::{Account, Config, Error};
pub use bellhop::{Bellhop, Stage};
pub use bellhop_protocol::bundle::KeyError;
pub use bellhop_protocol::envelope::OpenError;
pub use bellhop_protocol::ids::{AccountId, DeviceId, FileId, Token};
pub use bellhop_protocol::keys::ContentHash;
pub use bellhop_protocol::pairing::PairingCode;
pub use bellhop_protocol::recovery::{NewWords, RecoveryWords};
pub use bellhop_protocol::wire::{Call, FileCall, Refusal};
pub use collection::{
    Applied, Collection, CollectionError, Content, Direction, Merge, RecordName, RecordState,
    Remote, Stays,
};
pub use devices::{Device, WordsState};
pub use engine::{CancelToken, PausedDeletes, SyncReport};
#[cfg(feature = "http")]
pub use http::{HttpConfig, HttpTransport, is_this_computer};
pub use pairing::{Joiner, Joining, Pairing, Step};
pub use recovery::Recovery;
pub use state::StateError;
pub use transport::{CallError, Transport};
