//! The one way to the server and to the keychain item.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bellhop_protocol::ids::Token;
use bellhop_protocol::wire::Call;
use zeroize::Zeroizing;

use crate::access::SecretStore;
use crate::account::Error;
use crate::transport::Transport;

/// All that an app holds of one account on this device shares a door. When the user
/// turns sync off, the door closes for good, so nothing from before brings the
/// keychain item back or speaks to the server.
#[derive(Clone)]
pub(crate) struct Door {
    transport: Arc<dyn Transport>,
    /// Under the lock, a save comes wholly before the end or is refused.
    store: Arc<Mutex<Box<dyn SecretStore>>>,
    has_ended: Arc<AtomicBool>,
}

impl Door {
    pub fn new(transport: Arc<dyn Transport>, store: Box<dyn SecretStore>) -> Self {
        Self {
            transport,
            store: Arc::new(Mutex::new(store)),
            has_ended: Arc::default(),
        }
    }

    /// A new one to the same server.
    pub fn with(&self, store: Box<dyn SecretStore>) -> Self {
        Self::new(self.transport.clone(), store)
    }

    fn store(&self) -> MutexGuard<'_, Box<dyn SecretStore>> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Long work calls this between two steps.
    pub fn look(&self) -> Result<(), Error> {
        let has_ended = self.has_ended.load(Ordering::Relaxed);
        (!has_ended).then_some(()).ok_or(Error::Left)
    }

    pub fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, Error> {
        self.look()?;
        Ok(self.transport.send(token, call)?)
    }

    pub fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        let secret = self.store().load().map_err(Error::SecretStore)?;
        Ok(secret.map(Zeroizing::new))
    }

    pub fn save(&self, secret: &[u8]) -> Result<(), Error> {
        let store = self.store();
        self.look()?;
        store.save(secret).map_err(Error::SecretStore)
    }

    /// Closes the door, and then deletes the keychain item.
    #[cfg(feature = "testing")]
    pub fn end(&self) -> Result<(), Error> {
        let store = self.store();
        self.has_ended.store(true, Ordering::Relaxed);
        store.delete().map_err(Error::SecretStore)
    }
}
