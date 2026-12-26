//! The one way to the server and to the keychain item.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bellhop_protocol::ids::Token;
use bellhop_protocol::wire::{Answer, Call};
use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::access::{Item, SecretStore};
use crate::account::Error;
use crate::transport::Transport;

/// The app's keychain item. Nobody else has the [`SecretStore`].
pub(crate) struct Keychain {
    /// Under the lock, a save comes wholly before an end or is refused.
    store: Mutex<Box<dyn SecretStore>>,
    /// Goes up when the device begins with an account, and when sync is turned off.
    /// Only what has the newest number may save and send.
    beginning: AtomicU64,
}

impl Keychain {
    pub fn new(store: Box<dyn SecretStore>) -> Self {
        Self {
            store: Mutex::new(store),
            beginning: AtomicU64::default(),
        }
    }

    fn store(&self) -> MutexGuard<'_, Box<dyn SecretStore>> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The item, and the beginning that it belongs to.
    pub fn load(&self) -> Result<(u64, Option<Item>), Error> {
        let store = self.store();
        let secret = store.load().map_err(Error::SecretStore)?;
        let secret = secret.map(Zeroizing::new);
        let item = secret.map(|secret| Item::read(&secret)).transpose()?;
        Ok((self.beginning(), item))
    }

    pub fn beginning(&self) -> u64 {
        self.beginning.load(Ordering::Relaxed)
    }

    /// Ends all that came before.
    pub fn begin(&self) -> u64 {
        let _store = self.store();
        self.beginning.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// The same, and deletes the item.
    pub fn end(&self) -> Result<u64, Error> {
        let store = self.store();
        let ended = self.beginning.fetch_add(1, Ordering::Relaxed) + 1;
        store.delete().map_err(Error::SecretStore)?;
        Ok(ended)
    }
}

/// All that an app holds of one beginning shares a door. It closes for good with the
/// next beginning or when the user turns sync off, so nothing from before brings
/// the keychain item back or speaks to the server.
#[derive(Clone)]
pub(crate) struct Door {
    pub server: Arc<str>,
    pub transport: Arc<dyn Transport>,
    pub keychain: Arc<Keychain>,
    pub beginning: u64,
    /// Not for the recovery words, which are never stored.
    pub saves: bool,
}

impl Door {
    /// Long work calls this between two steps.
    pub fn look(&self) -> Result<(), Error> {
        let is_newest = self.beginning == self.keychain.beginning();
        is_newest.then_some(()).ok_or(Error::Left)
    }

    /// A page of a proxy on the way is no answer, whatever its status says.
    pub fn ask<T: DeserializeOwned>(
        &self,
        token: Option<&Token>,
        call: &Call,
    ) -> Result<Answer<T>, Error> {
        self.look()?;
        let answer = self.transport.send(token, call)?;
        serde_json::from_slice(&answer).map_err(|_| Error::BadAnswer)
    }

    pub fn save(&self, item: &Item) -> Result<(), Error> {
        let store = self.keychain.store();
        self.look()?;
        if self.saves {
            store.save(&item.write()?).map_err(Error::SecretStore)?;
        }
        Ok(())
    }
}
