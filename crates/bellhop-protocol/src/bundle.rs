//! The keys of an account and the list of its devices, encrypted for one device.

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{
    Deserializable, Kem, OpModeR, OpModeS, Serializable, single_shot_open, single_shot_seal,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::ids::{Bytes, DeviceId, PublicKey};
use crate::keys::{Keys, Secret};

const PROOF: &str = "bellhop/v1/bundle-proof\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("the message was changed or is for another device")]
    Forged,
    #[error("the message does not follow the format")]
    Malformed,
    #[error("the new keys come from a device that does not know this device's keys")]
    Untrusted,
    #[error("the pairing code is not complete")]
    Code,
    #[error("these are not the 24 words of a recovery")]
    Words,
}

/// An X25519 key pair.
pub struct KeyPair {
    secret: <X25519HkdfSha256 as Kem>::PrivateKey,
    public: PublicKey,
}

impl KeyPair {
    #[must_use]
    pub fn from_seed(seed: &Secret) -> Self {
        let (secret, public) = X25519HkdfSha256::derive_keypair(&seed.0);
        Self {
            secret,
            public: PublicKey(public.to_bytes().into()),
        }
    }

    #[must_use]
    pub fn public(&self) -> PublicKey {
        self.public
    }
}

type HpkeKey = <X25519HkdfSha256 as Kem>::PublicKey;

fn hpke_key(key: &PublicKey) -> Result<HpkeKey, KeyError> {
    HpkeKey::from_bytes(&key.0).map_err(|_| KeyError::Malformed)
}

/// HPKE (RFC 9180), in Auth mode when there is a sender. The result starts with
/// the encapsulated key.
pub(crate) fn seal(
    to: &PublicKey,
    from: Option<&KeyPair>,
    info: &[u8],
    plain: &[u8],
) -> Result<Vec<u8>, KeyError> {
    let mode = match from {
        Some(pair) => OpModeS::Auth((pair.secret.clone(), hpke_key(&pair.public)?)),
        None => OpModeS::Base,
    };
    let (start, sealed) = single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
        &mode,
        &hpke_key(to)?,
        info,
        plain,
        b"",
    )
    .map_err(|_| KeyError::Malformed)?;
    Ok([&start.to_bytes()[..], &sealed].concat())
}

pub(crate) fn open(
    me: &KeyPair,
    from: Option<&PublicKey>,
    info: &[u8],
    message: &[u8],
) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    let mode = match from {
        Some(key) => OpModeR::Auth(hpke_key(key)?),
        None => OpModeR::Base,
    };
    let (start, sealed) = message.split_at_checked(32).ok_or(KeyError::Malformed)?;
    let start = <X25519HkdfSha256 as Kem>::EncappedKey::from_bytes(start)
        .map_err(|_| KeyError::Malformed)?;
    single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
        &mode, &me.secret, &start, info, sealed, b"",
    )
    .map(Zeroizing::new)
    .map_err(|_| KeyError::Forged)
}

/// A device that the others give their keys to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: DeviceId,
    pub name: String,
    pub public_key: PublicKey,
    /// Only the member that is the recovery words has it. The words know no
    /// vault key, and with this they see who made a bundle for them.
    pub recovery: Option<Secret>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBundle {
    pub keys: Keys,
    pub members: Vec<Member>,
}

impl KeyBundle {
    pub(crate) fn encode(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(serde_json::to_vec(self).expect("a bundle has only text keys"))
    }

    pub(crate) fn decode(plain: &[u8]) -> Result<Self, KeyError> {
        let bundle: Self = serde_json::from_slice(plain).map_err(|_| KeyError::Malformed)?;
        if bundle.keys.vault.is_empty() {
            return Err(KeyError::Malformed);
        }
        Ok(bundle)
    }

    /// Encrypts the bundle for one member.
    ///
    /// The server knows every public key, so encryption alone does not say who
    /// made a bundle. A proof for each older epoch does: who has the vault key
    /// of the member's newest epoch was a device of the account at that time.
    ///
    /// The message is the number of proofs, each proof with its epoch, and what
    /// HPKE made. Numbers are big-endian and have 4 bytes.
    pub fn seal(&self, member: &Member) -> Result<Bytes, KeyError> {
        let epoch = self.keys.epoch();
        let info = info(epoch, member.id);
        let sealed = seal(&member.public_key, None, &info, &self.encode())?;
        let old = self.keys.vault.range(..epoch).map(|(at, key)| (*at, key));
        let words = member.recovery.iter().map(|secret| (0, secret));
        let proofs: Vec<_> = words.chain(old).collect();
        let count = u32::try_from(proofs.len()).map_err(|_| KeyError::Malformed)?;
        let mut message = count.to_be_bytes().to_vec();
        for (at, secret) in proofs {
            let at = at.to_be_bytes();
            message.extend(at);
            message.extend(secret.mac(PROOF, &[&at, &info, &sealed]));
        }
        message.extend(sealed);
        Ok(Bytes(message))
    }

    /// Decrypts the bundle of `epoch`. `known` is the newest epoch whose vault
    /// key the device has, or 0 with the secret of the recovery words.
    pub fn open(
        message: &Bytes,
        epoch: u32,
        me: DeviceId,
        pair: &KeyPair,
        known: (u32, &Secret),
    ) -> Result<Self, KeyError> {
        let (count, rest) = message.0.split_first_chunk().ok_or(KeyError::Malformed)?;
        let length = usize::try_from(u32::from_be_bytes(*count))
            .ok()
            .and_then(|count| count.checked_mul(36))
            .ok_or(KeyError::Malformed)?;
        let (proofs, sealed) = rest.split_at_checked(length).ok_or(KeyError::Malformed)?;
        let info = info(epoch, me);
        let at = known.0.to_be_bytes();
        let mut proofs = proofs
            .as_chunks::<36>()
            .0
            .iter()
            .map(|proof| proof.split_at(4));
        let proof = proofs.find(|(epoch, _)| *epoch == at);
        if !proof.is_some_and(|(_, mac)| known.1.verify(PROOF, &[&at, &info, sealed], mac)) {
            return Err(KeyError::Untrusted);
        }
        let bundle = Self::decode(&open(pair, None, &info, sealed)?)?;
        if bundle.keys.epoch() != epoch {
            return Err(KeyError::Malformed);
        }
        Ok(bundle)
    }
}

fn info(epoch: u32, member: DeviceId) -> Vec<u8> {
    [&b"bellhop/v1/bundle\0"[..], &epoch.to_be_bytes(), &member.0].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(recovery: Option<Secret>) -> (Member, KeyPair) {
        let pair = KeyPair::from_seed(&Secret::random());
        let member = Member {
            id: DeviceId::random(),
            name: "phone".into(),
            public_key: pair.public(),
            recovery,
        };
        (member, pair)
    }

    #[test]
    fn a_bundle_opens_only_for_its_member_with_a_proof() {
        let mut keys = Keys::random();
        let first = keys.vault[&1].clone();
        let second = Secret::random();
        keys.vault.insert(2, second.clone());
        keys.vault.insert(3, Secret::random());
        let (phone, pair) = member(None);
        let bundle = KeyBundle {
            keys,
            members: vec![phone.clone()],
        };
        let sealed = bundle.seal(&phone).unwrap();
        let open = |sealed: &Bytes, epoch, id, pair, known| {
            KeyBundle::open(sealed, epoch, id, pair, known)
        };
        assert_eq!(
            open(&sealed, 3, phone.id, &pair, (2, &second)),
            Ok(bundle.clone())
        );
        assert_eq!(
            open(&sealed, 3, phone.id, &pair, (1, &first)),
            Ok(bundle.clone())
        );

        let untrusted = Err(KeyError::Untrusted);
        let other = Secret::random();
        assert_eq!(open(&sealed, 3, phone.id, &pair, (2, &other)), untrusted);
        assert_eq!(open(&sealed, 3, phone.id, &pair, (0, &first)), untrusted);
        assert_eq!(open(&sealed, 4, phone.id, &pair, (2, &second)), untrusted);
        assert_eq!(
            open(&sealed, 3, DeviceId::random(), &pair, (2, &second)),
            untrusted
        );
        let (_, stranger) = member(None);
        let forged = open(&sealed, 3, phone.id, &stranger, (2, &second));
        assert_eq!(forged, Err(KeyError::Forged));
        for at in 0..sealed.0.len() {
            let mut changed = sealed.clone();
            changed.0[at] ^= 1;
            let both = [(1, &first), (2, &second)];
            // A changed proof leaves the others valid.
            let opened = both.map(|known| open(&changed, 3, phone.id, &pair, known).is_ok());
            assert_ne!(opened, [true, true], "byte {at}");
        }
        assert!(open(&Bytes(vec![255; 4]), 3, phone.id, &pair, (2, &second)).is_err());
    }

    #[test]
    fn the_recovery_words_check_a_bundle_without_a_vault_key() {
        let proof = Secret::random();
        let (words, pair) = member(Some(proof.clone()));
        let bundle = KeyBundle {
            keys: Keys::random(),
            members: vec![words.clone()],
        };
        let sealed = bundle.seal(&words).unwrap();
        let opened = KeyBundle::open(&sealed, 1, words.id, &pair, (0, &proof));
        assert_eq!(opened, Ok(bundle));
        let other = KeyBundle::open(&sealed, 1, words.id, &pair, (0, &Secret::random()));
        assert_eq!(other, Err(KeyError::Untrusted));
    }
}
