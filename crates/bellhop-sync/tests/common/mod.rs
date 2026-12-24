//! Simulated devices for the tests.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bellhop_protocol::bundle::KeyBundle;
use bellhop_protocol::ids::{Token, WriteId};
use bellhop_protocol::keys::Keys;
use bellhop_protocol::wire::{Bundle, Call, Row};
use bellhop_sync::NewWords;
use bellhop_sync::testing::{MemoryServer, MemoryStore, create_with_keys};
use bellhop_sync::{
    Applied, CallError, CancelToken, Collection, CollectionError, ContentHash, Direction, Error,
    Joining, Merge, PairingCode, Plaintext, RecoveryWords, Remote, SecretStore, SyncReport,
    Transport, Vault, VaultConfig,
};

/// A small generator, so that a seed gives the same run on every machine.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, end: usize) -> usize {
        usize::try_from(self.next() % end as u64).unwrap()
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn pick<T: Clone>(&mut self, of: &[T]) -> Option<T> {
        (!of.is_empty()).then(|| of[self.below(of.len())].clone())
    }
}

pub fn words(content: &[u8]) -> BTreeSet<String> {
    String::from_utf8(content.to_vec())
        .unwrap()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

pub fn text(words: &BTreeSet<String>) -> Plaintext {
    words
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ")
        .into_bytes()
}

/// One conflict that asked for a copy, and the name that was proposed.
#[derive(Clone, Debug)]
pub struct Proposal {
    pub record: String,
    /// The version that the server had then.
    pub remote: Option<WriteId>,
    /// Which state file the device had then.
    pub state: usize,
    /// How often the server had been restored.
    pub restores: usize,
    /// The other side, which goes into the copy.
    pub content: Plaintext,
    pub copy: String,
}

/// A collection in memory. A record's content is a set of words, and the
/// merge of two edits keeps every word that neither side removed.
pub struct Notes {
    pub name: String,
    pub device: String,
    pub direction: Direction,
    pub records: Mutex<BTreeMap<String, Plaintext>>,
    pub deleted: Mutex<BTreeSet<String>>,
    pub proposals: Mutex<Vec<Proposal>>,
    /// Every record that was ever written here, with its first content.
    pub written: Mutex<BTreeMap<String, Plaintext>>,
    pub state: Mutex<usize>,
    /// How often the server was restored, for a test that counts it.
    pub restores: Mutex<usize>,
    /// A record and a word that the user adds to it just before the next write
    /// of the app.
    pub edit_before_apply: Mutex<Option<(String, String)>>,
    /// The app stops: before the device applies anything when this is 0, or
    /// before this many times that the device looks for what it has to send.
    pub stops_at: Mutex<Option<usize>>,
    /// The app writes, and stops before it can say so. A copy from a conflict
    /// is only one of them when this is true.
    pub unsaid: Mutex<Option<bool>>,
    /// What was deleted when the app made its last list.
    known_deleted: Mutex<BTreeSet<String>>,
    /// The app cannot write.
    pub full: Mutex<bool>,
    /// What the app lists without its content.
    listed: Mutex<BTreeMap<String, ContentHash>>,
    server: Arc<MemoryServer>,
    keys: Keys,
}

impl Notes {
    fn new(world: &World, name: &str, device: &str, direction: Direction) -> Self {
        Self {
            server: world.server.clone(),
            keys: world.keys.clone(),
            name: name.into(),
            device: device.into(),
            direction,
            records: Mutex::default(),
            deleted: Mutex::default(),
            proposals: Mutex::default(),
            written: Mutex::default(),
            state: Mutex::default(),
            restores: Mutex::default(),
            edit_before_apply: Mutex::default(),
            stops_at: Mutex::default(),
            known_deleted: Mutex::default(),
            full: Mutex::default(),
            listed: Mutex::default(),
            unsaid: Mutex::default(),
        }
    }

    pub fn put(&self, name: &str, content: &str) {
        self.records
            .lock()
            .unwrap()
            .insert(name.into(), content.into());
        self.deleted.lock().unwrap().remove(name);
    }

    /// The content is gone, and the app still lists the record. It also names a
    /// deletion from long ago, which does not count then.
    pub fn lose_content(&self, name: &str) {
        let content = self.records.lock().unwrap().remove(name).unwrap();
        let mut listed = self.listed.lock().unwrap();
        listed.insert(name.into(), ContentHash::of(&content));
        self.deleted.lock().unwrap().insert(name.into());
    }

    /// The record is gone, and the user did not delete it.
    pub fn lose(&self, name: &str) {
        self.records.lock().unwrap().remove(name);
    }

    pub fn delete(&self, name: &str) -> Option<Plaintext> {
        self.deleted.lock().unwrap().insert(name.into());
        self.listed.lock().unwrap().remove(name);
        self.records.lock().unwrap().remove(name)
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let records = self.records.lock().unwrap();
        Some(String::from_utf8(records.get(name)?.clone()).unwrap())
    }

    pub fn all(&self) -> BTreeMap<String, Plaintext> {
        self.records.lock().unwrap().clone()
    }
}

impl Collection for Notes {
    fn name(&self) -> &str {
        &self.name
    }

    fn direction(&self) -> Direction {
        self.direction
    }

    fn list(&self) -> Result<Vec<(String, ContentHash)>, CollectionError> {
        if *self.stops_at.lock().unwrap() == Some(0) {
            return Err("the app stopped".into());
        }
        let records = self.records.lock().unwrap();
        (self.known_deleted.lock().unwrap()).clone_from(&self.deleted.lock().unwrap());
        Ok(records
            .iter()
            .map(|(name, content)| (name.clone(), ContentHash::of(content)))
            .chain(self.listed.lock().unwrap().clone())
            .collect())
    }

    fn deleted(&self) -> Result<Vec<String>, CollectionError> {
        // The device asks for these once each time that it looks.
        if let Some(left) = self.stops_at.lock().unwrap().as_mut() {
            *left -= 1;
            if *left == 0 {
                return Err("the app stopped".into());
            }
        }
        Ok(self.known_deleted.lock().unwrap().iter().cloned().collect())
    }

    fn read(&self, name: &str) -> Result<Option<Plaintext>, CollectionError> {
        Ok(self.records.lock().unwrap().get(name).cloned())
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Plaintext>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        if *self.full.lock().unwrap() {
            return Err("the disk is full".into());
        }
        if let Some((name, word)) = self.edit_before_apply.lock().unwrap().take() {
            let mut content = self
                .get(&name)
                .map_or_else(BTreeSet::new, |c| words(c.as_bytes()));
            content.insert(word);
            self.put(&name, &String::from_utf8(text(&content)).unwrap());
        }
        let mut records = self.records.lock().unwrap();
        if records.get(name).map(|content| ContentHash::of(content)) != expected {
            return Ok(Applied::ChangedLocally);
        }
        match content {
            Some(content) => {
                records.insert(name.into(), content.clone());
                self.listed.lock().unwrap().remove(name);
                self.deleted.lock().unwrap().remove(name);
                let mut written = self.written.lock().unwrap();
                written.entry(name.into()).or_insert(content.clone());
            }
            None => {
                records.remove(name);
            }
        }
        match *self.unsaid.lock().unwrap() {
            Some(copies) if copies || !name.contains('+') => Err("the app stopped".into()),
            _ => Ok(Applied::Applied),
        }
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Plaintext>,
        local: &Plaintext,
        remote: Remote<'_>,
    ) -> Merge {
        // Some records can never be merged, like an image.
        if let Some(base) = base
            && !name.contains("whole")
        {
            let (base, local, theirs) = (words(base), words(local), words(remote.content));
            let merged = local
                .union(&theirs)
                .filter(|word| {
                    !base.contains(*word) || (local.contains(*word) && theirs.contains(*word))
                })
                .cloned()
                .collect();
            return Merge::Merged(text(&merged));
        }
        let mut proposals = self.proposals.lock().unwrap();
        let copy = format!("{name}+{}{}", self.device, proposals.len());
        proposals.push(Proposal {
            record: name.into(),
            remote: find(&self.server, &self.keys, &self.name, name).map(|row| row.write_id),
            state: *self.state.lock().unwrap(),
            restores: *self.restores.lock().unwrap(),
            content: remote.content.clone(),
            copy: copy.clone(),
        });
        Merge::KeepBoth { copy }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    LostRequest,
    LostReply,
    /// The network delivers the request twice.
    Twice,
    /// The request gets no answer now and reaches the server later.
    Late,
}

/// A kind of call, and what to do with its answer.
pub type Change = (&'static str, fn(&mut serde_json::Value));

/// The network between one device and the server.
pub struct Link {
    pub server: Arc<MemoryServer>,
    pub faults: Mutex<VecDeque<Fault>>,
    pub late: Mutex<Vec<(Option<Token>, Call)>>,
    /// Changes the answers to one kind of call.
    pub change: Mutex<Option<Change>>,
    /// What a lying server gives out as the device's bundle.
    pub bundle: Mutex<Option<Bundle>>,
    /// Every call that left the device.
    pub sent: Mutex<Vec<Call>>,
    /// What happens just before the next write reaches the server.
    pub before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Link {
    pub fn deliver_late(&self) {
        for (token, call) in self.late.lock().unwrap().drain(..) {
            let _ = self.server.send(token.as_ref(), &call);
        }
    }
}

impl Transport for Link {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        self.sent.lock().unwrap().push(call.clone());
        if matches!(call, Call::Write(_)) {
            let before = self.before_write.lock().unwrap().take();
            before.into_iter().for_each(|act| act());
        }
        let fault = self.faults.lock().unwrap().pop_front();
        let lost = Err(CallError::Network("lost".into()));
        match fault.unwrap_or(Fault::None) {
            Fault::None => {
                let answer = self.server.send(token, call)?;
                let mut value: serde_json::Value = serde_json::from_slice(&answer).unwrap();
                let this = match call {
                    Call::Changes { .. } => "changes",
                    Call::DeviceState => "device",
                    Call::Devices => "devices",
                    Call::ReadPairing(_) => "pairing",
                    _ => "",
                };
                if let (Call::DeviceState, Some(bundle)) = (call, &*self.bundle.lock().unwrap()) {
                    value["value"]["bundle"] = serde_json::to_value(bundle).unwrap();
                    value["key_epoch"] = bundle.key_epoch.into();
                    return Ok(serde_json::to_vec(&value).unwrap());
                }
                match *self.change.lock().unwrap() {
                    Some((kind, change)) if kind == this => change(&mut value),
                    _ => return Ok(answer),
                }
                Ok(serde_json::to_vec(&value).unwrap())
            }
            Fault::LostRequest => lost,
            Fault::LostReply => {
                let _ = self.server.send(token, call);
                lost
            }
            Fault::Twice => {
                let _ = self.server.send(token, call);
                self.server.send(token, call)
            }
            Fault::Late => {
                self.late
                    .lock()
                    .unwrap()
                    .push((token.cloned(), call.clone()));
                lost
            }
        }
    }
}

pub struct Device {
    pub name: String,
    pub notes: Notes,
    pub link: Arc<Link>,
    pub vault: Option<Vault>,
    pub store: MemoryStore,
    pub config: VaultConfig,
}

impl Device {
    pub fn vault(&self) -> &Vault {
        self.vault.as_ref().unwrap()
    }

    pub fn try_sync(&self, cancel: &CancelToken) -> Result<SyncReport, Error> {
        self.vault().sync(&[&self.notes], cancel)
    }

    pub fn sync(&self) -> SyncReport {
        let report = self.try_sync(&CancelToken::default()).unwrap();
        assert!(!report.unfinished, "{} did not finish", self.name);
        report
    }

    /// Syncs until the network loses something, which it is told to do.
    pub fn sync_and_fail(&self, faults: &[Fault]) {
        *self.link.faults.lock().unwrap() = faults.iter().copied().collect();
        let result = self.try_sync(&CancelToken::default());
        assert!(
            matches!(result, Err(Error::Call(CallError::Network(_)))),
            "{result:?}"
        );
        self.link.faults.lock().unwrap().clear();
    }

    /// Ends the process and starts it again.
    pub fn restart(&mut self) {
        self.vault = None;
        self.vault = Some(self.open());
    }

    pub fn lose_state(&mut self) {
        self.vault = None;
        for suffix in ["", "-wal", "-shm"] {
            let mut path = self.config.state_file.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(path));
        }
        *self.notes.state.lock().unwrap() += 1;
        self.vault = Some(self.open());
    }

    fn open(&self) -> Vault {
        let config = self.config.clone();
        let vault = Vault::open(config, self.link.clone(), self.store.clone());
        vault.unwrap().unwrap()
    }

    /// The keys in the device's secret.
    pub fn keys(&self) -> Keys {
        self.bundle().keys
    }

    pub fn bundle(&self) -> KeyBundle {
        let secret = self.store.load().unwrap().unwrap();
        let mut secret: serde_json::Value = serde_json::from_slice(&secret).unwrap();
        serde_json::from_value(secret["bundle"].take()).unwrap()
    }

    /// Leaves the account, and keeps the notes.
    pub fn leave(&mut self) {
        self.vault = None;
        self.store.clear();
        *self.notes.state.lock().unwrap() += 1;
    }

    /// Joins with the code of another device.
    pub fn join(&mut self, other: &Vault) -> Result<(), Error> {
        let pairing = other.pair("https://sync.example")?;
        let code = PairingCode::parse(&pairing.code()).unwrap();
        assert_eq!(pairing.poll()?, None);
        let config = self.config.clone();
        let joining = Joining::new(config, self.link.clone(), self.store.clone(), code)?;
        assert_eq!(joining.digits()?, None);
        let joiner = pairing.poll()?.unwrap();
        assert_eq!(joiner.name, self.name);
        assert_eq!(joining.digits()?, Some(joiner.digits));
        assert!(joining.finish()?.is_none());
        pairing.confirm()?;
        self.vault = joining.finish()?;
        Ok(())
    }

    pub fn recover(&mut self, words: &RecoveryWords) -> Result<(), Error> {
        self.recover_if(words, &|_| true)
    }

    pub fn recover_if(
        &mut self,
        words: &RecoveryWords,
        go_on: &dyn Fn(&[bellhop_sync::Device]) -> bool,
    ) -> Result<(), Error> {
        let (config, link) = (self.config.clone(), self.link.clone());
        let vault = Vault::recover(config, link, self.store.clone(), words, go_on)?;
        self.vault = Some(vault);
        Ok(())
    }
}

/// One account, its server, and the folder for the state files.
pub struct World {
    pub server: Arc<MemoryServer>,
    /// The first keys. The ids that they give never change.
    pub keys: Keys,
    pub words: RecoveryWords,
    /// The device that made the account and lets others in. It has no notes.
    pub owner: Vault,
    folder: tempfile::TempDir,
}

impl World {
    pub fn new() -> Self {
        Self::with(Keys::random())
    }

    /// The same keys for the same seed, so that records keep their order.
    pub fn seeded(rng: &mut Rng) -> Self {
        let mut keys = Keys::random();
        keys.account.0[..8].copy_from_slice(&rng.next().to_be_bytes());
        keys.id_key.0.fill(0);
        keys.id_key.0[..8].copy_from_slice(&rng.next().to_be_bytes());
        Self::with(keys)
    }

    pub fn with(keys: Keys) -> Self {
        let server = Arc::new(MemoryServer::default());
        let folder = tempfile::tempdir().unwrap();
        let words = RecoveryWords::random();
        let owner = create_with_keys(
            config(&folder, "owner"),
            server.clone(),
            MemoryStore::default(),
            &server.invite(),
            &words,
            keys.clone(),
        );
        Self {
            server,
            keys,
            words,
            owner: owner.unwrap(),
            folder,
        }
    }

    pub fn device(&self, name: &str) -> Device {
        self.device_with(name, "notes", Direction::Both, 1000)
    }

    pub fn device_with(
        &self,
        name: &str,
        collection: &str,
        direction: Direction,
        delete_pause_count: usize,
    ) -> Device {
        let mut device = self.stranger(name, collection, direction);
        device.config.delete_pause_count = delete_pause_count;
        device.join(&self.owner).unwrap();
        device
    }

    /// A device that is not in the account yet.
    pub fn stranger(&self, name: &str, collection: &str, direction: Direction) -> Device {
        Device {
            name: name.into(),
            notes: Notes::new(self, collection, name, direction),
            link: Arc::new(Link {
                server: self.server.clone(),
                faults: Mutex::default(),
                late: Mutex::default(),
                change: Mutex::default(),
                bundle: Mutex::default(),
                sent: Mutex::default(),
                before_write: Mutex::default(),
            }),
            vault: None,
            store: MemoryStore::default(),
            config: config(&self.folder, name),
        }
    }

    /// The server's row of a note.
    pub fn row(&self, name: &str) -> Row {
        find(&self.server, &self.keys, "notes", name).unwrap()
    }
}

pub fn config(folder: &tempfile::TempDir, name: &str) -> VaultConfig {
    VaultConfig {
        state_file: folder.path().join(format!("{name}.sqlite")),
        device_name: name.into(),
        padding_bytes: 64,
        record_bytes: 1 << 21,
        delete_pause_count: 1000,
        delete_pause_percent: 100,
    }
}

fn find(server: &MemoryServer, keys: &Keys, collection: &str, name: &str) -> Option<Row> {
    let id = keys.record_id(keys.collection_id(collection), name);
    let mut rows = server.rows(keys.account).into_iter();
    rows.find(|row| row.record == id)
}

/// What a user types who has the new words on paper.
pub fn answers(new: &NewWords) -> [String; 3] {
    let text = new.words().to_text();
    let words: Vec<_> = text.split(' ').collect();
    new.asked().map(|at| words[at - 1].to_owned())
}

/// Syncs all devices until none has anything left to say.
pub fn settle(devices: &[&Device]) {
    for _ in 0..3 {
        for device in devices {
            device.sync();
        }
    }
}
