//! Devices that add, change and delete files in random order, while the server
//! purges, goes back to a backup, and days pass. With the real server, Postgres
//! and a store.
//!
//! `BELLHOP_SEEDS=500` runs more seeds, and `BELLHOP_SEED=17` one of them.

mod common;
#[path = "../../bellhop-files/tests/common/mod.rs"]
mod files;
#[path = "../../bellhop-sync/tests/common/rng.rs"]
mod rng;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bellhop_files::{Carrier, Error, FileRecord, FileRecords, Files, HttpCarrier, PART};
use bellhop_protocol::file::Padded;
use bellhop_sync::testing::MemoryStore;
use bellhop_sync::{
    Account, Bellhop, Call, CallError, CancelToken, Config, FileId, HttpTransport, RecoveryWords,
    Token, Transport,
};
use common::{Postgres, Server as _, stored_names, transport};
use files::Table;
use rng::Rng;

const STEPS: usize = 60;
const KEEP_DAYS: u32 = 30;
const UPLOAD_DAYS: u32 = 7;
const LOST: &str = "lost";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    None,
    LostRequest,
    LostReply,
}

/// The way to the server and to the store. Both can break.
struct Network {
    server: HttpTransport,
    store: HttpCarrier,
    calls: Mutex<VecDeque<Fault>>,
    parts: Mutex<VecDeque<Fault>>,
}

fn open(config: &Config, network: &Arc<Network>, secret: &MemoryStore) -> Bellhop {
    let network = network.clone();
    Bellhop::open(config.clone(), move |_| Ok(network.clone()), secret.clone())
}

fn next(faults: &Mutex<VecDeque<Fault>>) -> Fault {
    faults.lock().unwrap().pop_front().unwrap_or(Fault::None)
}

impl Transport for Network {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        let fault = next(&self.calls);
        let lost = || CallError::Network(LOST.into());
        if fault == Fault::LostRequest {
            return Err(lost());
        }
        let answer = self.server.send(token, call)?;
        (fault == Fault::None).then_some(answer).ok_or_else(lost)
    }
}

impl Carrier for Network {
    fn put(&self, link: &str, headers: &[(&str, String)], part: &[u8]) -> Result<(), Error> {
        let fault = next(&self.parts);
        if fault != Fault::LostRequest {
            self.store.put(link, headers, part)?;
        }
        let lost = || Error::FileStore(LOST.into());
        (fault == Fault::None).then_some(()).ok_or_else(lost)
    }

    fn get(&self, link: &str, size: usize) -> Result<Option<Vec<u8>>, Error> {
        self.store.get(link, size)
    }
}

struct Device {
    /// Nothing only while the program starts again.
    account: Option<Arc<Account>>,
    config: Config,
    secret: MemoryStore,
    network: Arc<Network>,
    table: FileRecords<'static, Table>,
    folder: PathBuf,
    /// An upload that broke off, for a record that is not in the table yet.
    begun: Option<(String, FileRecord)>,
    /// What the user deleted or replaced, and can take back.
    old: Vec<(String, FileRecord)>,
    cancel: CancelToken,
}

impl Device {
    fn files(&self) -> Files<'_> {
        Files {
            account: self.account.as_ref().unwrap(),
            carrier: &*self.network,
            cancel: &self.cancel,
        }
    }

    /// Where the bytes of a file are, when this device has them.
    fn bytes(&self, record: &FileRecord) -> PathBuf {
        self.folder.join(record.file.id.to_text())
    }

    fn has(&self, record: &FileRecord) -> bool {
        self.bytes(record).exists()
    }

    fn prepare(&self, content: &Path) -> FileRecord {
        let copy = self.folder.join("copy");
        let record = self.files().prepare(content, &copy, b"new".to_vec());
        let record = record.unwrap();
        fs::rename(copy, self.bytes(&record)).unwrap();
        record
    }

    fn records(&self) -> BTreeMap<String, FileRecord> {
        let rows = self.table.0.0.lock().unwrap();
        let decode =
            |(name, row): (&String, &Vec<u8>)| (name.clone(), FileRecord::decode(row).unwrap());
        rows.iter().map(decode).collect()
    }

    fn put(&self, name: &str, record: &FileRecord) {
        self.table.0.put(name, record);
    }

    /// What an app does for a name in `no_file`. An older try can have stopped
    /// for good. Then the bytes get a record of their own.
    fn give_back(&self, name: &str) -> Result<(), Error> {
        let Some(record) = self.records().remove(name) else {
            return Ok(());
        };
        let bytes = self.bytes(&record);
        let original = self.has(&record).then_some(&*bytes);
        match self.files().give_back(&record, original) {
            Err(Error::StartAgain) if original.is_some() => {
                let new = self.prepare(&bytes);
                self.files().upload(&new, &self.bytes(&new))?;
                self.put(name, &new);
                Ok(())
            }
            Err(Error::StartAgain) => Ok(()),
            result => result.map(drop),
        }
    }
}

struct Run {
    rng: Rng,
    server: Postgres,
    devices: Vec<Device>,
    day: u32,
    /// When the only backup was made, with `restored` as it was then.
    backup: Option<(u32, Option<u32>)>,
    /// The last time that `restored` ran for the database that is there.
    restored: Option<u32>,
    /// The last day on which a record named each file.
    held: BTreeMap<String, u32>,
    /// The day on which a device first sent something of each file.
    begun: BTreeMap<String, u32>,
    /// The files that no record named in a backup that came back without
    /// `restored`. The server may lose them: see G9 in THREAT_MODEL.md.
    in_danger: BTreeSet<String>,
    /// The files that a purge deleted.
    purged: BTreeSet<String>,
    written: usize,
    /// The image that a device added last, with its name.
    last: Option<(String, Vec<u8>)>,
    story: Vec<String>,
    _home: tempfile::TempDir,
}

impl Run {
    fn new(seed: u64) -> Option<Self> {
        let store = common::files()?;
        let server = Postgres::new(|config| {
            config.files = Some(store);
            config.record_bytes = 20_000;
            config.batch_bytes = 100_000;
            config.page_bytes = 100_000;
            config.account_records = 1000;
            config.account_bytes = 10_000_000;
        })?;
        let mut rng = Rng::new(seed);
        let home = tempfile::tempdir().unwrap();
        let words = RecoveryWords::random();
        let mut devices = Vec::new();
        for name in &["a", "b", "c"][..2 + rng.below(2)] {
            let folder = home.path().join(name);
            fs::create_dir(&folder).unwrap();
            let config = Config {
                state_file: folder.join("state.sqlite"),
                device_name: (*name).into(),
                padding_bytes: 256,
                record_bytes: 20_000,
                delete_pause_count: 1000,
                delete_pause_percent: 100,
            };
            let network = Arc::new(Network {
                server: transport(&server.url),
                store: HttpCarrier::new(&server.url, Duration::from_secs(30)),
                calls: Mutex::default(),
                parts: Mutex::default(),
            });
            // The table borrows it, and lives as long as the test.
            let carrier: &'static Network = Box::leak(Box::new(network.clone()));
            let secret = MemoryStore::default();
            let bellhop = open(&config, &network, &secret);
            let account = if devices.is_empty() {
                bellhop.create(&server.url, &server.invite(), &words)
            } else {
                bellhop.recover(&server.url, &words).and_then(|recovery| {
                    let all: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
                    recovery.finish(&all)
                })
            };
            devices.push(Device {
                account: Some(account.unwrap()),
                config,
                secret,
                network,
                table: FileRecords::new(Table::default(), carrier),
                folder,
                begun: None,
                old: Vec::new(),
                cancel: CancelToken::default(),
            });
        }
        Some(Self {
            rng,
            server,
            devices,
            day: 0,
            backup: None,
            restored: None,
            held: BTreeMap::new(),
            begun: BTreeMap::new(),
            in_danger: BTreeSet::new(),
            purged: BTreeSet::new(),
            written: 0,
            last: None,
            story: Vec::new(),
            _home: home,
        })
    }

    fn tell(&mut self, what: String) {
        self.story.push(format!("day {}: {what}", self.day));
    }

    fn faults(&mut self, percent: usize) -> VecDeque<Fault> {
        let mut fault = || match self.rng.below(100) {
            lost if lost < percent / 2 => Fault::LostRequest,
            lost if lost < percent => Fault::LostReply,
            _ => Fault::None,
        };
        (0..12).map(|_| fault()).collect()
    }

    /// Uploads a file, and names it in the table only when the server has it.
    fn upload(&mut self, at: usize, name: String, record: FileRecord) {
        let (calls, parts) = (self.faults(20), self.faults(30));
        let device = &mut self.devices[at];
        *device.network.calls.lock().unwrap() = calls;
        *device.network.parts.lock().unwrap() = parts;
        let result = device.files().upload(&record, &device.bytes(&record));
        device.network.calls.lock().unwrap().clear();
        device.network.parts.lock().unwrap().clear();
        match &result {
            Ok(()) => {
                let old = device.records().remove(&name);
                device.old.extend(old.map(|old| (name.clone(), old)));
                device.put(&name, &record);
            }
            Err(Error::StartAgain) => {}
            Err(Error::FileStore(text)) if text == LOST => {
                device.begun = Some((name.clone(), record.clone()));
            }
            Err(Error::Sync(bellhop_sync::Error::Call(CallError::Network(text))))
                if text == LOST =>
            {
                device.begun = Some((name.clone(), record.clone()));
            }
            Err(error) => panic!("{error}"),
        }
        let file = record.file.id.to_text();
        self.begun.entry(file.clone()).or_insert(self.day);
        self.tell(format!("{at} uploads {file} for {name}: {result:?}"));
    }

    fn add(&mut self, at: usize) {
        // Now and then the last image once more, in a file of its own. Mostly it is
        // on another device.
        if self.last.is_none() || !self.rng.chance(30) {
            self.written += 1;
            let mut content = format!("content {}", self.written).into_bytes();
            if self.rng.chance(5) {
                content.resize(PART + 9, 7);
            }
            self.last = Some((format!("n{}", self.rng.below(4)), content));
        }
        let (name, content) = self.last.clone().unwrap();
        let device = &self.devices[at];
        let source = device.folder.join("source");
        fs::write(&source, content).unwrap();
        let record = device.prepare(&source);
        self.upload(at, name, record);
    }

    fn sync(&mut self, at: usize, percent: usize) {
        let calls = self.faults(percent);
        let cancel = if self.rng.chance(percent) {
            CancelToken::after(i64::try_from(self.rng.below(25)).unwrap())
        } else {
            CancelToken::default()
        };
        let device = &mut self.devices[at];
        *device.network.calls.lock().unwrap() = calls;
        let result = device
            .account
            .as_ref()
            .unwrap()
            .sync(&[&device.table], &cancel);
        device.network.calls.lock().unwrap().clear();
        match &result {
            Ok(report) => {
                assert!(report.failed.is_empty(), "{:?}", report.failed);
                for name in &report.no_file {
                    device.give_back(name).unwrap();
                }
            }
            Err(bellhop_sync::Error::Cancelled) => {
                device.account = None;
                let bellhop = open(&device.config, &device.network, &device.secret);
                device.account = bellhop.account().unwrap();
            }
            Err(bellhop_sync::Error::Call(CallError::Network(_))) => {}
            Err(error) => panic!("{error}"),
        }
        self.tell(format!("{at} syncs: {result:?}"));
    }

    /// No part goes that somebody could still need.
    fn purge(&mut self) {
        // As `purge` does first. It misses a restore when nothing ran since the backup.
        if self.server.notices_a_restore() {
            self.restored = Some(self.day);
            self.tell("the server notices the restore".into());
        }
        let (before, known) = (self.in_store(), self.known());
        let purged = self.server.store.purge();
        self.server.runtime.block_on(purged).unwrap();
        let after = self.in_store();
        for (file, part) in before.difference(&after) {
            let is_over = |since: Option<&u32>, days| since.is_none_or(|it| self.day - it >= days);
            let part = format!("part {part} of {file}");
            assert!(is_over(self.held.get(file), KEEP_DAYS), "{part}: held");
            // The store's clock stands still. So a file that the database does not
            // know looks as old as all days that this test let pass.
            let is_new = known.contains_key(file) && !is_over(self.begun.get(file), UPLOAD_DAYS);
            assert!(!is_new, "{part}: new");
            // The backup did not know it, and a device can still name it.
            let waits = !known.contains_key(file) && !is_over(self.restored.as_ref(), KEEP_DAYS);
            assert!(!waits, "{part}: from after the backup");
            self.purged.insert(file.clone());
        }
        let count = before.len() - after.len();
        self.tell(format!("purge deletes {count} parts"));
    }

    /// Each part in the store, with its file.
    fn in_store(&self) -> BTreeSet<(String, u32)> {
        let names = stored_names(self.server.config.files.as_ref().unwrap());
        let part = |name: String| {
            let mut names = name.split('/').skip(1);
            let file = names.next().unwrap().to_owned();
            (file, names.next().unwrap().parse().unwrap())
        };
        names.into_iter().map(part).collect()
    }

    /// The files that the database knows, with their sizes.
    fn known(&self) -> BTreeMap<String, Padded> {
        let rows = sqlx::query_as("SELECT id, size FROM files").fetch_all(&self.server.pool);
        let rows: Vec<(Vec<u8>, i64)> = self.server.runtime.block_on(rows).unwrap();
        let file = |(id, size): (Vec<u8>, i64)| {
            let size = Padded(size.try_into().unwrap());
            (FileId(id.try_into().unwrap()).to_text(), size)
        };
        rows.into_iter().map(file).collect()
    }

    /// Goes back to the backup, when `purge` cannot have deleted anything that it
    /// needs. The instructions say how old it may be.
    fn restore(&mut self, with_the_command: bool) {
        if self
            .backup
            .is_none_or(|(day, _)| self.day - day >= KEEP_DAYS)
        {
            return;
        }
        self.server.put_back();
        let (day, restored) = self.backup.unwrap();
        self.restored = restored;
        if with_the_command {
            self.server.new_generation();
            self.restored = Some(self.day);
        } else {
            let named = self.named();
            let files = self.begun.keys().filter(|file| !named.contains(*file));
            self.in_danger.extend(files.cloned());
            // The server knows nothing of the records since the backup.
            self.held.retain(|file, _| named.contains(file));
        }
        self.tell(format!("back to day {day}, command {with_the_command}"));
    }

    /// The files that records name.
    fn named(&self) -> BTreeSet<String> {
        let named =
            sqlx::query_scalar("SELECT DISTINCT file_id FROM records WHERE file_id IS NOT NULL");
        let named = named.fetch_all(&self.server.pool);
        let named: Vec<Vec<u8>> = self.server.runtime.block_on(named).unwrap();
        let file = |id: Vec<u8>| FileId(id.try_into().unwrap()).to_text();
        named.into_iter().map(file).collect()
    }

    /// A file that a record names is always there, with each part.
    fn look(&mut self) {
        let (there, known) = (self.in_store(), self.known());
        for file in self.named() {
            for part in 0..known[&file].parts().unwrap() {
                let part = (file.clone(), part);
                let is_there = there.contains(&part) || self.in_danger.contains(&file);
                assert!(is_there, "the store lost {part:?}");
            }
            self.held.insert(file, self.day);
        }
    }

    fn step(&mut self) {
        let at = self.rng.below(self.devices.len());
        let names: Vec<_> = self.devices[at].records().into_keys().collect();
        let name = self.rng.pick(&names);
        match (self.rng.below(100), name) {
            (0..18, _) => self.add(at),
            (18..26, Some(name)) => {
                let mut record = self.devices[at].table.0.get(&name);
                record.about = format!("edit {}", self.story.len()).into_bytes();
                self.devices[at].put(&name, &record);
                self.tell(format!("{at} edits {name}"));
            }
            (26..32, Some(name)) => {
                let device = &mut self.devices[at];
                device.old.push((name.clone(), device.table.0.get(&name)));
                device.table.0.delete(&name);
                self.tell(format!("{at} deletes {name}"));
            }
            // Mostly a file that no record names, and maybe for long.
            (32..38, _) => {
                if let Some((name, record)) = self.rng.pick(&self.devices[at].old) {
                    self.devices[at].put(&name, &record);
                    let file = record.file.id.to_text();
                    self.tell(format!("{at} takes back {file} as {name}"));
                }
            }
            (38..56, _) => self.sync(at, 15),
            (56..61, Some(name)) => {
                let device = &self.devices[at];
                let record = device.table.0.get(&name);
                let result = if device.has(&record) {
                    Ok(())
                } else {
                    let to = device.folder.join("download");
                    let result = device.files().download(&record, &to);
                    if result.is_ok() {
                        fs::rename(to, device.bytes(&record)).unwrap();
                    }
                    result
                };
                assert!(
                    matches!(result, Ok(()) | Err(Error::NotThere)),
                    "{result:?}"
                );
                self.tell(format!("{at} downloads {name}: {result:?}"));
            }
            (61..71, _) => {
                let days = u32::try_from(self.rng.below(20)).unwrap();
                self.pass(1 + days);
            }
            (71..80, _) => self.purge(),
            (80..87, _) => {
                self.server.back_up();
                self.backup = Some((self.day, self.restored));
                self.tell("a backup".into());
            }
            (87..96, _) => {
                let with_the_command = self.rng.chance(60);
                self.restore(with_the_command);
                // The daily run can come before any device.
                if self.rng.chance(40) {
                    self.purge();
                }
            }
            (96.., _) => {
                if let Some((name, record)) = self.devices[at].begun.take() {
                    self.upload(at, name, record);
                }
            }
            _ => {}
        }
    }

    fn pass(&mut self, days: u32) {
        self.day += days;
        self.server.set_clock(self.day);
        self.tell("some days pass".into());
    }

    fn finish(&mut self) {
        // The bytes go to the server first, and then each device hears of them.
        for _ in 0..5 {
            for at in 0..self.devices.len() {
                self.sync(at, 0);
            }
            self.look();
        }
        let end = self.devices[0].records();
        for device in &self.devices[1..] {
            assert!(end == device.records(), "the devices differ");
        }
        let (mut whole, named) = (BTreeSet::new(), self.named());
        for (name, record) in &end {
            let file = record.file.id.to_text();
            let to = self.devices[0].folder.join("end");
            let _ = fs::remove_file(&to);
            match self.devices[0].files().download(record, &to) {
                Ok(()) => whole.extend((0..).zip(&record.parts).map(|(at, _)| (file.clone(), at))),
                // Somebody named a file again that had been free for long, and
                // nobody has its bytes.
                Err(Error::NotThere) => {
                    let somebody = self.devices.iter().any(|device| device.has(record));
                    // The server does not ask for the bytes when it believes an old
                    // list, in which the file is whole. Else a device brings it back.
                    let believes = self.in_danger.contains(&file) && named.contains(&file);
                    let somebody = somebody && !believes;
                    assert!(!somebody, "{name}: a device has {file}, and the server not");
                    assert!(self.purged.contains(&file), "{name}: nobody deleted {file}");
                }
                Err(error) => panic!("{name}: {error}"),
            }
        }
        for _ in 0..2 {
            self.pass(KEEP_DAYS + 1);
            self.purge();
        }
        self.look();
        assert_eq!(self.in_store(), whole, "the store has something else");
    }
}

/// Returns whether there is a database and a store for it.
fn run(seed: u64) -> bool {
    let Some(mut run) = Run::new(seed) else {
        return false;
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..STEPS {
            run.step();
            run.look();
        }
        run.finish();
    }));
    if let Err(panic) = result {
        if std::env::var("BELLHOP_SEED").is_ok() {
            eprintln!("{}", run.story.join("\n"));
        }
        eprintln!("seed {seed} failed. Replay it with BELLHOP_SEED={seed}");
        std::panic::resume_unwind(panic);
    }
    true
}

#[test]
fn no_order_of_events_loses_a_file_or_leaves_one_behind() {
    let number = |name: &str| {
        let value = std::env::var(name).ok()?;
        Some(value.parse::<u64>().expect("a number"))
    };
    if let Some(seed) = number("BELLHOP_SEED") {
        run(seed);
        return;
    }
    let first = number("BELLHOP_FIRST_SEED").unwrap_or(0);
    let end = first + number("BELLHOP_SEEDS").unwrap_or(10);
    let next = AtomicU64::new(first);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let seed = next.fetch_add(1, Ordering::Relaxed)
                    && seed < end
                    && run(seed)
                {}
            });
        }
    });
}
