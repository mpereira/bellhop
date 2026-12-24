//! File records in the app's own database, which must not hold a readable key.

use bellhop_protocol::file::FileRecord;
use bellhop_protocol::ids::random;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

const LABEL: &[u8] = b"bellhop/v2/entry\0";

/// Encrypts a record for the app's database, also one whose upload is not done.
/// The key is 32 random bytes that the app keeps in the system's keychain.
#[must_use]
pub fn seal_entry(key: &[u8; 32], record: &FileRecord) -> Vec<u8> {
    let nonce = random::<24>();
    let plain = Payload {
        msg: &record.encode(),
        aad: LABEL,
    };
    let cipher = XChaCha20Poly1305::new(&(*key).into());
    // It fails only for more than 256 GB.
    let sealed = cipher.encrypt(&XNonce::from(nonce), plain);
    [&nonce[..], &sealed.unwrap_or_default()].concat()
}

/// Returns nothing for another key, or for bytes that [`seal_entry`] did not make.
#[must_use]
pub fn open_entry(key: &[u8; 32], entry: &[u8]) -> Option<FileRecord> {
    let (nonce, msg) = entry.split_first_chunk::<24>()?;
    let sealed = Payload { msg, aad: LABEL };
    let cipher = XChaCha20Poly1305::new(&(*key).into());
    let plain = cipher.decrypt(&XNonce::from(*nonce), sealed).ok()?;
    FileRecord::decode(&plain)
}
