//! A new device that comes in with the recovery words.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use bellhop_protocol::bundle::{KeyError, KeyPair, Member};
use bellhop_protocol::ids::{DeviceId, Token};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::recovery::RecoveryWords;
use bellhop_protocol::wire::{Call, DeviceState, Refusal};

use crate::access::{Access, Change, Connection};
use crate::account::Account;
use crate::bellhop::Bellhop;
use crate::devices::{Device, tidy};
use crate::door::Door;
use crate::engine::CancelToken;
use crate::error::{Error, Seen};
use crate::transport::CallError;

/// An account that recovery words open, from [`Bellhop::start_recovery`]. A clone is the same one,
/// and [`Bellhop::pending_recovery`] has it too.
#[derive(Clone)]
pub struct Recovery {
    bellhop: Bellhop,
    found: Arc<Found>,
}

/// What the words led to, and how far the tries came.
pub(crate) struct Found {
    server: Arc<str>,
    /// The words, as a member of the account.
    words: Arc<Access>,
    devices: Vec<Device>,
    /// The new device. It is the same one in each call of [`Recovery::finish_keeping`].
    id: DeviceId,
    token: Token,
    seed: Secret,
    /// [`Bellhop::cancels`] at the look.
    cancels: u64,
    /// From the first try: its door, and who has to go. The door closes when the user
    /// turns sync off, so no later try brings the account back.
    tried: OnceLock<(Door, Vec<DeviceId>)>,
    /// The server has the device.
    access: Mutex<Option<Access>>,
}

impl Found {
    pub fn look(door: Door, words: &RecoveryWords, cancels: u64) -> Result<Self, Error> {
        let server = door.server.clone();
        let connection = Connection::with_words(door, words).map_err(unknown)?;
        Ok(Self {
            server,
            words: connection.access(),
            devices: connection.devices(),
            id: DeviceId::random(),
            token: Token::random(),
            seed: Secret::random(),
            cancels,
            tried: OnceLock::new(),
            access: Mutex::default(),
        })
    }

    pub fn is_open(&self) -> bool {
        let door = self.tried.get().map(|(door, _)| door);
        door.is_none_or(|door| door.look().is_ok())
    }
}

impl Recovery {
    pub(crate) fn new(bellhop: Bellhop, found: Arc<Found>) -> Self {
        Self { bellhop, found }
    }

    /// The devices of the account. Show them, and ask which ones the user still
    /// has. When the user does not know one of them, stop here: words that were
    /// replaced can lead to an account that somebody else made.
    #[must_use]
    pub fn devices(&self) -> &[Device] {
        &self.found.devices
    }

    /// Adds this device, and removes all that `keep` does not name in the same
    /// step. So an empty list leaves only this device.
    ///
    /// This device must have no account: one that was removed calls
    /// [`Bellhop::disconnect`] first. The same words stay in use. After a removal they
    /// have to be replaced, see [`Account::recovery_words_status`].
    ///
    /// After an error, call it again with the same list, and there is still only one
    /// new device. After [`Error::Outdated`], the devices have changed since the
    /// user saw them, or this is another list than in the first try, which can have worked:
    /// call [`Bellhop::start_recovery`] again. If the app ends before this has
    /// worked, [`Bellhop::setup_stage`] says whether the device is in the account. When it
    /// is not, the next list can have a device that nobody has, from the try before. Do
    /// not keep it.
    pub fn finish_keeping(&self, keep: &[DeviceId]) -> Result<Arc<Account>, Error> {
        let found = &*self.found;
        let asked = self.bellhop.asked();
        let mut now = self.bellhop.turn();
        // The keychain can have this device after an error too.
        let saved = self.bellhop.saved()?;
        if saved.is_some_and(|saved| saved.id != found.id) {
            return Err(Error::HasAccount);
        }
        let others = found.devices.iter().map(|device| device.id);
        let leave: Vec<_> = others.filter(|id| !keep.contains(id)).collect();
        // Who holds `now` is alone here.
        let (door, first) = if let Some(tried) = found.tried.get() {
            tried
        } else {
            if self.bellhop.cancels() != found.cancels {
                return Err(Error::Left);
            }
            let door = self.bellhop.begin(&mut now, &found.server, asked)?;
            found.tried.get_or_init(|| (door, leave.clone()))
        };
        door.look()?;
        if *first != leave {
            return Err(Error::Outdated(Seen::Recovery));
        }
        let mut access = (found.access.lock()).unwrap_or_else(PoisonError::into_inner);
        let access = match &mut *access {
            Some(access) => access,
            none => none.insert(self.come_in(door.clone(), leave)?),
        };
        // After a restore, the server can have the change and not know the token.
        match door.ask::<DeviceState>(Some(&found.token), &Call::DeviceState) {
            Err(Error::Call(CallError::Refused(Refusal::Unauthorized))) => {
                return Err(Error::Outdated(Seen::Recovery));
            }
            state => drop(state?),
        }
        (self.bellhop).turn_on(&mut now, door.clone(), access.clone())
    }

    fn come_in(&self, door: Door, remove: Vec<DeviceId>) -> Result<Access, Error> {
        let found = &*self.found;
        let member = Member {
            id: found.id,
            name: tidy(self.bellhop.name())?,
            public_key: KeyPair::from_seed(&found.seed).public(),
            recovery: None,
        };
        // Each change of the devices makes a new epoch.
        let epoch = found.words.bundle.keys.epoch();
        let change = Change {
            add: Some((member, found.token.hash())),
            remove,
            fits: Some(&|bundle| bundle.keys.epoch() == epoch),
            seen: Seen::Recovery,
            ..Change::default()
        };
        let raise = |raise, _: &_| Ok(Call::RaiseEpoch(raise));
        let words = Door {
            saves: false,
            ..door
        };
        let words = Connection::new(words, (*found.words).clone());
        let cancel = CancelToken::default();
        words.raise(&cancel, &change, &raise).map_err(unknown)?;
        let words = words.access();
        Ok(Access {
            id: found.id,
            token: found.token.clone(),
            seed: found.seed.clone(),
            bundle: words.bundle.clone(),
            known: words.known.clone(),
            papers: Vec::new(),
        })
    }
}

/// The server cannot tell unknown words from those of an account that is gone.
fn unknown(error: Error) -> Error {
    match error {
        Error::Call(CallError::Refused(Refusal::Unauthorized)) => Error::UnknownWords,
        // There is no device yet that somebody could have removed.
        Error::Keys(KeyError::Untrusted) => Error::BadAnswer,
        error => error,
    }
}
