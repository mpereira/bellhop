//! Records that Bellhop keeps for an app without a database of its own.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bellhop_protocol::keys::ContentHash;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::bellhop::Bellhop;
use crate::door::lock;
use crate::error::{Cause, Error};
use crate::keep::Keeper;
use crate::state::{StateError, connect};
use crate::store::{
    ApplyOutcome, BoxError, Conflict, MergeOutcome, RecordState, RecordStore, is_collection_name,
};

/// It has your user's only copy, so nothing here deletes the file. One row says both that a
/// record is there and with which hash, so the two never differ.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS records (
    collection TEXT NOT NULL,
    name TEXT NOT NULL,
    -- Both are nothing once your user deleted the record.
    hash BLOB,
    content BLOB,
    PRIMARY KEY (collection, name)
) STRICT";
/// Each of these counts a row only when something changes, or a save of the same content would
/// start a sync.
const SET: &str = "INSERT INTO records VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO UPDATE
                   SET hash = excluded.hash, content = excluded.content
                   WHERE hash IS NOT excluded.hash";
const SET_NEW: &str = "INSERT OR IGNORE INTO records VALUES (?1, ?2, ?3, ?4)";
const FORGET: &str = "DELETE FROM records WHERE collection = ?1 AND name = ?2";
const DELETE: &str = "UPDATE records SET hash = NULL, content = NULL
                      WHERE collection = ?1 AND name = ?2 AND hash IS NOT NULL";

type MergeWith = dyn Fn(&Conflict<'_>) -> Option<Vec<u8>> + Send + Sync;

/// What becomes of two edits of one record. A change always wins over a deletion.
#[derive(Clone)]
pub struct ConflictPolicy(Policy);

#[derive(Clone)]
enum Policy {
    KeepOne,
    KeepBoth,
    MergeWith(Arc<MergeWith>),
}

impl ConflictPolicy {
    /// Exactly one value for each key, such as a setting. The version that reached the server
    /// first stays on all devices, because no two clocks are the same. **The other one is
    /// gone**, and [`SyncReport::replaced`](crate::SyncReport::replaced) names its key on the
    /// device that had it.
    #[must_use]
    pub fn keep_one() -> Self {
        Self(Policy::KeepOne)
    }

    /// Both stay, for a list that your user sees. The value of this device keeps its key, and
    /// the other one gets a new key, which
    /// [`SyncReport::conflict_copies`](crate::SyncReport::conflict_copies) names: another UUID
    /// for a UUID, and else such as `trip (from Phone 3f9a1c)`. An app that reads only keys
    /// that it knows never sees that one.
    #[must_use]
    pub fn keep_both() -> Self {
        Self(Policy::KeepBoth)
    }

    /// Your app makes one value of two. When `merge` returns `None`, both stay, as with
    /// [`ConflictPolicy::keep_both`].
    #[must_use]
    pub fn merge_with(
        merge: impl Fn(&Conflict<'_>) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        Self(Policy::MergeWith(Arc::new(merge)))
    }
}

impl fmt::Debug for ConflictPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            Policy::KeepOne => "keep_one",
            Policy::KeepBoth => "keep_both",
            Policy::MergeWith(_) => "merge_with(..)",
        })
    }
}

/// Values under a key, which sync as one collection. They are in `data.db` in
/// [`Config::data_dir`](crate::Config::data_dir), as readable as any database of your app, with
/// sync and without it. No call waits for a request. An edit tells the background sync by
/// itself. A clone has the same values.
#[derive(Clone)]
pub struct Kv(Arc<Opened>);

struct Opened {
    name: OpenName,
    on_conflict: ConflictPolicy,
    db: Mutex<Connection>,
}

impl fmt::Debug for Kv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Kv").field(&&*self.0.name).finish()
    }
}

impl Bellhop {
    /// The values of the collection with this name, which is the same on all devices. Bellhop
    /// keeps them, so your app needs no database. Open it once, when your app starts, and
    /// share clones of it. Until the last one is dropped, the name is taken,
    /// and opening it again is an error.
    ///
    /// ```
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let bellhop = example::new_device(&server, data.path());
    /// use bellhop_sync::ConflictPolicy;
    ///
    /// let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
    /// notes.put("shopping", b"milk")?;
    /// notes.put("travel", b"train to Rome")?;
    /// assert_eq!(notes.get("shopping")?.as_deref(), Some(&b"milk"[..]));
    ///
    /// notes.delete("travel")?;
    /// assert_eq!(notes.keys()?, ["shopping"]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn kv(&self, name: &str, on_conflict: ConflictPolicy) -> Result<Kv, Error> {
        /// Two threads that make the file at once can disturb each other.
        static OPENS: Mutex<()> = Mutex::new(());
        let name = self.open_name(name)?;
        let opens = lock(&OPENS);
        let db = connect(&self.config().data_file())?;
        let version = |row: &rusqlite::Row<'_>| row.get::<_, i64>(0);
        let version = db.pragma_query_value(None, "user_version", version);
        if version.map_err(StateError::from)? != 0 {
            return Err(StateError::NewerVersion.into());
        }
        db.execute_batch(SCHEMA).map_err(StateError::from)?;
        drop(opens);
        Ok(Kv(Arc::new(Opened {
            name,
            on_conflict,
            db: Mutex::new(db),
        })))
    }

    pub(crate) fn open_name(&self, name: &str) -> Result<OpenName, Cause> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if !is_collection_name(name) {
            return Err(Cause::CollectionName(name.into()));
        }
        let keeper = self.keeper().clone();
        let mut open = lock(&keeper.open);
        if open.contains_key(name) {
            return Err(Cause::CollectionOpen(name.into()));
        }
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        open.insert(name.into(), number);
        drop(open);
        Ok(OpenName {
            name: name.into(),
            number,
            keeper,
            edit_delay: self.config().edit_delay,
            edits: AtomicU64::new(0),
        })
    }
}

/// The name of an open store. It is free again when this goes.
pub(crate) struct OpenName {
    name: String,
    pub number: u64,
    keeper: Arc<Keeper>,
    edit_delay: Duration,
    pub edits: AtomicU64,
}

impl OpenName {
    /// Your user or your app has changed a record, and no sync did.
    pub fn edited(&self) {
        self.edits.fetch_add(1, Ordering::Relaxed);
        self.keeper.edited(self.edit_delay);
    }
}

impl std::ops::Deref for OpenName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.name
    }
}

impl Drop for OpenName {
    fn drop(&mut self) {
        lock(&self.keeper.open).remove(&self.name);
    }
}

impl Kv {
    /// Makes the value or changes it, whatever it is by now. For a text that stood open in an
    /// editor, there is [`Kv::put_if_unchanged`].
    pub fn put(&self, key: &str, value: &[u8]) -> Result<(), Error> {
        self.edit(SET, key, Some(value)).map(drop)
    }

    /// Puts it unless this device has a value for this key, or your user deleted one here.
    /// Returns whether it did. It is for moving an older storage, and a move that stopped can
    /// begin again. **Finish it before the first sync**: a value that another device deleted
    /// leaves no trace here, and would come back.
    pub fn put_if_new(&self, key: &str, value: &[u8]) -> Result<bool, Error> {
        self.edit(SET_NEW, key, Some(value))
    }

    /// Puts it only when the key still has the value that your app read: `expected` is
    /// [`ContentHash::of`] that, or nothing when there was none. After
    /// [`ApplyOutcome::ChangedLocally`] nothing was changed. Another device can have edited the
    /// value, made it or deleted it, so read it again and show your user both.
    pub fn put_if_unchanged(
        &self,
        key: &str,
        value: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, Error> {
        self.edit_if(SET, key, Some(value), expected)
    }

    /// The value of this key on this device, or `None` when there is none. It asks no server,
    /// so it also works offline and without an account. It fails only when `data.db` cannot be
    /// read.
    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>, Error> {
        let content = "SELECT content FROM records WHERE collection = ?1 AND name = ?2";
        let content = lock(&self.0.db)
            .query_row(content, [&*self.0.name, key], |row| row.get(0))
            .optional();
        Ok(content.map_err(StateError::from)?.flatten())
    }

    /// Deletes the value on all devices. It is nothing when there is none.
    pub fn delete(&self, key: &str) -> Result<(), Error> {
        self.edit(DELETE, key, None).map(drop)
    }

    /// Deletes the value only when it is still the one that your user saw, as in
    /// [`Kv::put_if_unchanged`].
    pub fn delete_if_unchanged(
        &self,
        key: &str,
        expected: ContentHash,
    ) -> Result<ApplyOutcome, Error> {
        self.edit_if(DELETE, key, None, Some(expected))
    }

    /// Every key that has a value on this device, in no fixed order. A deleted one is not
    /// among them.
    pub fn keys(&self) -> Result<Vec<String>, Error> {
        let there = |(key, hash): (_, Option<_>)| hash.map(|_| key);
        Ok(self.all()?.into_iter().filter_map(there).collect())
    }

    /// Every key, with nothing for one that your user deleted.
    fn all(&self) -> Result<Vec<(String, Option<ContentHash>)>, StateError> {
        let db = lock(&self.0.db);
        let mut all = db.prepare("SELECT name, hash FROM records WHERE collection = ?1")?;
        let all = all.query_map([&*self.0.name], |row| {
            Ok((row.get(0)?, row.get::<_, Option<_>>(1)?.map(ContentHash)))
        })?;
        Ok(all.collect::<Result<_, _>>()?)
    }

    fn write(
        &self,
        db: &Connection,
        change: &str,
        key: &str,
        value: Option<&[u8]>,
    ) -> Result<usize, StateError> {
        let name = &*self.0.name;
        Ok(match value {
            Some(value) => {
                let hash = ContentHash::of(value).0;
                db.execute(change, params![name, key, hash, value])
            }
            None => db.execute(change, [name, key]),
        }?)
    }

    /// Returns whether something has changed.
    fn edit(&self, change: &str, key: &str, value: Option<&[u8]>) -> Result<bool, Error> {
        let is_new = self.write(&lock(&self.0.db), change, key, value)? > 0;
        if is_new {
            self.0.name.edited();
        }
        Ok(is_new)
    }

    fn edit_if(
        &self,
        change: &str,
        key: &str,
        value: Option<&[u8]>,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, Error> {
        let outcome = self.write_if(change, key, value, expected)?;
        let is_same_value = value.map(ContentHash::of) == expected;
        if outcome == ApplyOutcome::Applied && !is_same_value {
            self.0.name.edited();
        }
        Ok(outcome)
    }

    /// Also for the sync, and what that writes is no edit.
    fn write_if(
        &self,
        change: &str,
        key: &str,
        value: Option<&[u8]>,
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, StateError> {
        let db = lock(&self.0.db);
        // With the lock from the start, so that no other process writes in between.
        let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        let hash = "SELECT hash FROM records WHERE collection = ?1 AND name = ?2";
        let hash = tx.query_row(hash, [&*self.0.name, key], |row| row.get(0));
        if hash.optional()?.flatten() != expected.map(|it| it.0) {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        self.write(&tx, change, key, value)?;
        tx.commit()?;
        Ok(ApplyOutcome::Applied)
    }
}

impl RecordStore for Kv {
    fn collection_name(&self) -> &str {
        &self.0.name
    }

    fn list(&self) -> Result<Vec<(String, RecordState)>, BoxError> {
        let state = |hash: Option<_>| hash.map_or(RecordState::Deleted, RecordState::There);
        let all = self.all()?.into_iter();
        Ok(all.map(|(key, hash)| (key, state(hash))).collect())
    }

    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, BoxError> {
        Ok(self.get(key)?)
    }

    fn apply_write(
        &self,
        key: &str,
        value: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        Ok(self.write_if(SET, key, Some(value), expected)?)
    }

    /// Your user did not delete it here, so no key stays.
    fn apply_delete(&self, key: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        Ok(self.write_if(FORGET, key, None, Some(expected))?)
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        match &self.0.on_conflict.0 {
            Policy::KeepOne => return Ok(MergeOutcome::KeepRemote),
            Policy::MergeWith(merge) => {
                if let Some(merged) = merge(conflict) {
                    return Ok(MergeOutcome::Merged(merged));
                }
            }
            Policy::KeepBoth => {}
        }
        // An app that reads its keys as UUIDs would never find any other copy.
        let key = conflict.name;
        let is_uuid = key.len() == 36
            && (key.bytes().enumerate()).all(|(at, it)| match at {
                8 | 13 | 18 | 23 => it == b'-',
                _ => it.is_ascii_hexdigit(),
            });
        Ok(match is_uuid {
            true => conflict.keep_both_uuid(),
            // What follows a dot belongs to the key, as in "ui.theme".
            false => conflict.keep_both_between(key, ""),
        })
    }

    fn opened_as(&self) -> Option<u64> {
        Some(self.0.name.number)
    }
}
