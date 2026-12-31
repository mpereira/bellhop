//! Devices with a collection of files, and a server in memory.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bellhop_files::{Carrier, Error, FileRecord, FileRecords};
use bellhop_sync::testing::{MemoryLimits, MemoryServer};
use bellhop_sync::{
    Account, ApplyOutcome, Bellhop, BoxError, Call, CallError, CancelToken, Config, Content,
    ContentHash, Direction, FileId, MemorySecretStore, MergeOutcome, RecordState, RecordStore,
    RecoveryWords, Refusal, Remote, SyncReport, Token, Transport,
};

/// An app's table of files, and the names that the user deleted. A content is a
/// file record.
#[derive(Default)]
pub struct Table(
    pub Mutex<BTreeMap<String, Content>>,
    Mutex<BTreeSet<String>>,
    pub OnceLock<Direction>,
    /// Whether the app cannot read a record now.
    pub AtomicBool,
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

    fn read(&self, name: &str) -> Result<Option<Content>, BoxError> {
        if self.3.load(Ordering::Relaxed) {
            return Err("the database is locked".into());
        }
        Ok(self.0.lock().unwrap().get(name).cloned())
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        _: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        let mut rows = self.0.lock().unwrap();
        match content {
            Some(content) => {
                self.1.lock().unwrap().remove(name);
                rows.insert(name.into(), content.clone())
            }
            None => rows.remove(name),
        };
        Ok(ApplyOutcome::Applied)
    }

    /// Keeps the file of the other side and what both apps said. For a record
    /// that says "bad merge", the app makes a mistake. For one that says "keep
    /// both", it does that.
    fn merge(
        &self,
        _: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Result<MergeOutcome, BoxError> {
        assert!(base.is_none_or(|it| FileRecord::decode(it).is_some()));
        let ours = FileRecord::decode(local).unwrap();
        if ours.about == b"bad merge" {
            return Ok(MergeOutcome::Merged(b"milk".to_vec()));
        }
        if ours.about == b"keep both" {
            let (copy, content) = (remote.copy_number.to_string(), remote.content.clone());
            return Ok(MergeOutcome::KeepBoth { copy, content });
        }
        let mut merged = FileRecord::decode(remote.content).unwrap();
        merged.about = [ours.about, merged.about].concat();
        Ok(MergeOutcome::Merged(merged.encode()))
    }
}

/// Keeps what it is sent, and can change its answers to calls about files.
pub struct Server {
    real: Arc<MemoryServer>,
    pub sent: Mutex<Vec<Call>>,
    pub lie: Mutex<Option<serde_json::Value>>,
    /// What another device does just before the next write.
    pub before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// How it refuses each call about files.
    pub refusal: Mutex<Option<Refusal>>,
    /// It is busy for calls about files, for this many seconds.
    pub busy: Mutex<Option<u64>>,
    /// How long it takes for each answer about files.
    pub takes: Mutex<Duration>,
}

impl Transport for Server {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        self.sent.lock().unwrap().push(call.clone());
        if matches!(call, Call::Write(_)) {
            let happens = self.before_write.lock().unwrap().take();
            happens.into_iter().for_each(|happens| happens());
        }
        if matches!(call, Call::File(_)) {
            std::thread::sleep(*self.takes.lock().unwrap());
        }
        if let (Call::File(_), Some(refusal)) = (call, *self.refusal.lock().unwrap()) {
            return Err(refusal.into());
        }
        if let (Call::File(_), Some(seconds)) = (call, *self.busy.lock().unwrap()) {
            return Err(CallError::RateLimited(Some(Duration::from_secs(seconds))));
        }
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
    /// Fails when this many parts have come.
    pub stops_after: Mutex<Option<usize>>,
    pub change: Mutex<Option<Change>>,
    pub has_old_parts: AtomicBool,
    /// How long each part takes to come.
    pub part_takes: Mutex<Duration>,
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
            stops_after: Mutex::default(),
            change: Mutex::default(),
            has_old_parts: AtomicBool::default(),
            part_takes: Mutex::default(),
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
        if *self.stops_after.lock().unwrap() == Some(self.got.load(Ordering::Relaxed)) {
            return Err(Error::FileStore("the network is gone".into()));
        }
        self.got.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(*self.part_takes.lock().unwrap());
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
    pub table: FileRecords<'static, Table>,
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
            before_write: Mutex::default(),
            refusal: Mutex::default(),
            busy: Mutex::default(),
            takes: Mutex::default(),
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
            table: FileRecords::new(Table::default(), network),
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
