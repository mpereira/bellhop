//! Encrypted files for apps that sync with Bellhop.
//!
//! An app keeps one [`FileRecord`] for each file, in a collection that it wraps
//! in [`FileRecords`]. The bytes go straight to a store, which this crate cannot
//! do yet.
//!
//! This crate stores nothing. The app keeps the records, sealed with
//! [`seal_entry`] and a key from the system's keychain.

#![deny(unnameable_types)]

mod collection;
mod entry;

pub use bellhop_protocol::file::{FileKey, FileRecord};
pub use collection::FileRecords;
pub use entry::{open_entry, seal_entry};
