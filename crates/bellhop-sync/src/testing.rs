//! A server in memory, with the same rules as the real one, for the tests of your app.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Cursor, Read};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bellhop_protocol::accept::{Admission, Quota, Stored, Usage, admit, check, decide};
use bellhop_protocol::file::Padded;
use bellhop_protocol::ids::{
    AccountId, Bytes, CollectionId, DeviceId, FileId, Generation, PairingId, PartHash, RecordId,
    RowHash, RowsSum, Token, TokenHash,
};
use bellhop_protocol::keys::Keys;
use bellhop_protocol::wire::{
    Answer, Bundle, Call, Changes, DeviceState, ErrorBody, FileCall, FinishPairing, LastBatch,
    Limits, NewAccount, NewDevice, OpenedPairing, PairingState, ROW, RaiseEpoch, Refusal, Row,
    Version, WriteBatch, WriteResult,
};
use http::{Request, Response};
use serde::Serialize;

use crate::account::Account;
use crate::bellhop::Bellhop;
use crate::error::Error;
use crate::folder::SyncedFolder;
use crate::store::BoxError;
use crate::transport::{CallError, Transport, Way};
use crate::words::RecoveryWords;

/// The disk as [`FolderStore`](crate::FolderStore) sees it, where something can happen before
/// each call.
#[doc(hidden)]
pub mod fs {
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::time::Duration;

    pub use std::fs::*;

    type Happens = Box<dyn FnOnce() + Send>;

    thread_local! {
        static NEXT: RefCell<Vec<Option<Happens>>> = RefCell::default();
        static REST: Cell<Option<Duration>> = const { Cell::new(None) };
        static FAILS: Cell<bool> = const { Cell::new(false) };
        static IS_SIMPLE: Cell<bool> = const { Cell::new(false) };
        static IN_USE: Cell<Option<&'static str>> = const { Cell::new(None) };
    }

    /// On this thread, a file is old enough to be read after this time.
    pub fn set_rest(rest: Duration) {
        REST.set(Some(rest));
    }

    pub(crate) fn rest() -> Option<Duration> {
        REST.get()
    }

    /// The next look at a file on this thread gets an error of the disk.
    pub fn fail() {
        FAILS.set(true);
    }

    /// The next "rename" or "remove_file" on this thread is refused, as on Windows for a file that
    /// a program has open.
    pub fn refuse(call: &'static str) {
        IN_USE.set(Some(call));
    }

    fn in_use(call: &str) -> std::io::Result<()> {
        if IN_USE.get() == Some(call) {
            IN_USE.set(None);
            return Err(std::io::ErrorKind::ResourceBusy.into());
        }
        Ok(())
    }

    /// On this thread, a drive cannot rename without replacing, such as an exFAT stick.
    pub fn set_simple(is_simple: bool) {
        IS_SIMPLE.set(is_simple);
    }

    /// Only where such a rename exists.
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    pub(crate) fn exclusive() -> std::io::Result<()> {
        match IS_SIMPLE.get() {
            true => Err(rustix::io::Errno::NOTSUP.into()),
            false => Ok(()),
        }
    }

    /// What happens before each of the next calls on this thread. An older plan ends.
    pub fn plan(next: Vec<Option<Happens>>) {
        NEXT.set(next);
    }

    fn call() {
        let happens = NEXT.with_borrow_mut(|next| (!next.is_empty()).then(|| next.remove(0)));
        if let Some(happens) = happens.flatten() {
            happens();
        }
    }

    pub fn metadata(path: impl AsRef<Path>) -> std::io::Result<Metadata> {
        call();
        std::fs::metadata(path)
    }

    pub fn symlink_metadata(path: impl AsRef<Path>) -> std::io::Result<Metadata> {
        call();
        if FAILS.take() {
            return Err(std::io::Error::other("the disk is slow"));
        }
        std::fs::symlink_metadata(path)
    }

    pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> std::io::Result<()> {
        call();
        in_use("rename")?;
        std::fs::rename(from, to)
    }

    pub fn remove_file(path: impl AsRef<Path>) -> std::io::Result<()> {
        call();
        in_use("remove_file")?;
        std::fs::remove_file(path)
    }
}

/// What the examples in the documentation have around them.
#[doc(hidden)]
pub mod example {
    use std::path::{Component, Path, PathBuf};
    use std::time::Duration;
    use std::{fs, io};

    use bellhop_protocol::keys::ContentHash;

    use super::MemoryServer;
    use crate::{
        ApplyOutcome, BackupDir, Bellhop, BoxError, CancelToken, Config, Conflict, FolderStore,
        FoundFile, MemorySecretStore, MergeOutcome, OldFile, PendingRecoveryWords, SecretStore,
        SyncedFolder, WaitingFile,
    };

    /// It has nothing and keeps nothing, for an example that makes no account.
    pub struct YourKeychain;

    impl SecretStore for YourKeychain {
        fn load(&self) -> Result<Option<Vec<u8>>, BoxError> {
            Ok(None)
        }

        fn save(&self, _: &[u8]) -> Result<(), BoxError> {
            Ok(())
        }

        fn delete(&self) -> Result<(), BoxError> {
            Ok(())
        }
    }

    /// A device without an account, with its data in this folder.
    pub fn new_device(server: &MemoryServer, data: &Path) -> Bellhop {
        let keychain = MemorySecretStore::default();
        Bellhop::open_with(Config::new(data), server.clone(), keychain).unwrap()
    }

    /// A user who has written the words down.
    pub fn three_words(words: &PendingRecoveryWords) -> [String; 3] {
        let text = words.words().to_text();
        let word = |at: usize| text.split(' ').nth(at - 1).unwrap().to_owned();
        words.asked().map(word)
    }

    /// A device with a new account, and its recovery words.
    pub fn first_device(server: &MemoryServer, data: &Path) -> (Bellhop, String) {
        let device = new_device(server, data);
        let words = device.prepare_first_recovery_words().unwrap();
        let (invite, cancel) = (server.invite(), CancelToken::new());
        let typed = three_words(&words);
        let made = device.create_account(server.address(), &invite, &typed, &cancel);
        made.unwrap();
        (device, words.words().to_text().to_string())
    }

    /// One more device in the account of another one.
    pub fn next_device(first: &Bellhop, server: &MemoryServer, data: &Path) -> Bellhop {
        let (device, cancel) = (new_device(server, data), CancelToken::new());
        let pairing = first.start_pairing(&cancel).unwrap();
        device.join_account(&pairing.code()).unwrap();
        device.poll_setup(&cancel).unwrap();
        pairing.wait(&cancel).unwrap().confirm(&cancel).unwrap();
        while !device.is_on() {
            device.poll_setup(&cancel).unwrap();
        }
        device
    }

    /// A phone whose account has the video `beach.mov`, and the phone's folder without it.
    pub fn video_on_the_server(
        server: &MemoryServer,
        data: &Path,
    ) -> (Bellhop, SyncedFolder<YourFiles>) {
        let (laptop, _) = first_device(server, &data.join("laptop"));
        let phone = next_device(&laptop, server, &data.join("phone"));
        let videos = data.join("videos");
        let from = laptop.synced_folder("photos", YourFiles::new(&videos));
        fs::write(videos.join("beach.mov"), "sun, sand and sea").unwrap();
        let photos = phone.synced_folder("photos", YourFiles::new(&data.join("photos")));
        let (from, photos, cancel) = (from.unwrap(), photos.unwrap(), CancelToken::new());
        laptop.sync_if_on(&[&from], &cancel).unwrap();
        phone.sync_if_on(&[&photos], &cancel).unwrap();
        (phone, photos)
    }

    /// The files of a folder. A video is a large file, which comes only when somebody asks for it.
    pub struct YourFiles {
        pub folder: PathBuf,
        pub backups: BackupDir,
    }

    impl YourFiles {
        /// The backups are beside the folder.
        pub fn new(folder: &Path) -> Self {
            fs::create_dir_all(folder).unwrap();
            // The files of an example have no time to rest.
            super::fs::set_rest(Duration::ZERO);
            Self {
                folder: folder.into(),
                backups: BackupDir::new(folder.with_extension("old"), Duration::MAX, 0),
            }
        }

        fn place(&self, name: &str) -> Result<PathBuf, BoxError> {
            let is_safe = |part| matches!(part, Component::Normal(_));
            if !Path::new(name).components().all(is_safe) {
                return Err("this name leads out of the folder".into());
            }
            Ok(self.folder.join(name))
        }

        fn has(&self, name: &str, expected: Option<ContentHash>) -> Result<bool, BoxError> {
            let now = self.read(name)?;
            Ok(now.map(|it| ContentHash::of(&it)) == expected)
        }
    }

    impl FolderStore for YourFiles {
        fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
            let (mut found, mut folders) = (Vec::new(), vec![self.folder.clone()]);
            while let Some(folder) = folders.pop() {
                for entry in fs::read_dir(folder)? {
                    let path = entry?.path();
                    if path.is_dir() {
                        folders.push(path);
                        continue;
                    }
                    // The same name on all devices, also on Windows.
                    let parts = path.strip_prefix(&self.folder)?.iter();
                    let parts: Option<Vec<_>> = parts.map(|it| it.to_str()).collect();
                    let name = parts.ok_or("not Unicode")?.join("/");
                    let mut file = FoundFile::new(name, &path);
                    file.large = path.extension().is_some_and(|it| it == "mov");
                    found.push(file);
                }
            }
            Ok(found)
        }

        fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
            match fs::read(self.place(name)?) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                content => Ok(Some(content?)),
            }
        }

        fn back_up(&self, old: &OldFile<'_>) -> Result<(), BoxError> {
            self.backups.save(old)
        }

        fn apply_write(
            &self,
            name: &str,
            content: &[u8],
            expected: Option<ContentHash>,
        ) -> Result<ApplyOutcome, BoxError> {
            if !self.has(name, expected)? {
                return Ok(ApplyOutcome::ChangedLocally);
            }
            let place = self.place(name)?;
            fs::create_dir_all(place.parent().ok_or("no folder")?)?;
            fs::write(place, content)?;
            Ok(ApplyOutcome::Applied)
        }

        fn apply_delete(
            &self,
            name: &str,
            expected: ContentHash,
        ) -> Result<ApplyOutcome, BoxError> {
            if !self.has(name, Some(expected))? {
                return Ok(ApplyOutcome::ChangedLocally);
            }
            fs::remove_file(self.place(name)?)?;
            Ok(ApplyOutcome::Applied)
        }

        fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
            Ok(conflict.keep_both_suffixed())
        }

        fn path_of(&self, name: &str) -> Result<PathBuf, BoxError> {
            self.place(name)
        }

        fn auto_download(&self, _: &WaitingFile) -> bool {
            false
        }
    }
}

/// As if each file of this folder that is away now had been away for that much longer.
#[doc(hidden)]
pub fn time_passes<F>(files: &SyncedFolder<F>, time: Duration) {
    for since in lock(&files.0.missing).values_mut() {
        *since = since.checked_sub(time).expect("the system runs longer");
    }
}

#[derive(Clone, Debug, Default)]
struct AccountData {
    usage: Usage,
    rows: BTreeMap<(CollectionId, RecordId), Row>,
    files: BTreeMap<FileId, File>,
}

#[derive(Clone, Debug)]
struct File {
    size: Padded,
    created: u64,
    finished: bool,
}

/// The parts in the store. A restore of the database does not change them.
#[doc(hidden)]
pub type Parts = BTreeMap<(AccountId, FileId, u32), Vec<u8>>;

/// What a link is for. An upload fits one content of one length.
#[derive(Clone, Copy, Debug)]
struct Link {
    object: (AccountId, FileId, u32),
    upload: Option<(usize, PartHash)>,
    ends: u64,
}

#[derive(Clone, Debug)]
struct Device {
    id: DeviceId,
    account: AccountId,
    /// Whether it stands for the recovery words.
    words: bool,
    last_batch: Option<LastBatch>,
    bundle: Bundle,
    /// In days since 1970, with a clock that starts there.
    last_synced: Option<u32>,
}

#[derive(Clone, Debug)]
struct Pairing {
    account: AccountId,
    ends: u64,
    state: PairingState,
    /// The device that it let in. Then it does not end by time.
    device: Option<DeviceId>,
}

/// Everything that the server stores, for a restore to an earlier point.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct Database {
    generation: Generation,
    accounts: BTreeMap<AccountId, AccountData>,
    devices: HashMap<TokenHash, Device>,
    pairings: HashMap<PairingId, Pairing>,
    invites: HashSet<String>,
}

/// What the server allows.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct MemoryLimits {
    pub request: Limits,
    pub quota: Quota,
    pub page_rows: usize,
    pub page_bytes: u64,
    pub account_devices: usize,
    pub pairing_seconds: u64,
    /// The largest file, or nothing for a server that takes none.
    pub file_bytes: Option<u64>,
}

/// An unfinished file gets no more upload links after this many seconds.
#[doc(hidden)]
pub const UPLOAD_SECONDS: u64 = 7 * 86_400;

/// A link works for this many seconds.
#[doc(hidden)]
pub const LINK_SECONDS: u64 = 86_400;

impl Default for MemoryLimits {
    fn default() -> Self {
        Self {
            request: Limits {
                batch_writes: 100,
                batch_bytes: 4 << 20,
                record_bytes: 1 << 20,
            },
            quota: Quota {
                records: 100_000,
                bytes: 1 << 30,
            },
            page_rows: 100,
            page_bytes: 8_000_000,
            account_devices: 20,
            pairing_seconds: 300,
            file_bytes: Some(1 << 30),
        }
    }
}

/// [`Bellhop::create_account`] with keys that the test chooses, so that it can find a
/// record at the server.
#[doc(hidden)]
pub fn create_with_keys(
    bellhop: &Bellhop,
    server: &str,
    invite: &str,
    words: &RecoveryWords,
    keys: Keys,
) -> Result<(), Error> {
    Ok(bellhop.create_with(bellhop.asked(), server, invite, words, keys)?)
}

/// The account that this device has now, so that a test can ask the server itself.
#[doc(hidden)]
#[must_use]
pub fn account(bellhop: &Bellhop) -> Arc<Account> {
    bellhop.on().unwrap()
}

/// What a restore must not undo.
#[derive(Debug, Default)]
struct Log {
    devices: HashSet<(AccountId, TokenHash)>,
    accounts: HashSet<AccountId>,
    /// The newest key epoch, and the recovery words with its key.
    epochs: HashMap<AccountId, (u32, Vec<(TokenHash, Device)>)>,
}

/// A whole server in memory. A clone is the same one. It is a [`Transport`], so a test gives a
/// clone of it to [`Bellhop::open_with`], or wraps it to lose answers.
#[derive(Clone, Debug)]
pub struct MemoryServer(Arc<Server>);

#[derive(Debug)]
struct Server {
    database: Mutex<Database>,
    log: Mutex<Log>,
    clock: Mutex<u64>,
    files: Mutex<HashSet<FileId>>,
    store: Mutex<Parts>,
    links: Mutex<HashMap<String, Link>>,
    limits: MemoryLimits,
}

impl Default for MemoryServer {
    fn default() -> Self {
        Self::with_limits(MemoryLimits::default())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MemoryServer {
    /// An empty server, with limits like those of a real one. Make one for each test.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The address for [`Bellhop::create_account`] and [`Bellhop::start_recovery`].
    #[must_use]
    pub fn address(&self) -> &str {
        "https://sync.example"
    }

    /// Lets time pass for the server, such as until a pairing code is over.
    pub fn advance_clock(&self, time: Duration) {
        *lock(&self.0.clock) += time.as_secs();
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_limits(limits: MemoryLimits) -> Self {
        Self(Arc::new(Server {
            database: Mutex::new(Database {
                generation: Generation::random(),
                accounts: BTreeMap::new(),
                devices: HashMap::new(),
                pairings: HashMap::new(),
                invites: HashSet::new(),
            }),
            log: Mutex::default(),
            clock: Mutex::default(),
            files: Mutex::default(),
            store: Mutex::default(),
            links: Mutex::default(),
            limits,
        }))
    }

    /// A code that makes one account.
    #[must_use]
    pub fn invite(&self) -> String {
        let code = PairingId::random().to_text();
        lock(&self.0.database).invites.insert(code.clone());
        code
    }

    /// The server says that it has these files, without any bytes.
    #[doc(hidden)]
    pub fn set_files(&self, files: &[FileId]) {
        *lock(&self.0.files) = files.iter().copied().collect();
    }

    /// Lets a test look into the store, change parts and lose them.
    #[doc(hidden)]
    pub fn store<T>(&self, look: impl FnOnce(&mut Parts) -> T) -> T {
        look(&mut lock(&self.0.store))
    }

    /// The file of each record that has one.
    #[doc(hidden)]
    #[must_use]
    pub fn named(&self) -> Vec<FileId> {
        let database = lock(&self.0.database);
        let rows = (database.accounts.values()).flat_map(|it| it.rows.values());
        rows.filter_map(|row| row.file_id).collect()
    }

    /// What `bellhop-server purge` does, for files that no record has named for long.
    #[doc(hidden)]
    pub fn purge(&self) {
        let mut database = lock(&self.0.database);
        let mut store = lock(&self.0.store);
        for (id, account) in &mut database.accounts {
            let named: HashSet<_> = account.rows.values().filter_map(|it| it.file_id).collect();
            account.files.retain(|file, _| named.contains(file));
            store.retain(|at, _| at.0 != *id || named.contains(&at.1));
        }
    }

    /// What the store does with an upload. Returns whether it took the part.
    #[doc(hidden)]
    pub fn put(&self, link: &str, part: &[u8]) -> bool {
        let Some(link) = self.link(link) else {
            return false;
        };
        let fits = link.upload == Some((part.len(), PartHash::of(part)));
        let mut store = lock(&self.0.store);
        let new = fits && !store.contains_key(&link.object);
        if new {
            store.insert(link.object, part.to_vec());
        }
        new
    }

    fn link(&self, link: &str) -> Option<Link> {
        let now = *lock(&self.0.clock);
        let link = lock(&self.0.links).get(link).copied();
        link.filter(|link| now < link.ends)
    }

    /// What the store has behind a link for a download.
    #[doc(hidden)]
    #[must_use]
    pub fn get(&self, link: &str) -> Option<Vec<u8>> {
        let link = self.link(link)?;
        let part = lock(&self.0.store).get(&link.object).cloned();
        part.filter(|_| link.upload.is_none())
    }

    #[doc(hidden)]
    #[must_use]
    pub fn backup(&self) -> Database {
        lock(&self.0.database).clone()
    }

    /// Goes back to a backup, as `bellhop-server restored` finishes it.
    #[doc(hidden)]
    pub fn restore(&self, backup: Database) {
        // In the order of a call, or the two could wait for each other.
        let mut current = lock(&self.0.database);
        let log = lock(&self.0.log);
        let mut database = Database {
            generation: Generation::random(),
            ..backup
        };
        let gone = &log.accounts;
        database.accounts.retain(|id, _| !gone.contains(id));
        database.devices.retain(|token, device| {
            !log.devices.contains(&(device.account, *token)) && !gone.contains(&device.account)
        });
        for (id, account) in &mut database.accounts {
            if let Some((epoch, words)) = log.epochs.get(id) {
                account.usage.key_epoch = account.usage.key_epoch.max(*epoch);
                database.devices.extend(words.iter().cloned());
            }
        }
        *current = database;
    }

    /// Goes back to a backup without the command that has to follow.
    #[doc(hidden)]
    pub fn restore_and_forget_the_command(&self, backup: Database) {
        *lock(&self.0.database) = backup;
    }

    #[doc(hidden)]
    #[must_use]
    pub fn generation(&self) -> Generation {
        lock(&self.0.database).generation
    }

    /// The number of the newest keys of an account.
    #[doc(hidden)]
    #[must_use]
    pub fn key_epoch(&self, account: AccountId) -> u32 {
        lock(&self.0.database).accounts[&account].usage.key_epoch
    }

    /// Every row of an account.
    #[doc(hidden)]
    #[must_use]
    pub fn rows(&self, account: AccountId) -> Vec<Row> {
        let database = lock(&self.0.database);
        database
            .accounts
            .get(&account)
            .map(|account| account.rows.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Lets a test play a hostile server.
    #[doc(hidden)]
    pub fn tamper(&self, account: AccountId, change: impl FnOnce(&mut Vec<Row>)) {
        let mut database = lock(&self.0.database);
        let Some(account) = database.accounts.get_mut(&account) else {
            return;
        };
        let mut rows: Vec<Row> = std::mem::take(&mut account.rows).into_values().collect();
        change(&mut rows);
        account.usage.counter = rows
            .iter()
            .map(|row| row.seq)
            .fold(account.usage.counter, u64::max);
        account.usage.rows = RowsSum::default();
        for row in &rows {
            account.usage.rows.toggle(Version {
                seq: row.seq,
                write_id: row.write_id,
            });
        }
        account.rows = rows
            .into_iter()
            .map(|row| ((row.collection, row.record), row))
            .collect();
    }

    /// Whether these bytes are anywhere in the database.
    #[doc(hidden)]
    #[must_use]
    pub fn holds(&self, bytes: &[u8]) -> bool {
        let database = lock(&self.0.database);
        let in_rows = database
            .accounts
            .values()
            .flat_map(|account| account.rows.values())
            .any(|row| row.ciphertext.0 == bytes);
        // The base64 of the JSON would hide the bytes in the other parts.
        let text = serde_json::to_string(&Bytes(bytes.to_vec())).unwrap_or_default();
        let batches: Vec<_> = database
            .devices
            .values()
            .map(|device| &device.last_batch)
            .collect();
        in_rows
            || serde_json::to_string(&batches).is_ok_and(|all| all.contains(text.trim_matches('"')))
    }

    fn answer(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, Refusal> {
        call.check_message(self.0.limits.request.record_bytes)?;
        let mut database = lock(&self.0.database);
        let now = *lock(&self.0.clock);
        let generation = database.generation;
        let Database {
            pairings, devices, ..
        } = &mut *database;
        pairings.retain(|_, pairing| match pairing.device {
            Some(id) => devices
                .values()
                .any(|device| (device.account, device.id) == (pairing.account, id)),
            None => pairing.ends > now,
        });
        let open = |value| json(generation, 0, value);
        match call {
            Call::File(_) if self.0.limits.file_bytes.is_none() => return Err(Refusal::BadRequest),
            Call::File(call) => call.check()?,
            Call::CreateAccount(new) => return self.create(&mut database, new).and_then(open),
            Call::ReadPairing(id) => {
                let pairing = database.pairings.get(id).ok_or(Refusal::PairingClosed)?;
                return json(generation, 0, &pairing.state);
            }
            Call::JoinPairing(id, message) => {
                let pairing = database.pairings.get_mut(id);
                let state = &mut pairing.ok_or(Refusal::PairingClosed)?.state;
                put(&mut state.join, message)?;
                return open(());
            }
            _ => {}
        }

        let hash = token.ok_or(Refusal::Unauthorized)?.hash();
        let Database {
            accounts,
            devices,
            pairings,
            ..
        } = &mut *database;
        let device = devices.get_mut(&hash).ok_or(Refusal::Unauthorized)?;
        let (id, account_id) = (device.id, device.account);
        // It has saved its keys.
        pairings.retain(|_, it| (it.account, it.device) != (account_id, Some(id)));
        let most_devices = self.0.limits.account_devices * (1 + usize::from(device.words));
        let account = accounts.get_mut(&account_id).ok_or(Refusal::Unauthorized)?;
        let epoch = account.usage.key_epoch;
        let mine = |id: &PairingId, pairings: &HashMap<PairingId, Pairing>| match pairings.get(id) {
            Some(pairing) if pairing.account == account_id => Ok(pairing.clone()),
            _ => Err(Refusal::PairingClosed),
        };
        match call {
            Call::DeviceState => {
                let mut state = DeviceState {
                    device: id,
                    last_batch: device.last_batch.clone(),
                    limits: self.0.limits.request,
                    bundle: device.bundle.clone(),
                    last_synced: BTreeMap::new(),
                    lost_files: (account.rows.values().filter_map(|row| row.file_id))
                        .filter(|file| account.files.get(file).is_none_or(|it| !it.finished))
                        .filter(|file| !lock(&self.0.files).contains(file))
                        .collect(),
                };
                let all = devices.values();
                state.last_synced = all
                    .filter(|device| device.account == account_id)
                    .filter_map(|device| Some((device.id, device.last_synced?)))
                    .collect();
                json(generation, epoch, state)
            }
            Call::Changes { after, bytes } => {
                if !device.words {
                    device.last_synced = u32::try_from(now / 86_400).ok();
                }
                let mut rows: Vec<Row> = account
                    .rows
                    .values()
                    .filter(|row| row.seq > *after)
                    .cloned()
                    .collect();
                rows.sort_by_key(|row| row.seq);
                let (found, mut reads, mut sends) = (rows.len(), 0, 0);
                let mut fits = 0;
                for row in rows.iter_mut().take(self.0.limits.page_rows) {
                    let size = row.ciphertext.0.len() as u64 + ROW;
                    let is_left_out = size > *bytes;
                    reads += size;
                    sends += if is_left_out { ROW } else { size };
                    if fits > 0 && (reads > self.0.limits.page_bytes || sends > *bytes) {
                        break;
                    }
                    if is_left_out {
                        row.left_out = Some(RowHash::of(row.key_epoch, &row.ciphertext));
                        row.ciphertext = Bytes(Vec::new());
                    }
                    fits += 1;
                }
                let more = found > fits;
                rows.truncate(fits);
                let changes = Changes {
                    next: rows.last().map_or(*after, |row| row.seq),
                    rows,
                    more,
                    sum: account.usage.rows,
                };
                json(generation, epoch, changes)
            }
            Call::Write(batch) => {
                let results = self.write(generation, account, device, batch)?;
                json(generation, epoch, results)
            }
            Call::Devices => {
                let all = devices
                    .values()
                    .filter(|device| device.account == account_id);
                let mut ids: Vec<_> = all.map(|device| device.id).collect();
                ids.sort();
                json(generation, epoch, ids)
            }
            Call::RaiseEpoch(raise) => {
                self.raise(
                    devices,
                    account_id,
                    &mut account.usage,
                    id,
                    most_devices,
                    raise,
                )?;
                json(generation, raise.to, ())
            }
            Call::DeleteAccount => {
                lock(&self.0.log).accounts.insert(account_id);
                accounts.remove(&account_id);
                devices.retain(|_, device| device.account != account_id);
                pairings.retain(|_, pairing| pairing.account != account_id);
                json(generation, epoch, ())
            }
            Call::OpenPairing => {
                pairings.retain(|_, it| it.account != account_id || it.state.finish.is_some());
                let opened = OpenedPairing {
                    id: PairingId::random(),
                    seconds: self.0.limits.pairing_seconds,
                };
                pairings.insert(
                    opened.id,
                    Pairing {
                        account: account_id,
                        ends: now + opened.seconds,
                        state: PairingState::default(),
                        device: None,
                    },
                );
                json(generation, epoch, opened)
            }
            Call::AnswerPairing(id, message) => {
                let mut pairing = mine(id, pairings)?;
                let result = if pairing.state.join.is_some() {
                    put(&mut pairing.state.answer, message)
                } else {
                    Err(Refusal::PairingClosed)
                };
                pairings.insert(*id, pairing);
                result?;
                json(generation, epoch, ())
            }
            Call::FinishPairing(at, FinishPairing { raise, message }) => {
                let mut pairing = mine(at, pairings)?;
                let new = raise.add.as_ref().ok_or(Refusal::BadRequest)?;
                if pairing.state.answer.is_none() || pairing.state.finish.is_some() {
                    return Err(Refusal::PairingClosed);
                }
                self.raise(
                    devices,
                    account_id,
                    &mut account.usage,
                    id,
                    most_devices,
                    raise,
                )?;
                pairing.state.finish = Some(message.clone());
                pairing.device = Some(new.id);
                pairings.insert(*at, pairing);
                json(generation, raise.to, ())
            }
            Call::File(call) => match call {
                FileCall::Reserve { file, size } => {
                    let missing = self.reserve(account_id, account, *file, *size, now)?;
                    json(generation, epoch, missing)
                }
                FileCall::IsWhole { file, size } => {
                    let there = self.there(account_id, *file);
                    json(generation, epoch, size.is_whole(&there))
                }
                FileCall::Finish { file } => {
                    let known = account.files.get_mut(file).ok_or(Refusal::NoFile)?;
                    let there = self.there(account_id, *file);
                    if !known.finished && !known.size.missing(&there).is_empty() {
                        return Err(Refusal::Unfinished);
                    }
                    known.finished = true;
                    json(generation, epoch, ())
                }
                _ => json(
                    generation,
                    epoch,
                    self.links(account_id, account, call, now)?,
                ),
            },
            Call::CreateAccount(_) | Call::ReadPairing(_) | Call::JoinPairing(..) => {
                Err(Refusal::BadRequest)
            }
        }
    }

    /// The parts of a file in the store, with their sizes.
    fn there(&self, account: AccountId, file: FileId) -> HashMap<u32, u64> {
        let store = lock(&self.0.store);
        let parts = store.range((account, file, 0)..=(account, file, u32::MAX));
        parts.map(|(at, part)| (at.2, part.len() as u64)).collect()
    }

    fn reserve(
        &self,
        id: AccountId,
        account: &mut AccountData,
        file: FileId,
        size: Padded,
        now: u64,
    ) -> Result<Vec<u32>, Refusal> {
        let there = self.there(id, file);
        let known = account.files.get(&file);
        if known.is_some_and(|known| known.size != size) {
            return Err(Refusal::BadRequest);
        }
        if let Some(known) = account.files.get_mut(&file).filter(|it| it.finished) {
            let missing = size.missing(&there);
            (known.finished, known.created) = (missing.is_empty(), now);
            return Ok(missing);
        }
        let known = account.files.get(&file);
        let few = (size.parts()).is_none_or(|parts| there.len() < parts as usize);
        let large = known.is_none() && Some(size.bytes()) > self.0.limits.file_bytes;
        if large && (few || !size.missing(&there).is_empty()) {
            return Err(Refusal::TooLarge);
        }
        let missing = size.missing(&there);
        if there.is_empty() {
            account.files.remove(&file);
        } else if known.is_some_and(|known| now >= known.created + UPLOAD_SECONDS)
            && !missing.is_empty()
        {
            return Err(Refusal::NoFile);
        }
        account.files.entry(file).or_insert(File {
            size,
            created: now,
            finished: false,
        });
        Ok(missing)
    }

    fn links(
        &self,
        id: AccountId,
        account: &AccountData,
        call: &FileCall,
        now: u64,
    ) -> Result<Vec<String>, Refusal> {
        let file = call.file();
        let known = account.files.get(&file).ok_or(Refusal::NoFile)?;
        let parts: Vec<_> = match call {
            FileCall::Upload { .. } if known.finished => return Ok(Vec::new()),
            FileCall::Upload { parts, .. } if now < known.created + UPLOAD_SECONDS => {
                parts.iter().map(|(at, hash)| (*at, Some(*hash))).collect()
            }
            FileCall::Download { parts, .. } if known.finished => {
                parts.iter().map(|at| (*at, None)).collect()
            }
            _ => return Err(Refusal::NoFile),
        };
        let link = |(at, hash): (u32, Option<PartHash>)| {
            let size = known.size.sealed(at).ok_or(Refusal::BadRequest)?;
            let link = Link {
                object: (id, file, at),
                upload: hash.map(|hash| (size, hash)),
                ends: now + LINK_SECONDS,
            };
            let name = format!("{STORE}{}", PairingId::random().to_text());
            lock(&self.0.links).insert(name.clone(), link);
            Ok(name)
        };
        parts.into_iter().map(link).collect()
    }

    fn create(&self, database: &mut Database, new: &NewAccount) -> Result<(), Refusal> {
        let first = new.devices.first().ok_or(Refusal::BadRequest)?;
        if database.accounts.contains_key(&new.account) {
            let known = database.devices.get(&first.token);
            return if known.is_some_and(|device| device.account == new.account) {
                Ok(())
            } else {
                Err(Refusal::BadInvite)
            };
        }
        let is_deleted = lock(&self.0.log).accounts.contains(&new.account);
        if !database.invites.contains(&new.invite) || is_deleted {
            return Err(Refusal::BadInvite);
        }
        let most = self.0.limits.request.record_bytes;
        if new.devices.iter().any(|new| new.bundle.0.len() > most) {
            return Err(Refusal::TooLarge);
        }
        if new.devices.len() > self.0.limits.account_devices {
            return Err(Refusal::TooManyDevices);
        }
        let in_use = |token| database.devices.contains_key(token);
        if (new.devices.iter()).any(|new| new.recovery && in_use(&new.token)) {
            return Err(Refusal::WordsInUse);
        }
        let ids: HashSet<_> = new.devices.iter().map(|new| new.id).collect();
        let tokens: HashSet<_> = new.devices.iter().map(|new| new.token).collect();
        if ids.len().min(tokens.len()) < new.devices.len() || tokens.iter().any(in_use) {
            return Err(Refusal::BadRequest);
        }
        for device in &new.devices {
            insert(&mut database.devices, new.account, device, 1)?;
        }
        database.invites.remove(&new.invite);
        let mut account = AccountData::default();
        account.usage.key_epoch = 1;
        database.accounts.insert(new.account, account);
        Ok(())
    }

    fn raise(
        &self,
        devices: &mut HashMap<TokenHash, Device>,
        account: AccountId,
        usage: &mut Usage,
        asking: DeviceId,
        most_devices: usize,
        raise: &RaiseEpoch,
    ) -> Result<(), Refusal> {
        let mine = devices.values().filter(|device| device.account == account);
        let there: Vec<_> = mine.map(|device| device.id).collect();
        let most_bytes = self.0.limits.request.record_bytes;
        raise.check(usage.key_epoch, &there, asking, most_devices, most_bytes)?;
        if let Some(new) = &raise.add {
            insert(devices, account, new, raise.to)?;
        }
        let mut log = lock(&self.0.log);
        devices.retain(|token, device| {
            let gone = device.account == account && raise.remove.contains(&device.id);
            if gone {
                log.devices.insert((account, *token));
            }
            !gone
        });
        for (id, sealed) in &raise.bundles {
            let of_account = |device: &&mut Device| device.account == account && device.id == *id;
            if let Some(device) = devices.values_mut().find(of_account) {
                device.bundle = Bundle {
                    key_epoch: raise.to,
                    sealed: sealed.clone(),
                };
            }
        }
        usage.key_epoch = raise.to;
        let words = |(_, device): &(&TokenHash, &Device)| device.account == account && device.words;
        let words = devices.iter().filter(words);
        let words = words.map(|(token, device)| (*token, device.clone()));
        log.epochs.insert(account, (raise.to, words.collect()));
        Ok(())
    }

    fn write(
        &self,
        generation: Generation,
        account: &mut AccountData,
        device: &mut Device,
        batch: &WriteBatch,
    ) -> Result<Vec<WriteResult>, Refusal> {
        check(batch, &self.0.limits.request)?;
        let digest = batch.digest();
        if let Admission::Repeated(results) = admit(device.last_batch.as_ref(), batch, &digest)? {
            return Ok(results);
        }
        if batch.generation != generation {
            return Err(Refusal::GenerationChanged);
        }
        let stored = account
            .rows
            .iter()
            .map(|(key, row)| {
                let version = Version {
                    seq: row.seq,
                    write_id: row.write_id,
                };
                let bytes = row.ciphertext.0.len() as u64;
                (*key, Stored { version, bytes })
            })
            .collect();
        let mut files = lock(&self.0.files).clone();
        let finished = account.files.iter().filter(|(_, file)| file.finished);
        files.extend(finished.map(|(id, _)| *id));
        let results = decide(
            &mut account.usage,
            &self.0.limits.quota,
            &stored,
            &files,
            &batch.writes,
        );
        for (write, result) in batch.writes.iter().zip(&results) {
            let WriteResult::Accepted { seq } = *result else {
                continue;
            };
            let row = Row {
                collection: write.collection,
                record: write.record,
                seq,
                write_id: write.write_id,
                key_epoch: write.key_epoch,
                deleted: write.deleted,
                file_id: write.file_id,
                ciphertext: write.ciphertext.clone(),
                left_out: None,
                generation,
            };
            account.rows.insert((row.collection, row.record), row);
        }
        device.last_batch = Some(LastBatch {
            id: batch.id,
            digest,
            results: results.clone(),
        });
        Ok(results)
    }
}

fn insert(
    devices: &mut HashMap<TokenHash, Device>,
    account: AccountId,
    new: &NewDevice,
    key_epoch: u32,
) -> Result<(), Refusal> {
    if devices.contains_key(&new.token) {
        return Err(Refusal::BadRequest);
    }
    devices.insert(
        new.token,
        Device {
            id: new.id,
            account,
            words: new.recovery,
            last_batch: None,
            bundle: Bundle {
                key_epoch,
                sealed: new.bundle.clone(),
            },
            last_synced: None,
        },
    );
    Ok(())
}

/// Fills a message of a pairing once. The same message again is a retry.
fn put(place: &mut Option<Bytes>, message: &Bytes) -> Result<(), Refusal> {
    match place {
        Some(there) if there != message => Err(Refusal::PairingClosed),
        _ => {
            *place = Some(message.clone());
            Ok(())
        }
    }
}

fn json<T: Serialize>(
    generation: Generation,
    key_epoch: u32,
    value: T,
) -> Result<Vec<u8>, Refusal> {
    serde_json::to_vec(&Answer {
        generation,
        key_epoch,
        value,
    })
    .map_err(|_| Refusal::Unavailable)
}

impl Transport for MemoryServer {
    fn send(
        &self,
        request: Request<Vec<u8>>,
        _: Duration,
    ) -> Result<Response<Box<dyn Read + Send>>, BoxError> {
        let link = request.uri().to_string();
        if link.starts_with(STORE) {
            let (status, part) = match request.method() == "PUT" {
                true if self.put(&link, request.body()) => (200, None),
                true => (412, None),
                false => self
                    .get(&link)
                    .map_or((404, None), |part| (200, Some(part))),
            };
            let part = Cursor::new(part.unwrap_or_default());
            return Ok(Response::builder()
                .status(status)
                .body(Box::new(part) as _)?);
        }
        serve(&request, |token, call| Ok(self.answer(token, call)?))
    }
}

/// Answers a request as the real server does. An error without an answer goes on.
#[doc(hidden)]
pub fn serve(
    request: &Request<Vec<u8>>,
    answer: impl FnOnce(Option<&Token>, &Call) -> Result<Vec<u8>, CallError>,
) -> Result<Response<Box<dyn Read + Send>>, BoxError> {
    let path = request.uri().path_and_query().ok_or("no path")?;
    let token = (request.headers().get("authorization"))
        .and_then(|header| header.to_str().ok()?.strip_prefix("Bearer "))
        .and_then(Token::from_text);
    let call = Call::parse(request.method().as_str(), path.as_str(), request.body());
    let answer = match call {
        Ok(call) => answer(token.as_ref(), &call),
        Err(refusal) => Err(refusal.into()),
    };
    let mut response = Response::builder();
    let refusal = match answer {
        Ok(body) => return Ok(response.body(Box::new(Cursor::new(body)) as _)?),
        Err(CallError::Refused(refusal)) => refusal,
        Err(CallError::RateLimited(wait)) => {
            let wait = wait.map(|wait| wait.as_secs());
            response = wait
                .into_iter()
                .fold(response, |it, wait| it.header("retry-after", wait));
            Refusal::RateLimited
        }
        Err(CallError::Network(error)) => return Err(error),
        Err(error) => return Err(error.into()),
    };
    let body = serde_json::to_vec(&ErrorBody { error: refusal })?;
    let response = response.status(refusal.status());
    Ok(response.body(Box::new(Cursor::new(body)) as _)?)
}

/// Where the parts of the files are, beside the server.
#[doc(hidden)]
pub const STORE: &str = "https://store.test/";

/// Sends one call to the server at this address, as a device does.
#[doc(hidden)]
pub fn call(
    transport: impl Transport + 'static,
    server: &str,
    timeout: Duration,
    token: Option<&Token>,
    call: &Call,
) -> Result<Vec<u8>, CallError> {
    Way::new(Arc::new(transport), server, timeout, 100_000_000)?.send(token, call)
}
