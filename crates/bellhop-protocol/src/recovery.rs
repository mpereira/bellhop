//! The recovery words that stand for a device of their own.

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
    /// New words for one account. Whoever has them can read all of it.
    #[must_use]
    pub fn random() -> Self {
        Self(Secret::random())
    }

    /// Every word that can be one of the 24, in alphabetical order, so that an app
    /// can complete what the user types or say which word is wrong.
    #[must_use]
    pub fn list() -> &'static [&'static str] {
        Language::English.word_list()
    }

    /// The words, with a space between them.
    #[must_use]
    pub fn to_text(&self) -> Zeroizing<String> {
        let words = Mnemonic::from_entropy_in(Language::English, &self.0.0);
        Zeroizing::new(words.expect("32 bytes make 24 words").to_string())
    }

    /// Reads what a person typed: the words alone, or a list with a number before each word
    /// and any text around the list. The last word holds a checksum.
    pub fn parse(text: &str) -> Result<Self, KeyError> {
        let text = Zeroizing::new(text.to_lowercase());
        let parts = text.split(|letter: char| !letter.is_alphanumeric());
        let mut words: Vec<_> = parts.filter(|part| !part.is_empty()).collect();
        let is_list = |list: &&[&str]| {
            let mut numbers = list.iter().step_by(2).zip(1..);
            numbers.all(|(part, number)| part.parse() == Ok(number))
        };
        if let Some(list) = words.windows(48).find(is_list) {
            words = list.iter().skip(1).step_by(2).copied().collect();
        }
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
        Token(self.derive(label!("recovery-token")).0)
    }

    /// The words' key pair comes from this, with [`KeyPair::from_seed`].
    #[must_use]
    pub fn seed(&self) -> Secret {
        self.derive(label!("recovery-key"))
    }

    /// With this the words check who made a bundle for them.
    #[must_use]
    pub fn proof(&self) -> Secret {
        self.derive(label!("recovery-proof"))
    }

    /// The words as a member of the account. It has an id and a public key like any other
    /// device, and an empty name.
    #[must_use]
    pub fn member(&self) -> Member {
        let id = self.derive(label!("recovery-id"));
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
        assert!(RecoveryWords::list().is_sorted());
        assert!(
            text.split(' ')
                .all(|word| RecoveryWords::list().contains(&word))
        );
        let typed = format!("  {}\n", text.to_uppercase().replace(' ', "  "));
        assert_eq!(RecoveryWords::parse(&typed), Ok(words));
        let mut fewer = text.split(' ').collect::<Vec<_>>();
        fewer.truncate(12);
        for wrong in ["", "hello", &fewer.join(" "), &text.replace(' ', "")] {
            assert_eq!(RecoveryWords::parse(wrong), Err(KeyError::Words), "{wrong}");
        }
    }
    #[test]
    fn a_numbered_list_is_read() {
        let words = RecoveryWords::random();
        let text = words.to_text();
        let list = |line: fn(usize, &str) -> String| -> String {
            let lines = text.split(' ').zip(1..);
            lines.map(|(word, number)| line(number, word)).collect()
        };
        let lines = list(|number, word| format!("{number}. {word}\n"));
        for typed in [
            lines.clone(),
            list(|number, word| format!("{number:02}) {} ", word.to_uppercase())),
            list(|number, word| format!("| {number} | {word} |\n")),
            // On 1 May, about is a word of the list.
            format!("Paper 1 about sync, 1 May 2027\n{lines}Page 1 of 1"),
            text.replace(' ', ", "),
        ] {
            assert_eq!(RecoveryWords::parse(&typed).as_ref(), Ok(&words), "{typed}");
        }
    }

    #[test]
    fn a_number_in_the_wrong_place_is_refused() {
        let text = RecoveryWords::random().to_text();
        let list = |number: fn(usize) -> usize| -> String {
            let lines = text.split(' ').zip(1..);
            lines
                .map(|(word, at)| format!("{}. {word}\n", number(at)))
                .collect()
        };
        assert!(RecoveryWords::parse(&list(|at| at)).is_ok());
        for wrong in [
            list(|at| at + 1),
            list(|at| if at == 8 { 7 } else { at }),
            list(|at| [at, 13, 12][usize::from(at == 12) + 2 * usize::from(at == 13)]),
            list(|at| at).replace("\n5. ", "\n5. zoo\n5. "),
            list(|at| at).replace("\n5. ", "\n"),
        ] {
            assert_eq!(
                RecoveryWords::parse(&wrong),
                Err(KeyError::Words),
                "{wrong}"
            );
        }
    }
}
