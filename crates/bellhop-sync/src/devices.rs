//! How an account begins, and which devices are in it.

use std::sync::Arc;

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{DeviceId, Token};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::recovery::{NewWords, RecoveryWords};
use bellhop_protocol::wire::{Call, NewAccount, NewDevice};

use crate::account::{Access, Account, Change, SecretStore};
use crate::engine::CancelToken;
use crate::pairing::Pairing;
use crate::state::State;
use crate::transport::Transport;
use crate::vault::{Error, Vault, VaultConfig};

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Device {
    pub id: DeviceId,
    pub name: String,
    pub is_this_one: bool,
    /// Another device added it. Pass the id to [`Vault::know`] when the user has
    /// seen it.
    pub is_new: bool,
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
    /// replace them again. Pass the id to [`Vault::know`] when they have them.
    Replaced(DeviceId),
    /// Replace them. The server left them out, so none work.
    Missing,
}

impl Vault {
    /// Starts with a new secret, and without what an earlier account left in
    /// the state file.
    pub(crate) fn begin(
        config: VaultConfig,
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
    /// account, so call it with another invite. Or give up: delete the secret, and
    /// use new words the next time. Never use the words of another account: after a
    /// restore of the server, they may open only one of them.
    pub fn create(
        config: VaultConfig,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
        invite: &str,
        words: &RecoveryWords,
    ) -> Result<Self, Error> {
        Self::create_with(config, transport, store, invite, words, Keys::random())
    }

    pub(crate) fn create_with(
        config: VaultConfig,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
        invite: &str,
        words: &RecoveryWords,
        keys: Keys,
    ) -> Result<Self, Error> {
        let (transport, store) = (Arc::new(transport), Arc::new(store));
        let vault = if let Some(access) = Access::load(&*store)? {
            Self::with(config, transport, store, access)?
        } else {
            let (id, seed) = (DeviceId::random(), Secret::random());
            let this = Member {
                id,
                name: config.device_name.clone(),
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
        let access = vault.account.access();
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
        vault
            .account
            .transport
            .send(None, &Call::CreateAccount(new))?;
        Ok(vault)
    }

    /// Opens an account with its recovery words, as a new device of it.
    ///
    /// `keep` gets the devices of the account before anything changes. Show
    /// them, and return those that the user still has. All others are removed in
    /// the same step, so an empty list leaves only this device. Return nothing
    /// to stop, when the user does not know one of them: words that were
    /// replaced can lead to an account that somebody else made.
    ///
    /// The same words stay in use. After a removal they have to be replaced, see
    /// [`Vault::words`].
    ///
    /// After an error, use [`Vault::open`], and call this again when there is no
    /// account. With [`Error::Outdated`], the devices have changed since `keep`
    /// got them. A try whose answer was lost can have made a
    /// device that nobody has. The next one shows it, so do not keep it.
    pub fn recover(
        config: VaultConfig,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
        words: &RecoveryWords,
        keep: &dyn Fn(&[Device]) -> Option<Vec<DeviceId>>,
    ) -> Result<Self, Error> {
        let (transport, store) = (Arc::new(transport), Arc::new(store));
        if Access::load(&*store)?.is_some() {
            return Err(Error::HasAccount);
        }
        let (id, token, seed) = (DeviceId::random(), Token::random(), Secret::random());
        let member = Member {
            id,
            name: config.device_name.clone(),
            public_key: KeyPair::from_seed(&seed).public(),
            recovery: None,
        };
        let (bundle, known) =
            Account::recover(transport.clone(), words, keep, (member, token.hash()))?;
        let access = Access {
            id,
            token,
            seed,
            bundle,
            known,
        };
        Self::begin(config, transport, store, access)
    }

    /// The devices of the account, as this device last heard of them.
    #[must_use]
    pub fn devices(&self) -> Vec<Device> {
        self.account.access().devices()
    }

    /// Whether the user has to do something about the recovery words. Ask after
    /// each sync and after [`Vault::remove_device`].
    #[must_use]
    pub fn words(&self) -> WordsState {
        let access = self.account.access();
        match access.bundle.words() {
            None => WordsState::Missing,
            Some(_) if access.bundle.exposed => WordsState::Exposed,
            Some(words) if !access.known.contains(&words.id) => WordsState::Replaced(words.id),
            Some(_) => WordsState::Current,
        }
    }

    /// The user has seen these devices, or has these words.
    pub fn know(&self, ids: &[DeviceId]) -> Result<(), Error> {
        self.account.know(ids)
    }

    /// Words to show to the user, for [`Vault::replace_words`].
    #[must_use]
    pub fn new_words(&self) -> NewWords {
        let access = self.account.access();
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
        self.account
            .raise(&change, &|raise, _| Ok(Call::RaiseEpoch(raise)))
    }

    /// Shuts a device out. It keeps what it already has, and gets nothing new.
    /// The next syncs encrypt every record again. It knew the proof of the
    /// recovery words, so they have to be replaced, see [`Vault::words`].
    pub fn remove_device(&self, id: DeviceId) -> Result<(), Error> {
        let access = self.account.access();
        let mut members = access.bundle.members.iter();
        if id == access.id || members.any(|member| member.id == id && member.recovery.is_some()) {
            return Err(Error::MustStay);
        }
        let change = Change {
            remove: vec![id],
            ..Change::default()
        };
        self.account
            .raise(&change, &|raise, _| Ok(Call::RaiseEpoch(raise)))
    }

    /// Starts to add a device. `server` is the address that it will use.
    pub fn pair(&self, server: &str) -> Result<Pairing, Error> {
        Pairing::open(self.account.clone(), server)
    }

    /// Deletes the account and all its rows at the server. What the devices
    /// have stays on them.
    pub fn delete_account(&self) -> Result<(), Error> {
        self.account
            .ask::<()>(&CancelToken::default(), &Call::DeleteAccount)?;
        Ok(())
    }
}
