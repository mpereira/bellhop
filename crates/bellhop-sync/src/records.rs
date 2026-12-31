//! Records that Bellhop keeps for an app without a database of its own.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use bellhop_protocol::keys::ContentHash;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::bellhop::Bellhop;
use crate::collection::{
    Applied, Collection, CollectionError, Content, Merge, RecordName, RecordState, Remote,
    is_collection_name,
};
use crate::door::lock;
use crate::error::Error;
use crate::state::{StateError, connect};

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
const SET: &str = "INSERT OR REPLACE INTO records VALUES (?1, ?2, ?3, ?4)";
const DELETE: &str = "UPDATE records SET hash = NULL, content = NULL
                      WHERE collection = ?1 AND name = ?2";

/// What becomes of two edits of one record.
pub enum Conflict {
    /// The version of this device keeps its name, and the other one becomes a new record. The
    /// copy of a UUID gets a UUID, and any other one a name such as `trip (from Phone 3f9a1c)`.
    KeepBoth,
    /// Gets the version that both started from, when this device still knows it, then the one
    /// of this device, and then the other one. Nothing keeps both.
    #[allow(clippy::type_complexity)]
    Merge(Box<dyn Fn(Option<&[u8]>, &[u8], &[u8]) -> Option<Vec<u8>> + Send + Sync>),
}

/// Records in `data.db` in [`Config::folder`](crate::Config::folder), as readable as any
/// database of your app. They are there with sync and without it. No call waits for a request.
pub struct RecordCollection {
    name: OpenName,
    conflict: Conflict,
    db: Mutex<Connection>,
}

impl Bellhop {
    /// The records with this name, which is the same on all devices. Bellhop keeps them, so
    /// your app needs no database. Open it once, when your app starts, and share it. Until it
    /// is dropped, the name is taken: [`Error::CollectionOpen`].
    pub fn collection(&self, name: &str, conflict: Conflict) -> Result<RecordCollection, Error> {
        /// Two threads that make the file at once can disturb each other.
        static OPENS: Mutex<()> = Mutex::new(());
        let name = self.open_name(name)?;
        let opens = lock(&OPENS);
        let db = connect(&self.config().data_file())?;
        let version = |row: &rusqlite::Row<'_>| row.get::<_, i64>(0);
        let version = db.pragma_query_value(None, "user_version", version);
        if version.map_err(StateError::from)? != 0 {
            return Err(StateError::OtherVersion.into());
        }
        db.execute_batch(SCHEMA).map_err(StateError::from)?;
        drop(opens);
        Ok(RecordCollection {
            name,
            conflict,
            db: Mutex::new(db),
        })
    }
}

/// Two collections with one name would write over each other, and no report would say so. The
/// name is free again when this goes.
pub(crate) struct OpenName {
    name: String,
    all: Arc<Mutex<HashSet<String>>>,
}

impl Bellhop {
    pub(crate) fn open_name(&self, name: &str) -> Result<OpenName, Error> {
        if !is_collection_name(name) {
            return Err(Error::CollectionName);
        }
        let all = self.names().clone();
        if !lock(&all).insert(name.into()) {
            return Err(Error::CollectionOpen(name.into()));
        }
        let name = name.into();
        Ok(OpenName { name, all })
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
        lock(&self.all).remove(&self.name);
    }
}

impl RecordCollection {
    /// Makes the record or changes it, whatever it says by now. For a text that stood open in
    /// an editor, there is [`RecordCollection::put_if_unchanged`].
    pub fn put(&self, name: &str, content: &[u8]) -> Result<(), Error> {
        let hash = ContentHash::of(content).0;
        self.with(|db| db.execute(SET, params![&*self.name, name, hash, content]))?;
        Ok(())
    }

    /// Puts it unless this device has a record with this name, or your user deleted one here.
    /// It is for moving an older storage, and a move that stopped can begin again. **Finish it
    /// before the first sync**: a record that another device deleted leaves no trace here, and
    /// would come back.
    pub fn put_if_new(&self, name: &str, content: &[u8]) -> Result<(), Error> {
        let set = SET.replace("REPLACE", "IGNORE");
        let hash = ContentHash::of(content).0;
        self.with(|db| db.execute(&set, params![&*self.name, name, hash, content]))?;
        Ok(())
    }

    /// Puts it only when the record still has the content that your app read: `expected` is
    /// [`ContentHash::of`] that, or nothing when there was no record. After
    /// [`Applied::ChangedLocally`] nothing was changed. Another device can have edited the
    /// record, made it or deleted it, so read it again and show your user both.
    pub fn put_if_unchanged(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<Applied, Error> {
        let set = params![&*self.name, name, ContentHash::of(content).0, content];
        Ok(self.write_if(name, expected, |db| db.execute(SET, set))?)
    }

    pub fn get(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        let content = "SELECT content FROM records WHERE collection = ?1 AND name = ?2";
        let content = self.with(|db| {
            db.query_row(content, [&*self.name, name], |row| row.get(0))
                .optional()
        })?;
        Ok(content.flatten())
    }

    /// Deletes the record on all devices. It is nothing when there is no such record.
    pub fn delete(&self, name: &str) -> Result<(), Error> {
        self.with(|db| db.execute(DELETE, [&*self.name, name]))?;
        Ok(())
    }

    /// Deletes the record only when it still has the content that your user saw, as in
    /// [`RecordCollection::put_if_unchanged`].
    pub fn delete_if_unchanged(&self, name: &str, expected: ContentHash) -> Result<Applied, Error> {
        let delete = |db: &Connection| db.execute(DELETE, [&*self.name, name]);
        Ok(self.write_if(name, Some(expected), delete)?)
    }

    pub fn names(&self) -> Result<Vec<RecordName>, Error> {
        let all = self.with(|db| self.all(db))?;
        let there = |(name, hash): (_, Option<_>)| hash.map(|_| name);
        Ok(all.into_iter().filter_map(there).collect())
    }

    fn all(&self, db: &Connection) -> rusqlite::Result<Vec<(RecordName, Option<ContentHash>)>> {
        let mut all = db.prepare("SELECT name, hash FROM records WHERE collection = ?1")?;
        let all = all.query_map([&*self.name], |row| {
            Ok((row.get(0)?, row.get::<_, Option<_>>(1)?.map(ContentHash)))
        })?;
        all.collect()
    }

    fn write_if(
        &self,
        name: &str,
        expected: Option<ContentHash>,
        write: impl FnOnce(&Connection) -> rusqlite::Result<usize>,
    ) -> Result<Applied, StateError> {
        let db = lock(&self.db);
        // With the lock from the start, so that no other process writes in between.
        let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        let hash = "SELECT hash FROM records WHERE collection = ?1 AND name = ?2";
        let hash = tx.query_row(hash, [&*self.name, name], |row| row.get(0));
        if hash.optional()?.flatten() != expected.map(|it| it.0) {
            return Ok(Applied::ChangedLocally);
        }
        write(&tx)?;
        tx.commit()?;
        Ok(Applied::Applied)
    }

    fn with<T>(
        &self,
        work: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, StateError> {
        Ok(work(&lock(&self.db))?)
    }
}

impl Collection for RecordCollection {
    fn name(&self) -> &str {
        &self.name
    }

    fn list(&self) -> Result<Vec<(RecordName, RecordState)>, CollectionError> {
        let state = |hash: Option<_>| hash.map_or(RecordState::Deleted, RecordState::There);
        let all = self.with(|db| self.all(db))?.into_iter();
        Ok(all.map(|(name, hash)| (name, state(hash))).collect())
    }

    fn read(&self, name: &str) -> Result<Option<Content>, CollectionError> {
        Ok(self.get(name)?)
    }

    fn apply(
        &self,
        name: &str,
        content: Option<&Content>,
        expected: Option<ContentHash>,
    ) -> Result<Applied, CollectionError> {
        let Some(content) = content else {
            // Your user did not delete it here, so no name stays.
            let forget = "DELETE FROM records WHERE collection = ?1 AND name = ?2";
            let forget = |db: &Connection| db.execute(forget, [&*self.name, name]);
            return Ok(self.write_if(name, expected, forget)?);
        };
        Ok(self.put_if_unchanged(name, content, expected)?)
    }

    fn merge(
        &self,
        name: &str,
        base: Option<&Content>,
        local: &Content,
        remote: Remote<'_>,
    ) -> Result<Merge, CollectionError> {
        if let Conflict::Merge(merge) = &self.conflict
            && let Some(merged) = merge(base.map(Vec::as_slice), local, remote.content)
        {
            return Ok(Merge::Merged(merged));
        }
        // An app that reads its names as UUIDs would never find any other copy.
        let is_uuid = name.len() == 36
            && (name.bytes().enumerate()).all(|(at, it)| match at {
                8 | 13 | 18 | 23 => it == b'-',
                _ => it.is_ascii_hexdigit(),
            });
        Ok(match is_uuid {
            true => Merge::keep_both_uuid(remote),
            // What follows a dot belongs to the name, as in "ui.theme".
            false => Merge::keep_both_between(name, "", remote),
        })
    }
}
