//! The one type that an app uses.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::envelope::OpenError;
use bellhop_protocol::ids::{DeviceId, Token};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::recovery::RecoveryWords;
use bellhop_protocol::wire::{Call, NewAccount, NewDevice, Refusal};

use crate::account::{Access, Account, Change, SecretStore, StoreError};
use crate::collection::{Collection, CollectionError};
use crate::engine::{CancelToken, PausedDeletes, Run, SyncReport};
use crate::pairing::Pairing;
use crate::state::{State, StateError};
use crate::transport::{CallError, Transport};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Call(#[from] CallError),
    #[error("the server's answer does not follow the protocol")]
    BadAnswer,
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Open(#[from] OpenError),
    #[error(transparent)]
    Keys(#[from] KeyError),
    #[error("the device's secret could not be loaded or saved: {0}")]
    Store(#[source] StoreError),
    #[error("the device's stored secret is broken")]
    Secret,
    #[error("this device already has an account")]
    HasAccount,
    #[error("a device cannot remove itself or the recovery words")]
    MustStay,
    #[error("no device has read the pairing code yet")]
    NoJoiner,
    /// The server was restored to a point before a device was removed.
    #[error("another device has to sync first, because only it has the newest keys")]
    Behind,
    #[error("the app could not list its records: {0}")]
    Collection(#[source] CollectionError),
    #[error("a collection's name is empty, used twice or starts with bellhop/")]
    CollectionName,
    #[error("the sync was stopped")]
    Cancelled,
}

impl From<Refusal> for Error {
    fn from(refusal: Refusal) -> Self {
        Self::Call(refusal.into())
    }
}

#[derive(Clone, Debug)]
pub struct VaultConfig {
    /// A file of its own, in the app's data folder.
    pub state_file: PathBuf,
    /// Other devices show it next to what this one wrote.
    pub device_name: String,
    /// Sizes are rounded up to a multiple of this before the encryption.
    pub padding_bytes: usize,
    /// A sync that would delete more records than this asks first.
    pub delete_pause_count: usize,
    /// A sync that would delete more than this part of a collection asks first.
    pub delete_pause_percent: u8,
}

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: DeviceId,
    pub name: String,
    pub is_this_one: bool,
}

/// One account on one device.
pub struct Vault {
    config: VaultConfig,
    account: Arc<Account>,
    state: Mutex<State>,
    approved: Mutex<HashMap<(String, bool), usize>>,
}

impl Vault {
    /// Opens the account that the store has a secret for, if there is one.
    pub fn open(
        config: VaultConfig,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
    ) -> Result<Option<Self>, Error> {
        let access = Access::load(&store)?;
        access
            .map(|access| Self::with(config, Arc::new(transport), Arc::new(store), access))
            .transpose()
    }

    fn with(
        config: VaultConfig,
        transport: Arc<dyn Transport>,
        store: Arc<dyn SecretStore>,
        access: Access,
    ) -> Result<Self, Error> {
        Ok(Self {
            state: Mutex::new(State::open(&config.state_file)?),
            account: Arc::new(Account::new(transport, store, access)),
            config,
            approved: Mutex::default(),
        })
    }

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

    /// Brings this device and the server to the same state. It blocks.
    ///
    /// After an error, call it again later. Nothing is lost.
    pub fn sync(
        &self,
        collections: &[&dyn Collection],
        cancel: &CancelToken,
    ) -> Result<SyncReport, Error> {
        for (index, collection) in collections.iter().enumerate() {
            let name = collection.name();
            if name.is_empty()
                || name.starts_with("bellhop/")
                || collections[..index]
                    .iter()
                    .any(|other| other.name() == name)
            {
                return Err(Error::CollectionName);
            }
        }
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let keys = self.account.access().bundle.keys.clone();
        let approved = self
            .approved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|((name, outgoing), count)| ((keys.collection_id(&name), outgoing), count))
            .collect();
        Run::new(&self.config, &state, &self.account, keys, cancel, approved).sync(collections)
    }

    /// Lets the next sync make deletions that the last report named in
    /// [`SyncReport::paused`]. The yes is for that many, in that direction.
    pub fn approve_deletes(&self, paused: &PausedDeletes) {
        self.approved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((paused.collection.clone(), paused.outgoing), paused.count);
    }
}
