//! The recovery words that stand for a device of their own.

use std::fmt;

use bip39::{Language, Mnemonic};
use zeroize::Zeroizing;

use crate::bundle::{KeyError, KeyPair, Member};
use crate::ids::{DeviceId, Token, random};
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

    #[must_use]
    pub fn seed(&self) -> Secret {
        self.derive(label!("recovery-key"))
    }

    /// With this the words check who made a bundle for them.
    #[must_use]
    pub fn proof(&self) -> Secret {
        self.derive(label!("recovery-proof"))
    }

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

/// Words that the user has not typed back yet. Show them, and ask for three of
/// them back, so that nobody loses the old ones for some that are on no paper.
#[derive(Debug)]
pub struct PendingRecoveryWords {
    words: RecoveryWords,
    asked: [usize; 3],
}

/// Four words of one paper, for four buttons. One of them is right.
#[derive(Clone, PartialEq, Eq)]
pub struct WordChoice {
    /// Which word to ask for. The first word has number 1.
    pub number: usize,
    /// In alphabetical order, and always the same ones.
    pub words: [&'static str; 4],
}

impl PendingRecoveryWords {
    #[must_use]
    pub fn random() -> Self {
        let [a, b, c] = random::<3>().map(|byte| usize::from(byte % 8));
        Self {
            words: RecoveryWords::random(),
            asked: [a + 1, b + 9, c + 17],
        }
    }

    #[must_use]
    pub fn words(&self) -> &RecoveryWords {
        &self.words
    }

    /// Which words to ask for. The first word has number 1.
    #[must_use]
    pub fn asked(&self) -> [usize; 3] {
        self.asked
    }

    /// The same question with four buttons for each word, for an app without a field to type
    /// in. After a wrong one, show all words again.
    #[must_use]
    pub fn choices(&self) -> [WordChoice; 3] {
        let paper = Mnemonic::from_entropy_in(Language::English, &self.words.0.0);
        let paper: Vec<_> = paper.expect("32 bytes make 24 words").words().collect();
        self.asked.map(|number| {
            // Each seventh word meets all 24. A paper can have fewer than four different ones.
            let others = (0..24).map(|step| paper[(number - 1 + 7 * step) % 24]);
            let mut words = Vec::new();
            for word in others.chain(RecoveryWords::list().iter().copied()) {
                if words.len() < 4 && !words.contains(&word) {
                    words.push(word);
                }
            }
            words.sort_unstable();
            let words = words.try_into().expect("the list has more than four words");
            WordChoice { number, words }
        })
    }

    #[must_use]
    pub fn confirmed_by(&self, typed: &[impl AsRef<str>; 3]) -> bool {
        let text = self.words.to_text();
        let words: Vec<_> = text.split(' ').collect();
        let mut both = self.asked.iter().zip(typed);
        both.all(|(at, typed)| words[at - 1] == typed.as_ref().trim().to_lowercase())
    }
}

impl fmt::Debug for RecoveryWords {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryWords(..)")
    }
}

impl fmt::Debug for WordChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WordChoice({}, ..)", self.number)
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

    #[test]
    fn a_choice_has_the_right_word_once() {
        // The second paper has one word 23 times.
        for words in [RecoveryWords::random(), RecoveryWords(Secret([0; 32]))] {
            let new = PendingRecoveryWords {
                words,
                ..PendingRecoveryWords::random()
            };
            let text = new.words().to_text();
            let paper: Vec<_> = text.split(' ').collect();
            for (choice, asked) in new.choices().into_iter().zip(new.asked()) {
                assert_eq!(choice.number, asked);
                assert!(choice.words.contains(&paper[asked - 1]));
                assert!(choice.words.is_sorted_by(|one, next| one < next));
                assert_eq!(format!("{choice:?}"), format!("WordChoice({asked}, ..)"));
            }
            // A window that draws itself again shows the same buttons.
            assert_eq!(new.choices(), new.choices());
        }
    }
}
