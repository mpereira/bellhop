//! The account that is on, and its sync.

use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant, SystemTime};

use bellhop_protocol::ids::AccountId;
use bellhop_protocol::wire::{Call, FileCall};
use serde::de::DeserializeOwned;

use crate::access::{Access, Change, Connection};
use crate::config::Config;
use crate::devices::RecoveryWordsStatus;
use crate::door::{Door, lock};
use crate::engine::{CancelToken, PausedDeletes, Run, SyncReport};
use crate::error::Cause;
use crate::state::State;
use crate::status::{Status, SyncState};
use crate::store::RecordStore;

/// The account of this device, for as long as it has it.
pub struct Account {
    config: Config,
    pub(crate) connection: Arc<Connection>,
    /// Nothing once the account is closed.
    state: Mutex<Option<State>>,
    approved: Mutex<Vec<PausedDeletes>>,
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
        }
    }

    /// Without a click, it is [`Cause::Cancelled`] before the time that the server named.
    pub(crate) fn sync_if(
        &self,
        is_click: bool,
        collections: &[&dyn RecordStore],
        cancel: &CancelToken,
    ) -> Result<SyncReport, Cause> {
        let state = lock(&self.state);
        let state = state.as_ref().ok_or(Cause::Left)?;
        // The sync that this one waited for can have heard of that time.
        let is_later = |it: Instant| it > Instant::now();
        if !is_click && self.status().busy_until.is_some_and(is_later) {
            return Err(Cause::Cancelled);
        }
        let start = SystemTime::now();
        let keeper = &self.connection.door.keychain.keeper;
        let before = {
            let mut status = self.status();
            status.changed = Arc::default();
            let state = std::mem::replace(&mut status.state, SyncState::Syncing);
            (state, status.error.take())
        };
        keeper.ring();
        let result = self.run(state, collections, cancel);
        let is_done = result.as_ref().is_ok_and(|report| !report.unfinished);
        if is_done {
            // The sync has worked, also when the disk does not take its time.
            let _ = state.synced(start);
        }
        let report = result.as_ref().ok().cloned().map(Arc::new);
        let fails = result.as_ref().err().map(Status::fails);
        let mut status = self.status();
        match &result {
            Ok(_) => status.state = SyncState::Idle,
            Err(Cause::Cancelled | Cause::Left) => (status.state, status.error) = before,
            Err(_) => fails.into_iter().for_each(|fails| fails(&mut status)),
        }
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
    }

    /// Does something while no sync runs. It waits for one that does.
    pub(crate) fn between_syncs<T>(
        &self,
        cancel: &CancelToken,
        act: impl FnOnce(&State) -> Result<T, Cause>,
    ) -> Result<T, Cause> {
        let state = loop {
            cancel.step()?;
            match self.state.try_lock() {
                Ok(state) => break state,
                Err(TryLockError::Poisoned(state)) => break state.into_inner(),
                Err(TryLockError::WouldBlock) => cancel.pause(Duration::from_millis(50), || true),
            }
        };
        act(state.as_ref().ok_or(Cause::Left)?)
    }

    fn run(
        &self,
        state: &State,
        collections: &[&dyn RecordStore],
        cancel: &CancelToken,
    ) -> Result<SyncReport, Cause> {
        self.connection.door.keychain.keeper.check(collections)?;
        let keys = self.connection.access().bundle.keys.clone();
        // The question can be of an older account, or a sync has ended it meanwhile.
        let last = self.status().report.clone();
        let is_asked =
            |it: &PausedDeletes| last.as_ref().is_some_and(|last| last.paused.contains(it));
        let of = |it: &PausedDeletes| (keys.collection_id(&it.collection), it.outgoing);
        let approved = (std::mem::take(&mut *lock(&self.approved)).into_iter())
            .filter(is_asked)
            .map(|it| (of(&it), it.records))
            .collect();
        let connection = &self.connection;
        Run::new(&self.config, state, connection, keys, cancel, approved).sync(collections)
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        lock(&self.connection.status)
    }

    /// Lets go of the state file once a sync that is running has stopped.
    pub(crate) fn close(&self) {
        *lock(&self.state) = None;
    }

    /// Lets the next sync make these deletions.
    pub(crate) fn approve(&self, paused: &PausedDeletes) -> Result<(), Cause> {
        if paused.account != self.connection.door.current() {
            return Err(Cause::Left);
        }
        lock(&self.approved).push(paused.clone());
        Ok(())
    }

    pub(crate) fn change(
        &self,
        change: &Change,
        cancel: &CancelToken,
    ) -> Result<RecoveryWordsStatus, Cause> {
        let raise = |raise, _: &_| Ok(Call::RaiseEpoch(raise));
        self.connection.raise(cancel, change, &raise)?;
        Ok(self.connection.words())
    }

    /// Fails with [`Cause::Left`] when the user turned sync off, for a transfer that
    /// would go on.
    pub fn look(&self) -> Result<(), Cause> {
        self.connection.door.look()
    }

    /// Asks the server about a file. It can run during a
    /// sync, because a file is no part of one.
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub fn file_call<T: DeserializeOwned>(
        &self,
        call: FileCall,
        cancel: &CancelToken,
    ) -> Result<T, Cause> {
        Ok(self.connection.ask(cancel, &Call::File(call))?.value)
    }

    /// The account and the epoch of its keys, which go into a new file.
    #[must_use]
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub fn place(&self) -> (AccountId, u32) {
        self.connection.place()
    }
}
