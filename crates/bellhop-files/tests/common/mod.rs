//! Devices with a collection of files, and a server in memory.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use bellhop_files::{FileRecord, FileRecords};
use bellhop_sync::testing::{MemoryLimits, MemoryServer, MemoryStore};
use bellhop_sync::{
    Applied, Call, CallError, CancelToken, Collection, CollectionError, ContentHash, Direction,
    FileId, Merge, Plaintext, RecordState, Recovery, RecoveryWords, Remote, SyncReport, Token,
    Transport, Vault, VaultConfig,
};

/// An app's table of files, and the names that the user deleted. A content is a
/// file record.
#[derive(Default)]
pub struct Table(
    pub Mutex<BTreeMap<String, Plaintext>>,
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

impl Collection for Table {
    fn name(&self) -> &str {
        "images"
    }

    fn direction(&self) -> Direction {
        *self.2.get().unwrap_or(&Direction::Both)
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, CollectionError> {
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

    fn read(&self, name: &str) -> Result<Option<Plaintext>, CollectionError> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Plaintext>,
        _: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        let mut rows = self.0.lock().unwrap();
        match content {
            Some(content) => {
                self.1.lock().unwrap().remove(name);
                rows.insert(name.into(), content.clone())
            }
            None => rows.remove(name),
        };
        Ok(Applied::Applied)
    }

    /// Keeps the file of the other side and what both apps said. For a record
    /// that says "bad merge", the app makes a mistake.
    fn merge(
        &self,
        _: &str,
        base: Option<&Plaintext>,
        local: &Plaintext,
        remote: Remote<'_>,
    ) -> Merge {
        assert!(base.is_none_or(|it| FileRecord::decode(it).is_some()));
        let ours = FileRecord::decode(local).unwrap();
        if ours.app == b"bad merge" {
            return Merge::Merged(b"milk".to_vec());
        }
        let mut merged = FileRecord::decode(remote.content).unwrap();
        merged.app = [ours.app, merged.app].concat();
        Merge::Merged(merged.encode())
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

pub struct Device {
    pub vault: Vault,
    pub server: Arc<Server>,
    pub table: FileRecords<Table>,
    pub cancel: CancelToken,
    pub folder: PathBuf,
    _world: Arc<tempfile::TempDir>,
}

impl Device {
    pub fn sync(&self) -> SyncReport {
        self.vault.sync(&[&self.table], &self.cancel).unwrap()
    }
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

    fn device(&self, name: &str) -> Device {
        let folder = self.folder.path().join(name);
        fs::create_dir(&folder).unwrap();
        let config = VaultConfig {
            state_file: folder.join("state.sqlite"),
            device_name: name.into(),
            padding_bytes: 256,
            record_bytes: 1 << 20,
            delete_pause_count: 20,
            delete_pause_percent: 50,
        };
        let server = Arc::new(Server {
            real: self.server.clone(),
            sent: Mutex::default(),
            lie: Mutex::default(),
        });
        let (store, words, link) = (MemoryStore::default(), &self.words, server.clone());
        let vault = if name == "a" {
            Vault::create(config, link, store, &self.server.invite(), words)
        } else {
            Recovery::look(link, words).and_then(|recovery| {
                let all: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
                recovery.finish(config, store, &all)
            })
        };
        Device {
            vault: vault.unwrap(),
            server,
            table: FileRecords(Table::default()),
            cancel: CancelToken::default(),
            folder,
            _world: self.folder.clone(),
        }
    }

    /// The file that the server knows for the only record.
    pub fn held(&self, device: &Device) -> Option<FileId> {
        let rows = self.server.rows(device.vault.place().0);
        assert_eq!(rows.len(), 1);
        rows[0].file_id
    }
}
