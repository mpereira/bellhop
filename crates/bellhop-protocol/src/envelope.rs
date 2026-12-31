//! How one record is encrypted.

use chacha20poly1305::aead::{Aead, KeyInit, Payload as AeadPayload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

use crate::file::FileRecord;
use crate::history::{History, MOST_AUTHORS};
use crate::ids::{
    Author, Bytes, CollectionId, FileId, Generation, RecordId, WriteId, optional, random,
};
use crate::keys::{ContentHash, ContentMark, Keys};
use crate::wire::Row;

/// The first byte of every ciphertext, and a number that no other layout has or had.
/// There is one suite and no negotiation.
pub(crate) const LAYOUT: u8 = 4;
const NONCE: usize = 24;
const TAG: usize = 16;

/// Where a ciphertext belongs. The encryption binds all of it, so the server
/// cannot move a ciphertext or change what it says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// The collection that the record is in.
    pub collection: CollectionId,
    /// The id that the server knows the record by.
    pub record: RecordId,
    /// Names the version that the ciphertext holds.
    pub write_id: WriteId,
    /// The epoch whose account key encrypts it.
    pub key_epoch: u32,
    /// Whether this version is a deletion. The server sees that too.
    pub deleted: bool,
    /// The file that the record holds, so that the server keeps it. Nothing for a record
    /// without a file.
    pub file_id: Option<FileId>,
}

impl From<&Row> for Place {
    fn from(row: &Row) -> Self {
        Self {
            collection: row.collection,
            record: row.record,
            write_id: row.write_id,
            key_epoch: row.key_epoch,
            deleted: row.deleted,
            file_id: row.file_id,
        }
    }
}

/// What a version of a record says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// The bytes that the app gave to the record.
    Content(Vec<u8>),
    /// The record is gone. The mark is of the content that was deleted.
    Deleted(ContentMark),
    /// The collection's sender has settled everything in this generation.
    Confirmation(Generation),
    /// The record is about a file, and its row names that file. A row that names none
    /// says that the server does not have the file now.
    File(FileRecord),
}

impl Body {
    /// The only file that a row with this body may name.
    #[must_use]
    pub fn file_id(&self) -> Option<FileId> {
        match self {
            Self::File(record) => Some(record.file.id),
            _ => None,
        }
    }

    /// Of the bytes that the user has, also when they are in a file. So two uploads of one
    /// picture are one version. A deletion and a confirmation have none.
    #[must_use]
    pub fn hash(&self) -> Option<ContentHash> {
        match self {
            Self::Content(content) => Some(ContentHash::of(content)),
            Self::File(record) => Some(record.content),
            _ => None,
        }
    }
}

/// What only the account's devices can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payload {
    /// The record's real name. A new device cannot get it from the record id.
    pub name: String,
    /// The name of the device that wrote this version.
    pub device: String,
    /// A device stored the version again, after a restore or under a new key.
    pub repair: bool,
    /// The versions that this one has seen, and its own number at the end.
    pub history: History,
    /// The content, or what stands in its place.
    pub body: Body,
}

/// Why a device cannot take a ciphertext. It keeps what it had.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// The device does not have the account key of this epoch. The number is the epoch.
    #[error("this device has no key for epoch {0}")]
    NoKey(u32),
    /// It does not decrypt in this place, or its name belongs to another record.
    #[error("the record was changed, moved or not written by a device of this account")]
    Forged,
    /// It is too short, has another layout, or breaks a rule of the format inside.
    #[error("the record does not follow the format")]
    Malformed,
}

impl Payload {
    /// Encrypts under the key of `place.key_epoch`, with a new random nonce.
    pub fn seal(&self, keys: &Keys, place: &Place, padding: usize) -> Result<Bytes, OpenError> {
        self.seal_with_nonce(keys, place, padding, random())
    }

    pub(crate) fn seal_with_nonce(
        &self,
        keys: &Keys,
        place: &Place,
        padding: usize,
        nonce: [u8; NONCE],
    ) -> Result<Bytes, OpenError> {
        let key = keys
            .record_key(place.key_epoch)
            .ok_or(OpenError::NoKey(place.key_epoch))?;
        let mut plain = self.encode();
        plain.resize(plain.len().next_multiple_of(padding.max(1)), 0);
        let sealed = XChaCha20Poly1305::new(&key.0.into())
            .encrypt(
                &XNonce::from(nonce),
                AeadPayload {
                    msg: &plain,
                    aad: &associated_data(LAYOUT, keys, place),
                },
            )
            .map_err(|_| OpenError::Malformed)?;
        let mut out = Vec::with_capacity(1 + NONCE + sealed.len());
        out.push(LAYOUT);
        out.extend(nonce);
        out.extend(sealed);
        Ok(Bytes(out))
    }

    /// Decrypts a ciphertext and checks that its name belongs in its place.
    pub fn open(keys: &Keys, place: &Place, ciphertext: &Bytes) -> Result<Self, OpenError> {
        let key = keys
            .record_key(place.key_epoch)
            .ok_or(OpenError::NoKey(place.key_epoch))?;
        let bytes = &ciphertext.0;
        if bytes.len() < 1 + NONCE + TAG || bytes[0] != LAYOUT {
            return Err(OpenError::Malformed);
        }
        let (nonce, sealed) = bytes[1..].split_at(NONCE);
        let nonce: [u8; NONCE] = nonce.try_into().map_err(|_| OpenError::Malformed)?;
        let plain = XChaCha20Poly1305::new(&key.0.into())
            .decrypt(
                &XNonce::from(nonce),
                AeadPayload {
                    msg: sealed,
                    aad: &associated_data(bytes[0], keys, place),
                },
            )
            .map_err(|_| OpenError::Forged)?;
        let payload = Self::decode(&plain).ok_or(OpenError::Malformed)?;
        let expected = match payload.body {
            Body::Confirmation(_) => keys.confirmation_id(place.collection),
            _ => keys.record_id(place.collection, &payload.name),
        };
        if expected != place.record {
            return Err(OpenError::Forged);
        }
        if place.deleted != matches!(payload.body, Body::Deleted(_)) {
            return Err(OpenError::Malformed);
        }
        if place.file_id.is_some() && place.file_id != payload.body.file_id() {
            return Err(OpenError::Malformed);
        }
        Ok(payload)
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let file;
        let (kind, body): (u8, &[u8]) = match &self.body {
            Body::Content(content) => (0, content),
            Body::Deleted(mark) => (1, &mark.0),
            Body::Confirmation(generation) => (2, &generation.0),
            Body::File(record) => {
                file = record.encode();
                (3, &file)
            }
        };
        let mut out = vec![kind, u8::from(self.repair)];
        out.extend(length(self.history.0.len()));
        for (author, revision) in &self.history.0 {
            out.extend(author.0);
            out.extend(revision.to_be_bytes());
        }
        for part in [self.device.as_bytes(), self.name.as_bytes(), body] {
            out.extend(length(part.len()));
            out.extend(part);
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut rest = Reader(bytes);
        let [kind, repair] = rest.array()?;
        let count = rest.length()?;
        if !(1..=MOST_AUTHORS).contains(&count) {
            return None;
        }
        let mut history = Vec::new();
        for _ in 0..count {
            history.push((Author(rest.array()?), u64::from_be_bytes(rest.array()?)));
        }
        let device = String::from_utf8(rest.part()?.to_vec()).ok()?;
        let name = String::from_utf8(rest.part()?.to_vec()).ok()?;
        let body = rest.part()?;
        if rest.0.iter().any(|byte| *byte != 0) || repair > 1 {
            return None;
        }
        let body = match kind {
            0 => Body::Content(body.to_vec()),
            1 => Body::Deleted(ContentMark(body.try_into().ok()?)),
            2 => Body::Confirmation(Generation::from_slice(body)?),
            3 => Body::File(FileRecord::decode(body)?),
            _ => return None,
        };
        Some(Self {
            name,
            device,
            repair: repair == 1,
            history: History(history),
            body,
        })
    }
}

pub(crate) fn associated_data(layout: u8, keys: &Keys, place: &Place) -> Vec<u8> {
    let mut data = vec![layout];
    data.extend(label!("record").as_bytes());
    data.extend(keys.account.0);
    data.extend(place.collection.0);
    data.extend(place.record.0);
    data.extend(place.key_epoch.to_be_bytes());
    data.extend(place.write_id.0);
    data.push(u8::from(place.deleted));
    data.extend(optional(place.file_id.map(|id| id.0)));
    data
}

pub(crate) fn length(length: usize) -> [u8; 4] {
    u32::try_from(length)
        .expect("a record is far smaller than 4 GiB")
        .to_be_bytes()
}

/// Reads the length-prefixed parts of a decrypted message.
pub(crate) struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    pub fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    pub fn length(&mut self) -> Option<usize> {
        usize::try_from(u32::from_be_bytes(self.array()?)).ok()
    }

    pub fn part(&mut self) -> Option<&'a [u8]> {
        let length = self.length()?;
        self.take(length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(keys: &Keys) -> (Payload, Place) {
        let collection = keys.collection_id("notes");
        let payload = Payload {
            name: "shopping.txt".into(),
            device: "Laptop".into(),
            repair: false,
            history: History(vec![(Author([7; 16]), 3)]),
            body: Body::Content(b"milk".to_vec()),
        };
        let place = Place {
            collection,
            record: keys.record_id(collection, &payload.name),
            write_id: WriteId([5; 16]),
            key_epoch: 1,
            deleted: false,
            file_id: None,
        };
        (payload, place)
    }

    #[test]
    fn a_record_comes_back_and_its_size_is_padded() {
        let keys = Keys::random();
        let (payload, place) = sample(&keys);
        let sealed = payload.seal(&keys, &place, 256).unwrap();
        assert_eq!(sealed.0.len(), 1 + NONCE + 256 + TAG);
        assert_eq!(Payload::open(&keys, &place, &sealed), Ok(payload));
    }

    #[test]
    fn a_ciphertext_opens_only_in_its_own_place() {
        let mut keys = Keys::random();
        keys.account_keys.insert(2, keys.account_keys[&1].clone());
        let (payload, place) = sample(&keys);
        let sealed = payload.seal(&keys, &place, 1).unwrap();
        let moved = [
            Place {
                collection: keys.collection_id("other"),
                ..place
            },
            Place {
                record: keys.record_id(place.collection, "other"),
                ..place
            },
            Place {
                write_id: WriteId([6; 16]),
                ..place
            },
            Place {
                key_epoch: 2,
                ..place
            },
            Place {
                deleted: true,
                ..place
            },
            // No file is not the same as an id of zeros.
            Place {
                file_id: Some(FileId([0; 16])),
                ..place
            },
        ];
        for other in moved {
            assert_eq!(
                Payload::open(&keys, &other, &sealed),
                Err(OpenError::Forged)
            );
        }
        let mut stranger = keys.clone();
        stranger.account.0[0] ^= 1;
        assert_eq!(
            Payload::open(&stranger, &place, &sealed),
            Err(OpenError::Forged)
        );
    }

    #[test]
    fn a_name_that_belongs_to_another_record_is_refused() {
        let keys = Keys::random();
        let (mut payload, place) = sample(&keys);
        payload.name = "other.txt".into();
        let sealed = payload.seal(&keys, &place, 1).unwrap();
        assert_eq!(
            Payload::open(&keys, &place, &sealed),
            Err(OpenError::Forged)
        );
    }

    #[test]
    fn a_damaged_or_short_ciphertext_is_an_error() {
        let keys = Keys::random();
        let (payload, place) = sample(&keys);
        let sealed = payload.seal(&keys, &place, 1).unwrap();
        for cut in 0..sealed.0.len() {
            assert!(Payload::open(&keys, &place, &Bytes(sealed.0[..cut].to_vec())).is_err());
        }
    }
}
