//! The 24 words that stand for a device of their own.

use std::fmt;

use bip39::{Language, Mnemonic};
use zeroize::Zeroizing;

use crate::bundle::{KeyError, KeyPair, Member};
use crate::ids::{DeviceId, Token};
use crate::keys::Secret;

/// The words of BIP-39 for 32 random bytes. Everything that signs in and
/// decrypts is derived from the bytes, so the words are enough.
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryWords(Secret);

impl RecoveryWords {
    #[must_use]
    pub fn random() -> Self {
        Self(Secret::random())
    }

    /// The words, with a space between them.
    #[must_use]
    pub fn to_text(&self) -> Zeroizing<String> {
        let words = Mnemonic::from_entropy_in(Language::English, &self.0.0);
        Zeroizing::new(words.expect("32 bytes make 24 words").to_string())
    }

    /// Reads what a person typed. The last word holds a checksum.
    pub fn parse(text: &str) -> Result<Self, KeyError> {
        let words: Vec<_> = text.split_whitespace().map(str::to_lowercase).collect();
        let text = Zeroizing::new(words.join(" "));
        let words =
            Mnemonic::parse_in(Language::English, text.as_str()).map_err(|_| KeyError::Words)?;
        let bytes = Zeroizing::new(words.to_entropy());
        let bytes = bytes.as_slice().try_into().map_err(|_| KeyError::Words)?;
        Ok(Self(Secret(bytes)))
    }

    fn derive(&self, label: &str) -> Secret {
        self.0.derive(b"", label)
    }

    /// With this the words sign in at the server.
    #[must_use]
    pub fn token(&self) -> Token {
        Token(self.derive("bellhop/v1/recovery-token").0)
    }

    #[must_use]
    pub fn seed(&self) -> Secret {
        self.derive("bellhop/v1/recovery-key")
    }

    /// With this the words check who made a bundle for them.
    #[must_use]
    pub fn proof(&self) -> Secret {
        self.derive("bellhop/v1/recovery-proof")
    }

    #[must_use]
    pub fn member(&self) -> Member {
        let id = self.derive("bellhop/v1/recovery-id");
        Member {
            id: DeviceId::from_slice(&id.0[..16]).expect("16 bytes"),
            name: String::new(),
            public_key: KeyPair::from_seed(&self.seed()).public(),
            recovery: Some(self.proof()),
        }
    }
}

impl fmt::Debug for RecoveryWords {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryWords(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_survive_the_way_over_paper() {
        let words = RecoveryWords::random();
        let text = words.to_text();
        assert_eq!(text.split(' ').count(), 24);
        let typed = format!("  {}\n", text.to_uppercase().replace(' ', "  "));
        assert_eq!(RecoveryWords::parse(&typed), Ok(words));
        let mut fewer = text.split(' ').collect::<Vec<_>>();
        fewer.truncate(12);
        for wrong in ["", "hello", &fewer.join(" "), &text.replace(' ', "")] {
            assert_eq!(RecoveryWords::parse(wrong), Err(KeyError::Words), "{wrong}");
        }
    }
}
