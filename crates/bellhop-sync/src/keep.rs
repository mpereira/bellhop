//! The thread that keeps an app in sync, and when it syncs.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::bellhop::Bellhop;
use crate::collection::Collection;
use crate::config::Config;
use crate::door::lock;
use crate::engine::CancelToken;
use crate::error::{ErrorAction, PromptReason};
use crate::status::{Status, SyncState};

/// Its thread syncs until this is dropped, so keep it as long as your app runs. From
/// [`Bellhop::keep_in_sync`]. After a second call of that, this one does nothing any more.
#[must_use = "sync stops when this is dropped"]
pub struct Syncing {
    bellhop: Bellhop,
    number: u64,
}

/// What wakes the thread. Its lock is never held while something else is locked or called.
#[derive(Default)]
pub(crate) struct Keeper {
    wishes: Mutex<Wishes>,
    bell: Condvar,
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
    /// The server wants no call before this.
    until: Instant,
}

impl Keeper {
    /// Call it after each change of what [`Bellhop::status`] says.
    pub fn ring(&self) {
        lock(&self.wishes).has_news = true;
        self.bell.notify_all();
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
    /// When the next sync is due after one of the same account, if anything but your user or
    /// your app can help. Only a click comes before the time that the server named.
    fn next(&self, last: &Last, state: SyncState, times: &Config) -> Option<Instant> {
        if self.now {
            return Some(last.at);
        }
        let every = match state {
            SyncState::Stopped(
                ErrorAction::UpdateApp
                | ErrorAction::ResetSync
                | ErrorAction::PromptUser(PromptReason::Removed),
            ) => None,
            SyncState::On if !self.is_behind => Some(times.every_in_front),
            _ => Some(times.every_behind),
        };
        let due = every
            .map(|it| after(last.at, it))
            .into_iter()
            .chain(self.edit);
        Some(due.min()?.max(last.until))
    }
}

/// A very long time would be too much for the clock.
fn after(at: Instant, wait: Duration) -> Instant {
    at + wait.min(Duration::from_hours(24))
}

impl Bellhop {
    /// Syncs from a thread of its own while sync is on, until the [`Syncing`] is dropped: at
    /// once, after each edit, and every few seconds. While sync is off it waits, and a new
    /// account wakes it.
    ///
    /// `changed` gets each new [`Bellhop::status`], on that thread. It may call everything,
    /// also [`Bellhop::forget`]. A panic in it or in a collection ends the thread.
    pub fn keep_in_sync(
        &self,
        collections: Vec<Arc<dyn Collection + Send + Sync>>,
        changed: impl Fn(&Status) + Send + 'static,
    ) -> Syncing {
        let (bellhop, number) = (self.clone(), self.keeper().replace());
        std::thread::spawn(move || {
            let all: Vec<_> = collections.iter().map(|it| &**it as _).collect();
            bellhop.keep_on(number, &all, changed);
        });
        Syncing {
            bellhop: self.clone(),
            number,
        }
    }

    fn keep_on(&self, number: u64, collections: &[&dyn Collection], changed: impl Fn(&Status)) {
        let Keeper { wishes, bell } = self.keeper();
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
            let (is_on, asks, cell) = self.stands();
            let status = self.status();
            if told.as_ref() != Some(&status) {
                changed(&status);
                told = Some(status);
                continue;
            }

            let mut now = lock(wishes);
            if now.has_news || now.number != number {
                continue;
            }
            let last_here = last.as_ref().filter(|it| Arc::ptr_eq(&it.status, &cell));
            let wait = match last_here {
                _ if !is_on && !asks => None,
                None => Some(Duration::ZERO),
                Some(last) => (now.next(last, status.state, self.config()))
                    .map(|at| at.saturating_duration_since(Instant::now())),
            };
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
            if is_on {
                let status = told.insert(status);
                status.state = SyncState::Syncing;
                changed(status);
            }
            let result = self.sync_if_on(collections, &cancel);
            let at = Instant::now();
            last = Some(Last {
                // Without an account this was one look, and a new account is due at once.
                status: match result {
                    Ok(None) => cell,
                    _ => self.stands().2,
                },
                at,
                until: at + (result.err().and_then(|it| it.retry_after())).unwrap_or_default(),
            });
        }
    }
}

impl Syncing {
    /// Your app has changed a record. The sync comes [`Config::after_edit`] after the first
    /// edit that no sync has, so a user who types starts no sync at each letter.
    pub fn edited(&self) {
        let due = after(Instant::now(), self.bellhop.config().after_edit);
        self.wish(|it| it.edit = it.edit.or(Some(due)));
    }

    /// Your user clicked on "Sync now", or the network is back.
    pub fn now(&self) {
        self.wish(|it| it.now = true);
    }

    /// Whether your user is at the app, which it takes for granted at the start. When they
    /// leave, an edit that waits goes at once.
    pub fn in_front(&self, is: bool) {
        self.wish(|it| {
            it.is_behind = !is;
            it.edit = it.edit.map(|due| if is { due } else { Instant::now() });
        });
    }

    /// Stops the sync that runs, between two of its steps. The next one comes in its time.
    pub fn stop(&self) {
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

impl Drop for Syncing {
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
        until: u64,
    }

    fn case(change: impl FnOnce(&mut Wishes, Instant)) -> Case {
        let mut wishes = Wishes::default();
        change(&mut wishes, zero());
        Case {
            wishes,
            state: SyncState::On,
            until: 0,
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
            let last = Last {
                status: Arc::default(),
                at: at(100),
                until: at(100 + self.until),
            };
            let config = Config::standard("", "");
            let next = self.wishes.next(&last, self.state, &config);
            next.map(|it| (it - at(100)).as_secs())
        }

        fn stopped(mut self, action: ErrorAction) -> Self {
            self.state = SyncState::Stopped(action);
            self
        }

        fn until(mut self, until: u64) -> Self {
            self.until = until;
            self
        }
    }

    fn due(second: u64) -> impl Fn(&mut Wishes, Instant) {
        move |it, _| it.edit = Some(at(100 + second))
    }

    #[test]
    fn the_table_of_times() {
        use ErrorAction::*;
        let nothing = || case(|_, _| ());
        let behind = || case(|it, _| it.is_behind = true);
        assert_eq!(nothing().next(), Some(5));
        assert_eq!(behind().next(), Some(60));
        assert_eq!(case(|it, _| it.now = true).next(), Some(0));
        assert_eq!(case(due(3)).next(), Some(3));
        assert_eq!(case(due(6)).next(), Some(5));

        // These can get better by themselves.
        for action in [
            RetryOffline,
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
            let click = case(|it, _| it.now = true).stopped(action);
            assert_eq!(click.next(), Some(0));
        }
    }

    /// An edit waits for the time that the server named, and only a click does not.
    #[test]
    fn a_busy_server_gets_no_call_before_its_time() {
        let retry = ErrorAction::RetryOffline;
        for (wait, next) in [(30, 60), (90, 90)] {
            let waits = |case: Case| case.stopped(retry).until(wait).next();
            assert_eq!(waits(case(|_, _| ())), Some(next));
            assert_eq!(waits(case(due(1))), Some(wait));
            assert_eq!(waits(case(|it, _| it.now = true)), Some(0));
        }
    }

    #[test]
    fn a_very_long_time_is_a_day() {
        let mut config = Config::standard("", "");
        config.every_in_front = Duration::MAX;
        let last = Last {
            status: Arc::default(),
            at: at(0),
            until: at(0),
        };
        let day = Some(at(24 * 60 * 60));
        let next = Wishes::default().next(&last, SyncState::On, &config);
        assert_eq!(next, day);
    }
}
