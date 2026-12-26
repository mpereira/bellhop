//! Encrypted files for apps that sync with Bellhop.
//!
//! An app keeps one [`FileRecord`] for each file, in a collection that it wraps
//! in [`FileRecords`]. [`Files::prepare`] makes the record, [`Files::upload`]
//! brings the bytes to the file store, and only then does the record sync. Another
//! device gets the record and calls [`Files::download`].
//!
//! This crate stores nothing. The app keeps the records, sealed with
//! [`seal_entry`] and a key from the system's keychain.
//!
//! **Bellhop is new, so use it at your own risk.** Nobody outside the project
//! has reviewed it yet.

#![deny(unnameable_types)]

mod collection;
mod entry;
#[cfg(feature = "http")]
mod http;
mod transfer;

pub use bellhop_protocol::file::{FileKey, FileRecord, PART};
pub use collection::FileRecords;
pub use entry::{open_entry, seal_entry};
#[cfg(feature = "http")]
pub use http::HttpCarrier;
pub use transfer::{Carrier, Error, Files};
