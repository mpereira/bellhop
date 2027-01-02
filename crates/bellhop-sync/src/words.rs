//! The recovery words on a screen and on paper.

use std::fmt;

use bellhop_protocol::ids::random;
use bellhop_protocol::recovery::RecoveryWords as Words;
use zeroize::Zeroizing;

use crate::devices::DeviceId;
use crate::error::{Cause, Error};

/// 24 words that bring the account back. Show them, and never store them. `Debug` does not
/// print them.
#[derive(Clone, Debug)]
pub struct RecoveryWords(pub(crate) Words);

impl RecoveryWords {
    /// Every word that can be one of the 24, in alphabetical order, so that an app
    /// can complete what the user types or say which word is wrong.
    #[must_use]
    pub fn list() -> &'static [&'static str] {
        Words::list()
    }

    /// Reads what a person typed: the words alone, or a list with a number before each word
    /// and any text around the list. The last word holds a checksum, so a typing mistake fails
    /// with [`PromptReason::Words`](crate::PromptReason::Words).
    pub fn parse(text: &str) -> Result<Self, Error> {
        Ok(Self(Words::parse(text).map_err(Cause::Keys)?))
    }

    /// Three characters that tell two papers apart, such as for "Paper K7M". Show them with the
    /// words, so that your user writes them down too.
    ///
    /// They prove nothing. New words from
    /// [`Bellhop::prepare_recovery_words`](crate::Bellhop::prepare_recovery_words) never have
    /// those that
    /// [`Bellhop::recovery_words_status`](crate::Bellhop::recovery_words_status) has then. A paper
    /// that this device does not know can have the same ones, such as one from another device. And
    /// when it knows papers with all 4096 codes, no other is left.
    #[must_use]
    pub fn short_id(&self) -> String {
        DeviceId(self.0.member().id).short()
    }

    /// The words, with a space between them. Its memory is cleared after use.
    #[must_use]
    pub fn to_text(&self) -> Zeroizing<String> {
        self.0.to_text()
    }
}

/// Words that the user has not typed back yet. Show them, and ask for three of
/// them back, so that no account relies on words that are on no paper.
///
/// They come from
/// [`Bellhop::prepare_first_recovery_words`](crate::Bellhop::prepare_first_recovery_words) for a
/// new account, and from
/// [`Bellhop::prepare_recovery_words`](crate::Bellhop::prepare_recovery_words) for one that is
/// there. Bellhop holds them, so your app keeps them only for its page.
#[derive(Clone, Debug)]
pub struct PendingRecoveryWords {
    words: RecoveryWords,
    asked: [usize; 3],
}

/// Four words of one paper, for four buttons. One of them is right.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WordChoice {
    /// Which word to ask for. The first word has number 1.
    pub number: usize,
    /// In alphabetical order, and always the same ones.
    pub words: [&'static str; 4],
}

impl PendingRecoveryWords {
    pub(crate) fn random() -> Self {
        let [a, b, c] = random::<3>().map(|byte| usize::from(byte % 8));
        Self {
            words: RecoveryWords(Words::random()),
            asked: [a + 1, b + 9, c + 17],
        }
    }

    /// All 24, for the page that shows them.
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
        let text = self.words.to_text();
        let word = |word| RecoveryWords::list().iter().find(|it| **it == word);
        let paper: Vec<_> = text.split(' ').filter_map(word).copied().collect();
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

    /// Whether these are the words for [`PendingRecoveryWords::asked`], in the same order.
    /// Capitals and spaces around a word do not matter. The call that takes the words into use
    /// checks this too, so ask it only to show a mistake earlier.
    #[must_use]
    pub fn confirmed_by(&self, typed: &[impl AsRef<str>; 3]) -> bool {
        let text = self.words.to_text();
        let words: Vec<_> = text.split(' ').collect();
        let mut both = self.asked.iter().zip(typed);
        both.all(|(at, typed)| words[at - 1] == typed.as_ref().trim().to_lowercase())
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
    fn a_choice_has_the_right_word_once() {
        // The second paper has one word 23 times.
        let zeros = RecoveryWords::parse(&format!("{}art", "abandon ".repeat(23))).unwrap();
        for words in [RecoveryWords(Words::random()), zeros] {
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
