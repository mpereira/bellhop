//! End-to-end encrypted sync for apps.
//!
//! An app implements [`SecretStore`] over the system's keychain, and opens one [`Bellhop`].
//! That keeps the app's records with [`Bellhop::kv`], or syncs a folder of files with
//! [`Bellhop::synced_folder`], or the app implements [`RecordStore`] over its own storage. The
//! first device calls [`Bellhop::create_account`], the others come in with
//! [`Bellhop::start_pairing`] and [`Bellhop::join_account`], and [`Bellhop::start_sync`] syncs
//! on all of them. [`Bellhop::start_recovery`] brings an account back with its recovery words,
//! and [`Bellhop::disconnect`] turns sync off.
//!
//! **Bellhop is new, so use it at your own risk.** Nobody outside the project
//! has reviewed it yet.

#![deny(unnameable_types)]

mod access;
mod account;
mod bellhop;
#[cfg(feature = "http")]
mod client;
mod config;
mod devices;
mod door;
mod engine;
mod error;
mod files;
mod folder;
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
mod words;

pub use ::http;
pub use access::{MemorySecretStore, SecretStore};
pub use bellhop::{Bellhop, DeleteAccountOutcome, SetupStage};
pub use bellhop_protocol::keys::ContentHash;
pub use config::Config;
pub use devices::{Device, DeviceId, RecoveryWordsStatus, WordsState, WrittenWords};
pub use door::CurrentAccount;
pub use engine::{CancelToken, PausedDeletes, SyncReport};
pub use error::{Error, ErrorAction, PromptReason, RetryReason};
pub use folder::{BackupDir, FolderStore, FoundFile, OldFile, SyncedFolder, WaitingFile};
pub use keep::SyncGuard;
pub use kv::{ConflictPolicy, Kv};
pub use pairing::{Joiner, Pairing, SetupProgress};
pub use recovery::Recovery;
pub use status::{FailedRecord, Problem, ProblemKind, RecordId, ServerHas, Status, SyncState};
pub use store::{
    ApplyOutcome, BoxError, Conflict, Direction, MergeOutcome, RecordState, RecordStore,
};
pub use transport::Transport;
pub use words::{PendingRecoveryWords, RecoveryWords, WordChoice};

/// For the tests of Bellhop. It promises nothing.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub mod internal {
    pub use crate::account::Account;
    #[cfg(feature = "http")]
    pub use crate::client::Client;
    pub use crate::error::{Cause, Seen};
    pub use crate::files::entry::{open_file_record, seal_file_record};
    pub use crate::files::transfer::{Error as FileError, Files};
    pub use crate::state::StateError;
    pub use crate::store::Listed;
    pub use crate::transport::{CallError, Way};
}
