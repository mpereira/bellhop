//! The one type that an app uses.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use bellhop_protocol::envelope::OpenError;
use bellhop_protocol::ids::Token;
use bellhop_protocol::keys::Keys;
use bellhop_protocol::wire::Refusal;

use crate::collection::{Collection, CollectionError};
use crate::engine::{CancelToken, PausedDeletes, Run, SyncReport};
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

/// One account on one device.
pub struct Vault {
    config: VaultConfig,
    transport: Box<dyn Transport>,
    keys: Keys,
    token: Token,
    state: Mutex<State>,
    approved: Mutex<HashMap<(String, bool), usize>>,
}

impl Vault {
    /// Opens the state file, or starts a new one.
    pub fn open(
        config: VaultConfig,
        transport: impl Transport + 'static,
        keys: Keys,
        token: Token,
    ) -> Result<Self, Error> {
        let state = Mutex::new(State::open(&config.state_file)?);
        Ok(Self {
            config,
            transport: Box::new(transport),
            keys,
            token,
            state,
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
        let approved = self
            .approved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|((name, outgoing), count)| ((self.keys.collection_id(&name), outgoing), count))
            .collect();
        Run::new(
            &self.config,
            &state,
            &self.keys,
            &self.token,
            &*self.transport,
            cancel,
            approved,
        )
        .sync(collections)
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
