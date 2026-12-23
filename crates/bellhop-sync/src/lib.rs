//! End-to-end encrypted sync for apps.
//!
//! An app implements [`Collection`] over its own storage and calls
//! [`Vault::sync`]. Bellhop has not had an outside security review yet.

mod collection;
mod engine;
#[cfg(feature = "http")]
mod http;
mod state;
#[cfg(feature = "testing")]
pub mod testing;
mod transport;
mod vault;

pub use bellhop_protocol::keys::{ContentHash, Keys};
pub use collection::{
    Applied, Collection, CollectionError, Direction, Merge, Plaintext, RecordName, Remote,
};
pub use engine::{CancelToken, PausedDeletes, SyncReport};
#[cfg(feature = "http")]
pub use http::{HttpConfig, HttpTransport};
pub use transport::{CallError, Transport};
pub use vault::{Error, Vault, VaultConfig};
