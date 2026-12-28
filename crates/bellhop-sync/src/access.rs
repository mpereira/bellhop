//! This device's place in the account: its secrets, the other devices, and how
//! the keys change.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{Bytes, DeviceId, Token, TokenHash};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::recovery::RecoveryWords;
use bellhop_protocol::wire::{Answer, Bundle, Call, DeviceState, NewDevice, RaiseEpoch, Refusal};
use bellhop_protocol::{FORMAT, OLD_FORMATS};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::devices::Device;
use crate::door::{Door, lock};
use crate::engine::{CancelToken, ROUNDS};
use crate::error::{Error, Seen};
use crate::pairing::Joining;
use crate::status::{Status, SyncState};
use crate::transport::CallError;

pub type SecretStoreError = Box<dyn std::error::Error + Send + Sync>;

/// One item in the system's keychain, for this device alone.
///
/// Who has it can read the account. Keep it in an item that no backup copies to
/// another device. Only [`Bellhop`](crate::Bellhop) uses it.
pub trait SecretStore: Send + Sync {
    fn load(&self) -> Result<Option<Vec<u8>>, SecretStoreError>;

    /// Replaces the item in one step. After a crash the keychain has the old one
    /// or the new one.
    fn save(&self, secret: &[u8]) -> Result<(), SecretStoreError>;

    /// Deletes the item. That there is none is no error.
    fn delete(&self) -> Result<(), SecretStoreError>;
}

impl<T: SecretStore + ?Sized> SecretStore for Arc<T> {
    fn load(&self) -> Result<Option<Vec<u8>>, SecretStoreError> {
        (**self).load()
    }

    fn save(&self, secret: &[u8]) -> Result<(), SecretStoreError> {
        (**self).save(secret)
    }

    fn delete(&self) -> Result<(), SecretStoreError> {
        (**self).delete()
    }
}

/// A [`SecretStore`] in memory, for tests and previews of your app. A clone is the same
/// one. When it is gone, so is the way into the account.
#[derive(Clone, Default)]
pub struct MemoryStore(Arc<Mutex<Option<Vec<u8>>>>);

impl MemoryStore {
    /// Somebody deletes the item, and Bellhop does not know it.
    pub fn clear(&self) {
        *lock(&self.0) = None;
    }
}

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemoryStore(..)")
    }
}

impl SecretStore for MemoryStore {
    fn load(&self) -> Result<Option<Vec<u8>>, SecretStoreError> {
        Ok(lock(&self.0).clone())
    }

    fn save(&self, secret: &[u8]) -> Result<(), SecretStoreError> {
        *lock(&self.0) = Some(secret.to_vec());
        Ok(())
    }

    fn delete(&self) -> Result<(), SecretStoreError> {
        self.clear();
        Ok(())
    }
}

/// What the keychain has.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Item {
    /// The device has made its keys, and does not know whether the server has the
    /// account. This is all that the request needs once more.
    Creating {
        server: String,
        access: Access,
        invite: String,
        /// Of the recovery words, which are never stored.
        words: TokenHash,
    },
    /// The device wants to join, and does not know whether it is in the account.
    Joining(Joining),
    /// The device has an account.
    On { server: String, access: Access },
}

/// The format goes around it, so that each version of an app can tell whose it is. A stage or
/// a field that an older app cannot read needs a new name of the format, or that app takes the
/// item for broken and offers to delete it.
#[derive(Serialize, Deserialize)]
struct Labeled<T> {
    format: String,
    stage: T,
}

impl Item {
    pub fn read(secret: &[u8]) -> Result<Self, Error> {
        /// Only the name, because the rest can be anything.
        #[derive(Deserialize)]
        struct Label {
            format: Option<String>,
        }
        let label: Label = serde_json::from_slice(secret).map_err(|_| Error::Secret)?;
        match label.format.as_deref() {
            Some(FORMAT) => {}
            Some(other) if !OLD_FORMATS.contains(&other) => return Err(Error::NewFormat),
            _ => return Err(Error::OldFormat),
        }
        let item: Labeled<Self> = serde_json::from_slice(secret).map_err(|_| Error::Secret)?;
        Ok(item.stage)
    }

    pub fn write(&self) -> Result<Zeroizing<Vec<u8>>, Error> {
        let item = Labeled {
            format: FORMAT.to_owned(),
            stage: self,
        };
        let secret = serde_json::to_vec(&item).map_err(|_| Error::Secret)?;
        Ok(Zeroizing::new(secret))
    }
}

/// Who this device is in an account.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Access {
    pub id: DeviceId,
    pub token: Token,
    pub seed: Secret,
    /// The keys, and the devices that get new ones.
    pub bundle: KeyBundle,
    /// The devices and the recovery words that the user knows of.
    pub known: BTreeSet<DeviceId>,
    /// Recovery words that can be in use, while the user cannot know which paper counts. The
    /// newest is last. Only ids, which are no secret.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub papers: Vec<DeviceId>,
}

impl Access {
    /// These words come on paper, in the place of those that are in use. A second yes to
    /// words that work already says nothing new.
    fn note(&mut self, new: DeviceId) {
        let used = self.bundle.words().map(|words| words.id);
        if used == Some(new) {
            return;
        }
        for id in used.into_iter().chain([new]) {
            if !self.papers.contains(&id) {
                self.papers.push(id);
            }
        }
    }

    /// The user has the paper with these words. A newer one can still replace it.
    fn settle(&mut self, id: DeviceId) {
        let is_used = self.bundle.words().is_some_and(|words| words.id == id);
        match self.papers.iter().position(|paper| *paper == id) {
            Some(at) if at + 1 < self.papers.len() => drop(self.papers.drain(..at)),
            None if !is_used => {}
            _ => self.papers.clear(),
        }
    }

    pub fn save(&self, door: &Door) -> Result<(), Error> {
        door.save(&Item::On {
            server: door.server.to_string(),
            access: self.clone(),
        })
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

    /// The name that this device has in the list.
    pub fn name(&self) -> String {
        let mut members = self.bundle.members.iter();
        let this = members.find(|member| member.id == self.id);
        this.map(|member| member.name.clone()).unwrap_or_default()
    }
}

/// A change of the account's devices. New recovery words take the place of the
/// old ones.
#[derive(Default)]
pub(crate) struct Change<'a> {
    pub add: Option<(Member, TokenHash)>,
    pub remove: Vec<DeviceId>,
    pub rename: Option<(DeviceId, String)>,
    /// Whether the user still means it, now that the devices are these.
    pub fits: Option<&'a dyn Fn(&KeyBundle) -> bool>,
    pub seen: Seen,
}

/// How this device speaks to the server, and the secrets it does that with.
pub(crate) struct Connection {
    pub door: Door,
    access: Mutex<Arc<Access>>,
    /// Each account has its own, so an older one changes nothing that a window shows. Nobody
    /// holds it during a request, a write to the disk or a call of the app.
    pub status: Arc<Mutex<Status>>,
    /// What the server said last. It can be wrong, so nothing depends on it.
    last_synced: Mutex<BTreeMap<DeviceId, u32>>,
    /// Held while the keys change, so that they never go back.
    changing: Mutex<()>,
}

impl Connection {
    pub fn new(door: Door, access: Access) -> Self {
        let status = Status {
            state: SyncState::On,
            last_sync: None,
            server: Some(door.server.to_string()),
            report: None,
            words: Some(access.words()),
        };
        Self {
            door,
            access: Mutex::new(Arc::new(access)),
            status: Arc::new(Mutex::new(status)),
            last_synced: Mutex::default(),
            changing: Mutex::default(),
        }
    }

    /// Signs in with the recovery words, which are never stored.
    pub fn with_words(door: Door, words: &RecoveryWords) -> Result<Self, Error> {
        let door = Door {
            saves: false,
            ..door
        };
        let answer: Answer<DeviceState> = door.ask(Some(&words.token()), &Call::DeviceState)?;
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
            papers: Vec::new(),
            bundle,
        };
        let account = Self::new(door, access);
        *lock(&account.last_synced) = answer.value.last_synced;
        Ok(account)
    }

    pub fn devices(&self) -> Vec<Device> {
        let (access, days) = (self.access(), lock(&self.last_synced));
        let day = |days: &u32| Duration::from_hours(24).checked_mul(*days);
        let devices = access.bundle.members.iter();
        devices
            .filter(|member| member.recovery.is_none())
            .map(|member| Device {
                id: member.id,
                name: member.name.clone(),
                is_this_one: member.id == access.id,
                is_new: !access.known.contains(&member.id),
                last_synced: (days.get(&member.id).and_then(day))
                    .and_then(|since| UNIX_EPOCH.checked_add(since)),
            })
            .collect()
    }

    pub fn access(&self) -> Arc<Access> {
        lock(&self.access).clone()
    }

    /// What the server says about an account that has ended here is nothing for the next one:
    /// its user would hear that this device was removed.
    pub fn ask<T: DeserializeOwned>(
        &self,
        cancel: &CancelToken,
        call: &Call,
    ) -> Result<Answer<T>, Error> {
        let answer = self.ask_last(cancel, call);
        self.door.look()?;
        answer
    }

    /// Also a late answer, for the call that ends the account.
    pub fn ask_last<T: DeserializeOwned>(
        &self,
        cancel: &CancelToken,
        call: &Call,
    ) -> Result<Answer<T>, Error> {
        cancel.step()?;
        self.door.ask(Some(&self.access().token), call)
    }

    /// Asks for the device's state, and takes the keys that it brings.
    pub fn state(&self, cancel: &CancelToken) -> Result<Answer<DeviceState>, Error> {
        let _changing = lock(&self.changing);
        self.refresh(cancel)
    }

    /// The same, and again when another device was first.
    pub fn renew(&self, cancel: &CancelToken) -> Result<(), Error> {
        for _ in 0..ROUNDS {
            match self.state(cancel) {
                Err(error) if lost_a_race(&error) => {}
                other => return other.map(drop),
            }
        }
        Err(Refusal::EpochChanged.into())
    }

    fn refresh(&self, cancel: &CancelToken) -> Result<Answer<DeviceState>, Error> {
        let answer: Answer<DeviceState> = self.ask(cancel, &Call::DeviceState)?;
        lock(&self.last_synced).clone_from(&answer.value.last_synced);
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
        let mut access = (*self.access()).clone();
        // Nobody who has left comes back under the same id. A request from before these keys
        // cannot work any more, so the id that it adds does not arrive either.
        let now = bundle.ids();
        access.known.retain(|id| now.contains(id));
        self.keep(Access { bundle, ..access })
    }

    fn keep(&self, access: Access) -> Result<(), Error> {
        access.save(&self.door)?;
        lock(&self.status).words = Some(access.words());
        *lock(&self.access) = Arc::new(access);
        self.door.keychain.keeper.ring();
        Ok(())
    }

    /// The user knows of these devices and words.
    pub fn mark_seen(&self, ids: &[DeviceId]) -> Result<(), Error> {
        let _changing = lock(&self.changing);
        let mut access = (*self.access()).clone();
        access.known.extend(ids);
        ids.iter().for_each(|id| access.settle(*id));
        self.keep(access)
    }

    /// New words come on a screen. Returns what holds then. It is saved only while an older
    /// paper can still count, because until the first try nobody has to know.
    pub fn show_words(&self, new: DeviceId) -> Result<Access, Error> {
        let _changing = lock(&self.changing);
        let mut access = (*self.access()).clone();
        let is_unsure = !access.papers.is_empty();
        access.note(new);
        if is_unsure {
            self.keep(access.clone())?;
        }
        Ok(access)
    }

    /// Changes the devices, and repeats that when another device was first.
    /// `call` makes the request from the change and the new keys.
    pub fn raise(
        &self,
        cancel: &CancelToken,
        change: &Change,
        call: &dyn Fn(RaiseEpoch, &KeyBundle) -> Result<Call, Error>,
    ) -> Result<(), Error> {
        let _changing = lock(&self.changing);
        cancel.step()?;
        if let Some((new, _)) = &change.add
            && new.recovery.is_some()
        {
            let mut access = (*self.access()).clone();
            let is_late = change.fits.is_some_and(|fits| !fits(&access.bundle));
            if is_late {
                return Err(Error::Outdated(change.seen));
            }
            access.note(new.id);
            self.keep(access)?;
        }
        for _ in 0..ROUNDS {
            match self.refresh(cancel) {
                Err(error) if lost_a_race(&error) => continue,
                other => drop(other?),
            }
            if let Some((new, _)) = &change.add {
                // Its answer can be lost, and newer keys take the id out again.
                let mut access = (*self.access()).clone();
                if access.known.insert(new.id) {
                    self.keep(access)?;
                }
            }
            // An earlier try can have worked without an answer.
            let access = self.access();
            let members = &access.bundle.members;
            // By the id and the key, because it can have another name by now.
            let added = |(new, _): &(Member, _)| {
                let mut members = members.iter();
                members.any(|member| (member.id, member.public_key) == (new.id, new.public_key))
            };
            let renamed = |(id, name): &(DeviceId, String)| {
                let mut members = members.iter();
                members.any(|member| (member.id, &member.name) == (*id, name))
            };
            let removed = |id: &DeviceId| members.iter().all(|member| member.id != *id);
            if change.add.as_ref().is_none_or(added)
                && change.remove.iter().all(removed)
                && change.rename.as_ref().is_none_or(renamed)
            {
                return Ok(());
            }
            if change.fits.is_some_and(|fits| !fits(&access.bundle)) {
                return Err(Error::Outdated(change.seen));
            }
            match self.raise_once(cancel, change, call) {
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
        if let Some((id, name)) = &change.rename {
            let mut members = bundle.members.iter_mut();
            let device = members.find(|member| member.id == *id && member.recovery.is_none());
            device
                .ok_or(Error::Outdated(change.seen))?
                .name
                .clone_from(name);
        }
        let stays = |id: &DeviceId| bundle.members.iter().any(|member| member.id == *id);
        let remove: Vec<_> = listed
            .value
            .iter()
            .copied()
            .filter(|id| !stays(id))
            .collect();
        // Whoever leaves knows the old key.
        let all_stay = remove.is_empty() && bundle.members.len() == access.bundle.members.len();
        let key = match bundle.keys.account_keys.get(&own) {
            Some(key) if all_stay && !new_words => key.clone(),
            _ => Secret::random(),
        };
        bundle.keys.account_keys.insert(to, key);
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
