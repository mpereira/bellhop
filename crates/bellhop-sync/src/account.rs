//! The one type that an app uses.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bellhop_protocol::bundle::KeyError;
use bellhop_protocol::envelope::{Body, OpenError, Payload, Place};
use bellhop_protocol::ids::AccountId;
use bellhop_protocol::wire::{Call, FileCall, Refusal};
use serde::de::DeserializeOwned;

use crate::access::{Access, Connection, SecretStore, SecretStoreError};
use crate::collection::{Collection, CollectionError};
use crate::door::Door;
use crate::engine::{CancelToken, PausedDeletes, Run, SyncReport};
use crate::state::{Checked, State, StateError};
use crate::transport::{CallError, Transport};

/// How often a long check saves how far it came.
const SAVE_EVERY: Duration = Duration::from_secs(10);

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
    /// The user turned sync off, and this object is from before that.
    #[error("sync was turned off on this device")]
    Left,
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
pub struct Config {
    /// A file of its own, in the app's data folder.
    pub state_file: PathBuf,
    /// The first name of this device, such as "iPhone". After that,
    /// [`Account::rename_device`] changes it. The other devices show it, also next to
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
pub struct Account {
    config: Config,
    pub(crate) connection: Arc<Connection>,
    state: Mutex<State>,
    approved: Mutex<HashMap<(String, bool), usize>>,
}

impl Account {
    /// Opens the account that is in the secret store, if there is one.
    pub fn open(
        config: Config,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
    ) -> Result<Option<Self>, Error> {
        let door = Door::new(Arc::new(transport), Box::new(store));
        let access = Access::load(&door)?;
        access
            .map(|access| Self::with(config, door, access))
            .transpose()
    }

    pub(crate) fn with(config: Config, door: Door, access: Access) -> Result<Self, Error> {
        Ok(Self {
            state: Mutex::new(State::open(&config.state_file)?),
            connection: Arc::new(Connection::new(door, access)),
            config,
            approved: Mutex::default(),
        })
    }

    /// Brings this device and the server to the same state. It blocks.
    ///
    /// After an error, call it again later. Nothing is lost.
    ///
    /// At its end it can check files for some seconds, which
    /// `FileRecords::check_for` in `bellhop-files` changes. All records are synced by
    /// then, and another thread can sync meanwhile.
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
        let state = self.state();
        let keys = self.connection.access().bundle.keys.clone();
        let approved = self
            .approved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|((name, outgoing), count)| ((keys.collection_id(&name), outgoing), count))
            .collect();
        let run = Run::new(
            &self.config,
            &state,
            &self.connection,
            keys,
            cancel,
            approved,
        );
        let report = run.sync(collections)?;
        drop(state);
        for collection in collections {
            // Its error is none of the sync, which is done. The next one tries again.
            let _ = self.check(*collection, collection.check_time(), cancel);
        }
        Ok(report)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Checks files for up to this time, and until the file under way has one part more.
    /// So a check ends also with a slow server. The files are those of the records in
    /// [`SyncReport::undecided`]. Each sync does that by itself for some seconds, so an
    /// app needs it only to give a large file more time.
    ///
    /// Returns how many still wait. The next sync settles the others. After an error,
    /// a check goes on at the same part.
    pub fn check(
        &self,
        collection: &dyn Collection,
        time: Duration,
        cancel: &CancelToken,
    ) -> Result<usize, Error> {
        let start = Instant::now();
        let keys = self.connection.access().bundle.keys.clone();
        let id = keys.collection_id(collection.name());
        let waiting = self.state().unchecked(id)?;
        for record in waiting {
            if start.elapsed() >= time {
                break;
            }
            let (row, from) = {
                let state = self.state();
                (state.incoming_row(id, record)?, state.checked(id, record)?)
            };
            let (Some(row), Some(Checked::Until(from))) = (row, from) else {
                continue; // Another thread was faster.
            };
            let Ok(Payload {
                name,
                body: Body::Content(remote),
                ..
            }) = Payload::open(&keys, &Place::from(&row), &row.ciphertext)
            else {
                continue; // The next sync looks at it.
            };
            let (mut next, mut at) = (from, Checked::Until(from));
            let mut save = |to| {
                let from = std::mem::replace(&mut at, to);
                self.state()
                    .change(|change| change.check(&row, Some(from), to))
            };
            let mut saved = (Instant::now(), Ok(()));
            let mut go_on = |part| {
                next = part;
                if saved.0.elapsed() >= SAVE_EVERY {
                    saved = (Instant::now(), save(Checked::Until(next)));
                }
                saved.1.is_ok() && start.elapsed() < time
            };
            let stays = collection.check(self, &name, &remote, from, &mut go_on, cancel);
            saved.1?;
            save(match stays {
                Ok(Some((stays, file))) => Checked::Done(stays, file),
                _ => Checked::Until(next),
            })?;
            stays?;
        }
        Ok(self.state().unchecked(id)?.len())
    }

    /// Lets the next sync make deletions that the last report named in
    /// [`SyncReport::paused`]. The yes is for that many, in that direction.
    pub fn approve_deletes(&self, paused: &PausedDeletes) {
        self.approved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((paused.collection.clone(), paused.outgoing), paused.count);
    }

    /// Fails with [`Error::Left`] when the user turned sync off, for a transfer that
    /// would go on.
    #[doc(hidden)]
    pub fn look(&self) -> Result<(), Error> {
        self.connection.door.look()
    }

    /// Asks the server about a file, for `bellhop-files`. It can run during a
    /// sync, because a file is no part of one.
    #[doc(hidden)]
    pub fn file_call<T: DeserializeOwned>(
        &self,
        call: FileCall,
        cancel: &CancelToken,
    ) -> Result<T, Error> {
        Ok(self.connection.ask(cancel, &Call::File(call))?.value)
    }

    /// The account and the epoch of its keys, which go into a new file.
    #[doc(hidden)]
    #[must_use]
    pub fn place(&self) -> (AccountId, u32) {
        let keys = &self.connection.access().bundle.keys;
        (keys.account, keys.epoch())
    }
}
