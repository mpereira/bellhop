//! End-to-end encrypted sync for apps.
//!
//! An app implements [`SecretStore`] over the system's keychain, and opens one [`Bellhop`].
//! That keeps the app's records with [`Bellhop::collection`], or the app implements
//! [`Collection`] over its own storage. The first device calls
//! [`Bellhop::create`], the others come in with [`Account::pair`] and [`Bellhop::join`],
//! and [`Bellhop::keep_in_sync`] syncs on all of them. [`Bellhop::recover`] brings an account
//! back with its recovery words, and [`Bellhop::forget`] turns sync off.
//!
//! **Bellhop is new, so use it at your own risk.** Nobody outside the project
//! has reviewed it yet.

#![deny(unnameable_types)]

mod access;
mod account;
mod bellhop;
mod collection;
mod config;
mod devices;
mod door;
mod engine;
mod error;
mod folder;
#[cfg(feature = "http")]
mod http;
mod keep;
mod pairing;
mod records;
mod recovery;
mod sentences;
mod state;
mod status;
#[cfg(feature = "testing")]
pub mod testing;
mod transport;

pub use access::{MemoryStore, SecretStore, SecretStoreError};
pub use account::Account;
pub use bellhop::{Bellhop, Ended, Stage};
pub use bellhop_protocol::bundle::KeyError;
pub use bellhop_protocol::envelope::OpenError;
pub use bellhop_protocol::ids::{AccountId, DeviceId, FileId, Token};
pub use bellhop_protocol::keys::ContentHash;
pub use bellhop_protocol::recovery::{NewWords, RecoveryWords, WordChoice};
pub use bellhop_protocol::wire::{Call, FileCall, Refusal};
pub use collection::{
    Applied, Collection, CollectionError, Content, Direction, Merge, RecordName, RecordState,
    Remote, Stays,
};
pub use config::Config;
pub use devices::{Device, Paper, Words, WordsState};
pub use engine::{CancelToken, PausedDeletes, SyncReport};
pub use error::{Error, ErrorAction, PromptReason, Seen};
pub use folder::{BackupDir, Folder, FolderCollection, Found};
#[cfg(feature = "http")]
pub use http::{HttpTransport, is_this_computer};
pub use keep::Syncing;
pub use pairing::{Joiner, Pairing, Step};
pub use records::{Conflict, RecordCollection};
pub use recovery::Recovery;
pub use state::StateError;
pub use status::{Problem, Status, SyncState};
pub use transport::{CallError, Transport};
