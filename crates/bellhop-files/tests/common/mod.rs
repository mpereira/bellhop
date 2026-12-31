//! Devices with a collection of files, and a server in memory.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use bellhop_files::{Carrier, Error, FileRecord};
use bellhop_sync::testing::{MemoryLimits, MemoryServer};
use bellhop_sync::{
    Account, ApplyOutcome, Bellhop, BoxError, Call, CallError, CancelToken, Config, Conflict,
    ContentHash, Direction, FileId, MemorySecretStore, MergeOutcome, RecordState, RecordStore,
    RecoveryWords, SyncReport, Token, Transport,
};

/// An app's table of files, and the names that the user deleted. A content is a
/// file record.
#[derive(Default)]
pub struct Table(
    pub Mutex<BTreeMap<String, Vec<u8>>>,
    Mutex<BTreeSet<String>>,
    pub OnceLock<Direction>,
);

impl Table {
    pub fn put(&self, name: &str, record: &FileRecord) {
        let mut rows = self.0.lock().unwrap();
        rows.insert(name.into(), record.encode());
        self.1.lock().unwrap().remove(name);
    }

    pub fn delete(&self, name: &str) {
        self.0.lock().unwrap().remove(name);
        self.1.lock().unwrap().insert(name.into());
    }

    pub fn get(&self, name: &str) -> FileRecord {
        FileRecord::decode(&self.0.lock().unwrap()[name]).unwrap()
    }
}

impl RecordStore for Table {
    fn collection_name(&self) -> &str {
        "images"
    }

    fn direction(&self) -> Direction {
        *self.2.get().unwrap_or(&Direction::Both)
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        let there = self.0.lock().unwrap();
        let there = there
            .iter()
            .map(|(name, content)| (name.clone(), RecordState::There(ContentHash::of(content))));
        let deleted = self.1.lock().unwrap();
        let deleted = deleted
            .iter()
            .map(|name| (name.clone(), RecordState::Deleted));
        Ok(there.chain(deleted).collect())
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }

    fn has_files(&self) -> bool {
        true
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        _: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        let mut rows = self.0.lock().unwrap();
        self.1.lock().unwrap().remove(name);
        rows.insert(name.into(), content.to_vec());
        Ok(ApplyOutcome::Applied)
    }

    fn apply_delete(&self, name: &str, _: ContentHash) -> Result<ApplyOutcome, BoxError> {
        self.0.lock().unwrap().remove(name);
        Ok(ApplyOutcome::Applied)
    }

    /// Keeps the file of the other side and what both apps said.
    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        let [ours, mut merged] =
            [conflict.local, conflict.remote].map(|it| FileRecord::decode(it).unwrap());
        if ours.about == b"bad merge" {
            return Ok(MergeOutcome::Merged(b"milk".to_vec()));
        }
        merged.about = [ours.about, merged.about].concat();
        Ok(MergeOutcome::Merged(merged.encode()))
    }
}

/// Keeps what it is sent, and can change its answers to calls about files.
pub struct Server {
    real: Arc<MemoryServer>,
    pub sent: Mutex<Vec<Call>>,
    pub lie: Mutex<Option<serde_json::Value>>,
}

impl Transport for Server {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        self.sent.lock().unwrap().push(call.clone());
        let answer = self.real.send(token, call)?;
        match (call, &*self.lie.lock().unwrap()) {
            (Call::File(_), Some(lie)) => {
                let mut answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
                answer["value"] = lie.clone();
                Ok(serde_json::to_vec(&answer).unwrap())
            }
            _ => Ok(answer),
        }
    }
}

pub type Change = fn(&mut Vec<u8>);

/// Keeps what the device gets and sends, and can break off or change it.
pub struct Network {
    server: Arc<MemoryServer>,
    pub sent: Mutex<Vec<Vec<u8>>>,
    pub got: AtomicUsize,
    /// Fails when this many parts are up.
    pub breaks_after: Mutex<Option<usize>>,
    pub change: Mutex<Option<Change>>,
    pub has_old_parts: AtomicBool,
    /// What happens while the next part is on its way.
    pub meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Network {
    fn new(server: &Arc<MemoryServer>) -> Self {
        Self {
            server: server.clone(),
            sent: Mutex::default(),
            got: AtomicUsize::default(),
            breaks_after: Mutex::default(),
            change: Mutex::default(),
            has_old_parts: AtomicBool::default(),
            meanwhile: Mutex::default(),
        }
    }
}

impl Carrier for Network {
    fn put(&self, link: &str, _: &[(&str, String)], part: &[u8]) -> Result<(), Error> {
        let happens = self.meanwhile.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        let mut sent = self.sent.lock().unwrap();
        if *self.breaks_after.lock().unwrap() == Some(sent.len()) {
            return Err(Error::FileStore("the network is gone".into()));
        }
        // A store that has a part there already keeps it, which is no error.
        let is_new = self.server.put(link, part);
        assert!(is_new || self.has_old_parts.load(Ordering::Relaxed));
        sent.push(part.to_vec());
        Ok(())
    }

    fn get(&self, link: &str, _: usize) -> Result<Option<Vec<u8>>, Error> {
        self.got.fetch_add(1, Ordering::Relaxed);
        let happens = self.meanwhile.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        let mut part = self.server.get(link);
        if let (Some(change), Some(part)) = (*self.change.lock().unwrap(), &mut part) {
            change(part);
        }
        Ok(part)
    }
}

pub struct Device {
    pub bellhop: Bellhop,
    pub account: Arc<Account>,
    /// It lives as long as the test, because the table has it too.
    pub network: &'static Network,
    pub store: MemorySecretStore,
    pub config: Config,
    pub server: Arc<Server>,
    pub table: Table,
    pub cancel: CancelToken,
    pub folder: PathBuf,
    _world: Arc<tempfile::TempDir>,
}

impl Device {
    pub fn sync(&self) -> Report {
        Report(self.account.sync(&[&self.table], &self.cancel).unwrap())
    }

    /// The app is closed and starts again. Only the disk is left.
    pub fn restart(&mut self) {
        self.bellhop = open(&self.config, &self.server, &self.store);
        self.account = self.bellhop.account().unwrap().unwrap();
    }
}

/// The report of a sync that a test can leave aside.
#[derive(Debug)]
pub struct Report(pub SyncReport);

impl std::ops::Deref for Report {
    type Target = SyncReport;
    fn deref(&self) -> &SyncReport {
        &self.0
    }
}

fn open(config: &Config, link: &Arc<Server>, store: &MemorySecretStore) -> Bellhop {
    let link = link.clone();
    Bellhop::open_with(config.clone(), move |_| Ok(link.clone()), store.clone()).unwrap()
}

pub struct World {
    pub server: Arc<MemoryServer>,
    words: RecoveryWords,
    folder: Arc<tempfile::TempDir>,
}

impl World {
    /// An account with two devices.
    pub fn new() -> (Self, Device, Device) {
        Self::with(|_| {})
    }

    pub fn with(change: impl FnOnce(&mut MemoryLimits)) -> (Self, Device, Device) {
        let mut limits = MemoryLimits::default();
        change(&mut limits);
        let world = Self {
            server: Arc::new(MemoryServer::new(limits)),
            words: RecoveryWords::random(),
            folder: Arc::new(tempfile::tempdir().unwrap()),
        };
        let (a, b) = (world.device("a"), world.device("b"));
        (world, a, b)
    }

    pub fn device(&self, name: &str) -> Device {
        let folder = self.folder.path().join(name);
        fs::create_dir(&folder).unwrap();
        let config = Config {
            device_name: name.into(),
            max_record_bytes: 1 << 20,
            ..Config::new("https://sync.example", &folder)
        };
        let server = Arc::new(Server {
            real: self.server.clone(),
            sent: Mutex::default(),
            lie: Mutex::default(),
        });
        let store = MemorySecretStore::default();
        let bellhop = open(&config, &server, &store);
        let account = if name == "a" {
            bellhop.create_account(&self.server.invite(), &self.words)
        } else {
            bellhop.start_recovery(&self.words).and_then(|recovery| {
                let all: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
                recovery.finish_keeping(&all)
            })
        };
        let network: &'static Network = Box::leak(Box::new(Network::new(&self.server)));
        Device {
            bellhop,
            account: account.unwrap(),
            network,
            store,
            config,
            server,
            table: Table::default(),
            cancel: CancelToken::default(),
            folder,
            _world: self.folder.clone(),
        }
    }

    /// The file that the server knows for the only record.
    pub fn held(&self, device: &Device) -> Option<FileId> {
        let rows = self.server.rows(device.account.place().0);
        assert_eq!(rows.len(), 1);
        rows[0].file_id
    }
}
