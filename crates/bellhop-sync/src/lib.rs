//! End-to-end encrypted sync for apps.
//!
//! An app implements [`SecretStore`] over the system's keychain, and opens one [`Bellhop`].
//! That keeps the app's records with [`Bellhop::kv`], or the app implements [`RecordStore`]
//! over its own storage. The first device calls [`Bellhop::create_account`], the others come in
//! with [`Account::start_pairing`] and [`Bellhop::join_account`], and [`Bellhop::start_sync`]
//! syncs on all of them. [`Bellhop::start_recovery`] brings an account back with its recovery
//! words, and [`Bellhop::disconnect`] turns sync off.
//!
//! **Bellhop is new, so use it at your own risk.** Nobody outside the project
//! has reviewed it yet.

#![deny(unnameable_types)]

mod access;
mod account;
mod bellhop;
mod config;
mod devices;
mod door;
mod engine;
mod error;
mod folder;
#[cfg(feature = "http")]
mod http;
mod keep;
mod kv;
mod pairing;
mod recovery;
mod sentences;
mod state;
mod status;
mod store;
#[cfg(feature = "testing")]
pub mod testing;
mod transport;

pub use access::{MemorySecretStore, SecretStore};
pub use account::Account;
pub use bellhop::{Bellhop, DeleteAccountOutcome, SetupStage};
pub use bellhop_protocol::bundle::KeyError;
pub use bellhop_protocol::envelope::OpenError;
pub use bellhop_protocol::ids::{AccountId, DeviceId, FileId, Token};
pub use bellhop_protocol::keys::ContentHash;
pub use bellhop_protocol::recovery::{PendingRecoveryWords, RecoveryWords, WordChoice};
pub use bellhop_protocol::wire::{Call, FileCall, Refusal};
pub use config::Config;
pub use devices::{Device, RecoveryWordsStatus, WordsState, WrittenWords};
pub use engine::{CancelToken, PausedDeletes, SyncReport};
pub use error::{Error, ErrorAction, PromptReason, Seen};
pub use folder::{BackupDir, FolderStore, FoundFile, SyncedFolder};
#[cfg(feature = "http")]
pub use http::{HttpTransport, is_this_computer};
pub use keep::SyncGuard;
pub use kv::{ConflictPolicy, Kv};
pub use pairing::{Joiner, Pairing, SetupProgress};
pub use recovery::Recovery;
pub use state::StateError;
pub use status::{FailedRecord, Problem, ProblemKind, RecordId, Status, SyncState};
pub use store::{
    ApplyOutcome, BoxError, Conflict, Direction, MergeOutcome, RecordState, RecordStore,
};
pub use transport::{CallError, Transport};
