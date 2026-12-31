//! The account that is on, and its sync.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime};

use bellhop_protocol::ids::AccountId;
use bellhop_protocol::wire::{Call, FileCall};
use serde::de::DeserializeOwned;

use crate::access::{Access, Connection};
use crate::config::Config;
use crate::devices::Shown;
use crate::door::{Door, lock};
use crate::engine::{CancelToken, PausedDeletes, Run, SyncReport};
use crate::error::Error;
use crate::state::State;
use crate::status::{Status, SyncState};
use crate::store::RecordStore;

/// The account of this device, from [`Bellhop::account`](crate::Bellhop::account).
pub struct Account {
    config: Config,
    pub(crate) connection: Arc<Connection>,
    /// Nothing once the account is closed.
    state: Mutex<Option<State>>,
    approved: Mutex<Vec<PausedDeletes>>,
    /// The words that the user writes down. They are nowhere else.
    pub(crate) shown: Mutex<Option<Shown>>,
}

impl Account {
    pub(crate) fn new(config: Config, door: Door, access: Access, state: State) -> Self {
        let connection = Connection::new(door, access);
        lock(&connection.status).last_sync = state.last_sync();
        Self {
            connection: Arc::new(connection),
            state: Mutex::new(Some(state)),
            config,
            approved: Mutex::default(),
            shown: Mutex::default(),
        }
    }

    /// The address of its server. An app that sends files needs it, and a page with
    /// settings can show it.
    #[must_use]
    pub fn server(&self) -> &str {
        &self.connection.door.server
    }

    /// Brings this device and the server to the same state. It blocks.
    ///
    /// After an error, call it again later. Nothing is lost.
    pub fn sync(
        &self,
        collections: &[&dyn RecordStore],
        cancel: &CancelToken,
    ) -> Result<SyncReport, Error> {
        self.sync_if(true, collections, cancel)
    }

    /// Without a click, it is [`Error::Cancelled`] before the time that the server named.
    pub(crate) fn sync_if(
        &self,
        is_click: bool,
        collections: &[&dyn RecordStore],
        cancel: &CancelToken,
    ) -> Result<SyncReport, Error> {
        self.with_state(|state| {
            // The sync that this one waited for can have heard of that time.
            let is_later = |it: Instant| it > Instant::now();
            if !is_click && self.status().busy_until.is_some_and(is_later) {
                return Err(Error::Cancelled);
            }
            let start = SystemTime::now();
            let keeper = &self.connection.door.keychain.keeper;
            let before = std::mem::replace(&mut self.status().state, SyncState::Syncing);
            keeper.ring();
            let result = self.run(state, collections, cancel);
            let is_done = result.as_ref().is_ok_and(|report| !report.unfinished);
            if is_done {
                // The sync has worked, also when the disk does not take its time.
                let _ = state.synced(start);
            }
            let report = result.as_ref().ok().cloned().map(Arc::new);
            let mut status = self.status();
            status.state = match &result {
                Ok(_) => SyncState::Idle,
                Err(Error::Cancelled | Error::Left) => before,
                Err(error) => SyncState::Failed(error.action()),
            };
            if is_done {
                status.last_sync = Some(start);
            }
            // An error without an answer takes nothing back that the server said.
            match &result {
                Ok(_) => status.busy_until = None,
                Err(error) => {
                    let until = error.retry_after().map(|wait| Instant::now() + wait);
                    status.busy_until = until.or(status.busy_until);
                }
            }
            // Nobody waits while a large report comes or goes.
            let _old = report.and_then(|report| status.report.replace(report));
            drop(status);
            keeper.ring();
            result
        })
    }

    fn run(
        &self,
        state: &State,
        collections: &[&dyn RecordStore],
        cancel: &CancelToken,
    ) -> Result<SyncReport, Error> {
        self.connection.door.keychain.keeper.check(collections)?;
        let keys = self.connection.access().bundle.keys.clone();
        // The question can be of an older account, or a sync has ended it meanwhile.
        let last = self.status().report.clone();
        let is_asked =
            |it: &PausedDeletes| last.as_ref().is_some_and(|last| last.paused.contains(it));
        let approved = (std::mem::take(&mut *lock(&self.approved)).into_iter())
            .filter(is_asked)
            .map(|it| ((keys.collection_id(&it.collection), it.outgoing), it.count))
            .collect();
        let connection = &self.connection;
        Run::new(&self.config, state, connection, keys, cancel, approved).sync(collections)
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        lock(&self.connection.status)
    }

    fn state(&self) -> MutexGuard<'_, Option<State>> {
        lock(&self.state)
    }

    fn with_state<T>(&self, work: impl FnOnce(&State) -> Result<T, Error>) -> Result<T, Error> {
        work(self.state().as_ref().ok_or(Error::Left)?)
    }

    /// Lets go of new words, and of the state file once a sync that is running has stopped.
    pub(crate) fn close(&self) {
        *self.shown() = None;
        *self.state() = None;
    }

    /// Lets the next sync make deletions that the last report named in
    /// [`SyncReport::paused`]. The yes is for that many, in that direction. It counts for
    /// nothing when the last report asks something else by then.
    ///
    /// Take the account before you ask your user, and call this on the same one, never on a
    /// new [`Bellhop::account`](crate::Bellhop::account). The next account can ask for as many
    /// deletions, and a late yes would count for them.
    pub fn approve_deletes(&self, paused: &PausedDeletes) {
        lock(&self.approved).push(paused.clone());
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
