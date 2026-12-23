//! Simulated devices for the tests.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bellhop_protocol::ids::{Bytes, DeviceId, Token, WriteId};
use bellhop_protocol::wire::{Call, NewAccount, NewDevice, Row};
use bellhop_sync::testing::MemoryServer;
use bellhop_sync::{
    Applied, CallError, CancelToken, Collection, CollectionError, ContentHash, Direction, Error,
    Keys, Merge, Plaintext, Remote, SyncReport, Transport, Vault, VaultConfig,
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
    /// Every record that was ever written here.
    pub written: Mutex<BTreeSet<String>>,
    pub state: Mutex<usize>,
    /// A record and a word that the user adds to it just before the next write
    /// of the app.
    pub edit_before_apply: Mutex<Option<(String, String)>>,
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
            edit_before_apply: Mutex::default(),
        }
    }

    pub fn put(&self, name: &str, content: &str) {
        self.records
            .lock()
            .unwrap()
            .insert(name.into(), content.into());
        self.deleted.lock().unwrap().remove(name);
    }

    /// The record is gone, and the user did not delete it.
    pub fn lose(&self, name: &str) {
        self.records.lock().unwrap().remove(name);
    }

    pub fn delete(&self, name: &str) -> Option<Plaintext> {
        self.deleted.lock().unwrap().insert(name.into());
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
        let records = self.records.lock().unwrap();
        Ok(records
            .iter()
            .map(|(name, content)| (name.clone(), ContentHash::of(content)))
            .collect())
    }

    fn deleted(&self) -> Result<Vec<String>, CollectionError> {
        Ok(self.deleted.lock().unwrap().iter().cloned().collect())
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
                self.written.lock().unwrap().insert(name.into());
            }
            None => {
                records.remove(name);
            }
        }
        Ok(Applied::Applied)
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
        if matches!(call, Call::Write(_)) {
            let before = self.before_write.lock().unwrap().take();
            before.into_iter().for_each(|act| act());
        }
        let fault = self.faults.lock().unwrap().pop_front();
        let lost = Err(CallError::Network("lost".into()));
        match fault.unwrap_or(Fault::None) {
            Fault::None => {
                let answer = self.server.send(token, call)?;
                let mut value = serde_json::from_slice(&answer).unwrap();
                let this = match call {
                    Call::Changes { .. } => "changes",
                    Call::DeviceState => "device",
                    _ => "",
                };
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
    config: VaultConfig,
    keys: Keys,
    token: Token,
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
        Vault::open(
            self.config.clone(),
            self.link.clone(),
            self.keys.clone(),
            self.token.clone(),
        )
        .unwrap()
    }
}

/// One account, its server, and the folder for the state files.
pub struct World {
    pub server: Arc<MemoryServer>,
    pub keys: Keys,
    folder: tempfile::TempDir,
}

impl World {
    pub fn new() -> Self {
        Self {
            server: Arc::new(MemoryServer::default()),
            keys: Keys::random(),
            folder: tempfile::tempdir().unwrap(),
        }
    }

    /// The same keys for the same seed, so that records keep their order.
    pub fn seeded(rng: &mut Rng) -> Self {
        let mut world = Self::new();
        world.keys.account.0[..8].copy_from_slice(&rng.next().to_be_bytes());
        world.keys.id_key.0.fill(0);
        world.keys.id_key.0[..8].copy_from_slice(&rng.next().to_be_bytes());
        world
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
        let token = Token::random();
        add_device(&self.server, &self.keys, &token);
        let mut device = Device {
            name: name.into(),
            notes: Notes::new(self, collection, name, direction),
            link: Arc::new(Link {
                server: self.server.clone(),
                faults: Mutex::default(),
                late: Mutex::default(),
                change: Mutex::default(),
                before_write: Mutex::default(),
            }),
            vault: None,
            config: VaultConfig {
                state_file: self.folder.path().join(format!("{name}.sqlite")),
                device_name: name.into(),
                padding_bytes: 64,
                delete_pause_count,
                delete_pause_percent: 100,
            },
            keys: self.keys.clone(),
            token,
        };
        device.vault = Some(device.open());
        device
    }

    /// The server's row of a note.
    pub fn row(&self, name: &str) -> Row {
        find(&self.server, &self.keys, "notes", name).unwrap()
    }
}

/// Lets a token sign in. The first device makes the account.
fn add_device(server: &MemoryServer, keys: &Keys, token: &Token) {
    let mut first = keys.id_key.0;
    first[0] ^= 1;
    let owner = Token(first);
    let device = |token: &Token| NewDevice {
        id: DeviceId(token.0[..16].try_into().unwrap()),
        token: token.hash(),
        bundle: Bytes::default(),
    };
    let account = NewAccount {
        invite: server.invite(),
        account: keys.account,
        devices: vec![device(&owner)],
    };
    server.send(None, &Call::CreateAccount(account)).unwrap();
    server.add_device(keys.account, &device(token));
}

fn find(server: &MemoryServer, keys: &Keys, collection: &str, name: &str) -> Option<Row> {
    let id = keys.record_id(keys.collection_id(collection), name);
    let mut rows = server.rows(keys.account).into_iter();
    rows.find(|row| row.record == id)
}

/// Syncs all devices until none has anything left to say.
pub fn settle(devices: &[&Device]) {
    for _ in 0..3 {
        for device in devices {
            device.sync();
        }
    }
}
