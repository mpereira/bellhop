//! This device's place in the account: its secrets, the other devices, and how
//! the keys change.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, UNIX_EPOCH};

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{AccountId, Bytes, DeviceId, FileId, Token, TokenHash};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::recovery::RecoveryWords as Words;
use bellhop_protocol::wire::{Answer, Bundle, Call, DeviceState, NewDevice, RaiseEpoch, Refusal};
use bellhop_protocol::{FORMAT, OLD_FORMATS};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::devices::{self, Device, RecoveryWordsStatus, Shown, WrittenWords};
use crate::door::{Door, lock};
use crate::engine::{CancelToken, ROUNDS};
use crate::error::{Cause, Seen};
use crate::pairing::Joining;
use crate::status::{Status, SyncState};
use crate::store::BoxError;
use crate::transport::CallError;
use crate::words::PendingRecoveryWords;

/// One item in the system's keychain, for this device alone.
///
/// Who has it can read the account. Keep it in an item that no backup copies to
/// another device. Only [`Bellhop`](crate::Bellhop) uses it.
///
/// ```
/// use bellhop_sync::{BoxError, SecretStore};
///
/// /// `keychain` stands for the crate or the system calls that your app uses.
/// struct YourKeychain;
///
/// impl SecretStore for YourKeychain {
///     fn load(&self) -> Result<Option<Vec<u8>>, BoxError> {
///         keychain::get("com.example.notes.sync") // `None` only when there is no item
///     }
///
///     fn save(&self, secret: &[u8]) -> Result<(), BoxError> {
///         keychain::set("com.example.notes.sync", secret)
///     }
///
///     fn delete(&self) -> Result<(), BoxError> {
///         keychain::remove("com.example.notes.sync") // fine when there is none
///     }
/// }
/// # mod keychain {
/// #     use bellhop_sync::{BoxError, MemorySecretStore, SecretStore};
/// #     use std::sync::LazyLock;
/// #     static ITEM: LazyLock<MemorySecretStore> = LazyLock::new(Default::default);
/// #     pub fn get(_: &str) -> Result<Option<Vec<u8>>, BoxError> { ITEM.load() }
/// #     pub fn set(_: &str, secret: &[u8]) -> Result<(), BoxError> { ITEM.save(secret) }
/// #     pub fn remove(_: &str) -> Result<(), BoxError> { ITEM.delete() }
/// # }
/// # YourKeychain.save(b"key")?;
/// # assert_eq!(YourKeychain.load()?.as_deref(), Some(&b"key"[..]));
/// # YourKeychain.delete()?;
/// # assert_eq!(YourKeychain.load()?, None);
/// # Ok::<(), BoxError>(())
/// ```
pub trait SecretStore: Send + Sync {
    /// The item as [`SecretStore::save`] last got it, or nothing when there is none. A
    /// keychain that is locked is an error and not nothing, or Bellhop would take the account
    /// for gone.
    fn load(&self) -> Result<Option<Vec<u8>>, BoxError>;

    /// Replaces the item in one step. After a crash the keychain has the old one
    /// or the new one.
    fn save(&self, secret: &[u8]) -> Result<(), BoxError>;

    /// Deletes the item. That there is none is no error.
    fn delete(&self) -> Result<(), BoxError>;
}

impl<T: SecretStore + ?Sized> SecretStore for Arc<T> {
    fn load(&self) -> Result<Option<Vec<u8>>, BoxError> {
        (**self).load()
    }

    fn save(&self, secret: &[u8]) -> Result<(), BoxError> {
        (**self).save(secret)
    }

    fn delete(&self) -> Result<(), BoxError> {
        (**self).delete()
    }
}

/// A [`SecretStore`] in memory, for tests and previews of your app. A clone is the same
/// one. When it is gone, so is the way into the account.
#[derive(Clone, Default)]
pub struct MemorySecretStore(Arc<Mutex<Option<Vec<u8>>>>);

impl std::fmt::Debug for MemorySecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemorySecretStore(..)")
    }
}

impl SecretStore for MemorySecretStore {
    fn load(&self) -> Result<Option<Vec<u8>>, BoxError> {
        Ok(lock(&self.0).clone())
    }

    fn save(&self, secret: &[u8]) -> Result<(), BoxError> {
        *lock(&self.0) = Some(secret.to_vec());
        Ok(())
    }

    fn delete(&self) -> Result<(), BoxError> {
        *lock(&self.0) = None;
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
    pub fn read(secret: &[u8]) -> Result<Self, Cause> {
        /// Only the name, because the rest can be anything.
        #[derive(Deserialize)]
        struct Label {
            format: Option<String>,
        }
        let label: Label = serde_json::from_slice(secret).map_err(|_| Cause::Secret)?;
        match label.format.as_deref() {
            Some(FORMAT) => {}
            Some(other) if !OLD_FORMATS.contains(&other) => return Err(Cause::NewFormat),
            _ => return Err(Cause::OldFormat),
        }
        let item: Labeled<Self> = serde_json::from_slice(secret).map_err(|_| Cause::Secret)?;
        Ok(item.stage)
    }

    pub fn write(&self) -> Result<Zeroizing<Vec<u8>>, Cause> {
        let item = Labeled {
            format: FORMAT.to_owned(),
            stage: self,
        };
        let secret = serde_json::to_vec(&item).map_err(|_| Cause::Secret)?;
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

/// This device, for the list.
pub(crate) fn member(id: DeviceId, name: String, seed: &Secret) -> Member {
    Member {
        id,
        name,
        public_key: KeyPair::from_seed(seed).public(),
        recovery: None,
    }
}

impl Access {
    /// The user knows of all that the bundle names.
    pub fn new(id: DeviceId, token: Token, seed: Secret, bundle: KeyBundle) -> Self {
        Self {
            id,
            token,
            seed,
            known: bundle.ids(),
            papers: Vec::new(),
            bundle,
        }
    }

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

    /// The user has the paper with these words. A newer one can still replace it. When other
    /// words are in use by now, it stays, so that the user reads that it is void.
    fn settle(&mut self, id: DeviceId) {
        let is_used = self.bundle.words().is_some_and(|words| words.id == id);
        match self.papers.iter().position(|paper| *paper == id) {
            Some(at) if !is_used || at + 1 < self.papers.len() => drop(self.papers.drain(..at)),
            None if !is_used => {}
            _ => self.papers.clear(),
        }
    }

    pub fn item(&self, door: &Door) -> Item {
        Item::On {
            server: door.way.server.to_string(),
            access: self.clone(),
        }
    }

    /// Opens a bundle that is newer than the keys that this device has.
    fn open(&self, bundle: &Bundle) -> Result<KeyBundle, Cause> {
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
    /// Downloads that were wrong, and why. Only the next start of the app tries them again.
    pub damaged: Mutex<BTreeMap<FileId, &'static str>>,
    /// What the server said last. It can be wrong, so nothing depends on it.
    last_synced: Mutex<BTreeMap<DeviceId, u32>>,
    /// Held while the keys change, so that they never go back.
    changing: Mutex<()>,
    /// The words that the user writes down. They are nowhere else. Who changes the keys can
    /// take it, and nobody the other way around.
    shown: Mutex<Option<Shown>>,
}

impl Connection {
    pub fn new(door: Door, access: Access) -> Self {
        let status = Status {
            state: SyncState::Idle,
            server: Some(door.way.server.to_string()),
            recovery_words: Some(access.words(None)),
            ..Status::default()
        };
        Self {
            door,
            access: Mutex::new(Arc::new(access)),
            status: Arc::new(Mutex::new(status)),
            damaged: Mutex::default(),
            last_synced: Mutex::default(),
            changing: Mutex::default(),
            shown: Mutex::default(),
        }
    }

    /// Signs in with the recovery words, which are never stored.
    pub fn with_words(door: Door, words: &Words) -> Result<Self, Cause> {
        let door = door.unsaved();
        let answer: Answer<DeviceState> = door.ask(Some(&words.token()), &Call::DeviceState)?;
        let sent = &answer.value.bundle;
        let seed = words.seed();
        let id = words.member().id;
        let pair = KeyPair::from_seed(&seed);
        let bundle = KeyBundle::open(&sent.sealed, sent.key_epoch, id, &pair, (0, &words.proof()))?;
        let account = Self::new(door, Access::new(id, words.token(), seed, bundle));
        *lock(&account.last_synced) = answer.value.last_synced;
        Ok(account)
    }

    /// The account and the epoch of its keys, which go into a new file.
    pub fn place(&self) -> (AccountId, u32) {
        let keys = &self.access().bundle.keys;
        (keys.account, keys.epoch())
    }

    pub fn devices(&self) -> Vec<Device> {
        let (access, days) = (self.access(), lock(&self.last_synced));
        let day = |days: &u32| Duration::from_hours(24).checked_mul(*days);
        let devices = access.bundle.members.iter();
        devices
            .filter(|member| member.recovery.is_none())
            .map(|member| Device {
                id: devices::DeviceId(member.id),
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
    ) -> Result<Answer<T>, Cause> {
        let answer = self.ask_last(cancel, call);
        self.door.look()?;
        answer
    }

    /// Also a late answer, for the call that ends the account.
    pub fn ask_last<T: DeserializeOwned>(
        &self,
        cancel: &CancelToken,
        call: &Call,
    ) -> Result<Answer<T>, Cause> {
        cancel.step()?;
        self.door.ask(Some(&self.access().token), call)
    }

    /// Asks for the device's state, and takes the keys that it brings.
    pub fn state(&self, cancel: &CancelToken) -> Result<Answer<DeviceState>, Cause> {
        let _changing = lock(&self.changing);
        self.refresh(cancel)
    }

    /// The same, and again when another device was first.
    pub fn renew(&self, cancel: &CancelToken) -> Result<(), Cause> {
        for _ in 0..ROUNDS {
            match self.state(cancel) {
                Err(error) if lost_a_race(&error) => {}
                other => return other.map(drop),
            }
        }
        Err(Refusal::EpochChanged.into())
    }

    fn refresh(&self, cancel: &CancelToken) -> Result<Answer<DeviceState>, Cause> {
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
            return Err(Cause::Behind);
        }
        if forgot_our_keys(own, answer.key_epoch, sent.key_epoch) {
            self.raise_once(cancel, &Change::default(), &|raise, _| {
                Ok(Call::RaiseEpoch(raise))
            })?;
            return self.ask(cancel, &Call::DeviceState);
        }
        Ok(answer)
    }

    /// Takes keys that a connection from before has heard of.
    pub fn catch_up(&self, cancel: &CancelToken, bundle: &KeyBundle) -> Result<(), Cause> {
        let _changing = lock(&self.changing);
        match bundle.keys.epoch() > self.access().bundle.keys.epoch() {
            true => self.install(cancel, bundle.clone()),
            false => Ok(()),
        }
    }

    fn install(&self, cancel: &CancelToken, bundle: KeyBundle) -> Result<(), Cause> {
        cancel.step()?;
        let mut access = (*self.access()).clone();
        // Nobody who has left comes back under the same id. A request from before these keys
        // cannot work any more, so the id that it adds does not arrive either.
        let now = bundle.ids();
        access.known.retain(|id| now.contains(id));
        self.keep(Access { bundle, ..access })
    }

    fn keep(&self, access: Access) -> Result<(), Cause> {
        self.door.save(&access.item(&self.door))?;
        *lock(&self.access) = Arc::new(access);
        self.tell_words();
        Ok(())
    }

    /// The words that wait for a yes.
    pub fn shown(&self) -> MutexGuard<'_, Option<Shown>> {
        lock(&self.shown)
    }

    /// What to say about the words, also about those that were only shown.
    pub fn words(&self) -> RecoveryWordsStatus {
        let shown = self.shown();
        self.access().words(shown.as_ref())
    }

    fn tell_words(&self) {
        let words = self.words();
        lock(&self.status).recovery_words = Some(words);
        self.door.keychain.keeper.ring();
    }

    /// The user knows of these devices.
    pub fn know_devices(&self, ids: &[DeviceId]) -> Result<(), Cause> {
        let _changing = lock(&self.changing);
        let mut access = (*self.access()).clone();
        let words = access.bundle.words().map(|words| words.id);
        (access.known).extend(ids.iter().filter(|id| Some(**id) != words));
        self.keep(access)
    }

    /// The user has read what this says. Other words that came since stay unread.
    pub fn know_words(&self, seen: &RecoveryWordsStatus) -> Result<(), Cause> {
        let _changing = lock(&self.changing);
        let mut access = (*self.access()).clone();
        let words = access.bundle.words().map(|words| words.id);
        let seen = seen.words.map(|id| id.0);
        if let Some(id) = seen {
            access.known.insert(id);
            access.settle(id);
        }
        self.keep(access)?;
        if seen == words {
            let bundle = &self.access().bundle;
            self.shown().take_if(|shown| !shown.waits(bundle));
            self.tell_words();
        }
        Ok(())
    }

    /// The user has read that these papers are void, and not yet whether they have others.
    pub fn know_void(&self, seen: &RecoveryWordsStatus) -> Result<(), Cause> {
        let _changing = lock(&self.changing);
        if seen.written != Some(WrittenWords::DiscardAll) || self.words() != *seen {
            return Ok(());
        }
        let mut access = (*self.access()).clone();
        access.papers.clear();
        self.keep(access)?;
        *self.shown() = None;
        self.tell_words();
        Ok(())
    }

    /// Words for a screen: those of before while they can still come into use, or new ones.
    /// These are saved only while an older paper can still count, because until the first try
    /// nobody has to know.
    pub fn show_words(&self) -> Result<PendingRecoveryWords, Cause> {
        let waiting = |shown: &Option<Shown>| {
            let shown = shown.as_ref()?;
            shown
                .waits(&self.access().bundle)
                .then(|| shown.new.clone())
        };
        // Without a wait for a request that changes the keys.
        if let Some(new) = waiting(&self.shown()) {
            return Ok(new);
        }
        let _changing = lock(&self.changing);
        if let Some(new) = waiting(&self.shown()) {
            return Ok(new);
        }
        let written = self.words().written;
        if written.is_some_and(|written| written != WrittenWords::KeepAll) {
            return Err(Cause::UnreadWords);
        }
        let mut access = (*self.access()).clone();
        let mut new = PendingRecoveryWords::random();
        // Else your user could not tell the papers apart. There are only 4096 codes.
        let taken = access.codes();
        while taken.len() < 4096 && taken.contains(&new.words().short_id()) {
            new = PendingRecoveryWords::random();
        }
        let is_unsure = !access.papers.is_empty();
        access.note(new.words().0.member().id);
        let shown = Shown::new(new.clone(), &access);
        if is_unsure {
            self.keep(access)?;
        }
        *self.shown() = Some(shown);
        self.tell_words();
        Ok(new)
    }

    /// Changes the devices, and repeats that when another device was first.
    /// `call` makes the request from the change and the new keys.
    pub fn raise(
        &self,
        cancel: &CancelToken,
        change: &Change,
        call: &dyn Fn(RaiseEpoch, &KeyBundle) -> Result<Call, Cause>,
    ) -> Result<(), Cause> {
        let _changing = lock(&self.changing);
        cancel.step()?;
        if let Some((new, _)) = &change.add
            && new.recovery.is_some()
        {
            let mut access = (*self.access()).clone();
            let is_late = change.fits.is_some_and(|fits| !fits(&access.bundle));
            if is_late {
                return Err(Cause::Outdated(change.seen));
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
                return Err(Cause::Outdated(change.seen));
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
        call: &dyn Fn(RaiseEpoch, &KeyBundle) -> Result<Call, Cause>,
    ) -> Result<(), Cause> {
        let listed: Answer<Vec<DeviceId>> = self.ask(cancel, &Call::Devices)?;
        let access = self.access();
        if !listed.value.contains(&access.id) {
            // The new list would be without this device.
            return Err(Cause::BadAnswer);
        }
        let mut bundle = access.bundle.clone();
        let own = bundle.keys.epoch();
        if listed.key_epoch > own {
            return Err(Refusal::EpochChanged.into());
        }
        let to = own.checked_add(1).ok_or(Cause::BadAnswer)?;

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
                .ok_or(Cause::Outdated(change.seen))?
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

/// The server went back to before a change of the keys that this device knows.
fn forgot_our_keys(own: u32, of_account: u32, sent: u32) -> bool {
    own > of_account || own > sent
}

pub(crate) fn lost_a_race(error: &Cause) -> bool {
    matches!(
        error,
        Cause::Call(CallError::Refused(
            Refusal::EpochChanged | Refusal::DevicesChanged
        ))
    )
}
