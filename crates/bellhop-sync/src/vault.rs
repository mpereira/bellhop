//! The one type that an app uses.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use bellhop_protocol::bundle::KeyError;
use bellhop_protocol::envelope::OpenError;
use bellhop_protocol::ids::AccountId;
use bellhop_protocol::wire::{Call, FileCall, Refusal};
use serde::de::DeserializeOwned;

use crate::account::{Access, Account, SecretStore, SecretStoreError};
use crate::collection::{Collection, CollectionError};
use crate::engine::{CancelToken, PausedDeletes, Run, SyncReport};
use crate::state::{State, StateError};
use crate::transport::{CallError, Transport};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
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
    #[error("the keychain item could not be loaded or saved: {0}")]
    SecretStore(#[source] SecretStoreError),
    #[error("the keychain item is broken")]
    Secret,
    #[error("this device already has an account")]
    HasAccount,
    #[error("a device cannot remove itself or the recovery words")]
    MustStay,
    #[error("these are not the words that were asked for")]
    OtherWords,
    #[error("the server has no account with these recovery words")]
    UnknownWords,
    #[error("a device needs a name")]
    Name,
    #[error("the devices or the recovery words have changed since the user saw them")]
    Outdated,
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

impl Error {
    /// Whether the same call can work later without a change by the user or the
    /// app: the server gave no answer, or it is busy. An app then tries again by
    /// itself. After any other error it tells the user.
    #[must_use]
    pub fn can_retry(&self) -> bool {
        use CallError::{Network, Refused};
        matches!(
            self,
            Self::Call(Network(_) | Refused(Refusal::RateLimited | Refusal::Unavailable))
        )
    }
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
    /// The first name of this device, such as "iPhone". After that,
    /// [`Vault::rename_device`] changes it. The other devices show it, also next to
    /// what this one wrote.
    pub device_name: String,
    /// Sizes are rounded up to a multiple of this before the encryption.
    pub padding_bytes: usize,
    /// The largest encrypted record that this device takes from the server or
    /// makes. A server that lies can name any limit, so the app has its own. All
    /// devices of an account need the same one.
    pub record_bytes: usize,
    /// A sync that would delete more records than this asks first.
    pub delete_pause_count: usize,
    /// A sync that would delete more than this part of a collection asks first.
    pub delete_pause_percent: u8,
}

/// One account on one device.
pub struct Vault {
    config: VaultConfig,
    pub(crate) account: Arc<Account>,
    state: Mutex<State>,
    approved: Mutex<HashMap<(String, bool), usize>>,
}

impl Vault {
    /// Opens the account that is in the secret store, if there is one.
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

    pub(crate) fn with(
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

    /// Asks the server about a file, for `bellhop-files`. It can run during a
    /// sync, because a file is no part of one.
    #[doc(hidden)]
    pub fn file_call<T: DeserializeOwned>(
        &self,
        call: FileCall,
        cancel: &CancelToken,
    ) -> Result<T, Error> {
        Ok(self.account.ask(cancel, &Call::File(call))?.value)
    }

    /// The account and the epoch of its keys, which go into a new file.
    #[doc(hidden)]
    #[must_use]
    pub fn place(&self) -> (AccountId, u32) {
        let keys = &self.account.access().bundle.keys;
        (keys.account, keys.epoch())
    }
}
