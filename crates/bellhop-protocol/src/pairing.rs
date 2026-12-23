//! The messages with which a new device gets the keys of an account.
//!
//! The old device shows a code, and the new one reads it. Three messages go
//! through a slot at the server: the new device names itself, the old one opens
//! what the code committed to, and then sends the keys. Before that the person
//! compares six digits on both screens. Someone who photographed the code and
//! controls the server can only guess them, once.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bundle::{KeyBundle, KeyError, KeyPair, Member, open, seal};
use crate::ids::{Bytes, PublicKey, SlotId, TokenHash, random};
use crate::keys::Secret;

const START: &str = "bellhop1:";

/// What the old device shows, as text or as a picture. It holds no key of the
/// account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingCode {
    pub server: String,
    pub slot: SlotId,
    /// The server never sees it.
    pub secret: Secret,
    /// The hash of the [`Opening`].
    pub commitment: [u8; 32],
}

impl PairingCode {
    #[must_use]
    pub fn to_text(&self) -> String {
        let parts = [
            &self.slot.0[..],
            &self.secret.0,
            &self.commitment,
            self.server.as_bytes(),
        ];
        format!("{START}{}", URL_SAFE_NO_PAD.encode(parts.concat()))
    }

    pub fn parse(text: &str) -> Result<Self, KeyError> {
        let text = text.trim().strip_prefix(START).ok_or(KeyError::Code)?;
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| KeyError::Code)?;
        let (slot, rest) = bytes.split_first_chunk().ok_or(KeyError::Code)?;
        let (secret, rest) = rest.split_first_chunk().ok_or(KeyError::Code)?;
        let (commitment, server) = rest.split_first_chunk().ok_or(KeyError::Code)?;
        Ok(Self {
            server: String::from_utf8(server.to_vec()).map_err(|_| KeyError::Code)?,
            slot: SlotId(*slot),
            secret: Secret(*secret),
            commitment: *commitment,
        })
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        let key = self.secret.derive(&self.slot.0, "bellhop/v1/pairing-join");
        XChaCha20Poly1305::new(&key.0.into())
    }

    /// The digits that both devices show.
    #[must_use]
    pub fn digits(&self, join: &Bytes, opening: &Opening) -> String {
        let parts = [&opening.0[..], &Sha256::digest(&join.0)];
        let mac = self.secret.mac("bellhop/v1/pairing-digits\0", &parts);
        let number = u64::from_be_bytes(*mac.first_chunk().expect("a MAC has 32 bytes"));
        format!("{:06}", number % 1_000_000)
    }

    /// Everything that the last message belongs to.
    fn finish_info(&self, join: &Bytes, opening: &Opening) -> Vec<u8> {
        let start = &b"bellhop/v1/pairing-finish\0"[..];
        [start, &self.slot.0, &Sha256::digest(&join.0), &opening.0].concat()
    }
}

/// The first message: who the new device is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Join {
    pub member: Member,
    pub token: TokenHash,
}

impl Join {
    #[must_use]
    pub fn seal(&self, code: &PairingCode) -> Bytes {
        self.seal_with_nonce(code, random())
    }

    pub(crate) fn seal_with_nonce(&self, code: &PairingCode, nonce: [u8; 24]) -> Bytes {
        let plain = serde_json::to_vec(self).expect("a device has only text keys");
        let payload = Payload {
            msg: &plain,
            aad: &code.slot.0,
        };
        let sealed = code.cipher().encrypt(&XNonce::from(nonce), payload);
        let sealed = sealed.expect("the message is far below the cipher's limit");
        Bytes([&nonce[..], &sealed].concat())
    }

    pub fn open(message: &Bytes, code: &PairingCode) -> Result<Self, KeyError> {
        let (nonce, sealed) = message
            .0
            .split_first_chunk::<24>()
            .ok_or(KeyError::Malformed)?;
        let payload = Payload {
            msg: sealed,
            aad: &code.slot.0,
        };
        let plain = code.cipher().decrypt(&XNonce::from(*nonce), payload);
        let join: Self = serde_json::from_slice(&plain.map_err(|_| KeyError::Forged)?)
            .map_err(|_| KeyError::Malformed)?;
        if join.member.recovery.is_some() {
            return Err(KeyError::Malformed);
        }
        Ok(join)
    }
}

/// The second message: a random number and the key that signs the last message.
/// The code holds its hash, so nobody can choose it after the first message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening([u8; 64]);

impl Opening {
    #[must_use]
    pub fn new(pair: &KeyPair) -> Self {
        Self::with_number(random(), pair)
    }

    pub(crate) fn with_number(number: [u8; 32], pair: &KeyPair) -> Self {
        let mut bytes = [0; 64];
        bytes[..32].copy_from_slice(&number);
        bytes[32..].copy_from_slice(&pair.public().0);
        Self(bytes)
    }

    #[must_use]
    pub fn commitment(&self) -> [u8; 32] {
        Sha256::digest([&b"bellhop/v1/pairing-commitment\0"[..], &self.0].concat()).into()
    }

    #[must_use]
    pub fn message(&self) -> Bytes {
        Bytes(self.0.to_vec())
    }

    /// Reads the message and compares it with the code.
    pub fn check(message: &Bytes, code: &PairingCode) -> Result<Self, KeyError> {
        let bytes = message.0.as_slice().try_into();
        let opening = Self(bytes.map_err(|_| KeyError::Malformed)?);
        if opening.commitment() == code.commitment {
            Ok(opening)
        } else {
            Err(KeyError::Forged)
        }
    }

    fn public_key(&self) -> PublicKey {
        PublicKey::from_slice(&self.0[32..]).expect("the second half has 32 bytes")
    }
}

/// The last message: the keys, from the device that showed the code.
pub fn seal_finish(
    bundle: &KeyBundle,
    code: &PairingCode,
    join: (&Join, &Bytes),
    opening: &Opening,
    pair: &KeyPair,
) -> Result<Bytes, KeyError> {
    let info = code.finish_info(join.1, opening);
    let to = &join.0.member.public_key;
    seal(to, Some(pair), &info, &bundle.encode()).map(Bytes)
}

pub fn open_finish(
    message: &Bytes,
    code: &PairingCode,
    join: &Bytes,
    opening: &Opening,
    me: &KeyPair,
) -> Result<KeyBundle, KeyError> {
    let info = code.finish_info(join, opening);
    KeyBundle::decode(&open(me, Some(&opening.public_key()), &info, &message.0)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{DeviceId, Token};
    use crate::keys::Keys;

    fn device() -> (Join, KeyPair) {
        let pair = KeyPair::from_seed(&Secret::random());
        let member = Member {
            id: DeviceId::random(),
            name: "phone".into(),
            public_key: pair.public(),
            recovery: None,
        };
        let token = Token::random().hash();
        (Join { member, token }, pair)
    }

    #[test]
    fn a_pairing_accepts_only_its_own_messages() {
        let pair = KeyPair::from_seed(&Secret::random());
        let opening = Opening::new(&pair);
        let code = PairingCode {
            server: "https://sync.example".into(),
            slot: SlotId::random(),
            secret: Secret::random(),
            commitment: opening.commitment(),
        };
        assert_eq!(PairingCode::parse(&code.to_text()), Ok(code.clone()));
        for wrong in ["", "bellhop1:", "https://sync.example", "bellhop1:AAAA"] {
            assert_eq!(PairingCode::parse(wrong), Err(KeyError::Code));
        }

        let (join, phone) = device();
        let message = join.seal(&code);
        assert_eq!(Join::open(&message, &code), Ok(join.clone()));
        let other_code = PairingCode {
            secret: Secret::random(),
            ..code.clone()
        };
        assert_eq!(Join::open(&message, &other_code), Err(KeyError::Forged));
        let mut words = join.clone();
        words.member.recovery = Some(Secret::random());
        assert_eq!(
            Join::open(&words.seal(&code), &code),
            Err(KeyError::Malformed)
        );

        assert_eq!(Opening::check(&opening.message(), &code), Ok(opening));
        // The same number with another key, and another number.
        let stranger = KeyPair::from_seed(&Secret::random());
        let number = *opening.0.first_chunk().unwrap();
        for forged in [Opening::with_number(number, &stranger), Opening::new(&pair)] {
            let checked = Opening::check(&forged.message(), &code);
            assert_eq!(checked, Err(KeyError::Forged));
        }

        // Another first message almost always has other digits.
        let same = (0..20)
            .filter(|_| {
                let other = device().0.seal(&code);
                code.digits(&other, &opening) == code.digits(&message, &opening)
            })
            .count();
        assert!(same < 2);

        let bundle = KeyBundle {
            keys: Keys::random(),
            members: vec![join.member.clone()],
        };
        let finish = |pair| seal_finish(&bundle, &code, (&join, &message), &opening, pair).unwrap();
        let read = |finish: &Bytes, join| open_finish(finish, &code, join, &opening, &phone);
        assert_eq!(read(&finish(&pair), &message), Ok(bundle.clone()));
        assert_eq!(read(&finish(&stranger), &message), Err(KeyError::Forged));
        let other_join = join.seal(&code);
        assert_eq!(read(&finish(&pair), &other_join), Err(KeyError::Forged));
    }
}
