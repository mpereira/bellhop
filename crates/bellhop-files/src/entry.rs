//! File records in the app's own database, which must not hold a readable key.

use bellhop_protocol::file::FileRecord;
use bellhop_protocol::ids::random;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

const LABEL: &[u8] = b"bellhop/v2/entry\0";

/// Encrypts a file record for the app's database, also one whose upload is not done.
/// The key is 32 random bytes that the app keeps in the system's keychain.
///
/// Returns nothing for a record that nobody could read again, such as one whose
/// size does not fit its parts.
#[must_use]
pub fn seal_file_record(key: &[u8; 32], record: &FileRecord) -> Option<Vec<u8>> {
    let plain = record.encode();
    FileRecord::decode(&plain)?;
    let nonce = random::<24>();
    let message = Payload {
        msg: &plain,
        aad: LABEL,
    };
    let cipher = XChaCha20Poly1305::new(&(*key).into());
    let sealed = cipher.encrypt(&XNonce::from(nonce), message).ok()?;
    Some([&nonce[..], &sealed].concat())
}

/// Returns nothing for another key, or for bytes that [`seal_file_record`] did not make.
#[must_use]
pub fn open_file_record(key: &[u8; 32], entry: &[u8]) -> Option<FileRecord> {
    let (nonce, msg) = entry.split_first_chunk::<24>()?;
    let sealed = Payload { msg, aad: LABEL };
    let cipher = XChaCha20Poly1305::new(&(*key).into());
    let plain = cipher.decrypt(&XNonce::from(*nonce), sealed).ok()?;
    FileRecord::decode(&plain)
}
