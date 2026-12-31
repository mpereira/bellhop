//! One sync: settle what is unfinished, download, apply, upload.
//!
//! Every step first reaches the disk and then has its effect, or can be
//! repeated without harm. Stopping between any two steps loses nothing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bellhop_protocol::envelope::{Body, Payload, Place};
use bellhop_protocol::file::FileRecord;
use bellhop_protocol::history::{History, Relation};
use bellhop_protocol::ids::{
    BatchId, Bytes, CollectionId, FileId, Generation, RecordId, RowHash, WriteId,
};
use bellhop_protocol::keys::{ContentHash, ContentMark, Keys};
use bellhop_protocol::wire::{
    Answer, Call, Changes, Limits, Refusal, Row, Version, Write, WriteBatch, WriteResult,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::access::{Connection, lost_a_race};
use crate::config::Config;
use crate::door::CurrentAccount;
use crate::error::Cause;
use crate::state::{Held, Note, State, Unreadable};
use crate::status::{FailedRecord, LOST_FILE, RecordId as Named};
use crate::store::{
    ApplyOutcome, BoxError, Conflict, Direction, MergeOutcome, RecordState, RecordStore,
};
use crate::transport::CallError;

/// The most rows that are too large in one account, or a server could fill the disk with
/// notes of them. An honest one has no room for so many. The tests have a smaller number.
const MOST_TOO_LARGE: usize = if cfg!(feature = "testing") {
    10_000
} else {
    1_000_000
};

/// How often one sync starts again because other devices wrote meanwhile.
pub(crate) const ROUNDS: usize = 10;
/// How often a record is looked at again because the user edits it right now.
const TRIES: usize = 3;
/// How many names an app is asked for, for one copy. All of them are looked at before
/// one is written, because the copy can have a later name than the first free one.
const NAMES: u8 = 10;

const NO_FILE_RECORD: &str = "this is not a file record";

/// What has the name of a copy, the best one first.
#[derive(PartialEq, PartialOrd)]
enum Copy {
    Here,
    /// The copy was there, and the app has lost it.
    Lost,
    Free,
    Taken,
    /// The server has its deletion. That goes first, or it would take the text that
    /// this conflict has to keep.
    Waits,
}

/// Stops the calls that got it, from another thread, between two requests. A clone is the same
/// one. Every call that asks the server takes one, always last.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    #[cfg(feature = "testing")]
    steps: Option<Arc<std::sync::atomic::AtomicI64>>,
}

impl CancelToken {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Such as for a long merge of your app, which can stop early.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// A token that lets `steps` steps happen, like a crash after them.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    #[must_use]
    pub fn after(steps: i64) -> Self {
        Self {
            cancelled: Arc::default(),
            steps: Some(Arc::new(steps.into())),
        }
    }

    /// Sleeps, and wakes up when somebody stops the work or it does not go on.
    pub(crate) fn pause(&self, time: Duration, goes_on: impl Fn() -> bool) {
        let start = Instant::now();
        while !self.is_cancelled()
            && goes_on()
            && let Some(left) = time.checked_sub(start.elapsed())
        {
            std::thread::sleep(left.min(Duration::from_millis(50)));
        }
    }

    /// Returns [`Cause::Cancelled`] when somebody stopped the work. Long work
    /// calls this between two steps.
    #[doc(hidden)]
    pub fn step(&self) -> Result<(), Cause> {
        #[cfg(feature = "testing")]
        if let Some(steps) = &self.steps
            && steps.fetch_sub(1, Ordering::Relaxed) <= 0
        {
            self.cancel();
        }
        if self.is_cancelled() {
            Err(Cause::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Deletions that wait for [`Bellhop::approve_deletes`](crate::Bellhop::approve_deletes). It
/// knows its account. A window can hold it as JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PausedDeletes {
    pub collection: String,
    pub count: usize,
    /// They would leave this device. Otherwise they come from another one.
    pub outgoing: bool,
    pub(crate) account: CurrentAccount,
}

/// What a sync did, and what needs attention.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
#[must_use]
pub struct SyncReport {
    pub uploaded: usize,
    pub applied: usize,
    pub merged: usize,
    /// The conflict copies: new records that hold the other side of a conflict.
    pub conflict_copies: Vec<Named>,
    /// Records whose content here gave way to that of another device, because
    /// [`ConflictPolicy::keep_one`](crate::ConflictPolicy::keep_one) or
    /// [`MergeOutcome::KeepRemote`] says so. After a sync that failed, the next report has
    /// them.
    pub replaced: Vec<Named>,
    /// Records that another device deleted and this one kept, because it could
    /// not tell whether they had been edited.
    pub kept: Vec<Named>,
    pub paused: Vec<PausedDeletes>,
    /// Collections that wait for their sender's confirmation.
    pub waiting: Vec<String>,
    /// Records for which the app's merge said [`MergeOutcome::Later`]. They wait for the next
    /// sync.
    pub undecided: Vec<Named>,
    /// Records that the app could not read, write or merge, with its error.
    pub failed: Vec<FailedRecord>,
    /// Records from a newer version of the app. They stay as they are here, and an edit of
    /// one waits.
    pub needs_update: Vec<Named>,
    /// Records that are too large or for which the account has no room.
    pub no_room: Vec<Named>,
    /// Versions that the server changed, forged or took from the past.
    pub refused_versions: usize,
    /// Records that are larger than this device takes. They stay as they are here, and an
    /// edit of one waits. A newer version of the app may take them.
    pub too_large: usize,
    /// Versions of every collection that the server may still have under an older
    /// key, after a removal or new recovery words. Deletions count too. The next
    /// sync of any device that has the collection changes that. After a restore, a
    /// receiver waits for the sender, and can count too many until the sender
    /// changes the record.
    pub under_old_key: usize,
    /// Other devices kept writing. The next sync goes on.
    pub unfinished: bool,
}

/// One write that a collection needs.
enum Job {
    Edit(String),
    Delete(ContentMark),
    /// The same version again: one that a restore took from the server, or one
    /// that is there under an old key. It is no edit, so it keeps its history.
    Repair,
    Confirm,
}

struct Draft {
    collection: CollectionId,
    record: RecordId,
    held: Option<Held>,
    job: Job,
}

pub(crate) struct Run<'a> {
    pub config: &'a Config,
    pub state: &'a State,
    pub connection: &'a Connection,
    pub keys: Keys,
    pub cancel: &'a CancelToken,
    /// The deletions that the user approved and that did not happen yet, for a
    /// collection and whether they leave this device.
    pub approved: HashMap<(CollectionId, bool), usize>,
    pub report: SyncReport,
    generation: Generation,
    limits: Limits,
    listed_again: bool,
    /// Records that the report names in `no_room`. Only the next sync tries them
    /// again.
    refused: HashSet<(CollectionId, RecordId)>,
    /// The same for versions that are only sent again. An edit or a deletion on top
    /// of one can be smaller, and replaces it.
    unrepaired: HashMap<(CollectionId, RecordId), Named>,
    /// The server's rows that nobody here can read. Only the next sync asks for them
    /// again, but not for one that is too large.
    unreadable: HashMap<(CollectionId, RecordId), Unreadable>,
    /// Records that this device does not have, and that a removed one can have
    /// written, with the server's row.
    late: HashMap<(CollectionId, RecordId), Version>,
    /// Files that the server does not have. Records go on without them, or a lost
    /// file would hold back each later edit too. Only the next sync asks again.
    lost: HashSet<FileId>,
    /// Copies that the app may have, each with its conflict, which is open. On another
    /// device the user would see the same text twice, and could delete the copy.
    unsettled: HashMap<RecordId, RecordId>,
    /// What the app cannot read now, from its last answer.
    blocked: HashSet<RecordId>,
    names: HashMap<CollectionId, String>,
}

type Local = BTreeMap<RecordId, (String, ContentHash)>;

impl<'a> Run<'a> {
    pub fn new(
        config: &'a Config,
        state: &'a State,
        connection: &'a Connection,
        keys: Keys,
        cancel: &'a CancelToken,
        approved: HashMap<(CollectionId, bool), usize>,
    ) -> Self {
        Self {
            config,
            state,
            connection,
            keys,
            cancel,
            approved,
            report: SyncReport::default(),
            generation: Generation([0; 16]),
            limits: Limits {
                batch_writes: 0,
                batch_bytes: 0,
                record_bytes: 0,
            },
            listed_again: false,
            refused: HashSet::new(),
            unrepaired: HashMap::new(),
            unreadable: HashMap::new(),
            late: HashMap::new(),
            unsettled: HashMap::new(),
            blocked: HashSet::new(),
            names: HashMap::new(),
            lost: HashSet::new(),
        }
    }

    pub fn sync(mut self, collections: &[&dyn RecordStore]) -> Result<SyncReport, Cause> {
        let names = collections.iter().map(|it| it.collection_name());
        self.names = names
            .map(|it| (self.keys.collection_id(it), it.into()))
            .collect();
        for _ in 0..ROUNDS {
            self.report.forget_open_questions();
            match self.round(collections) {
                Ok(true) => return self.finish(),
                Ok(false)
                | Err(Cause::Call(CallError::Refused(
                    Refusal::GenerationChanged | Refusal::BatchOutOfOrder,
                ))) => {}
                Err(error) if lost_a_race(&error) => {}
                Err(error) => return Err(error),
            }
        }
        self.report.unfinished = true;
        self.finish()
    }

    fn finish(mut self) -> Result<SyncReport, Cause> {
        let key = |epoch| self.keys.account_keys.get(&epoch);
        let newest = key(self.keys.epoch());
        if self
            .keys
            .account_keys
            .values()
            .any(|key| Some(key) != newest)
        {
            let mut epochs = self.state.row_epochs()?;
            epochs.extend((self.unreadable.iter()).map(|(of, it)| (*of, it.key_epoch)));
            self.report.under_old_key = epochs.values().filter(|it| key(**it) != newest).count();
        }
        let too_large = self.unreadable.values().filter(|it| it.above.is_some());
        self.report.too_large = too_large.count();
        let mut named = Vec::new();
        for by in self.state.replaced()? {
            // The next sync with this collection says it.
            let Some(collection) = self.names.get(&by.collection) else {
                continue;
            };
            self.report.replaced.push(Named {
                collection: collection.clone(),
                name: Payload::open(&self.keys, &Place::from(&by), &by.ciphertext)?.name,
            });
            named.push((by.collection, by.record));
        }
        // All or none, or one could be in no report.
        self.state
            .change(|change| (named.iter()).try_for_each(|of| change.finish_replaced(*of)))?;
        Ok(self.report)
    }

    /// Returns whether nothing is left to do.
    fn round(&mut self, collections: &[&dyn RecordStore]) -> Result<bool, Cause> {
        self.start()?;
        self.download()?;
        for collection in collections {
            self.apply_incoming(*collection)?;
        }
        let mut done = true;
        for collection in collections {
            done &= self.upload(*collection)?;
        }
        Ok(done)
    }

    /// Between two steps, the app or the user can end the sync.
    fn step(&self) -> Result<(), Cause> {
        self.connection.door.look()?;
        self.cancel.step()
    }

    fn ask<T: DeserializeOwned>(&self, call: &Call) -> Result<Answer<T>, Cause> {
        self.connection.ask(self.cancel, call)
    }

    /// Asks for the server's generation and settles the unfinished batch.
    fn start(&mut self) -> Result<(), Cause> {
        let answer = self.connection.state(self.cancel)?;
        self.keys = self.connection.access().bundle.keys.clone();
        self.generation = answer.generation;
        self.limits = answer.value.limits;
        self.limits.record_bytes = self.limits.record_bytes.min(self.config.max_record_bytes);
        if self.limits.batch_writes == 0 {
            return Err(Cause::BadAnswer);
        }
        let last = answer.value.last_batch;
        let last_id = last.as_ref().map(|last| last.id);
        let progress = self.state.progress()?;
        let restored = progress.generation != Some(self.generation);
        let mut dropped = Vec::new();
        let follows = match (self.state.batch()?, &last) {
            (Some((batch, notes)), Some(last)) if last.id == batch.id => {
                self.settle(&batch, &notes, &last.results)?;
                true
            }
            (Some((batch, notes)), _) if last_id == batch.previous && !restored => {
                self.send(&batch, &notes)?;
                true
            }
            (Some((batch, notes)), _) => {
                dropped = batch.writes.into_iter().zip(notes).collect();
                false
            }
            (None, _) => progress.last_batch == last_id,
        };
        // An update of the app can allow more. Then the rows come in a new listing.
        let ours = self.config.max_record_bytes;
        let grew = (self.state.too_large()?.iter()).any(|(_, it)| it.above < Some(ours));
        if restored || !follows || grew {
            self.step()?;
            self.state.change(|change| {
                // Another device can have these writes. So they count as done,
                // and as lost with the restore: the listing tells which ones the
                // server has.
                for (write, note) in &dropped {
                    let held = Held::written(write, note, None);
                    change.hold(write.collection, &held, &write.ciphertext)?;
                }
                if restored || !follows {
                    change.follow(last_id)?;
                }
                change.start_listing(self.generation)
            })?;
        }
        self.unreadable.retain(|_, it| it.above.is_none());
        self.unreadable.extend(self.state.too_large()?);
        Ok(())
    }

    fn download(&mut self) -> Result<(), Cause> {
        loop {
            let progress = self.state.progress()?;
            let page: Answer<Changes> = self.ask(&Call::Changes {
                after: progress.cursor,
                bytes: self.config.page_bytes(),
            })?;
            if page.generation != self.generation {
                return Err(Refusal::GenerationChanged.into());
            }
            if page.key_epoch != self.keys.epoch() {
                return Err(Refusal::EpochChanged.into());
            }
            let page = page.value;
            let read = page.rows.last().map_or(progress.cursor, |row| row.seq);
            let behind = page.rows.iter().any(|row| row.seq <= progress.cursor);
            let both = |row: &Row| row.left_out.is_some() && !row.ciphertext.0.is_empty();
            let stuck = page.more && read == progress.cursor;
            if page.next != read || behind || stuck || page.rows.iter().any(both) {
                return Err(Cause::BadAnswer);
            }
            for row in &page.rows {
                self.look_at(row);
            }
            // Some notes can be old, so it lists again. Then it stops, because to forget one
            // of them could lose an edit later.
            let too_large = self.unreadable.values().filter(|it| it.above.is_some());
            if self.unreadable.len() > MOST_TOO_LARGE && too_large.count() > MOST_TOO_LARGE {
                if self.listed_again {
                    return Err(Cause::BadAnswer);
                }
                self.list_again()?;
                continue;
            }
            self.step()?;
            self.state.change(|change| {
                for row in &page.rows {
                    let of = (row.collection, row.record);
                    let unreadable = self.unreadable.get(&of);
                    change.too_large(of, unreadable)?;
                    if unreadable.is_some() {
                        change.read_again(row.collection, row.record)?;
                    } else {
                        change.receive(row)?;
                    }
                }
                change.set_cursor(read)?;
                if !page.more && progress.listing {
                    change.finish_listing()?;
                }
                Ok(())
            })?;
            if page.more {
                continue;
            }
            // The rows and the sum fit together unless the server lost rows and
            // gave out their numbers again, or this device refused one. It never
            // asks for either again, because they are below its cursor.
            let mut sum = self.state.rows_sum()?;
            for ((collection, record), it) in &self.unreadable {
                sum.toggle(it.row);
                let held = self.state.held(*collection, *record)?;
                (held.and_then(|held| held.row).into_iter()).for_each(|row| sum.toggle(row));
            }
            self.report.unfinished = sum != page.sum;
            if !self.report.unfinished || self.listed_again {
                return Ok(());
            }
            self.list_again()?;
        }
    }

    fn list_again(&mut self) -> Result<(), Cause> {
        self.listed_again = true;
        self.step()?;
        self.state
            .change(|change| change.start_listing(self.generation))?;
        self.unreadable.retain(|_, it| it.above.is_none());
        Ok(())
    }

    /// Decides whether a downloaded row may take up room on this device. Only
    /// one that opens may, because the server has no key to make such a row.
    fn look_at(&mut self, row: &Row) {
        let of = (row.collection, row.record);
        let most = self.config.max_record_bytes;
        let is_too_large = row.left_out.is_some() || row.ciphertext.0.len() > most;
        let place = Place::from(row);
        if !is_too_large && Payload::open(&self.keys, &place, &row.ciphertext).is_ok() {
            self.unreadable.remove(&of);
        } else {
            let it = Unreadable {
                row: Version {
                    seq: row.seq,
                    write_id: row.write_id,
                },
                key_epoch: row.key_epoch,
                hash: (row.left_out).unwrap_or_else(|| RowHash::of(row.key_epoch, &row.ciphertext)),
                above: is_too_large.then_some(most),
            };
            let before = self.unreadable.insert(of, it);
            let first = before.is_none_or(|it| it.above.is_some());
            self.report.refused_versions += usize::from(first && !is_too_large);
        }
    }

    /// A row that waits. Its key can be gone since the download.
    fn incoming(
        &mut self,
        collection: CollectionId,
        record: RecordId,
    ) -> Result<Option<(Row, Payload)>, Cause> {
        let Some(row) = self.state.incoming_row(collection, record)? else {
            return Ok(None);
        };
        if let Ok(payload) = Payload::open(&self.keys, &Place::from(&row), &row.ciphertext) {
            return Ok(Some((row, payload)));
        }
        self.look_at(&row);
        self.step()?;
        self.state
            .change(|change| change.read_again(collection, record))?;
        Ok(None)
    }

    /// What is there now, and what the user deleted.
    fn local(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
    ) -> Result<(Local, HashSet<RecordId>), Cause> {
        let (mut there, mut deleted) = (Local::new(), HashSet::new());
        self.blocked.clear();
        for (name, state) in collection.list().map_err(Cause::Collection)? {
            let record = self.keys.record_id(id, &name);
            match state {
                RecordState::There(hash) => {
                    there.insert(record, (name, hash));
                }
                RecordState::Deleted => {
                    deleted.insert(record);
                }
                RecordState::Blocked(why) => {
                    self.failed(collection, &name, why);
                    self.blocked.insert(record);
                }
            }
        }
        there.retain(|record, _| !self.blocked.contains(record));
        Ok((there, deleted))
    }

    /// Whether this many deletions are few enough to happen without asking.
    /// One always is, or the last record of a collection could never go.
    fn may_delete(&self, id: CollectionId, outgoing: bool, count: usize, of: usize) -> bool {
        let approved = self.approved.get(&(id, outgoing)).copied();
        count <= approved.unwrap_or(0).max(1)
            || (count <= self.config.delete_pause_count
                && count * 100 <= of * usize::from(self.config.delete_pause_percent))
    }

    /// Uses up a part of the user's yes, which is not one for later deletions.
    fn deleted(&mut self, id: CollectionId, outgoing: bool) {
        if let Some(left) = self.approved.get_mut(&(id, outgoing)) {
            *left = left.saturating_sub(1);
        }
    }

    fn apply_incoming(&mut self, collection: &dyn RecordStore) -> Result<(), Cause> {
        let id = self.keys.collection_id(collection.collection_name());
        let incoming = self.state.incoming(id)?;
        if collection.direction() == Direction::ReceiveOnly && !self.confirmed(id)? {
            self.report
                .waiting
                .push(collection.collection_name().to_owned());
            return Ok(());
        }
        if incoming.is_empty() {
            return self.settle_key(id);
        }
        let (mut local, _) = self.local(collection, id)?;
        let mut deletes = 0;
        for row in &incoming {
            let asks = row.deleted && local.contains_key(&row.record);
            deletes += usize::from(asks && !self.is_late(id, row.record, row.key_epoch)?);
        }
        let paused = collection.direction() != Direction::SendOnly
            && !self.may_delete(id, false, deletes, local.len());
        if paused {
            self.report.paused.push(PausedDeletes {
                collection: collection.collection_name().to_owned(),
                count: deletes,
                outgoing: false,
                account: self.connection.door.current(),
            });
        }
        for row in incoming {
            if self.blocked.contains(&row.record) {
                continue;
            }
            let asks = row.deleted && local.contains_key(&row.record);
            if !(paused && asks) || self.is_late(id, row.record, row.key_epoch)? {
                self.apply_row(collection, id, row.record, &mut local)?;
            }
        }
        self.settle_key(id)
    }

    /// Notes that this device has taken in all of a collection under the newest
    /// key, but for what it could not. An honest server takes no write under an
    /// older key after that.
    fn settle_key(&self, id: CollectionId) -> Result<(), Cause> {
        let epoch = self.keys.epoch();
        if self.state.settled(id)? == epoch {
            return Ok(());
        }
        let unreadable = self.unreadable.iter().filter(|(of, _)| of.0 == id);
        let unreadable = unreadable.map(|(of, it)| (of.1, it.key_epoch));
        let incoming = self.state.incoming(id)?.into_iter();
        let mut left = Vec::new();
        for (record, key_epoch) in incoming
            .map(|row| (row.record, row.key_epoch))
            .chain(unreadable)
        {
            if !self.is_late(id, record, key_epoch)?
                && let Some(hash) = self.row_hash(id, record)?
            {
                left.push((record, hash));
            }
        }
        self.step()?;
        Ok(self
            .state
            .change(|change| change.settle(id, epoch, &left))?)
    }

    /// Whether a removed device can have written the row of this record that waits,
    /// together with the server.
    fn is_late(&self, id: CollectionId, of: RecordId, key_epoch: u32) -> Result<bool, Cause> {
        let settled = self.state.settled(id)?;
        let key = |epoch| self.keys.account_keys.get(&epoch);
        if key_epoch >= settled || key(settled).is_none_or(|it| key(key_epoch) == Some(it)) {
            return Ok(false);
        }
        // A thief knows the rest of what it wrote, and can write another text under
        // the same id. So the bytes have to be the same.
        let hash = self.row_hash(id, of)?;
        Ok(hash.is_none() || self.state.left_over(id, of)? != hash)
    }

    fn row_hash(&self, id: CollectionId, record: RecordId) -> Result<Option<RowHash>, Cause> {
        if let Some(it) = self.unreadable.get(&(id, record)) {
            return Ok(Some(it.hash));
        }
        let row = self.state.incoming_row(id, record)?;
        Ok(row.map(|row| RowHash::of(row.key_epoch, &row.ciphertext)))
    }

    /// Whether the sender has confirmed this generation. Every row that it
    /// settled before that has a lower number, so it was downloaded too.
    fn confirmed(&mut self, collection: CollectionId) -> Result<bool, Cause> {
        let record = self.keys.confirmation_id(collection);
        let current = Body::Confirmation(self.generation);
        if let Some((row, payload)) = self.incoming(collection, record)?
            && !self.is_late(collection, record, row.key_epoch)?
        {
            return Ok(payload.body == current);
        }
        if self.unreadable.contains_key(&(collection, record)) {
            return Ok(false);
        }
        match self.state.held(collection, record)? {
            Some(held) => Ok(self.open_held(collection, &held)?.body == current),
            None => Ok(false),
        }
    }

    fn open_held(&self, collection: CollectionId, held: &Held) -> Result<Payload, Cause> {
        let place = Place {
            collection,
            record: held.record,
            write_id: held.write_id,
            key_epoch: held.key_epoch,
            deleted: held.deleted,
            file_id: held.file_id,
        };
        let ciphertext = self.state.ciphertext(collection, held.record)?;
        Ok(Payload::open(&self.keys, &place, &ciphertext)?)
    }

    /// Brings one downloaded row into the app and the state file.
    fn apply_row(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
        record: RecordId,
        local: &mut Local,
    ) -> Result<(), Cause> {
        let Some((row, mut payload)) = self.incoming(id, record)? else {
            return Ok(());
        };
        // A thief can claim more than this state file wrote. The next edits would
        // look older than that, so they get another author.
        let (author, revision) = self.state.progress()?.next;
        if (payload.history.0.iter()).any(|seen| seen.0 == author && seen.1 >= revision) {
            self.state.change(|change| change.new_author())?;
        }
        let held = self.state.held(id, record)?;
        let mut next = Held {
            record,
            write_id: row.write_id,
            key_epoch: row.key_epoch,
            deleted: row.deleted,
            file_id: row.file_id,
            mark: (payload.body.hash()).map(|hash| self.keys.content_mark(record, hash)),
            history: payload.history.clone(),
            row: Some(Version {
                seq: row.seq,
                write_id: row.write_id,
            }),
            repair: false,
            unanswered: false,
        };
        // The app can change it at any time.
        let direction = collection.direction();
        let ours = (local.get(&record)).map(|(_, hash)| self.keys.content_mark(record, *hash));
        let mut known = None;
        let late = self.is_late(id, record, row.key_epoch)?;
        if late && held.is_none() {
            // It stays where it is. An edit of the user goes over it.
            let version = Version {
                seq: row.seq,
                write_id: row.write_id,
            };
            let first = self.late.insert((id, record), version).is_none();
            self.report.refused_versions += usize::from(first);
            return Ok(());
        }
        if let Some(held) = held {
            next.history = next.history.joined(&held.history);
            // Nobody writes two contents under one id, but a removed device and the
            // server can. That is a conflict, like that of any two versions.
            let mut same = held.write_id == row.write_id
                && (next.mark, next.deleted) == (held.mark, held.deleted);
            if same && late {
                let own = self.open_held(id, &held)?;
                same = (own.body, own.history) == (payload.body.clone(), payload.history.clone());
            }
            if same {
                return self.hold(id, &next, &row.ciphertext);
            }
            let restored = row.generation != self.generation || payload.repair || held.unanswered;
            let both = direction == Direction::Both;
            match History::relation(&held.history, &payload.history) {
                Relation::Older => {
                    // This device may have ended a conflict between the two, and
                    // another the other way around. Then both would put theirs
                    // back in turns. So equal versions need nothing, and what
                    // the app still has unchanged is in conflict again.
                    let own = &self.open_held(id, &held)?.history;
                    let ended = History::relation(own, &payload.history) == Relation::Apart;
                    if ended && !late && next.mark == held.mark {
                        return self.hold(id, &next, &row.ciphertext);
                    }
                    // Else the device puts its newer version back, and nothing of
                    // ours is lost. Within one generation no server should do this.
                    if late || !(ended && both && ours.is_some() && ours == held.mark) {
                        self.report.refused_versions += usize::from(!restored);
                        return self.keep_ours(id, &next);
                    }
                }
                _ if late => {
                    self.report.refused_versions += 1;
                    return self.keep_ours(id, &next);
                }
                Relation::Newer => known = Some(held),
                Relation::Apart => {}
            }
        }
        if matches!(payload.body, Body::Confirmation(_)) {
            return self.hold(id, &next, &row.ciphertext);
        }
        // What the app has already need not come in, such as a file record from before the
        // collection had files. The next upload names its file.
        let is_here = matches!(payload.body, Body::Content(_)) && ours == next.mark;
        if direction != Direction::SendOnly && !is_here {
            let Some(body) = self.for_app(collection, &payload.name, payload.body) else {
                return Ok(());
            };
            payload.body = body;
        }
        let done = match direction {
            Direction::SendOnly => true,
            Direction::ReceiveOnly => self.take(collection, record, &payload, local)?,
            Direction::Both => {
                self.reconcile(collection, id, &row, &payload, known.as_ref(), &next, local)?
            }
        };
        if done {
            self.hold(id, &next, &row.ciphertext)?;
            self.unsettled.retain(|_, conflict| *conflict != record);
        }
        Ok(())
    }

    fn hold(&self, id: CollectionId, held: &Held, ciphertext: &Bytes) -> Result<(), Cause> {
        self.step()?;
        Ok(self.state.change(|change| {
            change.hold(id, held, ciphertext)?;
            change.finish_incoming(id, held.record)
        })?)
    }

    fn app<T>(
        &mut self,
        collection: &dyn RecordStore,
        name: &str,
        result: Result<T, BoxError>,
    ) -> Option<T> {
        let failed = |error: BoxError| self.failed(collection, name, error.to_string());
        result.map_err(failed).ok()
    }

    fn failed(&mut self, collection: &dyn RecordStore, name: &str, reason: String) {
        let record = named(collection, name);
        once(&mut self.report.failed, FailedRecord { record, reason });
    }

    /// What the app gets, or nothing for a record that does not belong into the collection.
    fn for_app(&mut self, collection: &dyn RecordStore, name: &str, body: Body) -> Option<Body> {
        if matches!(body, Body::File(_)) && !collection.has_files() {
            once(&mut self.report.needs_update, named(collection, name));
            return None;
        }
        self.app(collection, name, for_app(collection, body))
    }

    /// Reads a record again after the app said that it changed.
    fn look_again(
        &mut self,
        collection: &dyn RecordStore,
        record: RecordId,
        name: &str,
        local: &mut Local,
    ) -> bool {
        match self.app(collection, name, collection.read(name)) {
            Some(Some(content)) => {
                local.insert(record, (name.to_owned(), ContentHash::of(&content)));
                true
            }
            Some(None) => {
                local.remove(&record);
                true
            }
            None => false,
        }
    }

    /// Writes to the app. Returns nothing when the app failed, which leaves
    /// the row for the next sync.
    fn write_app(
        &mut self,
        collection: &dyn RecordStore,
        record: RecordId,
        name: &str,
        content: Option<&[u8]>,
        local: &mut Local,
    ) -> Result<Option<ApplyOutcome>, Cause> {
        self.step()?;
        let expected = local.get(&record).map(|(_, hash)| *hash);
        let applied = match (content, expected) {
            (Some(content), _) => collection.apply_write(name, content, expected),
            (None, Some(expected)) => collection.apply_delete(name, expected),
            (None, None) => return Ok(Some(ApplyOutcome::Applied)),
        };
        let applied = self.app(collection, name, applied);
        if applied == Some(ApplyOutcome::Applied) {
            self.report.applied += 1;
            match content {
                Some(content) => {
                    local.insert(record, (name.to_owned(), ContentHash::of(content)));
                }
                None => {
                    local.remove(&record);
                    self.deleted(self.keys.collection_id(collection.collection_name()), false);
                }
            }
        }
        Ok(applied)
    }

    /// Makes the app's record equal to the server's, whatever it was.
    fn take(
        &mut self,
        collection: &dyn RecordStore,
        record: RecordId,
        payload: &Payload,
        local: &mut Local,
    ) -> Result<bool, Cause> {
        let remote = match &payload.body {
            Body::Content(content) => Some(&content[..]),
            Body::Deleted(_) => None,
            Body::File(_) | Body::Confirmation(_) => return Ok(false),
        };
        for _ in 0..TRIES {
            let ours = local.get(&record).map(|(_, hash)| *hash);
            if ours == remote.map(ContentHash::of) {
                return Ok(true);
            }
            match self.write_app(collection, record, &payload.name, remote, local)? {
                Some(ApplyOutcome::Applied) => return Ok(true),
                Some(ApplyOutcome::ChangedLocally) => {
                    if !self.look_again(collection, record, &payload.name, local) {
                        return Ok(false);
                    }
                }
                None => return Ok(false),
            }
        }
        Ok(false)
    }

    /// The device goes on with its own version, and puts it back if it may.
    fn keep_ours(&mut self, id: CollectionId, theirs: &Held) -> Result<(), Cause> {
        self.step()?;
        Ok(self.state.change(|change| {
            change.needs_repair(id, theirs.record, theirs.row)?;
            change.finish_incoming(id, theirs.record)
        })?)
    }

    /// Brings a newer row and a possible local edit together. Returns whether
    /// the state may record the row.
    ///
    /// `known` is the version that both sides started from. It is nothing for
    /// a record that is new here, after the state file was lost, and when the
    /// row's author had not seen our version.
    #[allow(clippy::too_many_arguments)]
    fn reconcile(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
        row: &Row,
        payload: &Payload,
        known: Option<&Held>,
        next: &Held,
        local: &mut Local,
    ) -> Result<bool, Cause> {
        let record = row.record;
        let name = &payload.name;
        for _ in 0..TRIES {
            let ours = local
                .get(&record)
                .map(|(_, hash)| self.keys.content_mark(record, *hash));
            if ours == next.mark || known.is_some_and(|held| held.mark == next.mark) {
                return Ok(true);
            }
            let edited = known.map_or(ours.is_some(), |held| ours.is_some() && ours != held.mark);
            let applied = match &payload.body {
                Body::Content(remote) if edited => {
                    let Some(content) = self.app(collection, name, collection.read(name)) else {
                        return Ok(false);
                    };
                    let hash = content.as_ref().map(|content| ContentHash::of(content));
                    if let Some(content) = content
                        && hash == local.get(&record).map(|(_, hash)| *hash)
                    {
                        // The app would get it as a file record.
                        if !self.is_valid(collection, name, &content) {
                            return Ok(false);
                        }
                        let base = self.base(collection, id, known)?;
                        let mut best = None::<(Copy, String, Vec<u8>)>;
                        let merged = 'merge: {
                            for attempt in 0..NAMES {
                                let device = self.connection.access().id;
                                let version = row.write_id;
                                let conflict = Conflict {
                                    name,
                                    base: base.as_deref(),
                                    local: &content,
                                    remote,
                                    device: &payload.device,
                                    copy_number: self
                                        .keys
                                        .copy_number(device, record, version, attempt),
                                };
                                let merge = collection.merge(&conflict);
                                let Some(merge) = self.app(collection, name, merge) else {
                                    return Ok(false);
                                };
                                let (copy, content) = match merge {
                                    MergeOutcome::Merged(merged) => break 'merge Some(merged),
                                    MergeOutcome::KeepRemote => break 'merge None,
                                    MergeOutcome::KeepBoth { copy, content } => (copy, content),
                                    MergeOutcome::Later => {
                                        let name = named(collection, name);
                                        once(&mut self.report.undecided, name);
                                        return Ok(false);
                                    }
                                };
                                if !self.is_valid(collection, name, &content) {
                                    return Ok(false);
                                }
                                let found =
                                    self.look_for_copy(collection, id, &copy, &content, local)?;
                                if found == Copy::Waits {
                                    return Ok(false);
                                }
                                if best.as_ref().is_none_or(|(best, ..)| found < *best) {
                                    best = Some((found, copy, content));
                                }
                                // Another call of the app could lose it after this look.
                                if matches!(best, Some((Copy::Here, ..))) {
                                    break;
                                }
                            }
                            let (found, copy, content) = best.expect("there are names");
                            if found == Copy::Taken {
                                let taken = "the name for the copy is taken";
                                self.failed(collection, &copy, taken.into());
                                return Ok(false);
                            }
                            if found != Copy::Here {
                                let copy_id = self.keys.record_id(id, &copy);
                                let content = Some(&content[..]);
                                let applied =
                                    self.write_app(collection, copy_id, &copy, content, local)?;
                                if applied != Some(ApplyOutcome::Applied) {
                                    self.unsettled.insert(copy_id, record);
                                    return Ok(false);
                                }
                            }
                            self.report.conflict_copies.push(named(collection, &copy));
                            return Ok(true);
                        };
                        if let Some(merged) = merged {
                            // Else it would take the place of the only good one.
                            if !self.is_valid(collection, name, &merged) {
                                return Ok(false);
                            }
                            let applied = match merged == content {
                                true => Some(ApplyOutcome::Applied),
                                false => {
                                    self.write_app(collection, record, name, Some(&merged), local)?
                                }
                            };
                            self.report.merged +=
                                usize::from(applied == Some(ApplyOutcome::Applied));
                            applied
                        } else {
                            // Before the write, because no later sync finds a trace of it.
                            let is_new = self.state.note_replaced(row)?;
                            let applied =
                                self.write_app(collection, record, name, Some(remote), local);
                            let is_written = match &applied {
                                Ok(Some(applied)) => *applied == ApplyOutcome::Applied,
                                // The app can have written it before its error. Only the old
                                // content says that it has not.
                                Ok(None) => {
                                    !self.look_again(collection, record, name, local)
                                        || local.get(&record).map(|it| it.1) != hash
                                }
                                Err(_) => false,
                            };
                            if is_new && !is_written {
                                self.state
                                    .change(|change| change.finish_replaced((id, record)))?;
                            }
                            applied?
                        }
                    } else {
                        Some(ApplyOutcome::ChangedLocally)
                    }
                }
                Body::Content(remote) => {
                    self.write_app(collection, record, name, Some(remote), local)?
                }
                // An edit wins over a deletion. Without a common version, only
                // the marker tells whether there was an edit.
                Body::Deleted(mark) if edited && (known.is_some() || ours != Some(*mark)) => {
                    if known.is_none() {
                        self.report.kept.push(named(collection, name));
                    }
                    return Ok(true);
                }
                Body::Deleted(_) => self.write_app(collection, record, name, None, local)?,
                Body::File(_) | Body::Confirmation(_) => return Ok(false),
            };
            match applied {
                Some(ApplyOutcome::Applied) => return Ok(true),
                Some(ApplyOutcome::ChangedLocally) => {
                    if !self.look_again(collection, record, name, local) {
                        return Ok(false);
                    }
                }
                None => return Ok(false),
            }
        }
        Ok(false)
    }

    /// Whether an app with files gave a file record. The report says when not.
    fn is_valid(&mut self, collection: &dyn RecordStore, name: &str, content: &[u8]) -> bool {
        !collection.has_files()
            || (self.app(collection, name, for_server(collection, content.into()))).is_some()
    }

    fn base(
        &self,
        collection: &dyn RecordStore,
        id: CollectionId,
        known: Option<&Held>,
    ) -> Result<Option<Vec<u8>>, Cause> {
        let Some(held) = known else { return Ok(None) };
        // It can be from before the collection had files.
        Ok(match for_app(collection, self.open_held(id, held)?.body) {
            Ok(Body::Content(content)) => Some(content),
            _ => None,
        })
    }

    /// What the app has under the name of a copy.
    fn look_for_copy(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
        copy: &str,
        content: &[u8],
        local: &mut Local,
    ) -> Result<Copy, Cause> {
        let copy_id = self.keys.record_id(id, copy);
        if self.blocked.contains(&copy_id) {
            return Ok(Copy::Taken);
        }
        let hash = ContentHash::of(content);
        let mut arrives = false;
        if let Some((row, payload)) = self.incoming(id, copy_id)?
            && !self.is_late(id, copy_id, row.key_epoch)?
        {
            match for_app(collection, payload.body) {
                Ok(Body::Content(there)) if ContentHash::of(&there) == hash => arrives = true,
                Ok(Body::Content(_)) | Err(_) => return Ok(Copy::Taken),
                _ => return Ok(Copy::Waits),
            }
        }
        // The list can be older than the app's loss of this copy, and the other side of the
        // conflict is nowhere else.
        if local.get(&copy_id).is_some_and(|(_, there)| *there == hash)
            && !self.look_again(collection, copy_id, copy, local)
        {
            return Ok(Copy::Waits);
        }
        if let Some((_, there)) = local.get(&copy_id) {
            return Ok(if *there == hash {
                Copy::Here
            } else {
                Copy::Taken
            });
        }
        // The app can have lost a record that has other text. A deleted one leaves
        // its name free.
        let held = self.state.held(id, copy_id)?.filter(|held| !held.deleted);
        let mark = Some(self.keys.content_mark(copy_id, hash));
        Ok(match held {
            Some(held) if held.mark != mark => Copy::Taken,
            None if !arrives => Copy::Free,
            _ => Copy::Lost,
        })
    }

    /// Uploads everything that a collection has to say. Returns whether the
    /// server took all of it.
    fn upload(&mut self, collection: &dyn RecordStore) -> Result<bool, Cause> {
        let id = self.keys.collection_id(collection.collection_name());
        if collection.direction() == Direction::ReceiveOnly && !self.confirmed(id)? {
            return Ok(true);
        }
        // A repair comes before the edits that wait on top of it. Each of the two
        // can go a second time, without its file.
        for _ in 0..4 {
            let lost = self.lost.len();
            let (drafts, _) = self.drafts(collection, id)?;
            let repaired = drafts.iter().any(|draft| matches!(draft.job, Job::Repair));
            if !self.write(collection, drafts)? {
                return Ok(false);
            }
            if !repaired && self.lost.len() == lost {
                break;
            }
        }
        if !self.lost.is_empty() && collection.has_files() {
            for held in self.state.all_held(id)? {
                if let Some((name, Some(file))) = self.unheld_file(collection, id, &held)?
                    && self.lost.contains(&file)
                {
                    self.failed(collection, &name, LOST_FILE.into());
                }
            }
        }
        if collection.direction() == Direction::SendOnly && !self.confirmed(id)? {
            let (drafts, held_back) = self.drafts(collection, id)?;
            if drafts.is_empty() && !held_back {
                let record = self.keys.confirmation_id(id);
                let draft = Draft {
                    collection: id,
                    record,
                    held: self.state.held(id, record)?,
                    job: Job::Confirm,
                };
                return self.write(collection, vec![draft]);
            }
        }
        Ok(true)
    }

    /// Finds what differs from the last sync, and whether something else had
    /// to be left out.
    fn drafts(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
    ) -> Result<(Vec<Draft>, bool), Cause> {
        let (mut local, deleted) = self.local(collection, id)?;
        let waiting: HashSet<RecordId> = self
            .state
            .incoming(id)?
            .into_iter()
            .map(|row| row.record)
            .filter(|record| !self.late.contains_key(&(id, *record)))
            .chain((self.unreadable.keys()).filter_map(|of| (of.0 == id).then_some(of.1)))
            .chain(self.unsettled.keys().copied())
            .collect();
        let all_held = self.state.all_held(id)?;
        let existing = all_held.iter().filter(|held| held.mark.is_some()).count();
        let (mut drafts, mut deletes, mut stuck) = (Vec::new(), 0, false);
        for held in all_held {
            let ours = local.remove(&held.record);
            if waiting.contains(&held.record) {
                continue;
            }
            let key = |epoch| self.keys.account_keys.get(&epoch);
            let old_key = key(held.key_epoch) != key(self.keys.epoch());
            let missing =
                ours.is_none() && held.mark.is_some() && !self.blocked.contains(&held.record);
            let gone = missing
                && match collection.direction() {
                    Direction::SendOnly => true,
                    Direction::Both => deleted.contains(&held.record),
                    // The server wins, but only with what it still has. The
                    // sender may have taken the rest back.
                    Direction::ReceiveOnly => held.repair,
                };
            if missing && !gone {
                self.put_back(collection, id, &held)?;
            }
            let mark = ours
                .as_ref()
                .map(|(_, hash)| self.keys.content_mark(held.record, *hash));
            let unrepaired = self.unrepaired.contains_key(&(id, held.record));
            let job = match (ours, held.mark) {
                // Before the edit that may wait on top of it, or that is too large.
                _ if (held.repair || old_key) && !unrepaired => Job::Repair,
                (Some((name, _)), _) if mark != held.mark => Job::Edit(name),
                (None, Some(mark)) if gone => Job::Delete(mark),
                _ if unrepaired => {
                    stuck |= held.repair;
                    continue;
                }
                _ => match self.unheld_file(collection, id, &held)? {
                    Some((_, Some(file))) if !self.lost.contains(&file) => Job::Repair,
                    Some((name, None)) if mark.is_some() => Job::Edit(name),
                    _ => continue,
                },
            };
            // A receiver only stores again what the server has, because the sender
            // can be gone.
            let receives = collection.direction() == Direction::ReceiveOnly;
            if !receives || (!held.repair && matches!(job, Job::Repair)) {
                // Also one that comes after a repair, because the user is asked once.
                deletes += usize::from(gone && !receives);
                drafts.push(Draft {
                    collection: id,
                    record: held.record,
                    held: Some(held),
                    job,
                });
            }
        }
        for (record, (name, _)) in local {
            if !waiting.contains(&record) && collection.direction() != Direction::ReceiveOnly {
                drafts.push(Draft {
                    collection: id,
                    record,
                    held: None,
                    job: Job::Edit(name),
                });
            }
        }
        let paused = !self.may_delete(id, true, deletes, existing);
        if paused {
            drafts.retain(|draft| !matches!(draft.job, Job::Delete(_)));
            let entry = PausedDeletes {
                collection: collection.collection_name().to_owned(),
                count: deletes,
                outgoing: true,
                account: self.connection.door.current(),
            };
            if !self.report.paused.contains(&entry) {
                self.report.paused.push(entry);
            }
        }
        let waits = stuck || !waiting.is_empty() || !self.blocked.is_empty();
        Ok((drafts, paused || waits))
    }

    /// The name and the file of a record that went on without its file. It has no file
    /// when it is from before the collection had files.
    fn unheld_file(
        &self,
        collection: &dyn RecordStore,
        id: CollectionId,
        held: &Held,
    ) -> Result<Option<(String, Option<FileId>)>, Cause> {
        if !collection.has_files() || held.file_id.is_some() || held.mark.is_none() {
            return Ok(None);
        }
        let payload = self.open_held(id, held)?;
        let file = payload.body.file_id();
        Ok(Some((payload.name, file)))
    }

    /// Writes a record again that is missing here and that nobody deleted. A
    /// device that stops while it applies a deletion leaves one, when a restore
    /// then takes the deletion from the server.
    fn put_back(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
        held: &Held,
    ) -> Result<(), Cause> {
        let payload = self.open_held(id, held)?;
        let body = self.for_app(collection, &payload.name, payload.body);
        if let Some(Body::Content(content)) = &body {
            let local = &mut Local::new();
            self.write_app(collection, held.record, &payload.name, Some(content), local)?;
        }
        Ok(())
    }

    /// Encrypts one write. Returns nothing when the record is gone again.
    fn encrypt(
        &mut self,
        collection: &dyn RecordStore,
        draft: &Draft,
    ) -> Result<Option<(Write, Note)>, Cause> {
        let held = draft.held.as_ref().map(|held| &held.history);
        let history = held.cloned().unwrap_or_default();
        let sent = self.state.sent(draft.collection, draft.record)?;
        let mut note = Note {
            mark: None,
            history: history.joined(&sent).edited(self.state.progress()?.next),
        };
        let mut write_id = WriteId::random();
        let mut payload = Payload {
            name: String::new(),
            device: self.connection.access().name(),
            repair: false,
            history: note.history.latest(),
            body: Body::Confirmation(self.generation),
        };
        match (&draft.job, &draft.held) {
            (Job::Edit(name), _) => {
                let Some(Some(content)) = self.app(collection, name, collection.read(name)) else {
                    return Ok(None);
                };
                let hash = ContentHash::of(&content);
                note.mark = Some(self.keys.content_mark(draft.record, hash));
                payload.name.clone_from(name);
                let body = for_server(collection, content);
                let Some(body) = self.app(collection, name, body) else {
                    return Ok(None);
                };
                payload.body = body;
            }
            (Job::Delete(mark), Some(held)) => {
                payload.name = self.open_held(draft.collection, held)?.name;
                payload.body = Body::Deleted(*mark);
            }
            (Job::Repair, Some(held)) => {
                payload = Payload {
                    repair: true,
                    ..self.open_held(draft.collection, held)?
                };
                write_id = held.write_id;
                note.mark = held.mark;
                note.history = history;
            }
            (Job::Confirm, _) => {}
            _ => return Ok(None),
        }
        let file_id = (payload.body.file_id()).filter(|file| !self.lost.contains(file));
        if let (Job::Repair, Some(held)) = (&draft.job, &draft.held) {
            // Another record of this batch was first to hear that the file is lost.
            let same_key = held.key_epoch == self.keys.epoch();
            if !held.repair && same_key && held.file_id == file_id {
                return Ok(None);
            }
        }
        let deleted = matches!(payload.body, Body::Deleted(_));
        let place = Place {
            collection: draft.collection,
            record: draft.record,
            write_id,
            key_epoch: self.keys.epoch(),
            deleted,
            file_id,
        };
        let ciphertext = payload.seal(&self.keys, &place, self.config.padding_bytes)?;
        if ciphertext.0.len() > self.limits.record_bytes {
            let repairs = matches!(draft.job, Job::Repair);
            self.refuse(draft.collection, draft.record, repairs, payload.name);
            return Ok(None);
        }
        let of = (draft.collection, draft.record);
        if let Some(name) = self.unrepaired.remove(&of) {
            let names = &mut self.report.no_room;
            (names.iter().position(|it| *it == name)).map(|at| names.remove(at));
        }
        let write = Write {
            collection: draft.collection,
            record: draft.record,
            base: match &draft.held {
                Some(held) => held.row,
                None => self.late.get(&of).copied(),
            },
            write_id,
            key_epoch: place.key_epoch,
            deleted,
            file_id,
            ciphertext,
        };
        Ok(Some((write, note)))
    }

    /// Leaves a write that has no room for the next sync. An unfinished batch can be from a
    /// collection that this one does not have. The next sync that has it says so.
    fn refuse(&mut self, id: CollectionId, record: RecordId, repairs: bool, name: String) {
        let of = (id, record);
        let Some(collection) = self.names.get(&id).cloned() else {
            return;
        };
        let name = Named { collection, name };
        if !self.unrepaired.contains_key(&of) {
            self.report.no_room.push(name.clone());
        }
        if repairs {
            self.unrepaired.insert(of, name);
        } else {
            self.refused.insert(of);
        }
    }

    fn write(&mut self, collection: &dyn RecordStore, drafts: Vec<Draft>) -> Result<bool, Cause> {
        let mut done = true;
        let (mut writes, mut notes, mut bytes) = (Vec::new(), Vec::new(), 0);
        for draft in drafts {
            if self.refused.contains(&(draft.collection, draft.record)) {
                continue;
            }
            let Some((write, note)) = self.encrypt(collection, &draft)? else {
                continue;
            };
            let size = write.ciphertext.0.len();
            if writes.len() >= self.limits.batch_writes
                || (bytes + size > self.limits.batch_bytes && !writes.is_empty())
            {
                done &= self.send_new(std::mem::take(&mut writes), std::mem::take(&mut notes))?;
                bytes = 0;
            }
            bytes += size;
            writes.push(write);
            notes.push(note);
        }
        if !writes.is_empty() {
            done &= self.send_new(writes, notes)?;
        }
        Ok(done)
    }

    fn send_new(&mut self, writes: Vec<Write>, notes: Vec<Note>) -> Result<bool, Cause> {
        let batch = WriteBatch {
            id: BatchId::random(),
            previous: self.state.progress()?.last_batch,
            generation: self.generation,
            writes,
        };
        self.step()?;
        self.state
            .change(|change| change.save_batch(&batch, &notes))?;
        self.send(&batch, &notes)
    }

    fn send(&mut self, batch: &WriteBatch, notes: &[Note]) -> Result<bool, Cause> {
        let answer: Answer<Vec<WriteResult>> = self.ask(&Call::Write(batch.clone()))?;
        self.settle(batch, notes, &answer.value)?;
        Ok(!answer
            .value
            .iter()
            .any(|result| matches!(result, WriteResult::Stale { .. } | WriteResult::OldEpoch)))
    }

    /// Records what the server did with each write of a batch.
    fn settle(
        &mut self,
        batch: &WriteBatch,
        notes: &[Note],
        results: &[WriteResult],
    ) -> Result<(), Cause> {
        if results.len() != batch.writes.len() || notes.len() != batch.writes.len() {
            return Err(Cause::BadAnswer);
        }
        let mut cursor = self.state.progress()?.cursor;
        self.step()?;
        self.state.change(|change| {
            for ((write, note), result) in batch.writes.iter().zip(notes).zip(results) {
                match result {
                    WriteResult::Accepted { seq } => {
                        // Nobody else wrote in between, so there is no need to
                        // download our own row.
                        if *seq == cursor + 1 {
                            cursor = *seq;
                        }
                        let row = Version {
                            seq: *seq,
                            write_id: write.write_id,
                        };
                        let held = Held::written(write, note, Some(row));
                        change.hold(write.collection, &held, &write.ciphertext)?;
                        // A late one, that this write went over.
                        change.finish_incoming(write.collection, write.record)?;
                    }
                    WriteResult::Stale { current: None } => {
                        change.needs_repair(write.collection, write.record, None)?;
                    }
                    // Another device has put it back after a restore.
                    WriteResult::Stale { current: Some(row) } if row.write_id == write.write_id => {
                        let held = Held::written(write, note, Some(*row));
                        change.hold(write.collection, &held, &write.ciphertext)?;
                    }
                    WriteResult::Stale { current: Some(_) }
                    | WriteResult::OldEpoch
                    | WriteResult::NoFile
                    | WriteResult::Full => {}
                }
            }
            change.set_cursor(cursor)?;
            change.finish_batch(Some(batch.id))
        })?;
        self.report.uploaded += results
            .iter()
            .filter(|result| matches!(result, WriteResult::Accepted { .. }))
            .count();
        for (write, result) in batch.writes.iter().zip(results) {
            if write.deleted && matches!(result, WriteResult::Accepted { .. }) {
                self.deleted(write.collection, true);
            }
            if *result == WriteResult::NoFile {
                // A write without a file cannot get this answer.
                self.lost.insert(write.file_id.ok_or(Cause::BadAnswer)?);
            }
            if *result != WriteResult::Full {
                continue;
            }
            let place = Place {
                collection: write.collection,
                record: write.record,
                write_id: write.write_id,
                key_epoch: write.key_epoch,
                deleted: write.deleted,
                file_id: write.file_id,
            };
            let payload = Payload::open(&self.keys, &place, &write.ciphertext)?;
            let held = self.state.held(write.collection, write.record)?;
            let repairs = held.is_some_and(|held| held.write_id == write.write_id);
            self.refuse(write.collection, write.record, repairs, payload.name);
        }
        Ok(())
    }
}

impl SyncReport {
    /// A new round asks these again.
    fn forget_open_questions(&mut self) {
        self.paused.clear();
        self.waiting.clear();
        self.undecided.clear();
        self.failed.clear();
        self.needs_update.clear();
    }
}

fn named(collection: &dyn RecordStore, name: &str) -> Named {
    let (collection, name) = (collection.collection_name().to_owned(), name.to_owned());
    Named { collection, name }
}

/// A sync can look at a record many times, and the report has it once.
fn once<T: PartialEq>(all: &mut Vec<T>, it: T) {
    if !all.contains(&it) {
        all.push(it);
    }
}

/// What the app gets: a file record is a content like any other. Fails for a record
/// that does not belong into the collection.
fn for_app(collection: &dyn RecordStore, body: Body) -> Result<Body, BoxError> {
    match body {
        Body::File(record) if collection.has_files() => Ok(Body::Content(record.encode())),
        Body::File(_) => Err("this needs a newer version of the app".into()),
        Body::Content(_) if collection.has_files() => Err(NO_FILE_RECORD.into()),
        body => Ok(body),
    }
}

/// The other way.
fn for_server(collection: &dyn RecordStore, content: Vec<u8>) -> Result<Body, BoxError> {
    if !collection.has_files() {
        return Ok(Body::Content(content));
    }
    let record = FileRecord::decode(&content);
    Ok(Body::File(record.ok_or(NO_FILE_RECORD)?))
}
