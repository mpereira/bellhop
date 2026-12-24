//! This device's place in the account: its secrets, the other devices, and how
//! the keys change.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{Bytes, DeviceId, Token, TokenHash};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::recovery::RecoveryWords;
use bellhop_protocol::wire::{Answer, Bundle, Call, DeviceState, NewDevice, RaiseEpoch, Refusal};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::devices::Device;
use crate::engine::{CancelToken, ROUNDS};
use crate::transport::{CallError, Transport};
use crate::vault::Error;

pub type StoreError = Box<dyn std::error::Error + Send + Sync>;

/// One secret in the system's keychain, for this device alone.
///
/// Who has it can read the account. An app keeps one for each account, in an
/// item that no backup copies to another device.
pub trait SecretStore: Send + Sync {
    fn load(&self) -> Result<Option<Vec<u8>>, StoreError>;

    /// Replaces the secret in one step. After a crash the store has the old one
    /// or the new one.
    fn save(&self, secret: &[u8]) -> Result<(), StoreError>;
}

impl<T: SecretStore + ?Sized> SecretStore for Arc<T> {
    fn load(&self) -> Result<Option<Vec<u8>>, StoreError> {
        (**self).load()
    }

    fn save(&self, secret: &[u8]) -> Result<(), StoreError> {
        (**self).save(secret)
    }
}

/// The recovery words are never stored.
struct Nowhere;

impl SecretStore for Nowhere {
    fn load(&self) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(None)
    }

    fn save(&self, _: &[u8]) -> Result<(), StoreError> {
        Ok(())
    }
}

/// What the store holds.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Access {
    pub id: DeviceId,
    pub token: Token,
    pub seed: Secret,
    /// The keys, and the devices that get new ones.
    pub bundle: KeyBundle,
    /// The devices and the recovery words that the user knows of.
    pub known: BTreeSet<DeviceId>,
}

impl Access {
    pub fn load(store: &dyn SecretStore) -> Result<Option<Self>, Error> {
        let Some(secret) = store.load().map_err(Error::Store)? else {
            return Ok(None);
        };
        let secret = Zeroizing::new(secret);
        let access = serde_json::from_slice(&secret);
        access.map(Some).map_err(|_| Error::Secret)
    }

    pub fn save(&self, store: &dyn SecretStore) -> Result<(), Error> {
        let secret = Zeroizing::new(serde_json::to_vec(self).map_err(|_| Error::Secret)?);
        store.save(&secret).map_err(Error::Store)
    }

    /// Opens a bundle that is newer than the keys that this device has.
    fn open(&self, bundle: &Bundle) -> Result<KeyBundle, Error> {
        let keys = &self.bundle.keys;
        let at = keys.epoch();
        let proof = keys.proof_key(at).ok_or(KeyError::Untrusted)?;
        let mut opened = KeyBundle::open(
            &bundle.sealed,
            bundle.key_epoch,
            self.id,
            &KeyPair::from_seed(&self.seed),
            (at, &proof),
        )?;
        // These two never change.
        if opened.keys.account != keys.account || opened.keys.id_key != keys.id_key {
            return Err(KeyError::Untrusted.into());
        }
        opened.follow(&self.bundle);
        Ok(opened)
    }

    pub fn devices(&self) -> Vec<Device> {
        let members = self.bundle.members.iter();
        members
            .filter(|member| member.recovery.is_none())
            .map(|member| Device {
                id: member.id,
                name: member.name.clone(),
                is_this_one: member.id == self.id,
                is_new: !self.known.contains(&member.id),
            })
            .collect()
    }
}

/// A change of the account's devices. New recovery words take the place of the
/// old ones.
#[derive(Default)]
pub(crate) struct Change<'a> {
    pub add: Option<(Member, TokenHash)>,
    pub remove: Vec<DeviceId>,
    /// Whether the user still means it, now that the devices are these.
    pub fits: Option<&'a dyn Fn(&KeyBundle) -> bool>,
}

pub(crate) struct Account {
    pub transport: Arc<dyn Transport>,
    pub store: Arc<dyn SecretStore>,
    access: Mutex<Arc<Access>>,
    /// Held while the keys change, so that they never go back.
    changing: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Account {
    pub fn new(transport: Arc<dyn Transport>, store: Arc<dyn SecretStore>, access: Access) -> Self {
        Self {
            transport,
            store,
            access: Mutex::new(Arc::new(access)),
            changing: Mutex::default(),
        }
    }

    /// Signs in with the recovery words, and shows the devices. One request then
    /// adds a new one and removes all others that `keep` does not name. Returns
    /// what the new device needs, and what the user has seen.
    pub fn recover(
        transport: Arc<dyn Transport>,
        words: &RecoveryWords,
        keep: &dyn Fn(&[Device]) -> Option<Vec<DeviceId>>,
        new: (Member, TokenHash),
    ) -> Result<(KeyBundle, BTreeSet<DeviceId>), Error> {
        let answer = transport.send(Some(&words.token()), &Call::DeviceState)?;
        let answer: Answer<DeviceState> =
            serde_json::from_slice(&answer).map_err(|_| Error::BadAnswer)?;
        let sent = &answer.value.bundle;
        let seed = words.seed();
        let id = words.member().id;
        let pair = KeyPair::from_seed(&seed);
        let bundle = KeyBundle::open(&sent.sealed, sent.key_epoch, id, &pair, (0, &words.proof()))?;
        let access = Access {
            id,
            token: words.token(),
            seed,
            known: bundle.ids(),
            bundle,
        };
        let devices = access.devices();
        let keep = keep(&devices).ok_or(Error::Cancelled)?;
        let others = devices.iter().map(|device| device.id);
        let account = Self::new(transport, Arc::new(Nowhere), access);
        let change = Change {
            add: Some(new),
            remove: others.filter(|id| !keep.contains(id)).collect(),
            fits: Some(&|bundle| bundle.keys.epoch() == sent.key_epoch),
        };
        account.raise(&change, &|raise, _| Ok(Call::RaiseEpoch(raise)))?;
        let access = account.access();
        Ok((access.bundle.clone(), access.known.clone()))
    }

    pub fn access(&self) -> Arc<Access> {
        lock(&self.access).clone()
    }

    pub fn ask<T: DeserializeOwned>(
        &self,
        cancel: &CancelToken,
        call: &Call,
    ) -> Result<Answer<T>, Error> {
        cancel.step()?;
        let answer = self.transport.send(Some(&self.access().token), call)?;
        serde_json::from_slice(&answer).map_err(|_| Error::BadAnswer)
    }

    /// Asks for the device's state, and takes the keys that it brings.
    pub fn state(&self, cancel: &CancelToken) -> Result<Answer<DeviceState>, Error> {
        let _changing = lock(&self.changing);
        self.refresh(cancel)
    }

    fn refresh(&self, cancel: &CancelToken) -> Result<Answer<DeviceState>, Error> {
        let answer: Answer<DeviceState> = self.ask(cancel, &Call::DeviceState)?;
        let sent = &answer.value.bundle;
        let access = self.access();
        if sent.key_epoch > access.bundle.keys.epoch() {
            self.install(cancel, access.open(sent)?)?;
        }
        let own = self.access().bundle.keys.epoch();
        if own < answer.key_epoch {
            // The server went back to before a change that it still counts, and
            // a device that knows the change has to repeat it.
            return Err(Error::Behind);
        }
        if own > answer.key_epoch || own > sent.key_epoch {
            self.raise_once(cancel, &Change::default(), &|raise, _| {
                Ok(Call::RaiseEpoch(raise))
            })?;
            return self.ask(cancel, &Call::DeviceState);
        }
        Ok(answer)
    }

    fn install(&self, cancel: &CancelToken, bundle: KeyBundle) -> Result<(), Error> {
        cancel.step()?;
        self.keep(Access {
            bundle,
            ..(*self.access()).clone()
        })
    }

    fn keep(&self, access: Access) -> Result<(), Error> {
        access.save(&*self.store)?;
        *lock(&self.access) = Arc::new(access);
        Ok(())
    }

    /// The user knows of these devices and words.
    pub fn know(&self, ids: &[DeviceId]) -> Result<(), Error> {
        let _changing = lock(&self.changing);
        self.add_known(ids)
    }

    fn add_known(&self, ids: &[DeviceId]) -> Result<(), Error> {
        let mut access = (*self.access()).clone();
        access.known.extend(ids);
        // Nobody who is gone comes back under the same id.
        let here = access.bundle.ids();
        access
            .known
            .retain(|id| here.contains(id) || ids.contains(id));
        self.keep(access)
    }

    /// Changes the devices, and repeats that when another device was first.
    /// `call` makes the request from the change and the new keys.
    pub fn raise(
        &self,
        change: &Change,
        call: &dyn Fn(RaiseEpoch, &KeyBundle) -> Result<Call, Error>,
    ) -> Result<(), Error> {
        let _changing = lock(&self.changing);
        let cancel = CancelToken::default();
        if let Some((new, _)) = &change.add {
            self.add_known(&[new.id])?;
        }
        for _ in 0..ROUNDS {
            match self.refresh(&cancel) {
                Err(error) if lost_a_race(&error) => continue,
                other => drop(other?),
            }
            // An earlier try can have worked without an answer.
            let access = self.access();
            let members = &access.bundle.members;
            let added = |(new, _): &(Member, _)| members.contains(new);
            let removed = |id: &DeviceId| members.iter().all(|member| member.id != *id);
            if change.add.as_ref().is_none_or(added) && change.remove.iter().all(removed) {
                return Ok(());
            }
            if change.fits.is_some_and(|fits| !fits(&access.bundle)) {
                return Err(Error::Outdated);
            }
            match self.raise_once(&cancel, change, call) {
                Err(error) if lost_a_race(&error) => {}
                other => return other,
            }
        }
        Err(Refusal::EpochChanged.into())
    }

    fn raise_once(
        &self,
        cancel: &CancelToken,
        change: &Change,
        call: &dyn Fn(RaiseEpoch, &KeyBundle) -> Result<Call, Error>,
    ) -> Result<(), Error> {
        let listed: Answer<Vec<DeviceId>> = self.ask(cancel, &Call::Devices)?;
        let access = self.access();
        if !listed.value.contains(&access.id) {
            // The new list would be without this device.
            return Err(Error::BadAnswer);
        }
        let mut bundle = access.bundle.clone();
        let own = bundle.keys.epoch();
        if listed.key_epoch > own {
            return Err(Refusal::EpochChanged.into());
        }
        let to = own.checked_add(1).ok_or(Error::BadAnswer)?;

        // Only a device that both this one and the server know gets the keys.
        // The server could name one of its own.
        let there = |member: &Member| listed.value.contains(&member.id);
        let new_words = (change.add.iter()).any(|(new, _)| new.recovery.is_some());
        let leaves = |member: &Member| {
            change.remove.contains(&member.id) || (new_words && member.recovery.is_some())
        };
        bundle
            .members
            .retain(|member| there(member) && !leaves(member));
        let stays = |id: &DeviceId| bundle.members.iter().any(|member| member.id == *id);
        let remove: Vec<_> = listed
            .value
            .iter()
            .copied()
            .filter(|id| !stays(id))
            .collect();
        // Whoever leaves knows the old key.
        let all_stay = remove.is_empty() && bundle.members.len() == access.bundle.members.len();
        let key = match bundle.keys.vault.get(&own) {
            Some(key) if all_stay && !new_words => key.clone(),
            _ => Secret::random(),
        };
        bundle.keys.vault.insert(to, key);
        let old = bundle.members.len();
        bundle
            .members
            .extend(change.add.iter().map(|(member, _)| member.clone()));
        bundle.exposed &= !new_words;
        bundle.follow(&access.bundle);
        let sealed = bundle
            .members
            .iter()
            .map(|member| Ok((member.id, bundle.seal(member)?)));
        let mut sealed: Vec<(DeviceId, Bytes)> = sealed.collect::<Result<_, KeyError>>()?;
        let new = sealed.split_off(old).pop();
        let raise = RaiseEpoch {
            from: listed.key_epoch,
            to,
            add: change
                .add
                .as_ref()
                .zip(new)
                .map(|((_, token), (id, bundle))| NewDevice {
                    id,
                    token: *token,
                    recovery: new_words,
                    bundle,
                }),
            remove,
            bundles: sealed,
        };
        self.ask::<()>(cancel, &call(raise, &bundle)?)?;
        self.install(cancel, bundle)
    }
}

pub(crate) fn lost_a_race(error: &Error) -> bool {
    matches!(
        error,
        Error::Call(CallError::Refused(
            Refusal::EpochChanged | Refusal::DevicesChanged
        ))
    )
}
