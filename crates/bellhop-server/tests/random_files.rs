//! Devices that add, change and delete files in random order, while the server
//! purges, goes back to a backup, and days pass. With the real server, Postgres
//! and a store.
//!
//! `BELLHOP_SEEDS=500` runs more seeds, and `BELLHOP_SEED=17` one of them.

mod common;
#[path = "../../bellhop-sync/tests/files/mod.rs"]
mod files;
#[path = "../../bellhop-sync/tests/common/rng.rs"]
mod rng;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bellhop_protocol::file::{FileRecord, PART, Padded};
use bellhop_protocol::ids::FileId;
use bellhop_sync::internal::{CallError, Cause, Client, FileError as Error, Files};
use bellhop_sync::{Bellhop, BoxError, CancelToken, Config, MemorySecretStore, Transport, http};
use common::{Postgres, Server as _, stored_names};
use files::{InOneCall, Table, answers};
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
    client: Client,
    server: String,
    calls: Mutex<VecDeque<Fault>>,
    parts: Mutex<VecDeque<Fault>>,
}

fn open(config: &Config, network: &Arc<Network>, secret: &MemorySecretStore) -> Bellhop {
    Bellhop::open_with(config.clone(), network.clone(), secret.clone()).unwrap()
}

fn is_network(error: &bellhop_sync::Error) -> bool {
    matches!(error.cause(), Cause::Call(CallError::Network(_)))
}

fn next(faults: &Mutex<VecDeque<Fault>>) -> Fault {
    faults.lock().unwrap().pop_front().unwrap_or(Fault::None)
}

impl Transport for Network {
    fn send(
        &self,
        request: http::Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<http::Response<Box<dyn Read + Send>>, BoxError> {
        let is_call = request.uri().to_string().starts_with(&self.server);
        let fault = next(if is_call { &self.calls } else { &self.parts });
        if fault == Fault::LostRequest {
            return Err(LOST.into());
        }
        let send = || {
            let (head, mut body) = self.client.send(request.clone(), timeout)?.into_parts();
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes)?;
            let body: Box<dyn Read + Send> = Box::new(Cursor::new(bytes));
            Ok::<_, BoxError>(http::Response::from_parts(head, body))
        };
        let mut answer = send();
        // The store itself can be in trouble for a moment, or too slow on a slow computer. When
        // it stays so, the test fails.
        for tries in 1..5 {
            if is_call || (answer.as_ref()).is_ok_and(|it| !it.status().is_server_error()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200) * tries);
            answer = send();
        }
        let answer = answer?;
        (fault == Fault::None)
            .then_some(answer)
            .ok_or_else(|| LOST.into())
    }

    fn accepts(&self, server: &str) -> bool {
        self.client.accepts(server)
    }
}

struct Device {
    bellhop: Bellhop,
    config: Config,
    secret: MemorySecretStore,
    network: Arc<Network>,
    table: Table,
    folder: PathBuf,
    /// An upload that broke off, for a record that is not in the table yet.
    begun: Option<(String, FileRecord)>,
    /// What the user deleted or replaced, and can take back.
    old: Vec<(String, FileRecord)>,
    cancel: CancelToken,
}

impl Device {
    fn files(&self) -> Files<'_> {
        Files::new(&self.bellhop, &self.cancel).unwrap()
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
        let record = self.files().prepare(content, &copy);
        let record = record.unwrap();
        fs::rename(copy, self.bytes(&record)).unwrap();
        record
    }

    fn records(&self) -> BTreeMap<String, FileRecord> {
        let rows = self.table.0.lock().unwrap();
        let decode =
            |(name, row): (&String, &Vec<u8>)| (name.clone(), FileRecord::decode(row).unwrap());
        rows.iter().map(decode).collect()
    }

    fn put(&self, name: &str, record: &FileRecord) {
        self.table.put(name, record);
    }

    /// What an app does for a record whose file the server does not have. An older try can have stopped
    /// for good. Then the bytes get a record of their own.
    fn give_back(&self, name: &str) -> Result<(), Error> {
        let Some(record) = self.records().remove(name) else {
            return Ok(());
        };
        let bytes = self.bytes(&record);
        // Without them, the sync has asked for it, when the store has all of it.
        if !self.has(&record) {
            return Ok(());
        }
        match self.files().upload(&record, &bytes) {
            Err(Error::StartAgain) => {
                let new = self.prepare(&bytes);
                self.files().upload(&new, &self.bytes(&new))?;
                self.put(name, &new);
                Ok(())
            }
            result => result,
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
        let mut words = None;
        let mut devices = Vec::new();
        for name in &["a", "b", "c"][..2 + rng.below(2)] {
            let folder = home.path().join(name);
            fs::create_dir(&folder).unwrap();
            let mut config = Config::new(&folder);
            config.device_name = (*name).into();
            config.max_record_bytes = 20_000;
            (config.delete_pause_count, config.delete_pause_percent) = (1000, 100);
            let network = Arc::new(Network {
                client: Client::new(),
                server: server.url.clone(),
                calls: Mutex::default(),
                parts: Mutex::default(),
            });
            let secret = MemorySecretStore::default();
            let bellhop = open(&config, &network, &secret);
            let cancel = CancelToken::new();
            if devices.is_empty() {
                let new = bellhop.prepare_first_recovery_words().unwrap();
                (bellhop.create_account(&server.url, &server.invite(), &answers(&new), &cancel))
                    .unwrap();
                words = Some(new.words().clone());
            } else {
                let recovery = bellhop
                    .start_recovery(&server.url, words.as_ref().unwrap(), &cancel)
                    .unwrap();
                let all: Vec<_> = recovery.devices().iter().map(|it| it.id).collect();
                recovery.finish_keeping(&all, &cancel).unwrap();
            }
            devices.push(Device {
                bellhop,
                config,
                secret,
                network,
                table: Table::default(),
                folder,
                begun: None,
                old: Vec::new(),
                cancel,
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
            Err(Error::FileStore(text)) if text.to_string() == LOST => {
                device.begun = Some((name.clone(), record.clone()));
            }
            Err(Error::Sync(error)) if is_network(error) => {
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
        let result = device.bellhop.sync_if_on(&[&device.table], &cancel);
        device.network.calls.lock().unwrap().clear();
        match &result {
            Ok(None) => panic!("no account"),
            Ok(Some(report)) => {
                for it in &report.failed {
                    // Its question about the store can be lost too.
                    assert!(it.is_lost_file() || it.reason.ends_with(LOST), "{it:?}");
                    device.give_back(&it.record.name).unwrap();
                }
            }
            Err(error) if matches!(error.cause(), Cause::Cancelled) => {
                device.bellhop = open(&device.config, &device.network, &device.secret);
            }
            Err(error) if is_network(error) => {}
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
            let size = Padded::of(size.try_into().unwrap());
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
                // No part goes up again, so the server must never see the file without a name.
                let new = format!("n{}", self.rng.below(4));
                let device = &mut self.devices[at];
                if let Some(old) = device.records().remove(&new) {
                    device.old.push((new.clone(), old));
                }
                let record = device.table.get(&name);
                device.table.delete(&name);
                device.put(&new, &record);
                self.tell(format!("{at} moves {name} to {new}"));
            }
            (26..32, Some(name)) => {
                let device = &mut self.devices[at];
                device.old.push((name.clone(), device.table.get(&name)));
                device.table.delete(&name);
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
                let record = device.table.get(&name);
                let result = if device.has(&record) {
                    Ok(())
                } else {
                    let to = device.folder.join("download");
                    let _ = fs::remove_file(&to);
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
            // Parts get lost on the way down too, and then the user tries again.
            let parts = self.faults(30);
            *self.devices[0].network.parts.lock().unwrap() = parts;
            let download = || self.devices[0].files().download(record, &to);
            let is_lost = |it: &Result<_, _>| matches!(it, Err(Error::FileStore(text)) if text.to_string() == LOST);
            match std::iter::repeat_with(download)
                .find(|it| !is_lost(it))
                .unwrap()
            {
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
