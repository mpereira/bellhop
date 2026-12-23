//! How an account begins, and which devices are in it.

use std::sync::Arc;

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{DeviceId, Token};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::recovery::RecoveryWords;
use bellhop_protocol::wire::{Call, NewAccount, NewDevice};

use crate::account::{Access, Account, Change, SecretStore};
use crate::engine::CancelToken;
use crate::pairing::Pairing;
use crate::state::State;
use crate::transport::Transport;
use crate::vault::{Error, Vault, VaultConfig};

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: DeviceId,
    pub name: String,
    pub is_this_one: bool,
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
    /// Show the words to the user first, and have them written down. When this
    /// fails, call it again with the same words.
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
                },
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
    /// After an error, call it again. A try whose answer was lost can leave a
    /// device in [`Vault::devices`] that nobody has.
    pub fn recover(
        config: VaultConfig,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
        words: &RecoveryWords,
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
        let bundle = Account::recover(transport.clone(), words, (member, token.hash()))?;
        let access = Access {
            id,
            token,
            seed,
            bundle,
        };
        Self::begin(config, transport, store, access)
    }

    /// The devices of the account, as this device last heard of them.
    #[must_use]
    pub fn devices(&self) -> Vec<Device> {
        let access = self.account.access();
        let members = access.bundle.members.iter();
        members
            .filter(|member| member.recovery.is_none())
            .map(|member| Device {
                id: member.id,
                name: member.name.clone(),
                is_this_one: member.id == access.id,
            })
            .collect()
    }

    /// Shuts a device out. It keeps what it already has, and gets nothing new.
    /// The next syncs encrypt every record again.
    pub fn remove_device(&self, id: DeviceId) -> Result<(), Error> {
        let access = self.account.access();
        let mut members = access.bundle.members.iter();
        if id == access.id || members.any(|member| member.id == id && member.recovery.is_some()) {
            return Err(Error::MustStay);
        }
        let change = Change {
            remove: Some(id),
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
