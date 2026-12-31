//! Simulated devices for the tests.
#![allow(dead_code)]

mod rng;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bellhop_protocol::bundle::KeyBundle;
use bellhop_protocol::envelope::Body;
use bellhop_protocol::file::{FileKey, FileRecord, PART, Padded};
use bellhop_protocol::ids::{FileId, PartHash, Token, WriteId};
use bellhop_protocol::keys::Keys;
use bellhop_protocol::wire::{Bundle, Call, Refusal, Row};
use bellhop_sync::internal::{CallError, Cause};
use bellhop_sync::testing::{self, MemoryLimits, MemoryServer, create_with_keys};
use bellhop_sync::{
    ApplyOutcome, Bellhop, BoxError, CancelToken, Config, Conflict, ContentHash, Device as Listed,
    DeviceId, Direction, Error, ErrorAction, MemorySecretStore, MergeOutcome, Pairing,
    PendingRecoveryWords, RecordId, RecordState, RecordStore, Recovery, RecoveryWords, SecretStore,
    SetupProgress, SyncReport, Transport, http,
};
pub use rng::Rng;

/// What it was, which an app does not see.
pub trait Why<T> {
    fn why(self) -> Result<T, Cause>;
}

impl<T> Why<T> for Result<T, Error> {
    fn why(self) -> Result<T, Cause> {
        self.map_err(Error::into_cause)
    }
}

/// Whether the same call can work later.
pub trait Retry {
    fn can_retry(&self) -> bool;
}

impl Retry for Error {
    fn can_retry(&self) -> bool {
        matches!(self.action(), ErrorAction::RetryLater(_))
    }
}

/// The names of records in a report.
pub fn names(records: &[RecordId]) -> Vec<&str> {
    records.iter().map(|it| &*it.name).collect()
}

/// The records that a report names in `failed`, with the reasons.
pub fn failed(report: &SyncReport) -> Vec<(&str, &str)> {
    let failed = report.failed.iter();
    failed.map(|it| (&*it.record.name, &*it.reason)).collect()
}

pub fn words(content: &[u8]) -> BTreeSet<String> {
    String::from_utf8(content.to_vec())
        .unwrap()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Every word that neither side removed.
pub fn merged(base: &[u8], local: &[u8], remote: &[u8]) -> Vec<u8> {
    let (base, local, remote) = (words(base), words(local), words(remote));
    let stays = |it: &&String| !base.contains(*it) || (local.contains(*it) && remote.contains(*it));
    text(&local.union(&remote).filter(stays).cloned().collect())
}

pub fn text(words: &BTreeSet<String>) -> Vec<u8> {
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
    /// How often the device had joined or recovered.
    pub joined: usize,
    pub record: String,
    /// The version that the server had then.
    pub remote: Option<WriteId>,
    /// The other side, which goes into the copy.
    pub content: Vec<u8>,
    pub copy: String,
}

/// Gets the number of the try.
pub type EachTry = Box<dyn Fn(usize) + Send>;

/// A collection in memory. A record's content is a set of words, and the
/// merge of two edits keeps every word that neither side removed.
pub struct Notes {
    pub name: String,
    pub device: String,
    pub direction: Direction,
    /// It says first that it only sends, this many times.
    pub only_sends: Mutex<usize>,
    pub records: Mutex<BTreeMap<String, Vec<u8>>>,
    pub deleted: Mutex<BTreeSet<String>>,
    pub proposals: Mutex<Vec<Proposal>>,
    /// Every record that was ever written here, with its first content.
    pub written: Mutex<BTreeMap<String, Vec<u8>>>,
    /// A record and a word that the user adds to it just before the next write
    /// of the app.
    pub edit_before_apply: Mutex<Option<(String, String)>>,
    /// What happens while the app writes the next record.
    pub meanwhile: Mutex<Option<Hook>>,
    /// The same for each record, with how often it has happened.
    pub always: Mutex<Option<EachTry>>,
    applies: Mutex<usize>,
    /// The app stops: before the device applies anything when this is 0, or
    /// before this many times that the device looks for what it has to send.
    pub stops_at: Mutex<Option<usize>>,
    pub joined: Mutex<usize>,
    /// The app writes, and stops before it can say so. A copy from a conflict
    /// is only one of them when this is true.
    pub unsaid: Mutex<Option<bool>>,
    /// The name for every copy. Without it each one is made from the number.
    pub copy_name: Mutex<Option<String>>,
    /// The app cannot read this record.
    pub unreadable: Mutex<Option<String>>,
    /// The app itself says that this one cannot be read.
    pub blocked: Mutex<Option<String>>,
    /// What happens while the app begins its next merge.
    pub before_merge: Mutex<Option<Hook>>,
    /// The app cannot merge now, and says so.
    pub fails_to_merge: Mutex<bool>,
    /// What happens right after the app has written a record and not said so.
    pub after_unsaid: Mutex<Option<Hook>>,
    /// The other side always wins.
    pub keeps_remote: Mutex<bool>,
    /// How often the device looked through all records.
    pub looks: Mutex<usize>,
    /// It can have files beside notes. A content that is a file record is one.
    pub files: Mutex<bool>,
    /// The device's calls to the server, and how many there were at the last look.
    sent: Arc<Mutex<Vec<Call>>>,
    sent_before: Mutex<usize>,
    state_file: PathBuf,
    server: Arc<MemoryServer>,
    keys: Keys,
    /// The numbers of conflicts, in the order in which the devices saw them.
    numbers: Arc<Mutex<BTreeMap<u128, usize>>>,
}

impl Notes {
    fn new(world: &World, name: &str, device: &str, direction: Direction) -> Self {
        Self {
            server: world.server.clone(),
            keys: world.keys.clone(),
            numbers: world.numbers.clone(),
            name: name.into(),
            device: device.into(),
            direction,
            only_sends: Mutex::default(),
            records: Mutex::default(),
            deleted: Mutex::default(),
            proposals: Mutex::default(),
            written: Mutex::default(),
            edit_before_apply: Mutex::default(),
            meanwhile: Mutex::default(),
            always: Mutex::default(),
            applies: Mutex::default(),
            stops_at: Mutex::default(),
            joined: Mutex::default(),
            unsaid: Mutex::default(),
            copy_name: Mutex::default(),
            unreadable: Mutex::default(),
            blocked: Mutex::default(),
            before_merge: Mutex::default(),
            fails_to_merge: Mutex::default(),
            after_unsaid: Mutex::default(),
            keeps_remote: Mutex::default(),
            looks: Mutex::default(),
            files: Mutex::default(),
            sent: Arc::default(),
            sent_before: Mutex::default(),
            state_file: state_file(&config(&world.folder, device)),
        }
    }

    /// A file has the hash of what is in it.
    fn hash(&self, content: &[u8]) -> ContentHash {
        let file = self.takes_files().then(|| FileRecord::decode(content));
        file.flatten()
            .map_or_else(|| ContentHash::of(content), |it| it.content)
    }

    pub fn put(&self, name: &str, content: &str) {
        self.records
            .lock()
            .unwrap()
            .insert(name.into(), content.into());
        self.deleted.lock().unwrap().remove(name);
    }

    /// Writes the record of a file.
    /// The file record takes about as much room as `content`, and each part of a file has 32 bytes
    /// there.
    pub fn put_file(&self, name: &str, id: FileId, content: &str) {
        let size = content.len() as u64 * PART as u64 / 32;
        let parts = Padded::of(size).parts().unwrap();
        let record = FileRecord {
            file: FileKey {
                id,
                ..FileKey::random()
            },
            size,
            content: ContentHash::of(content.as_bytes()),
            parts: vec![PartHash([5; 32]); parts as usize],
        };
        let mut records = self.records.lock().unwrap();
        records.insert(name.into(), record.encode());
    }

    pub fn file(&self, name: &str) -> FileRecord {
        FileRecord::decode(&self.records.lock().unwrap()[name]).unwrap()
    }

    /// The record is gone, and the user did not delete it.
    pub fn lose(&self, name: &str) {
        self.records.lock().unwrap().remove(name);
    }

    pub fn delete(&self, name: &str) -> Option<Vec<u8>> {
        self.deleted.lock().unwrap().insert(name.into());
        self.records.lock().unwrap().remove(name)
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let records = self.records.lock().unwrap();
        Some(String::from_utf8(records.get(name)?.clone()).unwrap())
    }

    pub fn all(&self) -> BTreeMap<String, Vec<u8>> {
        self.records.lock().unwrap().clone()
    }

    /// A device also looks before it applies what waits: once, right after the
    /// download.
    fn looks_for_what_to_send(&self) -> bool {
        if self.stops_at.lock().unwrap().is_none() {
            return true;
        }
        let sent = self.sent.lock().unwrap();
        let before = std::mem::replace(&mut *self.sent_before.lock().unwrap(), sent.len());
        if before == sent.len() || !matches!(sent.last(), Some(Call::Changes { .. })) {
            return true;
        }
        let state = rusqlite::Connection::open(&self.state_file).unwrap();
        let waits = "SELECT EXISTS (SELECT 1 FROM incoming WHERE collection = ?1)";
        let id = self.keys.collection_id(&self.name);
        !state
            .query_row(waits, [&id.0[..]], |row| row.get::<_, bool>(0))
            .unwrap()
    }
}

impl RecordStore for Notes {
    fn collection_name(&self) -> &str {
        &self.name
    }

    fn direction(&self) -> Direction {
        let mut only_sends = self.only_sends.lock().unwrap();
        if *only_sends == 0 {
            return self.direction;
        }
        *only_sends -= 1;
        Direction::SendOnly
    }

    fn takes_files(&self) -> bool {
        *self.files.lock().unwrap()
    }

    fn read_body(&self, name: &str) -> Result<Option<Body>, BoxError> {
        let Some(content) = self.read(name)? else {
            return Ok(None);
        };
        let file = self.takes_files().then(|| FileRecord::decode(&content));
        Ok(Some(match file.flatten() {
            Some(record) => Body::File(record),
            None => Body::Content(content),
        }))
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        *self.looks.lock().unwrap() += 1;
        let sends = self.looks_for_what_to_send();
        if let Some(left) = self.stops_at.lock().unwrap().as_mut() {
            *left = left.saturating_sub(usize::from(sends));
            if *left == 0 {
                return Err("the app stopped".into());
            }
        }
        let records = self.records.lock().unwrap();
        let there = records.iter().map(|(name, content)| {
            let state = match self.blocked.lock().unwrap().as_deref() == Some(name) {
                true => RecordState::Blocked("cannot read it".into()),
                false => RecordState::There(self.hash(content)),
            };
            (name.clone(), state)
        });
        let deleted = self.deleted.lock().unwrap();
        let deleted = deleted
            .iter()
            .map(|name| (name.clone(), RecordState::Deleted));
        Ok(there.chain(deleted).collect())
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        if self.unreadable.lock().unwrap().as_deref() == Some(name) {
            return Err("cannot read it".into());
        }
        Ok(self.records.lock().unwrap().get(name).cloned())
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        self.apply(name, Some(content), expected)
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        self.apply(name, None, Some(expected))
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        let Conflict {
            name,
            base,
            local,
            remote,
            ..
        } = *conflict;
        let happens = self.before_merge.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        if *self.keeps_remote.lock().unwrap() {
            return Ok(MergeOutcome::KeepRemote);
        }
        if *self.fails_to_merge.lock().unwrap() {
            return Err("no merge today".into());
        }
        assert!(base.is_none_or(|it| FileRecord::decode(it).is_none()));
        // Some records can never be merged, like an image.
        if let Some(base) = base
            && !name.contains("whole")
        {
            return Ok(MergeOutcome::Merged(merged(base, local, remote)));
        }
        let mut proposals = self.proposals.lock().unwrap();
        // The numbers are random, and a seed has to give the same names again.
        let mut numbers = self.numbers.lock().unwrap();
        let next = numbers.len();
        let number = *numbers.entry(conflict.copy_number).or_insert(next);
        let new_name = format!("{name}+{number}");
        let copy = self.copy_name.lock().unwrap().clone().unwrap_or(new_name);
        proposals.push(Proposal {
            joined: *self.joined.lock().unwrap(),
            record: name.into(),
            remote: find(&self.server, &self.keys, &self.name, name).map(|row| row.write_id),
            content: remote.to_vec(),
            copy: copy.clone(),
        });
        let content = remote.to_vec();
        Ok(MergeOutcome::KeepBoth { copy, content })
    }
}

impl Notes {
    fn apply(
        &self,
        name: &str,
        content: Option<&[u8]>,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        let happens = self.meanwhile.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        if let Some(happens) = &*self.always.lock().unwrap() {
            *self.applies.lock().unwrap() += 1;
            let count = *self.applies.lock().unwrap();
            happens(count);
        }
        if let Some((name, word)) = self.edit_before_apply.lock().unwrap().take() {
            let mut content = self
                .get(&name)
                .map_or_else(BTreeSet::new, |c| words(c.as_bytes()));
            content.insert(word);
            self.put(&name, &String::from_utf8(text(&content)).unwrap());
        }
        let mut records = self.records.lock().unwrap();
        if records.get(name).map(|content| self.hash(content)) != expected {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        match content {
            Some(content) => {
                records.insert(name.into(), content.to_vec());
                self.deleted.lock().unwrap().remove(name);
                let mut written = self.written.lock().unwrap();
                written.entry(name.into()).or_insert(content.to_vec());
            }
            None => {
                records.remove(name);
            }
        }
        drop(records);
        match *self.unsaid.lock().unwrap() {
            Some(copies) if copies || !name.contains('+') => {
                let happens = self.after_unsaid.lock().unwrap().take();
                happens.into_iter().for_each(|happens| happens());
                Err("the app stopped".into())
            }
            _ => Ok(ApplyOutcome::Applied),
        }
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
    /// A page of a proxy, which has asked nobody and says that all is well.
    Page,
    /// The same page, but the server has the request.
    PageAfter,
    /// The server says no.
    Refused(Refusal),
    /// The server is busy for so many seconds.
    Busy(u64),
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
    pub sent: Arc<Mutex<Vec<Call>>>,
    /// What happens just before the next write, or the next change of the devices or
    /// new account, reaches the server.
    pub before_write: Mutex<Option<Hook>>,
    /// The same for the next question for the device's state.
    pub before_state: Mutex<Option<Hook>>,
    /// The same for the next look at a pairing.
    pub before_pairing: Mutex<Option<Hook>>,
    /// The next request that is lost cancels this.
    pub gives_up: Mutex<CancelToken>,
}

impl Link {
    pub fn deliver_late(&self) {
        for (token, call) in self.late.lock().unwrap().drain(..) {
            let _ = self.pass(token.as_ref(), &call);
        }
    }
}

impl Transport for Link {
    fn send(
        &self,
        request: http::Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<http::Response<Box<dyn Read + Send>>, BoxError> {
        if request.uri().to_string().starts_with(testing::STORE) {
            // A part gets lost too, before the store has it or after.
            let fault = self.faults.lock().unwrap().pop_front();
            let answer =
                (fault != Some(Fault::LostRequest)).then(|| self.server.send(request, timeout));
            return match (fault, answer) {
                (None | Some(Fault::None | Fault::Twice), Some(answer)) => answer,
                _ => Err("lost".into()),
            };
        }
        testing::serve(&request, |token, call| self.answer(token, call))
    }
}

impl Link {
    fn pass(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        send(&self.server, token, call)
    }

    fn answer(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        self.sent.lock().unwrap().push(call.clone());
        if matches!(
            call,
            Call::Write(_)
                | Call::RaiseEpoch(_)
                | Call::JoinPairing(..)
                | Call::FinishPairing(..)
                | Call::CreateAccount(_)
                | Call::DeleteAccount
        ) {
            let before = self.before_write.lock().unwrap().take();
            before.into_iter().for_each(|act| act());
        }
        if matches!(call, Call::DeviceState) {
            let before = self.before_state.lock().unwrap().take();
            before.into_iter().for_each(|act| act());
        }
        if matches!(call, Call::ReadPairing(_)) {
            let before = self.before_pairing.lock().unwrap().take();
            before.into_iter().for_each(|act| act());
        }
        let fault = self.faults.lock().unwrap().pop_front();
        let fault = fault.unwrap_or(Fault::None);
        if fault != Fault::None {
            self.gives_up.lock().unwrap().cancel();
        }
        let lost = Err(CallError::Network("lost".into()));
        match fault {
            Fault::None => {
                let answer = self.pass(token, call)?;
                let mut value: serde_json::Value = serde_json::from_slice(&answer).unwrap();
                let this = match call {
                    Call::Changes { .. } => "changes",
                    Call::DeviceState => "device",
                    Call::Devices => "devices",
                    Call::ReadPairing(_) => "pairing",
                    Call::OpenPairing => "opened",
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
            Fault::Page => Ok(b"<html>".to_vec()),
            Fault::PageAfter => {
                self.pass(token, call)?;
                Ok(b"<html>".to_vec())
            }
            Fault::Refused(refusal) => Err(refusal.into()),
            Fault::Busy(seconds) => Err(CallError::RateLimited(Some(Duration::from_secs(seconds)))),
            Fault::LostReply => {
                let _ = self.pass(token, call);
                lost
            }
            Fault::Twice => {
                let _ = self.pass(token, call);
                self.pass(token, call)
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
    pub notes: Arc<Notes>,
    pub link: Arc<Link>,
    pub bellhop: Bellhop,
    pub store: Store,
    pub config: Config,
}

impl Device {
    pub fn try_sync(&self, cancel: &CancelToken) -> Result<SyncReport, Cause> {
        let report = self.bellhop.sync_if_on(&[&*self.notes], cancel).why()?;
        report.ok_or(Cause::Left)
    }

    pub fn sync(&self) -> Report {
        let report = self.try_sync(&CancelToken::new()).unwrap();
        assert!(!report.unfinished, "{} did not finish", self.name);
        Report(report)
    }

    /// Syncs until the network loses something, which it is told to do.
    pub fn sync_and_fail(&self, faults: &[Fault]) {
        *self.link.faults.lock().unwrap() = faults.iter().copied().collect();
        let result = self.try_sync(&CancelToken::new());
        assert!(
            matches!(result, Err(Cause::Call(CallError::Network(_)))),
            "{result:?}"
        );
        self.link.faults.lock().unwrap().clear();
    }

    /// Ends the process and starts it again. A new config needs it too.
    pub fn restart(&mut self) {
        self.bellhop = open(&self.config, &self.link, &self.store);
    }

    pub fn lose_state(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut path = state_file(&self.config).into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(path));
        }
        self.restart();
        self.bellhop.resume_account().unwrap();
    }

    /// Whether the keychain has an account, without a look by Bellhop.
    pub fn has_account(&self) -> bool {
        let item = self.store.load().unwrap();
        item.is_some_and(|item| {
            let item: serde_json::Value = serde_json::from_slice(&item).unwrap();
            item["stage"].get("on").is_some()
        })
    }

    /// The keys in the device's secret.
    pub fn keys(&self) -> Keys {
        self.bundle().keys
    }

    pub fn bundle(&self) -> KeyBundle {
        self.bundle_of("on")
    }

    /// The one in this kind of keychain item.
    pub fn bundle_of(&self, stage: &str) -> KeyBundle {
        let item = self.store.load().unwrap().unwrap();
        let mut item: serde_json::Value = serde_json::from_slice(&item).unwrap();
        serde_json::from_value(item["stage"][stage]["access"]["bundle"].take()).unwrap()
    }

    /// Leaves the account, and keeps the notes.
    pub fn leave(&self) {
        self.bellhop.disconnect().unwrap();
    }

    /// For a user who gives up when the next request is lost.
    pub fn gives_up(&self) -> CancelToken {
        let cancel = CancelToken::new();
        *self.link.gives_up.lock().unwrap() = cancel.clone();
        cancel
    }

    /// For a user who gives up during the next look at a pairing.
    pub fn stops_a_wait(&self) -> CancelToken {
        let cancel = CancelToken::new();
        let token = cancel.clone();
        *self.link.before_pairing.lock().unwrap() = Some(Box::new(move || token.cancel()));
        cancel
    }

    /// Reads the code. The steps come after it.
    pub fn joining(&self, pairing: &Pairing) -> Result<Bellhop, Error> {
        self.bellhop.join_account(&pairing.code())?;
        Ok(self.bellhop.clone())
    }

    /// Joins with the code of another device.
    pub fn join(&self, other: &Bellhop) -> Result<(), Cause> {
        let cancel = CancelToken::new();
        let pairing = other.start_pairing(&cancel).why()?;
        assert!(pairing.poll(&cancel).why()?.is_none());
        let joining = self.joining(&pairing).why()?;
        assert_eq!(shown(joining.poll_setup(&cancel).why()?), None);
        let joiner = pairing.poll(&cancel).why()?.unwrap();
        assert_eq!(joiner.name(), self.name);
        let digits = shown(joining.poll_setup(&cancel).why()?);
        assert_eq!(digits.as_deref(), Some(joiner.digits()));
        joiner.confirm(&cancel).why()?;
        assert_eq!(joining.poll_setup(&cancel).why()?, SetupProgress::Done);
        *self.notes.joined.lock().unwrap() += 1;
        Ok(())
    }

    /// Looks into the account of these words.
    pub fn look(&self, words: &RecoveryWords) -> Result<Recovery, Cause> {
        let cancel = CancelToken::new();
        self.bellhop.start_recovery(SERVER, words, &cancel).why()
    }

    /// Keeps all devices. An app removes those that the user does not name.
    pub fn recover(&self, words: &RecoveryWords) -> Result<(), Cause> {
        self.recover_with(words, &|devices| {
            Some(devices.iter().map(|device| device.id).collect())
        })
    }

    pub fn recover_with(
        &self,
        words: &RecoveryWords,
        keep: &dyn Fn(&[Listed]) -> Option<Vec<DeviceId>>,
    ) -> Result<(), Cause> {
        let recovery = self.look(words)?;
        let keep = keep(recovery.devices()).ok_or(Cause::Cancelled)?;
        recovery.finish_keeping(&keep, &CancelToken::new()).why()?;
        *self.notes.joined.lock().unwrap() += 1;
        Ok(())
    }

    pub fn devices(&self) -> Vec<Listed> {
        self.bellhop.devices().unwrap()
    }

    /// The user turns sync off in another thread, when the first of these two is
    /// called. It returns as soon as nothing from before may save or send. The second
    /// one waits until all of it is done.
    pub fn turn_off(&self) -> (Hook, impl FnOnce()) {
        let (bellhop, store) = (self.bellhop.clone(), self.store.clone());
        let (tell, told) = std::sync::mpsc::channel();
        let begin = move || {
            std::thread::spawn(move || tell.send(bellhop.disconnect()));
            while store.load().unwrap().is_some() {
                std::thread::yield_now();
            }
        };
        let wait = move || told.recv_timeout(Duration::from_secs(20)).unwrap().unwrap();
        (Box::new(begin), wait)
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

/// What a test does in the middle of something.
pub type Hook = Box<dyn FnOnce() + Send>;

/// A keychain that can be locked for some time.
#[derive(Clone, Default)]
pub struct Store {
    item: MemorySecretStore,
    /// What becomes of the next changes. One that is lost fails. With a lost reply
    /// it has happened all the same.
    pub faults: Arc<Mutex<VecDeque<Fault>>>,
    /// Nobody can read it.
    pub is_locked: Arc<AtomicBool>,
    /// What happens while it deletes the item the next time.
    pub meanwhile: Arc<Mutex<Option<Hook>>>,
    /// What happens after the next look, while the look still has the keychain.
    pub after_load: Arc<Mutex<Option<Hook>>>,
    /// How often somebody has looked into it.
    pub loads: Arc<AtomicUsize>,
}

impl Store {
    /// It is locked for one change.
    pub fn refuse(&self) {
        self.faults.lock().unwrap().push_back(Fault::LostRequest);
    }

    fn change(&self, act: impl FnOnce()) -> Result<(), BoxError> {
        let fault = self.faults.lock().unwrap().pop_front();
        let fault = fault.unwrap_or(Fault::None);
        if fault != Fault::LostRequest {
            act();
        }
        (fault == Fault::None)
            .then_some(())
            .ok_or("the keychain is locked".into())
    }
}

impl SecretStore for Store {
    fn load(&self) -> Result<Option<Vec<u8>>, BoxError> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        if self.is_locked.load(Ordering::Relaxed) {
            return Err("the keychain is locked".into());
        }
        let item = self.item.load();
        let happens = self.after_load.lock().unwrap().take();
        happens.into_iter().for_each(|happens| happens());
        item
    }

    fn save(&self, secret: &[u8]) -> Result<(), BoxError> {
        self.change(|| self.item.save(secret).unwrap())
    }

    fn delete(&self) -> Result<(), BoxError> {
        self.change(|| {
            let happens = self.meanwhile.lock().unwrap().take();
            happens.into_iter().for_each(|happens| happens());
            self.item.delete().unwrap();
        })
    }
}

/// The address in each test. The link leads to the server whatever it is.
pub const SERVER: &str = "https://sync.example";

/// One call to the server, as another program could send it.
pub fn send(
    server: &MemoryServer,
    token: Option<&Token>,
    call: &Call,
) -> Result<Vec<u8>, CallError> {
    testing::call(server.clone(), SERVER, Duration::MAX, token, call)
}

pub fn open<T: Transport + 'static>(config: &Config, link: &Arc<T>, store: &Store) -> Bellhop {
    Bellhop::open_with(config.clone(), link.clone(), store.clone()).unwrap()
}

/// The digits that a joining device shows, if it has any yet.
pub fn shown(step: SetupProgress) -> Option<String> {
    match step {
        SetupProgress::Waiting => None,
        SetupProgress::Compare(digits) => Some(digits),
        SetupProgress::Retrying => panic!("only a wait says it"),
        SetupProgress::Done => panic!("nobody confirmed"),
    }
}

/// The device has joined.
pub fn joined(step: SetupProgress) {
    assert_eq!(step, SetupProgress::Done);
}

/// One account, its server, and the folder for the state files.
pub struct World {
    pub server: Arc<MemoryServer>,
    /// The first keys. The ids that they give never change.
    pub keys: Keys,
    pub words: RecoveryWords,
    /// The device that made the account and lets others in. It has no notes.
    pub owner: Bellhop,
    folder: tempfile::TempDir,
    record_bytes: usize,
    numbers: Arc<Mutex<BTreeMap<u128, usize>>>,
}

impl World {
    pub fn new() -> Self {
        Self::with(Keys::random())
    }

    /// The same keys for the same seed, so that records keep their order.
    pub fn seeded(rng: &mut Rng) -> Self {
        Self::seeded_with(rng, MemoryLimits::default())
    }

    pub fn seeded_with(rng: &mut Rng, limits: MemoryLimits) -> Self {
        let mut keys = Keys::random();
        keys.account.0[..8].copy_from_slice(&rng.next().to_be_bytes());
        keys.id_key.0.fill(0);
        keys.id_key.0[..8].copy_from_slice(&rng.next().to_be_bytes());
        Self::with_limits(keys, limits)
    }

    pub fn with(keys: Keys) -> Self {
        Self::with_limits(keys, MemoryLimits::default())
    }

    fn with_limits(keys: Keys, limits: MemoryLimits) -> Self {
        let server = Arc::new(MemoryServer::with_limits(limits));
        let folder = tempfile::tempdir().unwrap();
        let words = unknown_words();
        let owner = open(&config(&folder, "owner"), &server, &Store::default());
        create_with_keys(&owner, SERVER, &server.invite(), &words, keys.clone()).unwrap();
        Self {
            server,
            keys,
            words,
            owner,
            folder,
            record_bytes: limits.request.record_bytes,
            numbers: Arc::default(),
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
        device.restart();
        device.join(&self.owner).unwrap();
        device
    }

    /// A device that is not in the account yet.
    pub fn stranger(&self, name: &str, collection: &str, direction: Direction) -> Device {
        let notes = Arc::new(Notes::new(self, collection, name, direction));
        let link = Arc::new(Link {
            server: self.server.clone(),
            faults: Mutex::default(),
            late: Mutex::default(),
            change: Mutex::default(),
            bundle: Mutex::default(),
            sent: notes.sent.clone(),
            before_write: Mutex::default(),
            before_state: Mutex::default(),
            before_pairing: Mutex::default(),
            gives_up: Mutex::default(),
        });
        let (mut config, store) = (config(&self.folder, name), Store::default());
        config.max_record_bytes = config.max_record_bytes.max(self.record_bytes);
        Device {
            name: name.into(),
            bellhop: open(&config, &link, &store),
            link,
            notes,
            store,
            config,
        }
    }

    /// The server's row of a note.
    pub fn row(&self, name: &str) -> Row {
        find(&self.server, &self.keys, "notes", name).unwrap()
    }
}

pub fn config(folder: &tempfile::TempDir, name: &str) -> Config {
    let mut config = Config::new(folder.path().join(name));
    config.device_name = name.into();
    config.padding_bytes = 64;
    config.max_record_bytes = 1 << 21;
    config.delete_pause_count = 1000;
    config.delete_pause_percent = 100;
    config.edit_delay = Duration::from_millis(5);
    config
}

pub fn state_file(config: &Config) -> PathBuf {
    config.data_dir.join("state.db")
}

fn find(server: &MemoryServer, keys: &Keys, collection: &str, name: &str) -> Option<Row> {
    let id = keys.record_id(keys.collection_id(collection), name);
    let mut rows = server.rows(keys.account).into_iter();
    rows.find(|row| row.record == id)
}

/// The id of these words, as in [`RecoveryWordsStatus::id`](bellhop_sync::RecoveryWordsStatus).
pub fn id(words: &RecoveryWords) -> Option<DeviceId> {
    let words = protocol(words).member().id;
    Some(words.to_text().parse().unwrap())
}

/// The same words with the keys in them.
pub fn protocol(words: &RecoveryWords) -> bellhop_protocol::recovery::RecoveryWords {
    bellhop_protocol::recovery::RecoveryWords::parse(&words.to_text()).unwrap()
}

/// Words that no account has yet.
pub fn unknown_words() -> RecoveryWords {
    let words = bellhop_protocol::recovery::RecoveryWords::random();
    RecoveryWords::parse(&words.to_text()).unwrap()
}

/// The words of a new account, as its page shows them.
pub fn first_words(bellhop: &Bellhop) -> PendingRecoveryWords {
    bellhop.prepare_first_recovery_words().unwrap()
}

/// What a user types who has the new words on paper.
pub fn answers(new: &PendingRecoveryWords) -> [String; 3] {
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
