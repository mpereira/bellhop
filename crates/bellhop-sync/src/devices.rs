//! How an account begins, and which devices are in it.

use std::sync::Arc;
use std::time::SystemTime;

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{DeviceId, Token};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::recovery::{NewWords, RecoveryWords};
use bellhop_protocol::wire::{Call, NewAccount, NewDevice};

use crate::access::{Access, Change, SecretStore};
use crate::account::{Account, Config, Error};
use crate::engine::CancelToken;
use crate::pairing::Pairing;
use crate::state::State;
use crate::transport::Transport;

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Device {
    pub id: DeviceId,
    pub name: String,
    pub is_this_one: bool,
    /// Another device added it. Pass the id to [`Account::mark_seen`] when the user has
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
    pub fn code(&self) -> String {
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
    /// replace them again. Pass the id to [`Account::mark_seen`] when they have them.
    Replaced(DeviceId),
    /// Replace them. The server left them out, so none work.
    Missing,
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

impl Account {
    /// Starts with a new secret, and without what an earlier account left in
    /// the state file.
    pub(crate) fn begin(
        config: Config,
        transport: Arc<dyn Transport>,
        store: Arc<dyn SecretStore>,
        access: Access,
    ) -> Result<Self, Error> {
        State::remove(&config.state_file)?;
        access.save(&*store)?;
        Self::with(config, transport, store, access)
    }

    /// Makes a new account with this device in it.
    ///
    /// Show the words to the user first, and have them written down, so that no
    /// account is ever without them. When this fails, call it again with the same
    /// words. After [`Refusal::BadInvite`](crate::Refusal::BadInvite) there is no
    /// account, so call it with another invite. Or give up: delete the keychain item, and
    /// use new words the next time. Never use the words of another account: after a
    /// restore of the server, they may open only one of them.
    pub fn create(
        config: Config,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
        invite: &str,
        words: &RecoveryWords,
    ) -> Result<Self, Error> {
        Self::create_with(config, transport, store, invite, words, Keys::random())
    }

    pub(crate) fn create_with(
        config: Config,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
        invite: &str,
        words: &RecoveryWords,
        keys: Keys,
    ) -> Result<Self, Error> {
        let (transport, store) = (Arc::new(transport), Arc::new(store));
        let account = if let Some(access) = Access::load(&*store)? {
            Self::with(config, transport, store, access)?
        } else {
            let (id, seed) = (DeviceId::random(), Secret::random());
            let this = Member {
                id,
                name: tidy(&config.device_name)?,
                public_key: KeyPair::from_seed(&seed).public(),
                recovery: None,
            };
            let access = Access {
                id,
                token: Token::random(),
                seed,
                bundle: KeyBundle {
                    keys,
                    members: vec![this, words.member()],
                    exposed: false,
                },
                known: [id, words.member().id].into(),
            };
            Self::begin(config, transport, store, access)?
        };
        let access = account.connection.access();
        let members = &access.bundle.members;
        let (Some(this), true) = (
            members.iter().find(|member| member.id == access.id),
            members.contains(&words.member()),
        ) else {
            return Err(Error::HasAccount);
        };
        let device = |member: &Member, token: &Token| {
            Ok::<_, KeyError>(NewDevice {
                id: member.id,
                token: token.hash(),
                recovery: member.recovery.is_some(),
                bundle: access.bundle.seal(member)?,
            })
        };
        let new = NewAccount {
            invite: invite.to_owned(),
            account: access.bundle.keys.account,
            devices: vec![
                device(this, &access.token)?,
                device(&words.member(), &words.token())?,
            ],
        };
        account
            .connection
            .transport
            .send(None, &Call::CreateAccount(new))?;
        Ok(account)
    }

    /// The devices of the account, as this device last heard of them.
    #[must_use]
    pub fn devices(&self) -> Vec<Device> {
        self.connection.devices()
    }

    /// Whether the user has to do something about the recovery words. Ask after
    /// each sync and after [`Account::remove_device`].
    #[must_use]
    pub fn words_state(&self) -> WordsState {
        let access = self.connection.access();
        match access.bundle.words() {
            None => WordsState::Missing,
            Some(_) if access.bundle.exposed => WordsState::Exposed,
            Some(words) if !access.known.contains(&words.id) => WordsState::Replaced(words.id),
            Some(_) => WordsState::Current,
        }
    }

    /// The user has seen these devices, or has these words.
    pub fn mark_seen(&self, ids: &[DeviceId]) -> Result<(), Error> {
        self.connection.mark_seen(ids)
    }

    /// Words to show to the user, for [`Account::replace_words`].
    #[must_use]
    pub fn new_words(&self) -> NewWords {
        let access = self.connection.access();
        NewWords::random(access.bundle.words().map(|words| words.id))
    }

    /// Replaces the recovery words. `typed` is what the user typed for
    /// [`NewWords::asked`]. The next syncs encrypt every record again.
    ///
    /// Have the old paper destroyed when this returns, and not before. After an
    /// error either words can be in use, so the user keeps both papers until a
    /// call with the same words works. After [`Error::Outdated`], another device
    /// replaced the words first.
    pub fn replace_words(&self, new: &NewWords, typed: &[impl AsRef<str>; 3]) -> Result<(), Error> {
        if !new.confirmed_by(typed) {
            return Err(Error::OtherWords);
        }
        let change = Change {
            fits: Some(&|bundle| bundle.words().map(|words| words.id) == new.replaced()),
            add: Some((new.words().member(), new.words().token().hash())),
            ..Change::default()
        };
        self.connection
            .raise(&change, &|raise, _| Ok(Call::RaiseEpoch(raise)))
    }

    /// Removes a device. It keeps what it already has, and gets nothing new.
    /// The next syncs encrypt every record again. It could misuse the
    /// recovery words, so they have to be replaced, see [`Account::words_state`].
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
            .raise(&change, &|raise, _| Ok(Call::RaiseEpoch(raise)))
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
            .raise(&change, &|raise, _| Ok(Call::RaiseEpoch(raise)))
    }

    /// Starts to add a device. `server` is the address that it will use.
    pub fn pair(&self, server: &str) -> Result<Pairing, Error> {
        Pairing::open(self.connection.clone(), server)
    }

    /// Deletes the account and all its records at the server. What the devices
    /// have stays on them.
    pub fn delete_account(&self) -> Result<(), Error> {
        self.connection
            .ask::<()>(&CancelToken::default(), &Call::DeleteAccount)?;
        Ok(())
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
            .code()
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
