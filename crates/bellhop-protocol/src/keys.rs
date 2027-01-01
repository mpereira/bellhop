//! The keys of one account, and what is derived from them.

use std::collections::BTreeMap;
use std::fmt;

use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::ids::{AccountId, CollectionId, DeviceId, RecordId, WriteId, random, secret};

/// A 32-byte key.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Secret(pub [u8; 32]);

impl Secret {
    /// A new key from the operating system's random source.
    #[must_use]
    pub fn random() -> Self {
        Self(random())
    }

    /// HKDF-SHA256 with this secret as the input key material.
    #[must_use]
    pub fn derive(&self, salt: &[u8], label: &str) -> Self {
        let mut key = Self([0; 32]);
        Hkdf::<Sha256>::new(Some(salt), &self.0)
            .expand(label.as_bytes(), &mut key.0)
            .expect("32 bytes is a valid length for HKDF-SHA256");
        key
    }

    pub(crate) fn mac(&self, label: &str, parts: &[&[u8]]) -> [u8; 32] {
        self.start_mac(label, parts).finalize().into_bytes().into()
    }

    /// Compares in constant time.
    pub(crate) fn verify(&self, label: &str, parts: &[&[u8]], mac: &[u8]) -> bool {
        self.start_mac(label, parts).verify_slice(mac).is_ok()
    }

    fn start_mac(&self, label: &str, parts: &[&[u8]]) -> Hmac<Sha256> {
        let mut mac =
            <Hmac<Sha256> as KeyInit>::new_from_slice(&self.0).expect("HMAC takes any key length");
        mac.update(label.as_bytes());
        for part in parts {
            mac.update(part);
        }
        mac
    }
}

secret!(Secret);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// SHA-256 of a record's content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash(pub [u8; 32]);

impl ContentHash {
    /// Hashes the content.
    #[must_use]
    pub fn of(content: &[u8]) -> Self {
        Self(Sha256::digest(content).into())
    }
}

/// A keyed form of a content hash. A plain hash of a short password could be
/// guessed from the state file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentMark(pub [u8; 32]);

/// Everything that lets a device read an account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keys {
    /// The account that the keys belong to. Every derived key depends on it.
    pub account: AccountId,
    /// Turns names into ids. It never changes, because the ids must not.
    pub id_key: Secret,
    /// The account key of each epoch. Epochs between which no device was removed
    /// have the same one.
    pub account_keys: BTreeMap<u32, Secret>,
}

impl Keys {
    /// Keys for a new account, which starts at epoch 1.
    #[must_use]
    pub fn random() -> Self {
        Self {
            account: AccountId::random(),
            id_key: Secret::random(),
            account_keys: BTreeMap::from([(1, Secret::random())]),
        }
    }

    /// The newest epoch, which every new write uses.
    #[must_use]
    pub fn epoch(&self) -> u32 {
        self.account_keys
            .last_key_value()
            .map_or(0, |(epoch, _)| *epoch)
    }

    pub(crate) fn record_key(&self, epoch: u32) -> Option<Secret> {
        let account_key = self.account_keys.get(&epoch)?;
        Some(account_key.derive(&self.account.0, label!("record-key")))
    }

    /// The key of the proof on a newer bundle, see [`crate::bundle::KeyBundle::open`].
    #[must_use]
    pub fn proof_key(&self, epoch: u32) -> Option<Secret> {
        let account_key = self.account_keys.get(&epoch)?;
        Some(account_key.derive(&self.account.0, label!("bundle-proof-key")))
    }

    /// The id that stands for a collection's name at the server.
    #[must_use]
    pub fn collection_id(&self, name: &str) -> CollectionId {
        CollectionId(
            self.id_key
                .mac(label!("collection-id\0"), &[name.as_bytes()]),
        )
    }

    /// The id that stands for a record's name at the server. The same name in another
    /// collection has another one.
    #[must_use]
    pub fn record_id(&self, collection: CollectionId, name: &str) -> RecordId {
        RecordId(
            self.id_key
                .mac(label!("record-id\0"), &[&collection.0, name.as_bytes()]),
        )
    }

    /// The number of a device's conflict with one version of a record. It is the
    /// same one whenever that version comes back. Each device has another, because a
    /// user who deletes one copy must not take it from a device that relies on it.
    ///
    /// `attempt` counts from 0, when a record of the user has the name already.
    #[must_use]
    pub fn copy_number(
        &self,
        device: DeviceId,
        record: RecordId,
        version: WriteId,
        attempt: u8,
    ) -> u128 {
        let of: [&[u8]; 4] = [&device.0, &record.0, &version.0, &[attempt]];
        let mac = self.id_key.mac(label!("copy-number\0"), &of);
        u128::from_be_bytes(*mac.first_chunk().expect("a MAC has 32 bytes"))
    }

    /// The record in which a collection's sender confirms a generation.
    #[must_use]
    pub fn confirmation_id(&self, collection: CollectionId) -> RecordId {
        RecordId(
            self.id_key
                .mac(label!("confirmation-id\0"), &[&collection.0]),
        )
    }

    /// The mark that a deletion of this record holds for this content.
    #[must_use]
    pub fn content_mark(&self, record: RecordId, hash: ContentHash) -> ContentMark {
        ContentMark(
            self.id_key
                .mac(label!("content-mark\0"), &[&record.0, &hash.0]),
        )
    }
}
