//! The keys of an account and the list of its devices, encrypted for one device.

use std::collections::BTreeSet;

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::{X25519HkdfSha256, XWingRejectNonContrib};
use hpke::{
    Deserializable, Kem, OpModeR, OpModeS, Serializable, single_shot_open, single_shot_seal,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::ids::{Bytes, DeviceId, PublicKey};
use crate::keys::{Keys, Secret};

const PROOF: &str = "bellhop/v2/bundle-proof\0";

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

/// X-Wing: X25519 and ML-KEM-768 in one key, so an attacker has to break both.
/// This form refuses a message whose X25519 part gives zero for every key.
type Hybrid = XWingRejectNonContrib;
type HybridKey = <Hybrid as Kem>::PublicKey;
type Encapsulated = <Hybrid as Kem>::EncappedKey;

/// The length of the ML-KEM part of a public key. The X25519 part follows.
const ML_KEM: usize = 1184;

/// The length of the encapsulated key: 1,088 bytes for ML-KEM and 32 for X25519.
const ENCAPSULATED: usize = 1120;

/// A key pair of X-Wing.
pub struct KeyPair {
    secret: <Hybrid as Kem>::PrivateKey,
    public: PublicKey,
}

impl KeyPair {
    #[must_use]
    pub fn from_seed(seed: &Secret) -> Self {
        let (secret, public) = Hybrid::derive_keypair(&seed.0);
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

/// HPKE in Base mode, which does not say who the sender is. The result starts
/// with the encapsulated key.
///
/// X-Wing looks at the X25519 part only when it opens a message. A public key
/// that gives zero for every sender would leave ML-KEM alone, so HPKE's own
/// X25519, which refuses such a key, tries it first.
pub(crate) fn seal(to: &PublicKey, info: &[u8], plain: &[u8]) -> Result<Vec<u8>, KeyError> {
    Deserializable::from_bytes(&to.0[ML_KEM..])
        .and_then(|x25519| X25519HkdfSha256::encap(&x25519, None))
        .map_err(|_| KeyError::Malformed)?;
    let to = HybridKey::from_bytes(&to.0).map_err(|_| KeyError::Malformed)?;
    let (start, sealed) = single_shot_seal::<ChaCha20Poly1305, HkdfSha256, Hybrid>(
        &OpModeS::Base,
        &to,
        info,
        plain,
        b"",
    )
    .map_err(|_| KeyError::Malformed)?;
    Ok([&start.to_bytes()[..], &sealed].concat())
}

pub(crate) fn open(
    me: &KeyPair,
    info: &[u8],
    message: &[u8],
) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    let parts = message.split_at_checked(ENCAPSULATED);
    let (start, sealed) = parts.ok_or(KeyError::Malformed)?;
    let start = Encapsulated::from_bytes(start).map_err(|_| KeyError::Malformed)?;
    single_shot_open::<ChaCha20Poly1305, HkdfSha256, Hybrid>(
        &OpModeR::Base,
        &me.secret,
        &start,
        info,
        sealed,
        b"",
    )
    .map(Zeroizing::new)
    .map_err(|_| KeyError::Forged)
}

/// Reads JSON for which the format has only one way to write it. A field that is
/// there twice, or that this version does not know, is refused. Else two
/// programs could read the same message differently.
pub(crate) fn read_exact<T: Serialize + DeserializeOwned>(plain: &[u8]) -> Result<T, KeyError> {
    let value = serde_json::from_slice(plain).map_err(|_| KeyError::Malformed)?;
    let again = serde_json::to_vec(&value).map(Zeroizing::new);
    match again {
        Ok(again) if again[..] == *plain => Ok(value),
        _ => Err(KeyError::Malformed),
    }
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
    /// Whether a device that is gone knew the proof of these recovery words. It
    /// could make a bundle that they take, so they have to be replaced.
    pub exposed: bool,
}

impl KeyBundle {
    #[must_use]
    pub fn ids(&self) -> BTreeSet<DeviceId> {
        self.members.iter().map(|member| member.id).collect()
    }

    /// The member that is the recovery words.
    #[must_use]
    pub fn words(&self) -> Option<&Member> {
        self.members.iter().find(|member| member.recovery.is_some())
    }

    /// Takes over from an older list whether the words are exposed. Each device
    /// looks for itself who is gone, because a stolen one could leave the list
    /// without saying so.
    pub fn follow(&mut self, old: &Self) {
        let here = |id| self.members.iter().any(|member| member.id == id);
        let gone = !old.members.iter().all(|member| here(member.id));
        // Words that differ in only one of the two are the old ones, changed by
        // somebody who does not say so.
        let same = self.words().zip(old.words());
        if same.is_some_and(|(new, old)| new.id == old.id || new.recovery == old.recovery) {
            self.exposed |= old.exposed || gone;
        }
    }

    pub(crate) fn encode(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(serde_json::to_vec(self).expect("a bundle has only text keys"))
    }

    pub(crate) fn decode(plain: &[u8]) -> Result<Self, KeyError> {
        let bundle: Self = read_exact(plain)?;
        if bundle.keys.vault.is_empty() {
            return Err(KeyError::Malformed);
        }
        Ok(bundle)
    }

    /// Encrypts the bundle for one member.
    ///
    /// A public key is not a secret, so encryption alone does not say who
    /// made a bundle. A proof for each older epoch does: who has the vault key
    /// of the member's newest epoch was a device of the account at that time.
    ///
    /// The message is the number of proofs, each proof with its epoch, and what
    /// HPKE made. Numbers are big-endian and have 4 bytes.
    pub fn seal(&self, member: &Member) -> Result<Bytes, KeyError> {
        let epoch = self.keys.epoch();
        let info = info(epoch, member.id);
        let sealed = seal(&member.public_key, &info, &self.encode())?;
        let old = self.keys.vault.range(..epoch);
        let old = old.filter_map(|(at, _)| Some((*at, self.keys.proof_key(*at)?)));
        let words = member.recovery.iter().map(|secret| (0, secret.clone()));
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
    /// key the device has, with its [`Keys::proof_key`], or 0 with the secret of
    /// the recovery words.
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
        let bundle = Self::decode(&open(pair, &info, sealed)?)?;
        if bundle.keys.epoch() != epoch {
            return Err(KeyError::Malformed);
        }
        Ok(bundle)
    }
}

fn info(epoch: u32, member: DeviceId) -> Vec<u8> {
    [&b"bellhop/v2/bundle\0"[..], &epoch.to_be_bytes(), &member.0].concat()
}

#[cfg(test)]
mod tests {
    use hpke::kem::XWing;
    use serde_json::Value;

    use super::*;

    /// The key pair, the encapsulation and the cipher are the ones of the
    /// standard, and not only the same as last time.
    #[test]
    fn the_key_exchange_is_the_one_of_the_hpke_draft() {
        let file = include_str!("../tests/vectors/hpke.json");
        let file: Value = serde_json::from_str(file).unwrap();
        let read = |name: &str| {
            serde_json::from_value::<Bytes>(file[name].clone())
                .unwrap()
                .0
        };
        let (secret, public) = Hybrid::derive_keypair(&read("key_material"));
        assert_eq!(public.to_bytes()[..], read("public_key"));
        let opened = single_shot_open::<ChaCha20Poly1305, HkdfSha256, Hybrid>(
            &OpModeR::Base,
            &secret,
            &Encapsulated::from_bytes(&read("encapsulated")).unwrap(),
            &read("info"),
            &read("ciphertext"),
            &read("associated_data"),
        );
        assert_eq!(opened, Ok(read("plaintext")));
    }

    #[test]
    fn a_message_needs_both_parts_of_the_key() {
        let [phone, other] = [(); 2].map(|()| KeyPair::from_seed(&Secret::random()));
        let sealed = seal(&phone.public, b"info", b"keys").unwrap();
        assert_eq!(open(&phone, b"info", &sealed).unwrap()[..], b"keys"[..]);

        // Who has only one of the two private keys is one of these two.
        let mut mixed = phone.public;
        mixed.0[ML_KEM..].copy_from_slice(&other.public.0[ML_KEM..]);
        let sealed = seal(&mixed, b"info", b"keys").unwrap();
        for pair in [&phone, &other] {
            assert_eq!(open(pair, b"info", &sealed), Err(KeyError::Forged));
        }

        // An X25519 part of zero gives zero with every key, so ML-KEM would be
        // alone. The other form of X-Wing takes it.
        let mut sealed = seal(&phone.public, b"info", b"keys").unwrap();
        sealed[1088..ENCAPSULATED].fill(0);
        assert_eq!(open(&phone, b"info", &sealed), Err(KeyError::Forged));
        let start = Encapsulated::from_bytes(&sealed[..ENCAPSULATED]).unwrap();
        assert!(Hybrid::decap(&phone.secret, None, &start).is_err());
        let lenient = Deserializable::from_bytes(&phone.secret.to_bytes()).unwrap();
        assert!(XWing::decap(&lenient, None, &start).is_ok());

        // The same for a public key: these points give zero for every sender.
        for point in [0, 1] {
            let mut weak = phone.public;
            weak.0[ML_KEM..].fill(0);
            weak.0[ML_KEM] = point;
            assert_eq!(seal(&weak, b"info", b"keys"), Err(KeyError::Malformed));
        }

        // What format 1 made, with X25519 alone.
        let (_, old) = X25519HkdfSha256::derive_keypair(&[1; 32]);
        for length in [4, 4000] {
            let (start, sealed) =
                single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
                    &OpModeS::Base,
                    &old,
                    b"info",
                    &vec![0; length],
                    b"",
                )
                .unwrap();
            let message = [&start.to_bytes()[..], &sealed].concat();
            assert!(open(&phone, b"info", &message).is_err());
        }

        // FIPS 203 refuses numbers that are not below 3329.
        let mut broken = phone.public;
        broken.0[..3].fill(255);
        assert_eq!(seal(&broken, b"info", b"keys"), Err(KeyError::Malformed));
    }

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
        keys.vault.insert(2, Secret::random());
        keys.vault.insert(3, Secret::random());
        let [first, second] = [1, 2].map(|at| keys.proof_key(at).unwrap());
        let (phone, pair) = member(None);
        let bundle = KeyBundle {
            keys,
            members: vec![phone.clone()],
            exposed: false,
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
        // The vault key itself makes no proof.
        let other = &bundle.keys.vault[&2];
        assert_eq!(open(&sealed, 3, phone.id, &pair, (2, other)), untrusted);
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
    fn a_bundle_that_is_written_in_another_way_is_refused() {
        let bundle = KeyBundle {
            keys: Keys::random(),
            members: vec![member(None).0],
            exposed: false,
        };
        let plain = String::from_utf8(bundle.encode().to_vec()).unwrap();
        assert_eq!(KeyBundle::decode(plain.as_bytes()), Ok(bundle.clone()));
        let key = serde_json::to_string(&bundle.keys.vault[&1]).unwrap();
        let other = serde_json::to_string(&Secret::random()).unwrap();
        let once = format!(r#""1":{key}"#);
        let twice = format!(r#""1":{other},"1":{key}"#);
        for (from, to) in [
            (&once[..], &twice[..]),
            (&once, &once.replacen('1', "01", 1)),
            (r#""exposed":false"#, r#""exposed":false,"exposed":false"#),
            (r#""exposed":false"#, r#""exposed":false,"new":1"#),
            (r#""exposed":false"#, r#""exposed": false"#),
            (r#"{"id":"#, r#"{"extra":"","id":"#),
            (r#""phone""#, r#""\u0070hone""#),
        ] {
            let changed = plain.replacen(from, to, 1);
            assert_ne!(changed, plain);
            let read = KeyBundle::decode(changed.as_bytes());
            assert_eq!(read, Err(KeyError::Malformed), "{to}");
        }
    }

    #[test]
    fn the_recovery_words_check_a_bundle_without_a_vault_key() {
        let proof = Secret::random();
        let (words, pair) = member(Some(proof.clone()));
        let bundle = KeyBundle {
            keys: Keys::random(),
            members: vec![words.clone()],
            exposed: false,
        };
        let sealed = bundle.seal(&words).unwrap();
        let opened = KeyBundle::open(&sealed, 1, words.id, &pair, (0, &proof));
        assert_eq!(opened, Ok(bundle));
        let other = KeyBundle::open(&sealed, 1, words.id, &pair, (0, &Secret::random()));
        assert_eq!(other, Err(KeyError::Untrusted));
    }
}
