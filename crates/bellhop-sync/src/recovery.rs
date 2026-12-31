//! A new device that comes in with the recovery words.

use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use bellhop_protocol::bundle::KeyError;
use bellhop_protocol::ids::{self, Token};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::wire::{Call, Refusal};

use crate::access::{Access, Change, Connection, Item, member};
use crate::bellhop::Bellhop;
use crate::devices::{Device, DeviceId, RecoveryWordsStatus};
use crate::door::Door;
use crate::engine::CancelToken;
use crate::error::{Cause, Error, Seen};
use crate::transport::{CallError, Way};
use crate::words::RecoveryWords;

/// An account that recovery words open, from [`Bellhop::start_recovery`]. A clone is the same one,
/// and [`Bellhop::pending_recovery`] has it too.
#[derive(Clone)]
pub struct Recovery {
    bellhop: Bellhop,
    found: Arc<Found>,
}

impl fmt::Debug for Recovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Recovery").field(&self.devices()).finish()
    }
}

/// What the words led to, and how far the tries came.
pub(crate) struct Found {
    way: Way,
    /// The words, as a member of the account.
    words: Arc<Access>,
    devices: Vec<Device>,
    /// The new device. It is the same one in each call of [`Recovery::finish_keeping`].
    id: ids::DeviceId,
    token: Token,
    seed: Secret,
    /// [`Bellhop::cancels`] at the look.
    cancels: u64,
    /// From the first try: its door, and who has to go. The door closes when the user
    /// turns sync off, so no later try brings the account back.
    tried: OnceLock<(Door, Vec<ids::DeviceId>)>,
    /// The server has the device.
    access: Mutex<Option<Access>>,
}

impl Found {
    pub fn look(
        door: Door,
        words: &RecoveryWords,
        cancels: u64,
        cancel: &CancelToken,
    ) -> Result<Self, Cause> {
        cancel.step()?;
        let way = door.way.clone();
        let connection = Connection::with_words(door, &words.0).map_err(unknown)?;
        Ok(Self {
            way,
            words: connection.access(),
            devices: connection.devices(),
            id: ids::DeviceId::random(),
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
    /// have to be replaced, and the status that this returns says so.
    ///
    /// After an error, call it again with the same list, and there is still only one
    /// new device. After [`PromptReason::RecoverAgain`](crate::PromptReason::RecoverAgain), the
    /// devices have changed since the user saw them, or the list names one that is not in
    /// [`Recovery::devices`], or this is another list than in the first try, which can have
    /// worked: call [`Bellhop::start_recovery`] again. If the app ends
    /// before this has worked, [`Bellhop::setup_stage`] says whether the device is in the
    /// account. When it is not, the next list can have a device that nobody has, from the try
    /// before. Do not keep it.
    pub fn finish_keeping(
        &self,
        keep: &[DeviceId],
        cancel: &CancelToken,
    ) -> Result<RecoveryWordsStatus, Error> {
        cancel.step()?;
        let found = &*self.found;
        let asked = self.bellhop.asked();
        let mut now = self.bellhop.turn();
        // Of another account, perhaps. Without this, all the devices here would go.
        let is_here = |id: &DeviceId| found.devices.iter().any(|device| device.id == *id);
        if !keep.iter().all(is_here) {
            return Err(Cause::Outdated(Seen::Recovery).into());
        }
        // The keychain can have this device after an error too.
        let saved = self.bellhop.load()?.1;
        let has_another_account =
            matches!(saved, Some(Item::On { access, .. }) if access.id != found.id);
        if has_another_account {
            return Err(Cause::HasAccount.into());
        }
        let others = found.devices.iter().map(|device| device.id.0);
        let leave: Vec<_> = others.filter(|id| !keep.contains(&DeviceId(*id))).collect();
        // Who holds `now` is alone here.
        let (door, first) = if let Some(tried) = found.tried.get() {
            tried
        } else {
            if self.bellhop.cancels() != found.cancels {
                return Err(Cause::Left.into());
            }
            let door = self.bellhop.begin(&mut now, found.way.clone(), asked)?;
            found.tried.get_or_init(|| (door, leave.clone()))
        };
        door.look()?;
        if *first != leave {
            return Err(Cause::Outdated(Seen::Recovery).into());
        }
        let mut access = (found.access.lock()).unwrap_or_else(PoisonError::into_inner);
        let access = match &mut *access {
            Some(access) => access,
            none => none.insert(self.come_in(door.clone(), leave, cancel)?),
        };
        // The devices can have changed since a try that failed after this point.
        let connection = Connection::new(door.clone().unsaved(), access.clone());
        match connection.renew(cancel) {
            // After a restore, the server can have the change and not know the token.
            Err(Cause::Call(CallError::Refused(Refusal::Unauthorized))) => {
                return Err(Cause::Outdated(Seen::Recovery).into());
            }
            // The first sync says so too, and by then the account is on.
            Err(Cause::Behind) => {}
            state => state?,
        }
        *access = (*connection.access()).clone();
        let account = (self.bellhop).turn_on(&mut now, door.clone(), access.clone())?;
        // An earlier try can have saved it, with the keys of then.
        account.connection.catch_up(cancel, &access.bundle)?;
        Ok(account.connection.words())
    }

    fn come_in(
        &self,
        door: Door,
        remove: Vec<ids::DeviceId>,
        cancel: &CancelToken,
    ) -> Result<Access, Cause> {
        let found = &*self.found;
        let member = member(found.id, self.bellhop.config().name(), &found.seed);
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
        let words = Connection::new(door.unsaved(), (*found.words).clone());
        words.raise(cancel, &change, &raise).map_err(unknown)?;
        // The user knows of the devices that the words have seen, which can be fewer than all.
        Ok(Access {
            id: found.id,
            token: found.token.clone(),
            seed: found.seed.clone(),
            ..(*words.access()).clone()
        })
    }
}

/// The server cannot tell unknown words from those of an account that is gone.
fn unknown(error: Cause) -> Cause {
    match error {
        Cause::Call(CallError::Refused(Refusal::Unauthorized)) => Cause::UnknownWords,
        // There is no device yet that somebody could have removed.
        Cause::Keys(KeyError::Untrusted) => Cause::BadAnswer,
        error => error,
    }
}
