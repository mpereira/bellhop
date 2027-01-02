//! Which devices are in the account, and its recovery words.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;
use std::time::SystemTime;

use bellhop_protocol::bundle::KeyBundle;
use bellhop_protocol::ids;
use bellhop_protocol::wire::Call;
use serde::{Deserialize, Serialize};

use crate::access::{Access, Change};
use crate::bellhop::Bellhop;
use crate::engine::CancelToken;
use crate::error::{Cause, Error, Seen};
use crate::words::PendingRecoveryWords;

/// The id of a device. It is one text, also in JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(pub(crate) ids::DeviceId);

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.to_text())
    }
}

impl FromStr for DeviceId {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let id = ids::DeviceId::from_text(text).ok_or(Cause::DeviceId)?;
        Ok(Self(id))
    }
}

impl DeviceId {
    /// Three characters for a screen.
    pub(crate) fn short(self) -> String {
        // No two of these look or sound alike.
        const CHARACTERS: &[u8; 16] = b"234679FHKLMPRWXY";
        let [first, second, ..] = self.0.0;
        [first >> 4, first & 15, second >> 4]
            .map(|digit| char::from(CHARACTERS[usize::from(digit)]))
            .iter()
            .collect()
    }
}

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Device {
    /// What each call about this device takes. A device that pairs again gets another one.
    pub id: DeviceId,
    /// What your user calls it. Two devices can have the same name, so show
    /// [`Device::short_id`] next to it. Another device picks the name, so cut a long one on
    /// your page.
    pub name: String,
    /// Whether your app runs on it. It cannot remove itself: that is [`Bellhop::disconnect`].
    pub is_this_one: bool,
    /// Another device added it. Pass the id to [`Bellhop::acknowledge_devices`] when the user
    /// has seen it.
    pub is_new: bool,
    /// The start of the day on which it last synced, in UTC, as the server told
    /// this device in its last sync or change of the devices. There is none before
    /// the first of them after the app starts. For this device itself, it can be the
    /// day of the sync before.
    pub last_synced: Option<SystemTime>,
}

impl Device {
    /// Three characters that tell two devices with one name apart. They come from
    /// the id, so they are the same on each device and never change.
    ///
    /// They prove nothing: whoever adds a device can pick them, and two devices can
    /// have the same ones. A call to this library takes the id.
    #[must_use]
    pub fn short_id(&self) -> String {
        self.id.short()
    }
}

/// What the user should do about the recovery words that are in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WordsState {
    /// Nothing.
    Current,
    /// Replace them. A device that is gone could use them to lead a recovery to
    /// an account of its own, together with the server.
    Exposed,
    /// Another device replaced them. Ask whether the user has the new ones. After a yes, call
    /// [`Bellhop::acknowledge_recovery_words`], and else replace them again.
    Replaced,
    /// Replace them. The server left them out, so none work.
    Missing,
}

/// What your user does with the papers of [`RecoveryWordsStatus::written_short_ids`]. These have
/// the words that this device showed, and those that were in use before them, which another device
/// can have shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WrittenWords {
    /// Keep all of them. Any can be the right ones, or the newest ones work and a device that was
    /// removed could know them.
    ///
    /// It does not say which of the two it is, because your app can see the same after a lost
    /// answer and after a removal. So do not say that the new words failed, or that they work.
    /// [`RecoveryWordsStatus::state`] says whether your user needs new ones.
    KeepAll,
    /// Keep the newest ones, and destroy those from before.
    KeepNewest,
    /// Destroy all of them, because other words are in use now. One of them can have worked
    /// before. It is also for words that were only shown, until your app ends.
    /// [`Bellhop::acknowledge_void_words`] ends it.
    DiscardAll,
}

/// What to say about the recovery words, from [`Bellhop::recovery_words_status`].
///
/// It knows which words it is about, so two of them are equal only for the same words. A
/// window can hold it as JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RecoveryWordsStatus {
    /// Whether the words that are in use are still good, and what your user does when they are
    /// not.
    pub state: WordsState,
    /// About the words that this device showed and those from before them, until the user knows.
    pub written: Option<WrittenWords>,
    /// Those that are in use.
    pub(crate) words: Option<DeviceId>,
    /// Those that `written` is about. The newest is last.
    papers: Vec<DeviceId>,
}

impl RecoveryWordsStatus {
    /// The code of the words that are in use, as [`RecoveryWords::short_id`](crate::RecoveryWords::short_id)
    /// has it. There is none when the server left them out.
    #[must_use]
    pub fn short_id(&self) -> Option<String> {
        self.words.map(DeviceId::short)
    }

    /// The codes of the papers that [`RecoveryWordsStatus::written`] is about, with the newest
    /// last. With [`WrittenWords::KeepAll`], each can be the right one. Else those that are not
    /// [`RecoveryWordsStatus::short_id`] are void.
    #[must_use]
    pub fn written_short_ids(&self) -> Vec<String> {
        self.papers.iter().map(|id| id.short()).collect()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn id(&self) -> Option<DeviceId> {
        self.words
    }
}

/// New words that wait for a yes.
#[derive(Clone)]
pub(crate) struct Shown {
    pub new: PendingRecoveryWords,
    /// These words, and the ones that they may replace. That is settled when they are made, so
    /// a late try never replaces words that came after them.
    papers: Vec<ids::DeviceId>,
    /// The epoch, when there were no words.
    none_at: Option<u32>,
}

impl Shown {
    pub fn new(new: PendingRecoveryWords, access: &Access) -> Self {
        let bundle = &access.bundle;
        Self {
            new,
            papers: access.papers.clone(),
            none_at: bundle.words().is_none().then(|| bundle.keys.epoch()),
        }
    }

    fn fits(&self, bundle: &KeyBundle) -> bool {
        match bundle.words() {
            Some(words) => self.papers.contains(&words.id),
            None => self.none_at == Some(bundle.keys.epoch()),
        }
    }

    fn is_in_use(&self, bundle: &KeyBundle) -> bool {
        (bundle.words()).is_some_and(|words| words.id == self.new.words().0.member().id)
    }

    /// Whether they can still come into use.
    pub fn waits(&self, bundle: &KeyBundle) -> bool {
        self.fits(bundle) && !self.is_in_use(bundle)
    }
}

/// A name without control characters and spaces around it, cut to 64 characters,
/// because each device's keys hold all names. It is not checked in a list that
/// another device made: a name must not lock anybody out.
pub(crate) fn tidy(name: &str) -> Result<String, Cause> {
    let name: String = name.chars().filter(|letter| !letter.is_control()).collect();
    let name: String = name.trim().chars().take(64).collect();
    let name = name.trim_end().to_owned();
    (!name.is_empty()).then_some(name).ok_or(Cause::Name)
}

impl Access {
    /// The codes of the words in use, and of each paper that can still count.
    pub fn codes(&self) -> HashSet<String> {
        let used = self.bundle.words().map(|words| words.id);
        let all = self.papers.iter().copied().chain(used);
        all.map(|id| DeviceId(id).short()).collect()
    }

    pub fn words(&self, shown: Option<&Shown>) -> RecoveryWordsStatus {
        let id = self.bundle.words().map(|words| words.id);
        let state = match id {
            None => WordsState::Missing,
            Some(_) if self.bundle.exposed => WordsState::Exposed,
            Some(id) if !self.known.contains(&id) => WordsState::Replaced,
            Some(_) => WordsState::Current,
        };
        let mut papers = self.papers.clone();
        if let Some(shown) = shown.filter(|it| papers.is_empty() && !it.fits(&self.bundle)) {
            papers.push(shown.new.words().0.member().id);
        }
        let written = match id {
            _ if self.papers.is_empty() => papers.first().map(|_| WrittenWords::DiscardAll),
            Some(id) if !self.papers.contains(&id) => Some(WrittenWords::DiscardAll),
            _ if self.papers.last() == id.as_ref() && !self.bundle.exposed => {
                Some(WrittenWords::KeepNewest)
            }
            _ => Some(WrittenWords::KeepAll),
        };
        RecoveryWordsStatus {
            state,
            written,
            words: id.map(DeviceId),
            papers: papers.into_iter().map(DeviceId).collect(),
        }
    }
}

impl Bellhop {
    /// The devices of the account, as this device last heard. [`Bellhop::refresh_devices`] asks
    /// the server.
    pub fn devices(&self) -> Result<Vec<Device>, Error> {
        Ok(self.on()?.connection.devices())
    }

    /// The devices of the account, fresh from the server.
    pub fn refresh_devices(&self, cancel: &CancelToken) -> Result<Vec<Device>, Error> {
        let account = self.on()?;
        account.connection.renew(cancel)?;
        Ok(account.connection.devices())
    }

    /// Your user has seen these devices, so they are not new any more.
    pub fn acknowledge_devices(&self, ids: &[DeviceId]) -> Result<(), Error> {
        let ids: Vec<_> = ids.iter().map(|id| id.0).collect();
        Ok(self.on()?.connection.know_devices(&ids)?)
    }

    /// Gives a device another name, for all devices of the account. After an error, call it
    /// again, because the name can have arrived.
    ///
    /// [`ErrorAction::RefreshAndRetry`](crate::ErrorAction::RefreshAndRetry) says that the
    /// device is not in the account any more.
    pub fn rename_device(
        &self,
        id: DeviceId,
        name: &str,
        cancel: &CancelToken,
    ) -> Result<(), Error> {
        let change = Change {
            rename: Some((id.0, tidy(name)?)),
            ..Change::default()
        };
        self.on()?.change(&change, cancel)?;
        Ok(())
    }

    /// Removes a device. It keeps what it already has, and gets nothing new.
    /// The next syncs encrypt every record again.
    ///
    /// Returns what your user does about the recovery words now: the device could misuse them,
    /// so they have to be replaced.
    pub fn remove_device(
        &self,
        id: DeviceId,
        cancel: &CancelToken,
    ) -> Result<RecoveryWordsStatus, Error> {
        let account = self.on()?;
        let access = account.connection.access();
        let words = access.bundle.words().map(|words| words.id);
        if id.0 == access.id || Some(id.0) == words {
            return Err(Cause::MustStay.into());
        }
        let change = Change {
            remove: vec![id.0],
            ..Change::default()
        };
        Ok(account.change(&change, cancel)?)
    }

    /// What to say about the recovery words, as this device last heard. It is the same as
    /// [`Status::recovery_words`](crate::Status::recovery_words), which has nothing before the
    /// first sync after a start. It waits for no sync.
    pub fn recovery_words_status(&self) -> Result<RecoveryWordsStatus, Error> {
        Ok(self.on()?.connection.words())
    }

    /// Your user has read what your app said about this status. After [`WordsState::Replaced`],
    /// that means that they have the new words. When other words came since, those stay unread.
    pub fn acknowledge_recovery_words(&self, seen: &RecoveryWordsStatus) -> Result<(), Error> {
        Ok(self.on()?.connection.know_words(seen)?)
    }

    /// Your user has read that the papers of [`RecoveryWordsStatus::written_short_ids`] are void,
    /// so [`WrittenWords::DiscardAll`] ends. [`WordsState::Replaced`] stays, because your app still
    /// has to ask whether they have the new words. It does nothing when the status has changed
    /// since.
    pub fn acknowledge_void_words(&self, seen: &RecoveryWordsStatus) -> Result<(), Error> {
        Ok(self.on()?.connection.know_void(seen)?)
    }

    /// Words to show to your user, for [`Bellhop::replace_recovery_words`]. They are the same
    /// ones until they work, until other words are in use, or until your app ends.
    ///
    /// With [`WrittenWords::KeepAll`], it asks the server first, and shows no words without an
    /// answer. When your user has to read first which paper counts, it says
    /// [`PromptReason::UnreadWords`](crate::PromptReason::UnreadWords).
    pub fn prepare_recovery_words(
        &self,
        cancel: &CancelToken,
    ) -> Result<PendingRecoveryWords, Error> {
        let account = self.on()?;
        if account.connection.words().written == Some(WrittenWords::KeepAll) {
            account.connection.renew(cancel)?;
        }
        Ok(account.connection.show_words()?)
    }

    /// Puts the words from [`Bellhop::prepare_recovery_words`] in the place of the old ones.
    /// `typed` is what the user typed for [`PendingRecoveryWords::asked`] or picked from
    /// [`PendingRecoveryWords::choices`]. The next syncs encrypt every record again.
    ///
    /// Have older papers destroyed when this returns, and not before. After an error, the same
    /// call goes on, and [`Bellhop::recovery_words_status`] says which paper counts, also after
    /// a restart. After [`PromptReason::NewWords`](crate::PromptReason::NewWords), these words
    /// cannot be used any more: prepare new ones.
    pub fn replace_recovery_words(
        &self,
        typed: &[impl AsRef<str>; 3],
        cancel: &CancelToken,
    ) -> Result<(), Error> {
        let account = self.on()?;
        let connection = &account.connection;
        let shown = (connection.shown().clone()).ok_or(Cause::OtherWords)?;
        if !shown.new.confirmed_by(typed) {
            return Err(Cause::OtherWords.into());
        }
        let words = &shown.new.words().0;
        let change = Change {
            fits: Some(&|bundle| shown.fits(bundle)),
            seen: Seen::Words,
            add: Some((words.member(), words.token().hash())),
            ..Change::default()
        };
        connection.raise(cancel, &change, &|raise, _| Ok(Call::RaiseEpoch(raise)))?;
        // An earlier try can have worked, and a device that left since could know the words.
        let bundle = &connection.access().bundle;
        let work = shown.is_in_use(bundle) && !bundle.exposed;
        (work.then_some(())).ok_or(Cause::Outdated(Seen::Words).into())
    }
}

#[cfg(test)]
mod tests {
    use bellhop_protocol::ids::Token;
    use bellhop_protocol::keys::{Keys, Secret};

    use super::*;

    /// The words in use are on a paper too, also when no other one can count.
    #[test]
    fn the_code_of_the_words_in_use_is_taken() {
        let (id, seed) = (ids::DeviceId::random(), Secret::random());
        let words = crate::words::PendingRecoveryWords::random();
        let this = crate::access::member(id, "laptop".into(), &seed);
        let bundle = KeyBundle {
            keys: Keys::random(),
            members: vec![this, words.words().0.member()],
            exposed: false,
        };
        let access = Access::new(id, Token::random(), seed, bundle);
        assert!(access.papers.is_empty());
        assert_eq!(access.codes(), [words.words().short_id()].into());
    }

    /// `FORMAT.md` has the table, so that another client shows the same code.
    #[test]
    fn a_code_comes_from_the_first_three_hex_digits() {
        let code = |start: [u8; 3]| {
            let mut id = ids::DeviceId([0xff; 16]);
            id.0[..3].copy_from_slice(&start);
            let (is_this_one, is_new, last_synced) = (false, false, None);
            let name = "iPhone".into();
            Device {
                id: DeviceId(id),
                name,
                is_this_one,
                is_new,
                last_synced,
            }
            .short_id()
        };
        assert_eq!(code([0x84, 0xa1, 0x5c]), "K7M");
        assert_eq!(code([0x84, 0xaf, 0x00]), "K7M");
        let all = [
            [0x01, 0x20],
            [0x34, 0x50],
            [0x67, 0x80],
            [0x9a, 0xb0],
            [0xcd, 0xe0],
        ];
        let all = all.map(|[first, second]| code([first, second, 0])).concat();
        assert_eq!(all + &code([0xff, 0xf0, 0]), "234679FHKLMPRWXYYY");
    }
}
