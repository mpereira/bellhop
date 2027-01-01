//! The one way to the server and to the keychain item.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bellhop_protocol::ids::{Token, WriteId};
use bellhop_protocol::wire::{Answer, Call, Refusal};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::access::{Item, SecretStore};
use crate::error::Cause;
use crate::keep::Keeper;
use crate::transport::{CallError, Way};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One account in one open [`Bellhop`](crate::Bellhop), from its beginning to its end on this
/// device. Take it from [`Bellhop::current_account`](crate::Bellhop::current_account) when you
/// ask your user, and give it back with the yes.
///
/// In JSON it is one text, for a window to hold. It is good until your app ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CurrentAccount(String);

/// The app's keychain item. Nobody else has the [`SecretStore`].
pub(crate) struct Keychain {
    /// A random text, for [`CurrentAccount`].
    opening: String,
    /// Under the lock, a save comes wholly before an end or is refused.
    store: Mutex<Box<dyn SecretStore>>,
    /// Goes up when the device begins with an account, and when sync is turned off.
    /// Only what has the newest number may save and send.
    beginning: AtomicU64,
    ends: AtomicU64,
    /// The last beginning for which the item was an account.
    on: AtomicU64,
    /// The last beginning that has saved an item, and at the start the one that is there.
    saved: AtomicU64,
    pub keeper: Arc<Keeper>,
}

impl Keychain {
    pub fn new(store: Box<dyn SecretStore>) -> Self {
        Self {
            opening: WriteId::random().to_text(),
            store: Mutex::new(store),
            beginning: AtomicU64::default(),
            ends: AtomicU64::default(),
            on: u64::MAX.into(),
            saved: AtomicU64::default(),
            keeper: Arc::default(),
        }
    }

    fn store(&self) -> MutexGuard<'_, Box<dyn SecretStore>> {
        lock(&self.store)
    }

    /// The item, and the beginning that it belongs to. An account whose item somebody
    /// deleted ends here, so that no later save of it brings the item back.
    pub fn load(&self) -> Result<(u64, Option<Item>), Cause> {
        let store = self.store();
        let item = Self::read(&**store)?;
        if let Some(Item::On { .. }) = item {
            self.on.store(self.beginning(), Ordering::Relaxed);
        } else if item.is_none() && self.on.load(Ordering::Relaxed) == self.beginning() {
            self.next();
        }
        Ok((self.beginning(), item))
    }

    pub fn beginning(&self) -> u64 {
        self.beginning.load(Ordering::Relaxed)
    }

    /// Whether the item is of this beginning. One that nobody could delete is of none.
    pub fn is_of(&self, beginning: u64) -> bool {
        self.saved.load(Ordering::Relaxed) == beginning
    }

    /// How often sync was turned off or a beginning was cancelled.
    pub fn ends(&self) -> u64 {
        self.ends.load(Ordering::Relaxed)
    }

    fn next(&self) -> u64 {
        let next = self.beginning.fetch_add(1, Ordering::Relaxed) + 1;
        self.keeper.stop();
        next
    }

    /// Ends all that came before, and deletes what is not finished. `ends` is from when the
    /// user asked for this beginning: a cancel since then was meant for it.
    pub fn begin(&self, ends: u64) -> Result<u64, Cause> {
        let store = self.store();
        if self.ends() != ends {
            return Err(Cause::Left);
        }
        let item = Self::read(&**store)?;
        let beginning = self.next();
        if let Some(Item::Creating { .. } | Item::Joining(_)) = item {
            store.delete().map_err(Cause::SecretStore)?;
        }
        Ok(beginning)
    }

    /// Ends all that came before, and deletes the item. `note` runs before that. The number
    /// counts also when the keychain says no.
    pub fn end(&self, note: impl FnOnce()) -> (u64, Result<(), Cause>) {
        let store = self.store();
        self.ends.fetch_add(1, Ordering::Relaxed);
        let ended = self.next();
        note();
        (ended, store.delete().map_err(Cause::SecretStore))
    }

    /// Ends this beginning and no newer one. After an error it goes on, so the same call
    /// works again.
    pub fn end_this(&self, beginning: u64, note: impl FnOnce()) -> Result<Option<u64>, Cause> {
        let store = self.store();
        if self.beginning() != beginning {
            return Ok(None);
        }
        note();
        store.delete().map_err(Cause::SecretStore)?;
        self.ends.fetch_add(1, Ordering::Relaxed);
        Ok(Some(self.next()))
    }

    /// Ends what is not finished, and never an account. Returns whether it is one that `stays`.
    /// Then only what waits for its turn has ended.
    pub fn end_setup(&self, stays: impl Fn(&Item) -> bool) -> Result<bool, Cause> {
        let store = self.store();
        let item = Self::read(&**store)?;
        if let Some(Item::On { .. }) = item {
            return Ok(false);
        }
        self.ends.fetch_add(1, Ordering::Relaxed);
        if item.is_some_and(|item| stays(&item)) {
            return Ok(true);
        }
        self.next();
        store.delete().map_err(Cause::SecretStore)?;
        Ok(false)
    }

    fn read(store: &dyn SecretStore) -> Result<Option<Item>, Cause> {
        let secret = store.load().map_err(Cause::SecretStore)?;
        let secret = secret.map(Zeroizing::new);
        secret.map(|secret| Item::read(&secret)).transpose()
    }
}

/// All that an app holds of one beginning shares a door. It closes for good with the
/// next beginning or when the user turns sync off, so nothing from before brings
/// the keychain item back or speaks to the server.
#[derive(Clone)]
pub(crate) struct Door {
    pub way: Way,
    pub keychain: Arc<Keychain>,
    pub beginning: u64,
    /// Not for the recovery words, which are never stored.
    pub saves: bool,
}

impl Door {
    /// For what the keychain never gets.
    pub fn unsaved(self) -> Self {
        Self {
            saves: false,
            ..self
        }
    }

    /// Long work calls this between two steps.
    pub fn look(&self) -> Result<(), Cause> {
        let is_newest = self.beginning == self.keychain.beginning();
        is_newest.then_some(()).ok_or(Cause::Left)
    }

    /// What only this beginning is called.
    pub fn current(&self) -> CurrentAccount {
        CurrentAccount(format!("{}.{}", self.keychain.opening, self.beginning))
    }

    /// Writes down something about this beginning, unless another one has begun or ended.
    pub fn note(&self, note: impl FnOnce()) {
        let _store = self.keychain.store();
        if self.look().is_ok() {
            note();
        }
    }

    /// A page of a proxy on the way is no answer, whatever its status says. And the server
    /// cannot say that it does not know a device when none has asked.
    pub fn ask<T: DeserializeOwned>(
        &self,
        token: Option<&Token>,
        call: &Call,
    ) -> Result<Answer<T>, Cause> {
        self.look()?;
        let answer = match self.way.send(token, call) {
            Err(CallError::Refused(Refusal::Unauthorized)) if token.is_none() => {
                return Err(Cause::BadAnswer);
            }
            answer => answer?,
        };
        serde_json::from_slice(&answer).map_err(|error| match error.is_data() {
            true => Cause::BadAnswer,
            false => CallError::Network("the answer is no JSON".into()).into(),
        })
    }

    pub fn save(&self, item: &Item) -> Result<(), Cause> {
        let store = self.keychain.store();
        self.look()?;
        if self.saves {
            store.save(&item.write()?).map_err(Cause::SecretStore)?;
            self.keychain.saved.store(self.beginning, Ordering::Relaxed);
            if let Item::On { .. } = item {
                self.keychain.on.store(self.beginning, Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::MemorySecretStore;

    fn nowhere() -> Way {
        use http::{Request, Response};
        struct Nowhere;
        impl crate::Transport for Nowhere {
            fn send(
                &self,
                _: Request<Vec<u8>>,
                _: std::time::Duration,
            ) -> Result<Response<Box<dyn std::io::Read + Send>>, crate::BoxError> {
                unreachable!()
            }
        }
        Way::new(
            Arc::new(Nowhere),
            "https://a.example",
            Default::default(),
            0,
        )
        .unwrap()
    }

    /// A thread can stop between its save and its note, and sync goes off meanwhile.
    #[test]
    fn a_beginning_that_has_ended_notes_nothing() {
        let keychain = Arc::new(Keychain::new(Box::new(MemorySecretStore::default())));
        let door = Door {
            way: nowhere(),
            keychain: keychain.clone(),
            beginning: keychain.begin(0).unwrap(),
            saves: true,
        };
        let notes = || {
            let mut has_noted = false;
            door.note(|| has_noted = true);
            has_noted
        };
        assert!(notes());
        // Nobody ends it while it writes.
        door.note(|| assert!(keychain.store.try_lock().is_err()));
        keychain.end(|| ()).1.unwrap();
        assert!(!notes());
    }
}
