//! A new device that comes in with the recovery words.

use std::sync::{Arc, Mutex, PoisonError};

use bellhop_protocol::bundle::{KeyPair, Member};
use bellhop_protocol::ids::{DeviceId, Token};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::recovery::RecoveryWords;
use bellhop_protocol::wire::{Call, Refusal};

use crate::access::{Access, Change, Connection, SecretStore};
use crate::account::{Account, Config, Error};
use crate::devices::{Device, tidy};
use crate::transport::{CallError, Transport};

/// Opens an account with its recovery words, in two steps: look, and finish.
///
/// Nothing changes before [`Recovery::finish`], so an app can also look on a
/// device that still has an account, such as one that was removed.
pub struct Recovery {
    /// It signs in with the words.
    connection: Connection,
    devices: Vec<Device>,
    /// The keys when the user saw the devices. Each change of the devices makes
    /// a new epoch.
    epoch: u32,
    /// The new device. It is the same one in each call of [`Recovery::finish`].
    id: DeviceId,
    token: Token,
    seed: Secret,
    progress: Mutex<Progress>,
}

enum Progress {
    Shown,
    /// The device is in the account, and its secret may not be saved yet.
    In(Box<Access>),
    Finished,
}

impl Recovery {
    /// Signs in with the words. [`Error::UnknownWords`] says that the server has
    /// no account for them.
    pub fn look(transport: impl Transport + 'static, words: &RecoveryWords) -> Result<Self, Error> {
        let connection = Connection::with_words(Arc::new(transport), words).map_err(unknown)?;
        let access = connection.access();
        Ok(Self {
            devices: connection.devices(),
            epoch: access.bundle.keys.epoch(),
            connection,
            id: DeviceId::random(),
            token: Token::random(),
            seed: Secret::random(),
            progress: Mutex::new(Progress::Shown),
        })
    }

    /// The devices of the account. Show them, and ask which ones the user still
    /// has. When the user does not know one of them, stop here: words that were
    /// replaced can lead to an account that somebody else made.
    #[must_use]
    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    /// Adds this device, and removes all that `keep` does not name in the same
    /// step. So an empty list leaves only this device.
    ///
    /// The secret store must be empty: a device that was removed needs its old item
    /// deleted by the app. The same words stay in use. After a removal they have to
    /// be replaced, see [`Account::words_state`].
    ///
    /// After an error, call it again with the same list, and there is still only one
    /// new device. After [`Error::Outdated`], the devices have changed since the
    /// user saw them: look again. If the app ends before this has worked, use
    /// [`Account::open`], and look again when there is no account. The list can then
    /// have a device that nobody has, from the try before. Do not keep it.
    pub fn finish(
        &self,
        config: Config,
        store: impl SecretStore + 'static,
        keep: &[DeviceId],
    ) -> Result<Account, Error> {
        let mut progress = (self.progress.lock()).unwrap_or_else(PoisonError::into_inner);
        // The one of an earlier call is there when only the state file failed.
        let door = self.connection.door.with(Box::new(store));
        let other = Access::load(&door)?.is_some_and(|access| access.id != self.id);
        let access = match &*progress {
            _ if other => return Err(Error::HasAccount),
            Progress::Finished => return Err(Error::HasAccount),
            Progress::In(access) => (**access).clone(),
            Progress::Shown => self.come_in(&config.device_name, keep)?,
        };
        *progress = Progress::In(Box::new(access.clone()));
        // After a restore, the server can have the change and not know the token.
        match door.send(Some(&self.token), &Call::DeviceState) {
            Err(Error::Call(CallError::Refused(Refusal::Unauthorized))) => {
                return Err(Error::Outdated);
            }
            state => drop(state?),
        }
        let account = Account::begin(config, door, access)?;
        *progress = Progress::Finished;
        Ok(account)
    }

    fn come_in(&self, name: &str, keep: &[DeviceId]) -> Result<Access, Error> {
        let member = Member {
            id: self.id,
            name: tidy(name)?,
            public_key: KeyPair::from_seed(&self.seed).public(),
            recovery: None,
        };
        let others = self.devices.iter().map(|device| device.id);
        let change = Change {
            add: Some((member, self.token.hash())),
            remove: others.filter(|id| !keep.contains(id)).collect(),
            fits: Some(&|bundle| bundle.keys.epoch() == self.epoch),
            ..Change::default()
        };
        let raise = |raise, _: &_| Ok(Call::RaiseEpoch(raise));
        self.connection.raise(&change, &raise).map_err(unknown)?;
        let words = self.connection.access();
        Ok(Access {
            id: self.id,
            token: self.token.clone(),
            seed: self.seed.clone(),
            bundle: words.bundle.clone(),
            known: words.known.clone(),
        })
    }
}

/// The server cannot tell unknown words from those of an account that is gone.
fn unknown(error: Error) -> Error {
    match error {
        Error::Call(CallError::Refused(Refusal::Unauthorized)) => Error::UnknownWords,
        error => error,
    }
}
