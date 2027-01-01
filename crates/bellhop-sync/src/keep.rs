//! The thread that keeps an app in sync, and when it syncs.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::bellhop::{Bellhop, Standing};
use crate::config::Config;
use crate::door::lock;
use crate::engine::CancelToken;
use crate::error::{Cause, Error, ErrorAction, PromptReason};
use crate::status::{Status, SyncState};
use crate::store::{RecordStore, is_collection_name};

/// Its thread syncs until this is dropped, so keep it as long as your app runs. From
/// [`Bellhop::start_sync`]. After a second call of that, this one does nothing any more.
#[derive(Debug)]
#[must_use = "dropping the guard stops the background sync"]
pub struct SyncGuard {
    bellhop: Bellhop,
    number: u64,
}

/// What wakes the thread. No lock of it is held while something else is locked or called.
#[derive(Default)]
pub(crate) struct Keeper {
    wishes: Mutex<Wishes>,
    bell: Condvar,
    /// The stores of Bellhop that are open: see [`RecordStore::opened_as`].
    pub open: Mutex<HashMap<String, u64>>,
}

/// What came since the last sync began.
#[derive(Default)]
struct Wishes {
    /// Only the thread with the newest number goes on.
    number: u64,
    /// Something has changed since the thread looked last.
    has_news: bool,
    now: bool,
    /// When the first edit that no sync has is due.
    edit: Option<Instant>,
    is_behind: bool,
    /// Of the sync that runs.
    cancel: CancelToken,
}

/// The end of the last sync.
struct Last {
    /// That of its account, so another account has no last sync.
    status: Arc<Mutex<Status>>,
    at: Instant,
    /// A large file is on its way.
    has_more: bool,
}

impl Keeper {
    /// Call it after each change of what [`Bellhop::status`] says.
    pub fn ring(&self) {
        lock(&self.wishes).has_news = true;
        self.bell.notify_all();
    }

    /// An account has ended. The sync that runs is that of it, or of an older one.
    pub fn stop(&self) {
        lock(&self.wishes).cancel.cancel();
        self.ring();
    }

    /// A record has changed, and the sync is due at this time or before.
    pub fn edited(&self, delay: Duration) {
        lock(&self.wishes).edited(delay);
        self.ring();
    }

    /// Two stores with one name would write over each other, and no report would say so.
    pub fn check(&self, stores: &[&dyn RecordStore]) -> Result<(), Cause> {
        for (index, store) in stores.iter().enumerate() {
            let name = store.collection_name();
            if !is_collection_name(name) {
                return Err(Cause::CollectionName(name.into()));
            }
            let twice = |other: &&dyn RecordStore| other.collection_name() == name;
            let opened_as = lock(&self.open).get(name).copied();
            if stores[..index].iter().any(twice) || store.opened_as() != opened_as {
                return Err(Cause::CollectionOpen(name.into()));
            }
        }
        Ok(())
    }

    /// The thread of before ends, and so does its sync.
    fn replace(&self) -> u64 {
        let mut wishes = lock(&self.wishes);
        wishes.cancel.cancel();
        *wishes = Wishes {
            number: wishes.number + 1,
            ..Wishes::default()
        };
        self.bell.notify_all();
        wishes.number
    }
}

impl Wishes {
    fn edited(&mut self, delay: Duration) {
        self.edit = self.edit.or(Some(after(Instant::now(), delay)));
    }

    /// When the next sync is due after one of the same account, if anything but your user or
    /// your app can help.
    fn next(&self, last: Instant, state: SyncState, times: &Config) -> Option<Instant> {
        let every = match state {
            SyncState::Failed(
                ErrorAction::UpdateApp
                | ErrorAction::ResetSync
                | ErrorAction::PromptUser(PromptReason::Removed),
            ) => None,
            SyncState::Idle if !self.is_behind => Some(times.foreground_interval),
            _ => Some(times.background_interval),
        };
        let due = every.map(|it| after(last, it)).into_iter().chain(self.edit);
        due.min()
    }
}

/// A very long time would be too much for the clock.
pub(crate) fn after(at: Instant, wait: Duration) -> Instant {
    at + wait.min(Duration::from_hours(24))
}

impl Bellhop {
    /// Syncs from a thread of its own while sync is on, until the [`SyncGuard`] is dropped: at
    /// once, after each edit, and every few seconds. While sync is off it waits, and a new
    /// account wakes it.
    ///
    /// It also finishes a new account that was cut off, such as by a restart, so your app does
    /// not call [`Bellhop::wait_setup`] for [`SetupStage::Creating`](crate::SetupStage::Creating).
    /// After a refused invite it stops, and the status has
    /// [`PromptReason::NewInvite`]. Then call [`Bellhop::retry_with_invite`].
    ///
    /// `on_status` gets each new [`Bellhop::status`], on that thread. It may call everything,
    /// also [`Bellhop::disconnect`]. A panic in it or in a store ends the thread.
    ///
    /// Fails at once when two stores have one name, also when one of them is not in the list
    /// but open: see [`RecordStore::collection_name`]. The sync of before then goes on.
    ///
    /// ```
    /// # use bellhop_sync::Status;
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, _) = example::first_device(&server, data.path());
    /// # let (tell, told) = std::sync::mpsc::channel();
    /// # let show = move |status: &Status| drop(tell.send(status.clone()));
    /// use bellhop_sync::ConflictPolicy;
    /// use std::sync::Arc;
    ///
    /// let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
    /// let sync = bellhop.start_sync(vec![Arc::new(notes.clone())], move |status| show(status))?;
    ///
    /// notes.put("shopping", b"milk")?; // goes out by itself, a moment later
    /// sync.sync_now();                 // or at once, when your user clicks on "Sync now"
    /// # let is_sent = |it: Status| it.report.is_some_and(|it| it.uploaded == 1);
    /// # assert!(told.iter().any(is_sent));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn start_sync(
        &self,
        stores: Vec<Arc<dyn RecordStore>>,
        on_status: impl Fn(&Status) + Send + 'static,
    ) -> Result<SyncGuard, Error> {
        let all: Vec<_> = stores.iter().map(|it| &**it as _).collect();
        self.keeper().check(&all)?;
        let (bellhop, number) = (self.clone(), self.keeper().replace());
        std::thread::spawn(move || {
            let all: Vec<_> = stores.iter().map(|it| &**it as _).collect();
            bellhop.keep_on(number, &all, on_status);
        });
        Ok(SyncGuard {
            bellhop: self.clone(),
            number,
        })
    }

    fn keep_on(&self, number: u64, collections: &[&dyn RecordStore], changed: impl Fn(&Status)) {
        let Keeper { wishes, bell, .. } = &**self.keeper();
        let mut told = None;
        let mut last: Option<Last> = None;
        loop {
            // First this, so that a change after the look below rings again.
            let mut now = lock(wishes);
            if now.number != number {
                return;
            }
            now.has_news = false;
            drop(now);
            let (known, status) = (self.known(), self.status());
            if told.as_ref() != Some(&status) {
                changed(&status);
                told = Some(status);
                continue;
            }

            let next_try = self.next_try(&known);
            let mut now = lock(wishes);
            if now.has_news || now.number != number {
                continue;
            }
            let begin = Instant::now();
            let last_here = last
                .as_ref()
                .filter(|it| Arc::ptr_eq(&it.status, &known.status));
            let due = match last_here {
                _ if !known.is_on() && !known.ask => {
                    next_try.map(|at| if now.now { begin } else { at })
                }
                _ if now.now => Some(begin),
                None => Some(begin),
                Some(last) if last.has_more => Some(begin),
                Some(last) => now.next(last.at, status.state, self.config()),
            };
            // Only a click comes before the time that the server named.
            let is_click = now.now;
            let busy = status.busy_until.filter(|_| !is_click);
            let wait = due.map(|it| it.max(busy.unwrap_or(it)).saturating_duration_since(begin));
            if wait != Some(Duration::ZERO) {
                let _woken = bell.wait_timeout(now, wait.unwrap_or(Duration::MAX));
                continue;
            }
            // Before the sync, so an edit during it gets another one.
            let cancel = CancelToken::default();
            *now = Wishes {
                number,
                is_behind: now.is_behind,
                cancel: cancel.clone(),
                ..Wishes::default()
            };
            drop(now);
            if known.is_on() {
                // The sync of an older thread can still run, and then it is told already.
                if status.state != SyncState::Syncing {
                    let status = told.insert(status);
                    (status.state, status.error) = (SyncState::Syncing, None);
                    status.changed = Arc::default();
                    changed(status);
                }
                // It can have turned sync off, and then nobody looks into the keychain.
                if !Arc::ptr_eq(&self.known().status, &known.status) {
                    continue;
                }
            } else if !known.ask {
                self.try_alone(&known, &cancel);
                // When the keychain refused the account, the next look at it waits.
                last = Some(Last {
                    status: known.status,
                    at: Instant::now(),
                    has_more: false,
                });
                continue;
            }
            // The status has the errors. Another account can be on when a sync ends.
            let (mut synced, mut has_more) = (known.status.clone(), false);
            // One that has just come does not get the cancel that was for the one of before.
            if let Ok(Some(account)) = self.look(&known)
                && known.standing == Standing::On(account.connection.door.beginning)
            {
                synced = account.connection.status.clone();
                let report = account.sync_if(is_click, collections, &cancel);
                has_more = report.is_ok_and(|it| it.has_more);
            }
            last = Some(Last {
                status: synced,
                at: Instant::now(),
                has_more,
            });
        }
    }
}

impl SyncGuard {
    /// Your app has changed a record in a store of its own. A [`Kv`](crate::Kv) and
    /// [`SyncedFolder::mark_deleted`](crate::SyncedFolder::mark_deleted) say it themselves. The
    /// sync comes [`Config::edit_delay`] after the first edit that no sync has, so a user who
    /// types starts no sync at each letter.
    pub fn mark_edited(&self) {
        self.wish(|it| it.edited(self.bellhop.config().edit_delay));
    }

    /// Your user clicked on "Sync now", or the network is back.
    pub fn sync_now(&self) {
        self.wish(|it| it.now = true);
    }

    /// Whether your user is at the app, which it takes for granted at the start. When they
    /// leave, an edit that waits goes at once.
    pub fn set_foreground(&self, is_foreground: bool) {
        self.wish(|it| {
            it.is_behind = !is_foreground;
            it.edit = (it.edit).map(|due| if is_foreground { due } else { Instant::now() });
        });
    }

    /// Stops the sync that runs, between two of its steps. The next one comes in its time.
    pub fn cancel_current_sync(&self) {
        self.wish(|it| it.cancel.cancel());
    }

    fn wish(&self, wish: impl FnOnce(&mut Wishes)) {
        let keeper = self.bellhop.keeper();
        let mut wishes = lock(&keeper.wishes);
        if wishes.number == self.number {
            wish(&mut wishes);
            wishes.has_news = true;
            keeper.bell.notify_all();
        }
    }
}

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.wish(|it| {
            it.cancel.cancel();
            it.number += 1;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The times in seconds after the last sync, which ended at 100.
    struct Case {
        wishes: Wishes,
        state: SyncState,
    }

    fn case(change: impl FnOnce(&mut Wishes, Instant)) -> Case {
        let mut wishes = Wishes::default();
        change(&mut wishes, zero());
        Case {
            wishes,
            state: SyncState::Idle,
        }
    }

    fn zero() -> Instant {
        static ZERO: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *ZERO.get_or_init(Instant::now)
    }

    fn at(seconds: u64) -> Instant {
        zero() + Duration::from_secs(seconds)
    }

    impl Case {
        fn next(&self) -> Option<u64> {
            let config = Config::new("");
            let next = self.wishes.next(at(100), self.state, &config);
            next.map(|it| (it - at(100)).as_secs())
        }

        fn stopped(mut self, action: ErrorAction) -> Self {
            self.state = SyncState::Failed(action);
            self
        }
    }

    fn due(second: u64) -> impl Fn(&mut Wishes, Instant) {
        move |it, _| it.edit = Some(at(100 + second))
    }

    #[test]
    fn the_table_of_times() {
        use crate::error::RetryReason::*;
        use ErrorAction::*;
        let nothing = || case(|_, _| ());
        let behind = || case(|it, _| it.is_behind = true);
        assert_eq!(nothing().next(), Some(5));
        assert_eq!(behind().next(), Some(60));
        assert_eq!(case(due(3)).next(), Some(3));
        assert_eq!(case(due(6)).next(), Some(5));

        // These can get better by themselves.
        for action in [
            RetryLater(Unreachable),
            RetryLater(ServerBusy),
            UpdateServer,
            Fatal,
            PromptUser(PromptReason::Storage),
            PromptUser(PromptReason::OtherDeviceFirst),
        ] {
            assert_eq!(nothing().stopped(action).next(), Some(60), "{action:?}");
        }
        for action in [UpdateApp, ResetSync, PromptUser(PromptReason::Removed)] {
            assert_eq!(nothing().stopped(action).next(), None, "{action:?}");
            assert_eq!(case(due(3)).stopped(action).next(), Some(3));
        }
    }

    #[test]
    fn a_very_long_time_is_a_day() {
        let mut config = Config::new("");
        config.foreground_interval = Duration::MAX;
        let day = Some(at(24 * 60 * 60));
        let next = Wishes::default().next(at(0), SyncState::Idle, &config);
        assert_eq!(next, day);
    }
}
