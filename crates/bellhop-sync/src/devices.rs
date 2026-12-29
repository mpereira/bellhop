//! Which devices are in the account, and its recovery words.

use std::sync::{Arc, MutexGuard};
use std::time::SystemTime;

use bellhop_protocol::bundle::KeyBundle;
use bellhop_protocol::ids::DeviceId;
use bellhop_protocol::recovery::PendingRecoveryWords;
use bellhop_protocol::wire::Call;

use crate::access::{Access, Change};
use crate::account::Account;
use crate::door::lock;
use crate::engine::CancelToken;
use crate::error::{Error, Seen};
use crate::pairing::Pairing;

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Device {
    pub id: DeviceId,
    pub name: String,
    pub is_this_one: bool,
    /// Another device added it. Pass the id to [`Account::acknowledge_devices`] when the user has
    /// seen it.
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
        // No two of these look or sound alike.
        const CHARACTERS: &[u8; 16] = b"234679FHKLMPRWXY";
        let [first, second, ..] = self.id.0;
        [first >> 4, first & 15, second >> 4]
            .map(|digit| char::from(CHARACTERS[usize::from(digit)]))
            .iter()
            .collect()
    }
}

/// What the user should do about the recovery words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordsState {
    /// Nothing.
    Current,
    /// Replace them. A device that is gone could use them to lead a recovery to
    /// an account of its own, together with the server.
    Exposed,
    /// Another device replaced them. The user should have the new ones, or
    /// replace them again. Pass the id to [`Account::acknowledge_devices`] when they have them.
    Replaced(DeviceId),
    /// Replace them. The server left them out, so none work.
    Missing,
}

/// Which of the papers from this device counts, after new words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrittenWords {
    /// The user keeps every paper, because the server gave no answer.
    KeepAll,
    /// The newest one from this device. The user destroys the ones from before it.
    KeepNewest,
    /// None, because another device replaced the words.
    DiscardAll,
}

/// What to say about the recovery words, from [`Account::recovery_words_status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RecoveryWordsStatus {
    /// The words that are in use. Pass it to
    /// [`Bellhop::acknowledge_recovery_words`](crate::Bellhop::acknowledge_recovery_words) when
    /// the user has read what your app says about them.
    pub id: Option<DeviceId>,
    /// What to do.
    pub state: WordsState,
    /// What this device showed last, until the user knows of it.
    pub written: Option<WrittenWords>,
}

/// New words that wait for a yes.
#[derive(Clone)]
pub(crate) struct Shown {
    new: Arc<PendingRecoveryWords>,
    id: DeviceId,
    /// These words, and the ones that they may replace. That is settled when they are made, so
    /// a late try never replaces words that came after them.
    papers: Vec<DeviceId>,
    /// The epoch, when there were no words.
    none_at: Option<u32>,
}

impl Shown {
    fn fits(&self, bundle: &KeyBundle) -> bool {
        match bundle.words() {
            Some(words) => self.papers.contains(&words.id),
            None => self.none_at == Some(bundle.keys.epoch()),
        }
    }

    /// Whether they can still come into use.
    fn waits(&self, bundle: &KeyBundle) -> bool {
        self.fits(bundle) && bundle.words().is_none_or(|words| words.id != self.id)
    }
}

/// A name without control characters and spaces around it, cut to 64 characters,
/// because each device's keys hold all names. It is not checked in a list that
/// another device made: a name must not lock anybody out.
pub(crate) fn tidy(name: &str) -> Result<String, Error> {
    let name: String = name.chars().filter(|letter| !letter.is_control()).collect();
    let name: String = name.trim().chars().take(64).collect();
    let name = name.trim_end();
    (!name.is_empty())
        .then(|| name.to_owned())
        .ok_or(Error::Name)
}

impl Access {
    pub fn words(&self) -> RecoveryWordsStatus {
        let id = self.bundle.words().map(|words| words.id);
        let state = match id {
            None => WordsState::Missing,
            Some(_) if self.bundle.exposed => WordsState::Exposed,
            Some(id) if !self.known.contains(&id) => WordsState::Replaced(id),
            Some(_) => WordsState::Current,
        };
        let paper = match id {
            _ if self.papers.is_empty() => None,
            Some(id) if !self.papers.contains(&id) => Some(WrittenWords::DiscardAll),
            _ if self.papers.last() == id.as_ref() && !self.bundle.exposed => {
                Some(WrittenWords::KeepNewest)
            }
            _ => Some(WrittenWords::KeepAll),
        };
        RecoveryWordsStatus {
            id,
            state,
            written: paper,
        }
    }
}

impl Account {
    /// The devices of the account, as this device last heard of them.
    #[must_use]
    pub fn devices(&self) -> Vec<Device> {
        self.connection.devices()
    }

    /// What to say about the recovery words, as this device last heard. Ask after each sync
    /// and after [`Account::remove_device`].
    #[must_use]
    pub fn recovery_words_status(&self) -> RecoveryWordsStatus {
        self.connection.access().words()
    }

    /// The user has seen these devices, or has these words. See [`RecoveryWordsStatus::id`].
    pub fn acknowledge_devices(&self, ids: &[DeviceId]) -> Result<(), Error> {
        self.connection.mark_seen(ids)?;
        // The lock comes first, or newer words could be held against older keys.
        let mut shown = self.shown();
        let bundle = &self.connection.access().bundle;
        shown.take_if(|shown| !shown.waits(bundle));
        Ok(())
    }

    pub(crate) fn shown(&self) -> MutexGuard<'_, Option<Shown>> {
        lock(&self.shown)
    }

    /// Words to show to the user, for [`Account::replace_recovery_words`]. They are the same ones
    /// until they work, until other words are in use, or until your app ends.
    pub fn prepare_recovery_words(&self) -> Result<Arc<PendingRecoveryWords>, Error> {
        let mut shown = self.shown();
        self.look()?;
        let bundle = &self.connection.access().bundle;
        if let Some(shown) = shown.as_ref().filter(|shown| shown.waits(bundle)) {
            return Ok(shown.new.clone());
        }
        let new = Arc::new(PendingRecoveryWords::random());
        let id = new.words().member().id;
        let Access { papers, bundle, .. } = self.connection.show_words(id)?;
        let none_at = bundle.words().is_none().then(|| bundle.keys.epoch());
        *shown = Some(Shown {
            new: new.clone(),
            id,
            papers,
            none_at,
        });
        Ok(new)
    }

    /// Puts the words from [`Account::prepare_recovery_words`] in the place of the old ones.
    /// `typed` is what the user typed for [`PendingRecoveryWords::asked`] or picked from
    /// [`PendingRecoveryWords::choices`]. The next syncs encrypt every record again.
    ///
    /// Have older papers destroyed when this returns, and not before. After an error, the same
    /// call goes on, and [`Account::recovery_words_status`] says which paper counts, also after
    /// a restart. After [`Error::Outdated`], these words cannot be used any more: ask for new
    /// ones.
    pub fn replace_recovery_words(
        &self,
        typed: &[impl AsRef<str>; 3],
        cancel: &CancelToken,
    ) -> Result<(), Error> {
        self.look()?;
        let shown = self.shown().clone().ok_or(Error::OtherWords)?;
        if !shown.new.confirmed_by(typed) {
            return Err(Error::OtherWords);
        }
        let words = shown.new.words();
        let change = Change {
            fits: Some(&|bundle| shown.fits(bundle)),
            seen: Seen::Words,
            add: Some((words.member(), words.token().hash())),
            ..Change::default()
        };
        self.connection
            .raise(cancel, &change, &|raise, _| Ok(Call::RaiseEpoch(raise)))?;
        // An earlier try can have worked, and a device that left since could know the words.
        let bundle = &self.connection.access().bundle;
        let work = bundle.words().is_some_and(|words| words.id == shown.id) && !bundle.exposed;
        work.then_some(()).ok_or(Error::Outdated(Seen::Words))
    }

    /// Removes a device. It keeps what it already has, and gets nothing new.
    /// The next syncs encrypt every record again. It could misuse the
    /// recovery words, so they have to be replaced, see [`Account::recovery_words_status`].
    pub fn remove_device(&self, id: DeviceId) -> Result<(), Error> {
        let access = self.connection.access();
        let mut members = access.bundle.members.iter();
        if id == access.id || members.any(|member| member.id == id && member.recovery.is_some()) {
            return Err(Error::MustStay);
        }
        let change = Change {
            remove: vec![id],
            ..Change::default()
        };
        self.connection
            .raise(&CancelToken::default(), &change, &|raise, _| {
                Ok(Call::RaiseEpoch(raise))
            })
    }

    /// Gives a device another name, for all devices of the account. It needs the
    /// server. After an error, call it again, because the name can have arrived. The
    /// list can also be newer than before, so show it again.
    /// [`Error::Outdated`] says that the device is not in the account any more.
    pub fn rename_device(&self, id: DeviceId, name: &str) -> Result<(), Error> {
        let change = Change {
            rename: Some((id, tidy(name)?)),
            ..Change::default()
        };
        self.connection
            .raise(&CancelToken::default(), &change, &|raise, _| {
                Ok(Call::RaiseEpoch(raise))
            })
    }

    /// Starts to add a device.
    pub fn start_pairing(&self) -> Result<Pairing, Error> {
        Pairing::open(self.connection.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `FORMAT.md` has the table, so that another client shows the same code.
    #[test]
    fn a_code_comes_from_the_first_three_hex_digits() {
        let code = |start: [u8; 3]| {
            let mut id = DeviceId([0xff; 16]);
            id.0[..3].copy_from_slice(&start);
            let (is_this_one, is_new, last_synced) = (false, false, None);
            let name = "iPhone".into();
            Device {
                id,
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
