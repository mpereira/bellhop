//! Fixed-size identifiers and byte strings, written as URL-safe base64 in JSON.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Fills an array from the operating system's random source.
///
/// # Panics
/// When the operating system has no random source. Nothing here is safe then.
// Hidden, because only the other crates of Bellhop need it. A copy in each of them would be a
// second place that decides where secrets come from.
#[doc(hidden)]
#[must_use]
pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the operating system gives random bytes");
    bytes
}

/// A flag and the id, or only zeros. So no id is not the same as one of zeros.
pub(crate) fn optional(id: Option<[u8; 16]>) -> [u8; 17] {
    let mut bytes = [0; 17];
    if let Some(id) = id {
        bytes[0] = 1;
        bytes[1..].copy_from_slice(&id);
    }
    bytes
}

/// Compares a secret in constant time, and writes it into JSON that is encrypted
/// itself, or that an app keeps in the keychain.
macro_rules! secret {
    ($name:ident) => {
        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                subtle::ConstantTimeEq::ct_eq(&self.0[..], &other.0[..]).into()
            }
        }

        impl Eq for $name {}

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&$crate::ids::secret_text(&self.0))
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                $crate::ids::read_secret(deserializer).map(Self)
            }
        }
    };
}
pub(crate) use secret;

pub(crate) fn secret_text(secret: &[u8; 32]) -> Zeroizing<String> {
    Zeroizing::new(URL_SAFE_NO_PAD.encode(secret))
}

pub(crate) fn read_secret<'de, D: Deserializer<'de>>(from: D) -> Result<[u8; 32], D::Error> {
    let bytes = Zeroizing::new(decode(from)?);
    let bytes = bytes.as_slice().try_into();
    bytes.map_err(|_| D::Error::custom("wrong length"))
}

fn decode<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
    URL_SAFE_NO_PAD
        .decode(text.as_bytes())
        .map_err(|_| D::Error::custom("not URL-safe base64"))
}

macro_rules! id {
    ($(#[$doc:meta])* $name:ident, $size:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; $size]);

        impl $name {
            /// A new one from the operating system's random source.
            #[must_use]
            pub fn random() -> Self {
                Self(random())
            }

            /// The URL-safe base64 of the bytes, without padding, as it is in JSON and in a
            /// path.
            #[must_use]
            pub fn to_text(&self) -> String {
                URL_SAFE_NO_PAD.encode(self.0)
            }

            /// Reads what [`to_text`](Self::to_text) wrote. Returns nothing for another text
            /// or length.
            #[must_use]
            pub fn from_text(text: &str) -> Option<Self> {
                Self::from_slice(&URL_SAFE_NO_PAD.decode(text).ok()?)
            }

            /// Takes the bytes as they are. Returns nothing when there are too many or too
            /// few.
            #[must_use]
            pub fn from_slice(bytes: &[u8]) -> Option<Self> {
                bytes.try_into().ok().map(Self)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), URL_SAFE_NO_PAD.encode(&self.0[..6]))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.to_text())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                Self::from_slice(&decode(deserializer)?)
                    .ok_or_else(|| D::Error::custom("wrong length"))
            }
        }
    };
}

id!(
    /// Names one account at the server. The first device picks it.
    AccountId,
    16
);
id!(
    /// Names one device of an account. Every device picks its own, and the recovery words
    /// have one too.
    DeviceId,
    16
);
id!(
    /// The keyed hash of a collection's name.
    CollectionId,
    32
);
id!(
    /// The keyed hash of a collection's and a record's name.
    RecordId,
    32
);
id!(
    /// Names one version of one record. A repair keeps it.
    WriteId,
    16
);
id!(
    /// Names one batch of writes, so that the server knows it when it comes again.
    BatchId,
    16
);
id!(
    /// Names a file that a record holds. New bytes are a new file.
    FileId,
    16
);
id!(
    /// SHA-256 of one encrypted part of a file.
    PartHash,
    32
);
id!(
    /// The hash of a row's epoch and ciphertext, without a label.
    RowHash,
    32
);
id!(
    /// Names one life of the server's database. It changes after a restore.
    Generation,
    16
);
id!(
    /// Names one line of edits: what one device wrote with one state file, while
    /// that file and the server agreed.
    Author,
    16
);
id!(
    /// All rows of an account in one value.
    #[derive(Default)]
    RowsSum,
    16
);

id!(
    /// Names one pairing. Only the two devices know it.
    PairingId,
    16
);
id!(
    /// SHA-256 of a device's token, which is all that the server stores of it.
    TokenHash,
    32
);
id!(
    /// The hash of all writes of a batch, from
    /// [`WriteBatch::digest`](crate::wire::WriteBatch::digest).
    BatchDigest,
    32
);
id!(
    /// A device's key, to which others encrypt: 1,184 bytes for ML-KEM-768 and
    /// 32 for X25519.
    PublicKey,
    1216
);

/// The secret with which a device signs in at the server.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Token(pub(crate) [u8; 32]);

impl Token {
    /// A new secret from the operating system's random source.
    #[must_use]
    pub fn random() -> Self {
        Self(random())
    }

    /// What the server gets to know when the device comes in, and compares later.
    #[must_use]
    pub fn hash(&self) -> TokenHash {
        TokenHash(Sha256::digest(self.0).into())
    }

    /// The text that goes into the `Authorization` header of a request. Keep it out of logs.
    #[must_use]
    pub fn to_text(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// Reads what [`to_text`](Self::to_text) wrote. Returns nothing for another text or
    /// length.
    #[must_use]
    pub fn from_text(text: &str) -> Option<Self> {
        URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok().map(Self)
    }
}

secret!(Token);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

/// Encrypted or wrapped bytes.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({})", self.0.len())
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        decode(deserializer).map(Self)
    }
}
