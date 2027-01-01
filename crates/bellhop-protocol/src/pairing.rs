//! The messages with which a new device gets the keys of an account.
//!
//! The old device shows a code, and the new one reads it. Three messages go
//! through the server: the new device names itself, the old one opens
//! what the code committed to, and then sends the keys. Before that the user
//! compares six digits on both screens. Someone who photographed the code and
//! controls the server can only guess them, once.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::bundle::{KeyBundle, KeyError, KeyPair, Member, open, read_exact, seal};
use crate::ids::{Bytes, PairingId, TokenHash, random};
use crate::keys::Secret;

const START: &str = concat!("bellhop-", format_name!(), ":");

/// What the old device shows, as text or as a picture. It holds no key of the
/// account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingCode {
    /// The address of the server, so that your user does not type it on the new device.
    pub server: String,
    /// The pairing that this code is for.
    pub pairing: PairingId,
    /// The server never sees it.
    pub secret: Secret,
    /// The hash of the [`Opening`].
    pub commitment: [u8; 32],
}

impl PairingCode {
    /// The text of the code. Show it as a QR code, or let your user copy it.
    ///
    /// Who has it can take part in the pairing until it closes, so keep it out of logs.
    #[must_use]
    pub fn to_text(&self) -> String {
        let parts = [
            &self.pairing.0[..],
            &self.secret.0,
            &self.commitment,
            self.server.as_bytes(),
        ];
        format!("{START}{}", URL_SAFE_NO_PAD.encode(parts.concat()))
    }

    /// Reads a code, with or without spaces around it. Fails with [`KeyError::Code`] when it
    /// is not complete, and with [`KeyError::OtherFormat`] when another version of the app
    /// made it.
    pub fn parse(text: &str) -> Result<Self, KeyError> {
        let text = text.trim();
        let Some(text) = text.strip_prefix(START) else {
            let start = text.split_once(':').map_or("", |(start, _)| start);
            return Err(match start.strip_prefix("bellhop") {
                Some(_) => KeyError::OtherFormat,
                None => KeyError::Code,
            });
        };
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| KeyError::Code)?;
        let (pairing, rest) = bytes.split_first_chunk().ok_or(KeyError::Code)?;
        let (secret, rest) = rest.split_first_chunk().ok_or(KeyError::Code)?;
        let (commitment, server) = rest.split_first_chunk().ok_or(KeyError::Code)?;
        Ok(Self {
            server: String::from_utf8(server.to_vec()).map_err(|_| KeyError::Code)?,
            pairing: PairingId(*pairing),
            secret: Secret(*secret),
            commitment: *commitment,
        })
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        let key = self.secret.derive(&self.pairing.0, label!("pairing-join"));
        XChaCha20Poly1305::new(&key.0.into())
    }

    /// The digits that both devices show.
    #[must_use]
    pub fn digits(&self, join: &Bytes, opening: &Opening) -> String {
        let parts = [&opening.0[..], &Sha256::digest(&join.0)];
        let key = (self.secret).derive(&self.pairing.0, label!("pairing-digits-key"));
        let mac = key.mac(label!("pairing-digits\0"), &parts);
        let number = u64::from_be_bytes(*mac.first_chunk().expect("a MAC has 32 bytes"));
        format!("{:06}", number % 1_000_000)
    }

    /// Everything that the last message belongs to.
    fn finish_info(&self, join: &Bytes, opening: &Opening) -> Vec<u8> {
        let start = label!("pairing-finish\0").as_bytes();
        [start, &self.pairing.0, &Sha256::digest(&join.0), &opening.0].concat()
    }
}

/// The first message: who the new device is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Join {
    /// The new device, as the others will know it.
    pub member: Member,
    /// The hash of the token that the new device will sign in with.
    pub token: TokenHash,
}

impl Join {
    /// Encrypts the message with the secret from the code, with a new random nonce.
    #[must_use]
    pub fn seal(&self, code: &PairingCode) -> Bytes {
        self.seal_with_nonce(code, random())
    }

    pub(crate) fn seal_with_nonce(&self, code: &PairingCode, nonce: [u8; 24]) -> Bytes {
        let plain = serde_json::to_vec(self).expect("a device has only text keys");
        let payload = Payload {
            msg: &plain,
            aad: &code.pairing.0,
        };
        let sealed = code.cipher().encrypt(&XNonce::from(nonce), payload);
        let sealed = sealed.expect("the message is far below the cipher's limit");
        Bytes([&nonce[..], &sealed].concat())
    }

    /// Decrypts the message on the old device. Fails when it was made for another code, does
    /// not follow the format, or says that it is the recovery words.
    pub fn open(message: &Bytes, code: &PairingCode) -> Result<Self, KeyError> {
        let (nonce, sealed) = message
            .0
            .split_first_chunk::<24>()
            .ok_or(KeyError::Malformed)?;
        let payload = Payload {
            msg: sealed,
            aad: &code.pairing.0,
        };
        let plain = code.cipher().decrypt(&XNonce::from(*nonce), payload);
        let join: Self = read_exact(&plain.map_err(|_| KeyError::Forged)?)?;
        if join.member.recovery.is_some() {
            return Err(KeyError::Malformed);
        }
        Ok(join)
    }
}

/// The second message: a random number and the hash of the voucher. The code
/// holds its hash, so nobody can choose it after the first message.
///
/// The voucher is a secret of the old device, which goes out only inside the
/// last message. So a last message that holds it comes from the device that
/// showed the code. X-Wing itself cannot say who the sender is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening([u8; 64]);

impl Opening {
    /// Takes a new random number, and the hash of the voucher.
    #[must_use]
    pub fn new(voucher: &Secret) -> Self {
        Self::with_number(random(), voucher)
    }

    pub(crate) fn with_number(number: [u8; 32], voucher: &Secret) -> Self {
        let mut bytes = [0; 64];
        bytes[..32].copy_from_slice(&number);
        bytes[32..].copy_from_slice(&voucher_hash(&voucher.0));
        Self(bytes)
    }

    /// The hash that goes into the pairing code.
    #[must_use]
    pub fn commitment(&self) -> [u8; 32] {
        Sha256::digest([label!("pairing-commitment\0").as_bytes(), &self.0].concat()).into()
    }

    /// The bytes that go through the server once the first message is there.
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
}

fn voucher_hash(voucher: &[u8; 32]) -> [u8; 32] {
    Sha256::digest([label!("pairing-voucher\0").as_bytes(), voucher].concat()).into()
}

/// The last message: the keys, from the device that showed the code.
pub fn seal_finish(
    bundle: &KeyBundle,
    code: &PairingCode,
    join: (&Join, &Bytes),
    opening: &Opening,
    voucher: &Secret,
) -> Result<Bytes, KeyError> {
    let info = code.finish_info(join.1, opening);
    let plain = Zeroizing::new([&voucher.0[..], &bundle.encode()].concat());
    seal(&join.0.member.public_key, &info, &plain).map(Bytes)
}

/// Decrypts the last message on the new device. Fails when it is for another pairing, or when
/// its voucher is not the one that `opening` has the hash of.
pub fn open_finish(
    message: &Bytes,
    code: &PairingCode,
    join: &Bytes,
    opening: &Opening,
    me: &KeyPair,
) -> Result<KeyBundle, KeyError> {
    let info = code.finish_info(join, opening);
    let plain = open(me, &info, &message.0)?;
    let (voucher, bundle) = plain.split_first_chunk().ok_or(KeyError::Malformed)?;
    if voucher_hash(voucher) != opening.0[32..] {
        return Err(KeyError::Forged);
    }
    KeyBundle::decode(bundle)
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
        let voucher = Secret::random();
        let opening = Opening::new(&voucher);
        let code = PairingCode {
            server: "https://sync.example".into(),
            pairing: PairingId::random(),
            secret: Secret::random(),
            commitment: opening.commitment(),
        };
        assert_eq!(PairingCode::parse(&code.to_text()), Ok(code.clone()));
        let bare = START.to_owned() + "AAAA";
        for wrong in ["", START, "https://sync.example", "bellhop", &bare] {
            assert_eq!(PairingCode::parse(wrong), Err(KeyError::Code));
        }
        for other in ["bellhop2:", "bellhop-v9:", "bellhop-v1:"] {
            let code = code.to_text().replace(START, other);
            assert_eq!(PairingCode::parse(&code), Err(KeyError::OtherFormat));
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
        // The same number with another voucher, and another number.
        let stranger = Secret::random();
        let number = *opening.0.first_chunk().unwrap();
        for forged in [
            Opening::with_number(number, &stranger),
            Opening::new(&voucher),
        ] {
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
            exposed: false,
        };
        let finish =
            |voucher| seal_finish(&bundle, &code, (&join, &message), &opening, voucher).unwrap();
        let read = |finish: &Bytes, join| open_finish(finish, &code, join, &opening, &phone);
        assert_eq!(read(&finish(&voucher), &message), Ok(bundle.clone()));
        assert_eq!(read(&finish(&stranger), &message), Err(KeyError::Forged));
        let other_join = join.seal(&code);
        assert_eq!(read(&finish(&voucher), &other_join), Err(KeyError::Forged));
    }
}
