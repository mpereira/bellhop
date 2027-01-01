//! Devices with a collection of files, and a server in memory.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bellhop_protocol::envelope::Body;
use bellhop_protocol::file::FileRecord;
use bellhop_protocol::ids::FileId;
use bellhop_protocol::wire::{Call, FileCall, Refusal};
use bellhop_sync::internal::{Account, CallError, FileError, Files};
use bellhop_sync::testing::{self, MemoryLimits, MemoryServer, STORE};
use bellhop_sync::{
    ApplyOutcome, Bellhop, BoxError, CancelToken, Config, Conflict, ContentHash, Direction,
    MemorySecretStore, MergeOutcome, PendingRecoveryWords, RecordState, RecordStore, RecoveryWords,
    SyncReport, Transport, http,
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
        let there = there.iter().map(|(name, content)| {
            let record = FileRecord::decode(content);
            let hash = record.map_or_else(|| ContentHash::of(content), |it| it.content);
            (name.clone(), RecordState::There(hash))
        });
        let deleted = self.1.lock().unwrap();
        let deleted = deleted
            .iter()
            .map(|name| (name.clone(), RecordState::Deleted));
        Ok(there.chain(deleted).collect())
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }

    fn takes_files(&self) -> bool {
        true
    }

    fn read_body(&self, name: &str) -> Result<Option<Body>, BoxError> {
        let record = |it: Vec<u8>| FileRecord::decode(&it).map(Body::File);
        Ok(self.read(name)?.and_then(record))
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

    fn merge(&self, _: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        panic!("nobody can merge two files")
    }
}

/// All of a file in one call.
pub trait InOneCall {
    /// Copies a file, so that nobody writes to it, and makes its record.
    fn prepare(&self, source: &Path, copy: &Path) -> Result<FileRecord, FileError>;
    fn upload(&self, record: &FileRecord, copy: &Path) -> Result<(), FileError>;
    fn download(&self, record: &FileRecord, to: &Path) -> Result<(), FileError>;
}

fn no_limit() -> Instant {
    Instant::now() + Duration::from_hours(1)
}

impl InOneCall for Files<'_> {
    fn prepare(&self, source: &Path, copy: &Path) -> Result<FileRecord, FileError> {
        fs::copy(source, copy)?;
        self.record_of(copy)
    }

    fn upload(&self, record: &FileRecord, copy: &Path) -> Result<(), FileError> {
        let is_whole = self.upload_until(record, copy, no_limit())?;
        assert!(is_whole);
        Ok(())
    }

    fn download(&self, record: &FileRecord, to: &Path) -> Result<(), FileError> {
        let is_whole = self.download_until(record, to, no_limit())?;
        assert!(is_whole);
        Ok(())
    }
}

pub type Change = fn(&mut Vec<u8>);

/// The way to the server and to the file store. It keeps what goes over it, and can break off
/// or change it.
pub struct Network {
    server: MemoryServer,
    pub calls: Mutex<Vec<Call>>,
    /// The answer to a call about files.
    pub lie: Mutex<Option<serde_json::Value>>,
    /// What another device does just before the next write.
    pub before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// How the server refuses each call about files.
    pub refusal: Mutex<Option<Refusal>>,
    /// The account has no room for another file.
    pub is_full: AtomicBool,
    /// The server is busy for calls about files, for this many seconds.
    pub busy: Mutex<Option<u64>>,
    /// How long the server takes for each answer about files.
    pub takes: Mutex<Duration>,
    /// The parts that went up, and how many came down.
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
    fn new(server: &MemoryServer) -> Self {
        Self {
            server: server.clone(),
            calls: Mutex::default(),
            lie: Mutex::default(),
            before_write: Mutex::default(),
            refusal: Mutex::default(),
            is_full: AtomicBool::default(),
            busy: Mutex::default(),
            takes: Mutex::default(),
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

    fn part(&self, request: http::Request<Vec<u8>>, timeout: Duration) -> Answer {
        let happens = self.meanwhile.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        assert!(!request.headers().contains_key("authorization"));
        if request.method() == "PUT" {
            let mut sent = self.sent.lock().unwrap();
            if *self.breaks_after.lock().unwrap() == Some(sent.len()) {
                return Err("the network is gone".into());
            }
            let part = request.body().clone();
            let answer = self.server.send(request, timeout)?;
            // A store that has a part there already keeps it, which is no error.
            let is_new = answer.status().is_success();
            assert!(is_new || self.has_old_parts.load(Ordering::Relaxed));
            sent.push(part);
            return Ok(answer);
        }
        if *self.stops_after.lock().unwrap() == Some(self.got.load(Ordering::Relaxed)) {
            return Err(std::io::Error::other("the network is gone").into());
        }
        self.got.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(*self.part_takes.lock().unwrap());
        let answer = self.server.send(request, timeout)?;
        let (Some(change), true) = (*self.change.lock().unwrap(), answer.status().is_success())
        else {
            return Ok(answer);
        };
        let (head, mut body) = answer.into_parts();
        let mut part = Vec::new();
        body.read_to_end(&mut part)?;
        change(&mut part);
        Ok(http::Response::from_parts(
            head,
            Box::new(Cursor::new(part)),
        ))
    }
}

type Answer = Result<http::Response<Box<dyn Read + Send>>, BoxError>;

impl Transport for Network {
    fn send(&self, request: http::Request<Vec<u8>>, timeout: Duration) -> Answer {
        if request.uri().to_string().starts_with(STORE) {
            return self.part(request, timeout);
        }
        testing::serve(&request, |token, call| {
            self.calls.lock().unwrap().push(call.clone());
            if matches!(call, Call::Write(_)) {
                let happens = self.before_write.lock().unwrap().take();
                happens.into_iter().for_each(|happens| happens());
            }
            if matches!(call, Call::File(_)) {
                std::thread::sleep(*self.takes.lock().unwrap());
                if let Some(refusal) = *self.refusal.lock().unwrap() {
                    return Err(refusal.into());
                }
                let is_new = matches!(call, Call::File(FileCall::Reserve { .. }));
                if is_new && self.is_full.load(Ordering::Relaxed) {
                    return Err(Refusal::AccountFull.into());
                }
                if let Some(seconds) = *self.busy.lock().unwrap() {
                    return Err(CallError::RateLimited(Some(Duration::from_secs(seconds))));
                }
            }
            let (real, address) = (self.server.clone(), self.server.address());
            let answer = testing::call(real, address, timeout, token, call)?;
            match (call, &*self.lie.lock().unwrap()) {
                (Call::File(_), Some(lie)) => {
                    let mut answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
                    answer["value"] = lie.clone();
                    Ok(serde_json::to_vec(&answer).unwrap())
                }
                _ => Ok(answer),
            }
        })
    }
}

pub struct Device {
    pub bellhop: Bellhop,
    pub account: Arc<Account>,
    pub network: Arc<Network>,
    pub store: MemorySecretStore,
    pub config: Config,
    pub table: Table,
    pub cancel: CancelToken,
    pub folder: PathBuf,
    _world: Arc<tempfile::TempDir>,
}

impl Device {
    pub fn sync(&self) -> Report {
        let report = self.bellhop.sync_if_on(&[&self.table], &self.cancel);
        Report(report.unwrap().unwrap())
    }

    pub fn lose_state(&mut self) {
        fs::remove_file(self.config.data_dir.join("state.db")).unwrap();
        self.bellhop = open(&self.config, &self.network, &self.store);
        self.bellhop.resume_account().unwrap();
    }

    /// The app is closed and starts again. Only the disk is left.
    pub fn restart(&mut self) {
        self.bellhop = open(&self.config, &self.network, &self.store);
        self.account = testing::account(&self.bellhop);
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

fn open(config: &Config, network: &Arc<Network>, store: &MemorySecretStore) -> Bellhop {
    Bellhop::open_with(config.clone(), network.clone(), store.clone()).unwrap()
}

pub struct World {
    pub server: MemoryServer,
    words: OnceLock<RecoveryWords>,
    folder: Arc<tempfile::TempDir>,
}

/// What a user types who has the words on paper.
pub fn answers(new: &PendingRecoveryWords) -> [String; 3] {
    let text = new.words().to_text();
    let words: Vec<_> = text.split(' ').collect();
    new.asked().map(|at| words[at - 1].to_owned())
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
            server: MemoryServer::with_limits(limits),
            words: OnceLock::new(),
            folder: Arc::new(tempfile::tempdir().unwrap()),
        };
        let (a, b) = (world.device("a"), world.device("b"));
        (world, a, b)
    }

    pub fn device(&self, name: &str) -> Device {
        let folder = self.folder.path().join(name);
        fs::create_dir(&folder).unwrap();
        let mut config = Config::new(&folder);
        config.device_name = name.into();
        config.max_record_bytes = 1 << 20;
        // Also on a slow computer, one sync moves all parts. A test of this time sets its own.
        config.file_time = Duration::from_hours(1);
        let network = Arc::new(Network::new(&self.server));
        let store = MemorySecretStore::default();
        let bellhop = open(&config, &network, &store);
        // Ten times more steps than a test needs, so a sync that does not end fails soon.
        let (address, cancel) = (self.server.address(), CancelToken::after(10_000));
        if name == "a" {
            let new = bellhop.prepare_first_recovery_words().unwrap();
            let made =
                bellhop.create_account(address, &self.server.invite(), &answers(&new), &cancel);
            made.unwrap();
            self.words.set(new.words().clone()).unwrap();
        } else {
            let recovery = bellhop.start_recovery(address, self.words.get().unwrap(), &cancel);
            let recovery = recovery.unwrap();
            let all: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
            recovery.finish_keeping(&all, &cancel).unwrap();
        }
        Device {
            account: testing::account(&bellhop),
            bellhop,
            network,
            store,
            config,
            table: Table::default(),
            cancel,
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
