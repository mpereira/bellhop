//! One sync: settle what is unfinished, download, apply, upload.
//!
//! Every step first reaches the disk and then has its effect, or can be
//! repeated without harm. Stopping between any two steps loses nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::mem::Discriminant;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bellhop_protocol::envelope::{Body, Payload, Place};
use bellhop_protocol::file::{FileRecord, Padded};
use bellhop_protocol::history::{History, Relation};
use bellhop_protocol::ids::{
    Author, BatchId, Bytes, CollectionId, FileId, Generation, RecordId, RowHash, WriteId,
};
use bellhop_protocol::keys::{ContentHash, ContentMark, Keys};
use bellhop_protocol::wire::{
    Answer, Call, Changes, FileCall, Limits, Refusal, Row, Version, Write, WriteBatch, WriteResult,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::access::{Connection, lost_a_race};
use crate::config::Config;
use crate::door::{CurrentAccount, lock};
use crate::error::Cause;
use crate::folder::WaitingFile;
use crate::keep::after;
use crate::state::{Held, Note, State, Unreadable, What};
use crate::status::{FailedRecord, LOST_FILE, RecordId as Named, ServerHas, TAKEN};
use crate::store::{
    ApplyOutcome, BoxError, Conflict, Direction, Listed, MergeOutcome, NotHere, RecordState,
    RecordStore, UNTIL_NEXT_LOOK, bytes,
};
use crate::transport::CallError;

mod files;

use files::{Want, Wants};
pub(crate) use files::{file_key, forget_all, has_room, whole};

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

/// Stops the calls that got it, from another thread, between two steps, such as two requests or
/// two parts of a file. A clone is the same one. Every call that asks the server takes one, always last.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    #[cfg(feature = "testing")]
    steps: Option<Arc<std::sync::atomic::AtomicI64>>,
}

impl CancelToken {
    /// A token that nobody has cancelled. Make a new one for each call or page, because a
    /// cancelled one stays cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks every call that has this token or a clone of it to stop before its next step. A call
    /// that stops fails with [`ErrorAction::Ignore`](crate::ErrorAction::Ignore). A request that
    /// is under way still ends, so what it asked for can have happened, and the call can succeed.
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
    pub(crate) fn step(&self) -> Result<(), Cause> {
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
/// knows its account and which records they are, so two with the same number can differ. A window
/// can hold it as JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PausedDeletes {
    /// The collection that they are in.
    pub collection: String,
    /// How many records they would delete. Name the number when you ask your user.
    pub count: usize,
    /// They would leave this device. Otherwise they come from another one.
    pub outgoing: bool,
    pub(crate) account: CurrentAccount,
    /// Which records they are, in one value: [`hash_of`].
    pub(crate) records: Bytes,
}

/// What a sync did, and what needs attention.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
#[must_use]
pub struct SyncReport {
    /// How many versions the server took from this device. Deletions count, and so do versions
    /// that it stored once more, such as under a new key.
    pub uploaded: usize,
    /// How many changes of other devices this one wrote into your app, with the deletions.
    pub applied: usize,
    /// How many conflicts your app merged into one content.
    pub merged: usize,
    /// The conflict copies: new records that hold the other side of a conflict.
    pub conflict_copies: Vec<Named>,
    /// Records whose content here gave way to that of another device, because
    /// [`ConflictPolicy::keep_one`](crate::ConflictPolicy::keep_one) or
    /// [`MergeOutcome::KeepRemote`] says so. After a sync that failed, the next report has
    /// them.
    pub replaced: Vec<Named>,
    /// Records that another device deleted and this one kept, because it could not tell
    /// whether they had been edited, or because a file had no other name here.
    pub kept: Vec<Named>,
    /// Deletions that wait for a yes, because they are many. Ask your user, and pass the value
    /// to [`Bellhop::approve_deletes`](crate::Bellhop::approve_deletes).
    pub paused: Vec<PausedDeletes>,
    /// Collections that wait for their sender's confirmation.
    pub waiting: Vec<String>,
    /// Records that could not be read, written or merged, and large files that could not move,
    /// each with the reason.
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
    /// There was no time for more bytes of large files. The next sync comes at once.
    pub(crate) has_more: bool,
}

/// One write that a collection needs.
enum Job {
    Edit(Here),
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
    pub connection: &'a Arc<Connection>,
    pub keys: Keys,
    pub cancel: &'a CancelToken,
    /// What the user said yes to, for a collection and whether the deletions leave this device:
    /// the [`hash_of`] the records.
    pub approved: HashMap<(CollectionId, bool), Bytes>,
    /// The same as single records, once they were found again, without those that are deleted. A
    /// sync that starts again has only the rest of them.
    released: HashSet<(CollectionId, bool, RecordId)>,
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
    /// From the look before the server was asked, with the edits until then and the files that
    /// waited there. It saves the next look of a sync that finds nothing to do.
    first: HashMap<CollectionId, (u64, Vec<WaitingFile>, Vec<Listed>)>,
    /// Copies that the app may have, each with its conflict, which is open. On another
    /// device the user would see the same text twice, and could delete the copy.
    unsettled: HashMap<RecordId, RecordId>,
    /// Another file is here than the one that waits on the server under this name. Both stay,
    /// so the one on the server gets a name of its own first.
    apart: HashSet<RecordId>,
    /// The files that are only on the server, also under a name that something else has here.
    left: HashMap<RecordId, WaitingFile>,
    /// An edit waits until the server has the new name of the file that it replaces.
    is_behind: bool,
    /// What the app cannot read now, from its last answer, and whether only for a moment.
    blocked: HashMap<RecordId, bool>,
    names: HashMap<CollectionId, String>,
    wants: Wants,
    /// What has moved in this sync, and how. It waits for the next one before it moves again, or
    /// two files with one name would go round for ever.
    moved: HashSet<(CollectionId, RecordId, Discriminant<Want>)>,
    /// Large files that could not move, from the last try.
    not_moved: Vec<(Named, String)>,
}

/// What the app has under one name.
#[derive(Clone)]
struct Here {
    name: String,
    hash: ContentHash,
    /// Set when the content is that of a file.
    file: Option<FileId>,
    /// Set for a large file. When `file` is not, no record can name it yet, because the server
    /// does not have all of its bytes.
    path: Option<PathBuf>,
    /// Nobody asks the app to read it as a note. Also set when only the server has its bytes, or
    /// when this sync has just written it.
    is_large: bool,
}

impl Here {
    fn is_new(&self) -> bool {
        self.path.is_some() && self.file.is_none()
    }

    fn of(name: &str, body: &Body) -> Option<Self> {
        Some(Self {
            name: name.to_owned(),
            hash: body.hash()?,
            file: body.file_id(),
            path: None,
            is_large: false,
        })
    }
}

type Local = BTreeMap<RecordId, Here>;

impl<'a> Run<'a> {
    pub fn new(
        config: &'a Config,
        state: &'a State,
        connection: &'a Arc<Connection>,
        keys: Keys,
        cancel: &'a CancelToken,
        approved: HashMap<(CollectionId, bool), Bytes>,
    ) -> Self {
        Self {
            config,
            state,
            connection,
            keys,
            cancel,
            approved,
            released: HashSet::new(),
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
            apart: HashSet::new(),
            left: HashMap::new(),
            is_behind: false,
            blocked: HashMap::new(),
            names: HashMap::new(),
            lost: HashSet::new(),
            first: HashMap::new(),
            wants: Wants::new(),
            moved: HashSet::new(),
            not_moved: Vec::new(),
        }
    }

    pub fn sync(mut self, collections: &[&dyn RecordStore]) -> Result<SyncReport, Cause> {
        let names = collections.iter().map(|it| it.collection_name());
        self.names = names
            .map(|it| (self.keys.collection_id(it), it.into()))
            .collect();
        // A file that is back ends its old deletion, also when the server does not answer. Else that
        // deletion would go out later, when the file is only away for a moment.
        for collection in collections.iter().filter(|it| it.moves_files()) {
            self.step()?;
            // The look after the answer says what is wrong. While a drive is away, this device
            // still hears from the server.
            let edits = collection.edits();
            if let (Ok(left), Ok(all)) = (collection.left_files(), collection.list_files())
                && collection.edits() == edits
                && !(all.iter()).any(|it| matches!(it.1, RecordState::Blocked(_)))
            {
                let id = self.keys.collection_id(collection.collection_name());
                self.first.insert(id, (edits, left, all));
            }
        }
        let mut is_done = self.records(collections)?;
        // After the records, which can take longer than this.
        let until = after(Instant::now(), self.config.file_time);
        while is_done && self.move_files(collections, until)? {
            let is_over = Instant::now() >= until;
            is_done = self.records(collections)?;
            if is_over {
                break;
            }
        }
        self.forget_parts()?;
        for (record, reason) in std::mem::take(&mut self.not_moved) {
            let its = (collections.iter()).filter(|it| it.collection_name() == record.collection);
            its.for_each(|it| self.failed(*it, &record.name, reason.clone()));
        }
        self.report.unfinished |= !is_done;
        self.finish()
    }

    /// Returns whether nothing is left to do.
    fn records(&mut self, collections: &[&dyn RecordStore]) -> Result<bool, Cause> {
        for _ in 0..ROUNDS {
            self.report.forget_open_questions();
            self.wants.clear();
            match self.round(collections) {
                Ok(true) => return Ok(true),
                Ok(false)
                | Err(Cause::Call(CallError::Refused(
                    Refusal::GenerationChanged | Refusal::BatchOutOfOrder,
                ))) => {}
                Err(error) if lost_a_race(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(false)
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
        for of in self.state.replaced()? {
            // The next sync with this collection says it.
            let Some(collection) = self.names.get(&of.0) else {
                continue;
            };
            let by = self.state.replaced_by(of)?;
            self.report.replaced.push(Named {
                collection: collection.clone(),
                name: Payload::open(&self.keys, &Place::from(&by), &by.ciphertext)?.name,
            });
            named.push(of);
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
        self.lost.extend(answer.value.lost_files);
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
            // Only the answer was lost.
            (Some((batch, notes)), Some(last)) if last.id == batch.id => {
                self.settle(&batch, &notes, &last.results)?;
                true
            }
            // The request never arrived.
            (Some((batch, notes)), _) if last_id == batch.previous && !restored => {
                self.send(&batch, &notes)?;
                true
            }
            // The server or the state file went back.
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
        self.apart.clear();
        self.left.clear();
        let files = match collection.moves_files() {
            true => self.state.files_here(id)?,
            false => HashMap::new(),
        };
        let first = self.first.remove(&id);
        let (left, all) = match first.filter(|it| it.0 == collection.edits()) {
            Some((_, left, all)) => (left, all),
            None => {
                // Before the look at the folder, or a deletion that your user adds during it would
                // look like a file that is missing.
                let left = collection.left_files().map_err(Cause::Collection)?;
                (left, collection.list_files().map_err(Cause::Collection)?)
            }
        };
        for (name, state, file, path) in all {
            let record = self.keys.record_id(id, &name);
            match state {
                RecordState::There(hash) => {
                    let known = files.get(&record);
                    let known = known.filter(|it| it.0 == self.keys.content_mark(record, hash));
                    let here = Here {
                        name,
                        hash,
                        file: file.or(known.and_then(|it| it.1)),
                        is_large: path.is_some(),
                        path,
                    };
                    there.insert(record, here);
                }
                RecordState::Deleted => {
                    deleted.insert(record);
                }
                RecordState::Blocked(why) => {
                    let is_short = why == UNTIL_NEXT_LOOK;
                    self.blocked.insert(record, is_short);
                    if let Some(path) = path {
                        let want = (named(collection, &name), Want::Read(path));
                        self.wants.insert((id, record), want);
                    } else if !is_short {
                        let last = collection.gone_with_folder(&name);
                        let has = last.map(|last| self.server_has(id, record, last));
                        match has.transpose()?.flatten() {
                            Some(None) => {} // Nobody has anything to decide.
                            has => self.fails(collection, &name, why, has.flatten()),
                        }
                    }
                }
            }
        }
        there.retain(|record, _| !self.blocked.contains_key(record));
        for it in left {
            let record = self.keys.record_id(id, &it.name);
            let here = there.get(&record).map(|here| here.hash);
            let is_noted = files
                .get(&record)
                .is_some_and(|file| file.1 == Some(it.file));
            // After a stop. The record that comes asks again. One that is noted stays also when no
            // record names it, because it can be the only trace of the file.
            if mark_is_over(&it, is_noted, here) {
                collection.end_left(&it.name).map_err(Cause::Collection)?;
                continue;
            }
            if here.is_some() {
                self.apart.insert(record);
            } else if !self.blocked.contains_key(&record) {
                let here = Here {
                    name: it.name.clone(),
                    hash: ContentHash(it.hash),
                    file: Some(it.file),
                    path: None,
                    is_large: true,
                };
                there.insert(record, here);
            }
            self.left.insert(record, it);
        }
        Ok((there, deleted))
    }

    /// Gives each file on the server a name of its own when your user has put another one here
    /// under its name. Returns whether one has it now.
    fn rename_waiting_files(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
    ) -> Result<bool, Cause> {
        let (mut local, mut has_news) = (self.local(collection, id)?.0, false);
        for record in std::mem::take(&mut self.apart) {
            // What comes from the server says more.
            if self.state.incoming_row(id, record)?.is_none() {
                has_news |= self.rename_waiting_file(collection, id, record, None, &mut local)?;
            }
        }
        Ok(has_news)
    }

    fn rename_waiting_file(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
        record: RecordId,
        comes: Option<(&Row, &Payload)>,
        local: &mut Local,
    ) -> Result<bool, Cause> {
        let (write_id, key_epoch, mut payload) = match (self.state.held(id, record)?, comes) {
            (Some(held), _) => (held.write_id, held.key_epoch, self.open_held(id, &held)?),
            // The app stopped after the mark and before the record counted.
            (None, Some((row, payload))) => (row.write_id, row.key_epoch, payload.clone()),
            (None, None) => {
                // Without room for its record, or it would have been said before.
                if let Some(here) = local.get(&record) {
                    self.failed(collection, &here.name, TAKEN.into());
                }
                return Ok(false);
            }
        };
        // The record can have another version by now, such as after a restore.
        let Some(mut file) = self.file_here((id, record))? else {
            return Ok(false);
        };
        // The same content can be another file now. The server can have deleted the older one, or
        // its store can have lost the newer one without a word.
        if let Some(body @ Body::File(new)) = comes.map(|it| &it.1.body)
            && new.content == file.content
            && new.file.id != file.file.id
            && self.is_whole(body)?
        {
            file = new.clone();
        }
        let file_id = Some(file.file.id);
        payload.body = Body::File(file);
        let row = Row {
            collection: id,
            record,
            seq: 0,
            write_id,
            key_epoch,
            deleted: false,
            ciphertext: Bytes(Vec::new()),
            left_out: None,
            generation: self.generation,
            file_id,
        };
        let copies = self.report.conflict_copies.len();
        if !self.reconcile(collection, id, &row, &payload, None, local)? {
            return Ok(false);
        }
        if !(collection.end_left(&payload.name)).map_err(Cause::Collection)? {
            // Your user has deleted the file since then, so its new name goes too.
            for copy in self.report.conflict_copies.split_off(copies) {
                // One whose bytes were here is a file by now.
                if !(collection.end_left(&copy.name)).map_err(Cause::Collection)? {
                    self.report.conflict_copies.push(copy);
                }
            }
        }
        Ok(true)
    }

    /// Whether these deletions are few enough to happen without asking, or your user said yes to
    /// each of them. One always is, or the last record of a collection could never go.
    fn may_delete(
        &mut self,
        id: CollectionId,
        outgoing: bool,
        deletes: &BTreeSet<RecordId>,
        of: usize,
    ) -> bool {
        // Your user saw these records and no others, also when the number is the same. So each
        // look ends a yes to others.
        let yes = (id, outgoing);
        (self.released)
            .retain(|(id, outgoing, it)| (*id, *outgoing) != yes || deletes.contains(it));
        if (self.approved.remove(&yes)).is_some_and(|seen| seen == hash_of(deletes)) {
            let each = deletes.iter().map(|record| (id, outgoing, *record));
            self.released.extend(each);
        }
        let count = deletes.len();
        if count <= 1
            || (count <= self.config.delete_pause_count
                && count * 100 <= of * usize::from(self.config.delete_pause_percent))
        {
            return true;
        }
        (deletes.iter()).all(|record| self.released.contains(&(id, outgoing, *record)))
    }

    /// Uses up a part of the user's yes, which is not one for later deletions.
    fn deleted(&mut self, id: CollectionId, outgoing: bool, record: RecordId) {
        self.released.remove(&(id, outgoing, record));
    }

    /// Asks the user. An earlier look of this sync can have found others.
    fn pause(&mut self, of: &dyn RecordStore, outgoing: bool, deletes: &BTreeSet<RecordId>) {
        let collection = of.collection_name();
        let is_old = |it: &PausedDeletes| it.collection == collection && it.outgoing == outgoing;
        self.report.paused.retain(|it| !is_old(it));
        self.report.paused.push(PausedDeletes {
            collection: collection.to_owned(),
            count: deletes.len(),
            outgoing,
            account: self.connection.door.current(),
            records: hash_of(deletes),
        });
    }

    fn apply_incoming(&mut self, collection: &dyn RecordStore) -> Result<(), Cause> {
        let id = self.keys.collection_id(collection.collection_name());
        let mut incoming = self.state.incoming(id)?;
        if collection.direction() == Direction::ReceiveOnly && !self.confirmed(id)? {
            self.report
                .waiting
                .push(collection.collection_name().to_owned());
            return Ok(());
        }
        if incoming.is_empty() {
            return self.settle_key(id);
        }
        self.first.remove(&id);
        let (mut local, _) = self.local(collection, id)?;
        let mut deletes = BTreeSet::new();
        for row in &incoming {
            let asks = row.deleted && local.contains_key(&row.record);
            if asks && !self.is_late(id, row.record, row.key_epoch)? {
                deletes.insert(row.record);
            }
        }
        let paused = collection.direction() != Direction::SendOnly
            && !self.may_delete(id, false, &deletes, local.len());
        if paused {
            self.pause(collection, false, &deletes);
        }
        // A file with a new name comes first, while its bytes are still here under the old one.
        incoming.sort_by_key(|row| {
            row.deleted && (local.get(&row.record)).is_some_and(|it| it.file.is_some())
        });
        for row in incoming {
            if self.blocked.contains_key(&row.record) {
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
        // So the next edits get another author.
        if claims_our_next_edits(&payload.history, self.state.progress()?.next) {
            self.state.change(|change| change.new_author())?;
        }
        let held = self.state.held(id, record)?;
        let mut next = Held {
            record,
            write_id: row.write_id,
            key_epoch: row.key_epoch,
            deleted: row.deleted,
            file_id: row.file_id,
            file: payload.body.file_id(),
            let_go: None,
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
        let ours = self.what(record, local.get(&record));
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
            if self.is_the_version_we_have(id, &held, &next, &payload, late)? {
                // A deletion from before this write can come with it.
                next.let_go = held.let_go;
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
                    let ended = self.settled_conflict_with(id, &held, &payload.history)?;
                    if ended && !late && next.what() == held.what() {
                        return self.hold(id, &next, &row.ciphertext);
                    }
                    // Else the device puts its newer version back, and nothing of
                    // ours is lost. Within one generation no server should do this.
                    if late || !(ended && both && ours.0.is_some() && ours == held.what()) {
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
        if direction != Direction::SendOnly {
            let Some(body) = self.for_app(collection, &payload.name, payload.body) else {
                return Ok(());
            };
            payload.body = body;
        }
        let done = match direction {
            Direction::SendOnly => true,
            Direction::ReceiveOnly => self.take(collection, record, &payload, local)?,
            Direction::Both => {
                // Your user has put another file at the name of one that waits.
                if self.apart.contains(&record)
                    && let Some(waits) = self.left.get(&record)
                {
                    let is_known = (known.as_ref()).is_some_and(|it| it.file == Some(waits.file));
                    // Else its author has only put that file back, such as after a deletion.
                    let is_other = payload.body.hash() != Some(ContentHash(waits.hash));
                    if is_known && is_other {
                        // The author of this version replaced or deleted that file on purpose.
                        (collection.end_left(&payload.name)).map_err(Cause::Collection)?;
                    } else if !self.rename_waiting_file(
                        collection,
                        id,
                        record,
                        Some((&row, &payload)),
                        local,
                    )? {
                        // Its author did not know that file, such as after a restore, so this
                        // device can have the only trace of it.
                        return Ok(());
                    }
                }
                self.reconcile(collection, id, &row, &payload, known.as_ref(), local)?
            }
        };
        if done {
            self.hold(id, &next, &row.ciphertext)?;
            self.unsettled.retain(|_, conflict| *conflict != record);
        }
        Ok(())
    }

    /// Nobody writes two contents under one id, but a removed device and the server can. That is
    /// a conflict, like that of any two versions.
    fn is_the_version_we_have(
        &self,
        id: CollectionId,
        held: &Held,
        next: &Held,
        theirs: &Payload,
        late: bool,
    ) -> Result<bool, Cause> {
        let same = held.write_id == next.write_id
            && (next.what(), next.deleted) == (held.what(), held.deleted);
        if !(same && late) {
            return Ok(same);
        }
        let own = self.open_held(id, held)?;
        Ok((own.body, &own.history) == (theirs.body.clone(), &theirs.history))
    }

    /// Whether this device settled a conflict between its version and that one. Its own version
    /// had not seen the other, and only what this device holds has.
    fn settled_conflict_with(
        &self,
        id: CollectionId,
        held: &Held,
        theirs: &History,
    ) -> Result<bool, Cause> {
        let own = self.open_held(id, held)?.history;
        Ok(History::relation(&own, theirs) == Relation::Apart)
    }

    fn what(&self, record: RecordId, here: Option<&Here>) -> What {
        let mark = here.map(|it| self.keys.content_mark(record, it.hash));
        (mark, here.and_then(|it| it.file))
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

    /// Of a record whose folder is gone, with what a look last read of it. The inner one is nothing
    /// when others deleted the record too, and no edit of it was left to send. The record still
    /// waits, because the folder can come back. It is nothing at all when nobody here knows, such as
    /// for a version that this device cannot read.
    fn server_has(
        &mut self,
        id: CollectionId,
        of: RecordId,
        last: ContentHash,
    ) -> Result<Option<Option<ServerHas>>, Cause> {
        if self.unreadable.contains_key(&(id, of)) {
            return Ok(None);
        }
        let held = self.state.held(id, of)?;
        let mark = held.as_ref().and_then(|it| it.mark);
        let is_sent = mark == Some(self.keys.content_mark(of, last));
        // Whether the version that comes is the one of the look, or nothing when none comes. After
        // a restore, this device sends again what it holds.
        let ours = held
            .as_ref()
            .filter(|it| self.has_file(it.file, it.file_id));
        let mut comes = ours.and_then(|it| it.mark).map(|_| is_sent);
        if let Some((row, theirs)) = self.winner(id, of, held.as_ref())? {
            let relation = |ours: &Held| History::relation(&ours.history, &theirs.history);
            let has_ours = is_sent && held.as_ref().map(relation) == Some(Relation::Newer);
            if row.deleted && has_ours {
                return Ok(Some(None));
            }
            let hash = theirs.body.hash();
            let hash = hash.filter(|_| self.has_file(theirs.body.file_id(), row.file_id));
            comes = hash.map(|it| has_ours || it == last);
        } else if comes.is_some()
            && let Some(file) = held.and_then(|it| it.file)
            && (self.state.incoming_row(id, of)?).is_some_and(|row| row.file_id != Some(file))
        {
            // After a restore, no row can name the file. Asking for each would take many requests.
            return Ok(None);
        }
        Ok(Some(Some(match comes {
            None => ServerHas::Nothing,
            Some(true) => ServerHas::Latest,
            Some(false) => ServerHas::Older,
        })))
    }

    /// The version that waits here, when it wins over the held one because no file is here. One from
    /// before a restore can be older, and does not.
    fn winner(
        &mut self,
        id: CollectionId,
        of: RecordId,
        held: Option<&Held>,
    ) -> Result<Option<(Row, Payload)>, Cause> {
        let Some((row, theirs)) = self.incoming(id, of)? else {
            return Ok(None);
        };
        let is_older = held.is_some_and(|ours| {
            History::relation(&ours.history, &theirs.history) == Relation::Older
        });
        let wins = !is_older && !self.is_late(id, of, row.key_epoch)?;
        Ok(wins.then_some((row, theirs)))
    }

    /// Whether the server has the file that a record names. Its row names none that it lacks.
    fn has_file(&self, named: Option<FileId>, in_row: Option<FileId>) -> bool {
        named.is_none_or(|it| in_row == Some(it) && !self.lost.contains(&it))
    }

    fn failed(&mut self, collection: &dyn RecordStore, name: &str, reason: String) {
        self.fails(collection, name, reason, None);
    }

    fn fails(
        &mut self,
        collection: &dyn RecordStore,
        name: &str,
        reason: String,
        server_has: Option<ServerHas>,
    ) {
        let failed = FailedRecord {
            record: named(collection, name),
            reason,
            path: collection.last_path(name),
            server_has,
        };
        // A sync looks twice, and only the later look knows what a restore took.
        let is_old = |it: &FailedRecord| it.record == failed.record && it.reason == failed.reason;
        self.report.failed.retain(|it| !is_old(it));
        self.report.failed.push(failed);
    }

    /// What the app gets, or nothing for a record that does not belong into the collection.
    fn for_app(&mut self, collection: &dyn RecordStore, name: &str, body: Body) -> Option<Body> {
        if matches!(body, Body::File(_)) && !collection.takes_files() {
            once(&mut self.report.needs_update, named(collection, name));
            return None;
        }
        Some(body)
    }

    /// Reads a record again after the app said that it changed.
    fn look_again(
        &mut self,
        collection: &dyn RecordStore,
        record: RecordId,
        name: &str,
        local: &mut Local,
    ) -> Result<bool, Cause> {
        // Only a look says what is a large file now. One that is away still counts there, and
        // here somebody relies on it.
        if collection.moves_files() {
            let id = self.keys.collection_id(collection.collection_name());
            let here = self.local(collection, id)?.0.remove(&record);
            if let Some(here) = here.filter(|it| it.is_large) {
                let is_there = here.path.as_ref().is_none_or(|it| it.exists());
                local.insert(record, here);
                return Ok(is_there);
            }
            if self.blocked.contains_key(&record) {
                return Ok(false);
            }
        }
        let Some(body) = self.app(collection, name, collection.read_body(name)) else {
            return Ok(false);
        };
        match body.and_then(|body| Here::of(name, &body)) {
            Some(here) => drop(local.insert(record, here)),
            None => drop(local.remove(&record)),
        }
        Ok(true)
    }

    /// Writes to the app. Returns nothing when the app failed, which leaves
    /// the row for the next sync.
    fn write_app(
        &mut self,
        collection: &dyn RecordStore,
        record: RecordId,
        name: &str,
        body: Option<&Body>,
        local: &mut Local,
    ) -> Result<Option<ApplyOutcome>, Cause> {
        self.step()?;
        if !self.keep_last_name(collection, record, body, local)? {
            return Ok(None);
        }
        let expected = local.get(&record).map(|it| it.hash);
        if let Some(Body::File(file)) = body
            && expected != Some(file.content)
        {
            // Your user wants the room of a removed download, also under another name.
            let is_it = |(at, it): (&_, &WaitingFile)| *at == record || it.hash == file.content.0;
            if !self.left.iter().any(|it| it.1.removed && is_it(it)) {
                self.copy_here(file, local);
            }
        }
        let applied = match (body, expected) {
            (Some(body), _) => collection.apply_body(name, body, expected),
            (None, Some(expected)) => collection.apply_delete(name, expected),
            (None, None) => {
                // It can be on its way from the server.
                collection.end_left(name).map_err(Cause::Collection)?;
                return Ok(Some(ApplyOutcome::Applied));
            }
        };
        let of = (
            self.keys.collection_id(collection.collection_name()),
            record,
        );
        let file = match body {
            Some(Body::File(file)) if collection.moves_files() => Some(file),
            _ => None,
        };
        if let (Some(file), Err(error)) = (file, &applied)
            && error.is::<NotHere>()
        {
            let want = (named(collection, name), Want::Down(file.clone()));
            self.wants.insert(of, want);
            return Ok(None);
        }
        if !matches!(applied, Ok(ApplyOutcome::ChangedLocally)) {
            let changed = named(collection, name);
            Arc::make_mut(&mut lock(&self.connection.status).changed).insert(changed);
        }
        let applied = self.app(collection, name, applied);
        if applied == Some(ApplyOutcome::Applied) {
            if let Some(file) = file {
                self.note_file(of, file, true)?;
            }
            self.report.applied += 1;
            match body.and_then(|body| Here::of(name, body)) {
                Some(mut here) => {
                    here.is_large = file.is_some();
                    local.insert(record, here);
                }
                None => {
                    local.remove(&record);
                    self.deleted(of.0, false, record);
                }
            }
        }
        Ok(applied)
    }

    /// The user deleted another name of this file while it was still here under this one, and
    /// had not seen that this one goes. So the other name comes back. Returns whether this one
    /// can go now.
    fn keep_last_name(
        &mut self,
        collection: &dyn RecordStore,
        record: RecordId,
        body: Option<&Body>,
        local: &mut Local,
    ) -> Result<bool, Cause> {
        let Some(here) = local.get(&record).filter(|it| it.file.is_some()) else {
            return Ok(true);
        };
        let (file, name) = (here.file, here.name.clone());
        let id = self.keys.collection_id(collection.collection_name());
        let ours = self.body_here(collection, (id, record), here)?;
        if file == body.and_then(Body::file_id) {
            return Ok(true);
        }
        let seq = self.state.incoming_row(id, record)?.map(|row| row.seq);
        let names = self.state.names_of(id, file.ok_or(Cause::BadAnswer)?)?;
        let deleted = names.iter().find(|it| {
            let is_later = it.deleted && it.row.map(|row| row.seq) > seq;
            let is_there = local.contains_key(&it.record) || self.blocked.contains_key(&it.record);
            !is_there && (it.file == file || is_later)
        });
        let Some(held) = deleted.filter(|_| !is_elsewhere(local, record, file)) else {
            return Ok(true);
        };
        let back = self.open_held(id, held)?;
        let body = match back.body {
            Body::File(_) => Some(back.body),
            // That deletion is at the server already.
            _ => (self.app(collection, &name, ours)).flatten(),
        };
        let Some(body) = body.filter(|it| it.file_id() == file) else {
            return Ok(false);
        };
        let kept = self.write_app(collection, held.record, &back.name, Some(&body), local)?;
        let is_kept = kept == Some(ApplyOutcome::Applied);
        if is_kept {
            self.report.kept.push(named(collection, &back.name));
        }
        Ok(is_kept)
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
            body @ (Body::Content(_) | Body::File(_)) => Some(body),
            Body::Deleted(_) => None,
            Body::Confirmation(_) => return Ok(false),
        };
        for _ in 0..TRIES {
            let here = local.get(&record).map(|it| (it.hash, it.file));
            if here == payload.body.hash().map(|it| (it, payload.body.file_id())) {
                return Ok(true);
            }
            match self.write_app(collection, record, &payload.name, remote, local)? {
                Some(ApplyOutcome::Applied) => return Ok(true),
                Some(ApplyOutcome::ChangedLocally) => {
                    if !self.look_again(collection, record, &payload.name, local)? {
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

    /// Whether only this version's file has all its parts again. The server's rows say that
    /// neither is there.
    fn is_back(&self, id: CollectionId, held: &Held, theirs: &Body) -> Result<bool, Cause> {
        Ok(self.is_whole(&self.open_held(id, held)?.body)? && !self.is_whole(theirs)?)
    }

    fn is_whole(&self, body: &Body) -> Result<bool, Cause> {
        let Body::File(FileRecord { file, size, .. }) = body else {
            return Ok(false);
        };
        let (file, size) = (file.id, Padded::of(*size));
        match self.ask(&Call::File(FileCall::IsWhole { file, size })) {
            // The server has no file store.
            Err(Cause::Call(CallError::Refused(Refusal::BadRequest))) => Ok(false),
            answer => Ok(answer?.value),
        }
    }

    /// Brings a newer row and a possible local edit together. Returns whether
    /// the state may record the row.
    ///
    /// `known` is the version that both sides started from. It is nothing for
    /// a record that is new here, after the state file was lost, and when the
    /// row's author had not seen our version.
    fn reconcile(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
        row: &Row,
        payload: &Payload,
        known: Option<&Held>,
        local: &mut Local,
    ) -> Result<bool, Cause> {
        let record = row.record;
        let name = &payload.name;
        let remote = &payload.body;
        let theirs = Here::of(name, remote);
        let theirs = self.what(record, theirs.as_ref());
        let is_missing = remote.file_id().is_some() && row.file_id.is_none();
        for _ in 0..TRIES {
            let ours = self.what(record, local.get(&record));
            let same = ours.0 == theirs.0;
            // The server does not have their file, and ours can have its content. Only a file that
            // is known to be missing too gives way, or the two would go back and forth.
            let is_better =
                |held: &Held| ours != held.what() || ours.1.is_none() || held.file_id.is_some();
            let is_done = match same {
                // The same content can be in another file now. The one who changed that wins.
                true => {
                    ours == theirs
                        || known.is_some_and(|held| held.what() == theirs)
                        || match known.filter(|_| is_missing) {
                            Some(held) => is_better(held) || self.is_back(id, held, remote)?,
                            None => is_missing,
                        }
                }
                false => known.is_some_and(|held| held.mark == theirs.0),
            };
            if is_done {
                return Ok(true);
            }
            let edited = !same && ours.0.is_some() && known.is_none_or(|held| ours.0 != held.mark);
            let applied = match remote {
                Body::Content(_) | Body::File(_) if edited => {
                    // Nobody merges a large file, so its bytes are not needed.
                    let is_large = local.get(&record).is_some_and(|it| it.is_large);
                    let here = match is_large {
                        true => Ok(Some(Body::Content(Vec::new()))),
                        false => collection.read_body(name),
                    };
                    let Some(content) = self.app(collection, name, here) else {
                        return Ok(false);
                    };
                    let hash = content.as_ref().and_then(Body::hash);
                    if let Some(content) = content
                        && (is_large || hash == local.get(&record).map(|it| it.hash))
                    {
                        let base = self.base(id, known)?;
                        // The app can merge only what it can read.
                        let is_file = |it: &Body| matches!(it, Body::File(_));
                        let is_apart = is_large || is_file(&content) || is_file(remote);
                        let both = [&content, remote].map(bytes);
                        let mut best = None::<(Copy, String, Body)>;
                        let merged = 'merge: {
                            for attempt in 0..NAMES {
                                let device = self.connection.access().id;
                                let version = row.write_id;
                                let conflict = Conflict {
                                    name,
                                    base: base.as_deref(),
                                    local: &both[0],
                                    remote: &both[1],
                                    device: &payload.device,
                                    copy_number: self
                                        .keys
                                        .copy_number(device, record, version, attempt),
                                };
                                let merge = match is_apart {
                                    true => Ok(conflict.keep_both_suffixed()),
                                    false => collection.merge(&conflict),
                                };
                                let Some(merge) = self.app(collection, name, merge) else {
                                    return Ok(false);
                                };
                                let (copy, content) = match merge {
                                    MergeOutcome::Merged(merged) => {
                                        break 'merge Some(Body::Content(merged));
                                    }
                                    MergeOutcome::KeepRemote => break 'merge None,
                                    MergeOutcome::KeepBoth { copy, .. } if is_apart => {
                                        (copy, remote.clone())
                                    }
                                    MergeOutcome::KeepBoth { copy, content } => {
                                        (copy, Body::Content(content))
                                    }
                                };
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
                                let content = Some(&content);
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
                                    !self.look_again(collection, record, name, local)?
                                        || local.get(&record).map(|it| it.hash) != hash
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
                Body::Content(_) | Body::File(_) => {
                    self.write_app(collection, record, name, Some(remote), local)?
                }
                // An edit wins over a deletion. Without a common version, only
                // the marker tells whether there was an edit.
                Body::Deleted(mark) if edited && (known.is_some() || ours.0 != Some(*mark)) => {
                    if known.is_none() {
                        self.report.kept.push(named(collection, name));
                    }
                    return Ok(true);
                }
                // The other user still saw the file under a name that lets go of it here.
                Body::Deleted(_) if self.is_last_name(id, row, local)? => {
                    self.report.kept.push(named(collection, name));
                    return Ok(true);
                }
                Body::Deleted(_) => self.write_app(collection, record, name, None, local)?,
                Body::Confirmation(_) => return Ok(false),
            };
            match applied {
                Some(ApplyOutcome::Applied) => return Ok(true),
                Some(ApplyOutcome::ChangedLocally) => {
                    if !self.look_again(collection, record, name, local)? {
                        return Ok(false);
                    }
                }
                None => return Ok(false),
            }
        }
        Ok(false)
    }

    /// Whether another record named this one's file when it was deleted, and does not here.
    fn is_last_name(&self, id: CollectionId, row: &Row, local: &Local) -> Result<bool, Cause> {
        let Some(ours) = local.get(&row.record).and_then(|it| it.file) else {
            return Ok(false);
        };
        let names = self.state.names_of(id, ours)?;
        let mut others = names.iter().filter(|it| it.record != row.record);
        let had_it = others.any(|it| {
            let is_later = it.row.is_some_and(|it| it.seq > row.seq);
            it.file == Some(ours) || is_later
        });
        Ok(had_it && !is_elsewhere(local, row.record, Some(ours)))
    }

    fn base(&self, id: CollectionId, known: Option<&Held>) -> Result<Option<Vec<u8>>, Cause> {
        let Some(held) = known else { return Ok(None) };
        Ok(match self.open_held(id, held)?.body {
            Body::Content(content) => Some(content),
            _ => None,
        })
    }

    /// What the app has under the name of a copy.
    fn look_for_copy(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
        copy: &str,
        content: &Body,
        local: &mut Local,
    ) -> Result<Copy, Cause> {
        let copy_id = self.keys.record_id(id, copy);
        if let Some(is_short) = self.blocked.get(&copy_id) {
            return Ok(if *is_short { Copy::Waits } else { Copy::Taken });
        }
        let Some(hash) = content.hash() else {
            return Ok(Copy::Taken);
        };
        let theirs = content.file_id();
        let mut arrives = false;
        if let Some((row, payload)) = self.incoming(id, copy_id)?
            && !self.is_late(id, copy_id, row.key_epoch)?
        {
            match payload.body {
                there if (there.hash(), there.file_id()) == (Some(hash), theirs) => {
                    arrives = true;
                }
                Body::Content(_) | Body::File(_) => return Ok(Copy::Taken),
                _ => return Ok(Copy::Waits),
            }
        }
        // The list can be older than the app's loss of this copy, and the other side of the
        // conflict is nowhere else.
        if local.get(&copy_id).is_some_and(|there| there.hash == hash)
            && !self.look_again(collection, copy_id, copy, local)?
        {
            return Ok(Copy::Waits);
        }
        if let Some(there) = local.get(&copy_id) {
            // The server gets a new file again.
            return Ok(
                if there.hash == hash && (there.file == theirs || there.is_new()) {
                    Copy::Here
                } else {
                    Copy::Taken
                },
            );
        }
        // The app can have lost a record that has other text. A deleted one leaves
        // its name free.
        let held = self.state.held(id, copy_id)?.filter(|held| !held.deleted);
        let what = (Some(self.keys.content_mark(copy_id, hash)), theirs);
        Ok(match held {
            Some(held) if held.what() != what => Copy::Taken,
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
            let (lost, edits) = (self.lost.len(), collection.edits());
            let (drafts, _) = self.drafts(collection, id)?;
            let repaired = drafts.iter().any(|draft| matches!(draft.job, Job::Repair));
            if !self.write(collection, drafts, edits)? {
                return Ok(false);
            }
            // Only then, because each look can cost the app much.
            let is_apart = collection.direction() == Direction::Both && !self.apart.is_empty();
            if is_apart && self.rename_waiting_files(collection, id)? {
                continue;
            }
            if !repaired && !self.is_behind && self.lost.len() == lost {
                break;
            }
        }
        if !self.lost.is_empty() && collection.takes_files() {
            for held in self.state.all_held(id)? {
                if held.file.is_some_and(|it| self.lost.contains(&it)) {
                    let Payload { name, body, .. } = self.open_held(id, &held)?;
                    let of = (id, held.record);
                    // Nobody gets a file from a server that does not know it. A newer one comes.
                    let is_old =
                        |it: &Want| matches!(it, Want::Down(it) if Some(it.file.id) == held.file);
                    // It can also wait, such as when the folder of the record is gone.
                    let theirs = self.winner(id, held.record, Some(&held))?;
                    let is_replaced = theirs.is_some_and(|it| it.1.body.file_id() != held.file);
                    if !is_replaced && self.wants.get(&of).is_none_or(|it| is_old(&it.1)) {
                        let want = (named(collection, &name), Want::Back(body));
                        self.wants.insert(of, want);
                        self.failed(collection, &name, LOST_FILE.into());
                    }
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
                return self.write(collection, vec![draft], 0);
            }
        }
        Ok(true)
    }

    /// Finds what differs from the last sync, whether something else had to be left out.
    fn drafts(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
    ) -> Result<(Vec<Draft>, bool), Cause> {
        // Older than the answer, so with anything to do, a sync looks again before it does it.
        let is_first = (self.first.get(&id)).is_some_and(|it| it.0 == collection.edits());
        let (mut local, deleted) = self.local(collection, id)?;
        self.name_again(id, &mut local)?;
        let waiting: HashSet<RecordId> = self
            .state
            .incoming(id)?
            .into_iter()
            .map(|row| row.record)
            .filter(|record| !self.late.contains_key(&(id, *record)))
            .chain((self.unreadable.keys()).filter_map(|of| (of.0 == id).then_some(of.1)))
            .chain(self.unsettled.keys().copied())
            .chain(self.apart.iter().copied())
            .collect();
        let all_held = self.state.all_held(id)?;
        let existing = all_held.iter().filter(|held| held.mark.is_some()).count();
        // Only the server has the bytes of these, and it does not have their name yet.
        let mut left = std::mem::take(&mut self.left);
        let mut wanted = HashSet::new();
        for held in &all_held {
            let is_said = (left.get(&held.record)).is_some_and(|it| held.said() == Some(it.file));
            if is_said && left.remove(&held.record).is_some_and(|it| it.wanted) {
                wanted.insert(held.record);
            }
        }
        let unsaid: HashSet<_> = left.into_values().map(|it| Some(it.file)).collect();
        self.is_behind = false;
        let (mut drafts, mut deletes, mut stuck) = (Vec::new(), BTreeSet::new(), false);
        for held in all_held {
            let ours = local.remove(&held.record);
            if waiting.contains(&held.record) {
                continue;
            }
            let key = |epoch| self.keys.account_keys.get(&epoch);
            let old_key = key(held.key_epoch) != key(self.keys.epoch());
            let missing =
                ours.is_none() && held.mark.is_some() && !self.blocked.contains_key(&held.record);
            let gone = missing && counts_as_deleted(collection.direction(), &held, &deleted);
            let comes =
                wanted.contains(&held.record) && collection.direction() != Direction::SendOnly;
            let what = self.what(held.record, ours.as_ref());
            let goes_up = ours.as_ref().filter(|ours| {
                let is_lost =
                    ours.file == held.file && held.file.is_some_and(|it| self.lost.contains(&it));
                is_lost || (ours.is_new() && what != held.what())
            });
            let comes = comes || (missing && !gone);
            if is_first && (comes || goes_up.is_some()) {
                return self.drafts(collection, id);
            }
            if comes {
                self.put_back(collection, id, &held, ours.as_ref())?;
            }
            if let Some(ours) = goes_up {
                self.want_up(collection, (id, held.record), ours);
            }
            let unrepaired = self.unrepaired.contains_key(&(id, held.record));
            let job = match (ours, held.mark) {
                // Before the edit that may wait on top of it, or that is too large.
                _ if (held.repair || old_key) && !unrepaired => Job::Repair,
                (Some(ours), _) if what != held.what() && ours.is_new() => continue,
                (Some(ours), _) if what != held.what() => Job::Edit(ours),
                (None, Some(mark)) if gone => Job::Delete(mark),
                _ if unrepaired => {
                    stuck |= held.repair;
                    continue;
                }
                // The server can have the file by now.
                _ if (held.file_not_on_server()).is_some_and(|it| !self.lost.contains(&it)) => {
                    Job::Repair
                }
                _ => continue,
            };
            if lets_go_of_unnamed_file(&job, &held, &unsaid) {
                self.is_behind = true;
                continue;
            }
            // A receiver only stores again what the server has, because the sender
            // can be gone.
            let receives = collection.direction() == Direction::ReceiveOnly;
            if !receives || (!held.repair && matches!(job, Job::Repair)) {
                // Also one that comes after a repair, because the user is asked once.
                if gone && !receives {
                    deletes.insert(held.record);
                }
                drafts.push(Draft {
                    collection: id,
                    record: held.record,
                    held: Some(held),
                    job,
                });
            }
        }
        for (record, here) in local {
            if waiting.contains(&record) || collection.direction() == Direction::ReceiveOnly {
                continue;
            }
            if is_first {
                return self.drafts(collection, id);
            }
            if here.is_new() {
                self.want_up(collection, (id, record), &here);
                continue;
            }
            drafts.push(Draft {
                collection: id,
                record,
                held: None,
                job: Job::Edit(here),
            });
        }
        let waits = stuck || !waiting.is_empty() || !self.blocked.is_empty();
        if is_first && (waits || !drafts.is_empty()) {
            return self.drafts(collection, id);
        }
        let paused = !self.may_delete(id, true, &deletes, existing);
        if paused {
            drafts.retain(|draft| !matches!(draft.job, Job::Delete(_)));
            self.pause(collection, true, &deletes);
        }
        Ok((drafts, paused || waits))
    }

    fn want_up(&mut self, of: &dyn RecordStore, id: (CollectionId, RecordId), here: &Here) {
        if let Some(path) = &here.path {
            let want = (named(of, &here.name), Want::Up(here.hash, path.clone()));
            self.wants.insert(id, want);
        }
    }

    /// Writes a record again that is missing here and that nobody deleted. A
    /// device that stops while it applies a deletion leaves one, when a restore
    /// then takes the deletion from the server. Or gets a file that waits on the server.
    fn put_back(
        &mut self,
        collection: &dyn RecordStore,
        id: CollectionId,
        held: &Held,
        here: Option<&Here>,
    ) -> Result<(), Cause> {
        let payload = self.open_held(id, held)?;
        let body = self.for_app(collection, &payload.name, payload.body);
        if let Some(body @ (Body::Content(_) | Body::File(_))) = &body {
            // When its mark is gone by now, your user has deleted it.
            let here = here.map(|it| (held.record, it.clone()));
            let local = &mut here.into_iter().collect();
            self.write_app(collection, held.record, &payload.name, Some(body), local)?;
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
            file: None,
            let_go: draft.held.as_ref().and_then(|held| held.file),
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
            (Job::Edit(here), _) => {
                let (of, name) = ((draft.collection, draft.record), &here.name);
                let body = self.body_here(collection, of, here)?;
                let Some(Some(body)) = self.app(collection, name, body) else {
                    return Ok(None);
                };
                note.mark = (body.hash()).map(|hash| self.keys.content_mark(draft.record, hash));
                note.file = body.file_id();
                payload.name.clone_from(name);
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
                (note.mark, note.file) = held.what();
                note.let_go = held.let_go;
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

    /// `edits` is [`RecordStore::edits`] from before the look that the drafts come from.
    fn write(
        &mut self,
        collection: &dyn RecordStore,
        drafts: Vec<Draft>,
        edits: u64,
    ) -> Result<bool, Cause> {
        let mut done = true;
        let (mut batch, mut bytes) = (Vec::new(), 0);
        for draft in drafts {
            if self.refused.contains(&(draft.collection, draft.record)) {
                continue;
            }
            let Some((write, note)) = self.encrypt(collection, &draft)? else {
                continue;
            };
            let size = write.ciphertext.0.len();
            if batch.len() >= self.limits.batch_writes
                || (bytes + size > self.limits.batch_bytes && !batch.is_empty())
            {
                done &= self.send_new(collection, std::mem::take(&mut batch), edits)?;
                bytes = 0;
            }
            bytes += size;
            batch.push((write, note));
        }
        done &= self.send_new(collection, batch, edits)?;
        Ok(done)
    }

    fn send_new(
        &mut self,
        collection: &dyn RecordStore,
        mut batch: Vec<(Write, Note)>,
        edits: u64,
    ) -> Result<bool, Cause> {
        // Your user can have taken a deletion back since the look, so a sync looks again.
        let all = batch.len();
        if collection.edits() != edits {
            batch.retain(|(write, _)| !write.deleted);
        }
        let is_all = batch.len() == all;
        if batch.is_empty() {
            return Ok(is_all);
        }
        let (writes, notes): (Vec<_>, Vec<_>) = batch.into_iter().unzip();
        let batch = WriteBatch {
            id: BatchId::random(),
            previous: self.state.progress()?.last_batch,
            generation: self.generation,
            writes,
        };
        self.step()?;
        self.state
            .change(|change| change.save_batch(&batch, &notes))?;
        Ok(self.send(&batch, &notes)? && is_all)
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
                self.deleted(write.collection, true, write.record);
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
        self.failed.clear();
        self.needs_update.clear();
    }
}

/// Tells one set of records from another.
fn hash_of(records: &BTreeSet<RecordId>) -> Bytes {
    let ids: Vec<u8> = records.iter().flat_map(|record| record.0).collect();
    Bytes(ContentHash::of(&ids).0.into())
}

/// Whether a record that is missing here was deleted, and is not one that the app has lost.
fn counts_as_deleted(direction: Direction, held: &Held, deleted: &HashSet<RecordId>) -> bool {
    match direction {
        Direction::SendOnly => true,
        Direction::Both => deleted.contains(&held.record),
        // The server wins, but only with what it still has. The sender may have taken the rest
        // back.
        Direction::ReceiveOnly => held.repair,
    }
}

/// The server does not know the new name of the file yet, so it would delete the file.
fn lets_go_of_unnamed_file(job: &Job, held: &Held, unsaid: &HashSet<Option<FileId>>) -> bool {
    !matches!(job, Job::Repair) && held.file.is_some() && unsaid.contains(&held.file)
}

/// A mark ends when the app stopped before its record counted, or when the same file is here.
fn mark_is_over(it: &WaitingFile, is_noted: bool, here: Option<ContentHash>) -> bool {
    !is_noted || here == Some(ContentHash(it.hash))
}

/// A thief can claim more than this state file wrote. The next edits would look older than that.
fn claims_our_next_edits(history: &History, (author, revision): (Author, u64)) -> bool {
    (history.0.iter()).any(|seen| seen.0 == author && seen.1 >= revision)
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

/// Whether another record has this file here.
fn is_elsewhere(local: &Local, record: RecordId, file: Option<FileId>) -> bool {
    (local.iter()).any(|(other, here)| *other != record && here.file == file)
}
