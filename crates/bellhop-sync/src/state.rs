//! The state file: what this device last agreed on with the server.
//!
//! Losing it costs one full comparison. G12 in THREAT_MODEL.md says when it costs an edit.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bellhop_protocol::history::History;
use bellhop_protocol::ids::{
    Author, BatchId, Bytes, CollectionId, FileId, Generation, RecordId, RowHash, RowsSum, WriteId,
};
use bellhop_protocol::keys::ContentMark;
use bellhop_protocol::wire::{Row, Version, Write, WriteBatch};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

/// Another number with each change to the tables. A file with another one is left alone.
const SCHEMA_VERSION: i64 = 8;
const SCHEMA: &str = "
CREATE TABLE sync (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    author BLOB NOT NULL,
    revision INTEGER NOT NULL,
    generation BLOB,
    cursor INTEGER NOT NULL,
    listing INTEGER NOT NULL,
    last_batch BLOB,
    batch TEXT,
    batch_notes TEXT
) STRICT;
INSERT INTO sync VALUES (1, zeroblob(16), 1, NULL, 0, 1, NULL, NULL, NULL);
-- The version of each record that this device holds, and the server's row that
-- its next write replaces.
CREATE TABLE records (
    collection BLOB NOT NULL,
    record BLOB NOT NULL,
    write_id BLOB NOT NULL,
    key_epoch INTEGER NOT NULL,
    deleted INTEGER NOT NULL,
    ciphertext BLOB NOT NULL,
    mark BLOB,
    history TEXT NOT NULL,
    row_seq INTEGER,
    row_write_id BLOB,
    repair INTEGER NOT NULL,
    file_id BLOB,
    seen INTEGER NOT NULL,
    file BLOB,
    let_go BLOB,
    PRIMARY KEY (collection, record)
) STRICT, WITHOUT ROWID;
-- What the newest version that this device sent for each record has seen.
CREATE TABLE sent (
    collection BLOB NOT NULL,
    record BLOB NOT NULL,
    history TEXT NOT NULL,
    PRIMARY KEY (collection, record)
) STRICT, WITHOUT ROWID;
-- Rows that were downloaded and not applied yet.
CREATE TABLE incoming (
    collection BLOB NOT NULL,
    record BLOB NOT NULL,
    seq INTEGER NOT NULL,
    write_id BLOB NOT NULL,
    key_epoch INTEGER NOT NULL,
    deleted INTEGER NOT NULL,
    ciphertext BLOB NOT NULL,
    generation BLOB NOT NULL,
    file_id BLOB,
    PRIMARY KEY (collection, record)
) STRICT, WITHOUT ROWID;
-- Else each deleted picture would read the whole table.
CREATE INDEX by_file ON records (file) WHERE file IS NOT NULL;
CREATE INDEX by_let_go ON records (let_go) WHERE let_go IS NOT NULL;
-- What this device had begun or ended last: see `Standing` in `bellhop.rs`.
CREATE TABLE status (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    standing TEXT NOT NULL
) STRICT;
INSERT INTO status VALUES (1, 'begun');
-- `Status::last_sync`, in seconds.
CREATE TABLE last_sync (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    at INTEGER NOT NULL
) STRICT;
-- `Status::server`, of the account that the keychain has.
CREATE TABLE server (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    address TEXT NOT NULL
) STRICT;
-- The newest key under which this device has taken in all of a collection.
CREATE TABLE settled (
    collection BLOB PRIMARY KEY,
    key_epoch INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
-- The hash of each row that it had then, and could not take in yet.
CREATE TABLE left_over (
    collection BLOB NOT NULL,
    record BLOB NOT NULL,
    row_hash BLOB NOT NULL,
    PRIMARY KEY (collection, record)
) STRICT, WITHOUT ROWID;
-- What the next report has in `SyncReport::replaced`. The name is in the row, encrypted.
CREATE TABLE replaced (
    collection BLOB NOT NULL,
    record BLOB NOT NULL,
    by_row TEXT NOT NULL,
    PRIMARY KEY (collection, record)
) STRICT, WITHOUT ROWID;
-- The file record of each large file that is here, encrypted. `file` is empty until the server
-- has all of its bytes, and only then a record can name it.
CREATE TABLE files_here (
    collection BLOB NOT NULL,
    record BLOB NOT NULL,
    mark BLOB NOT NULL,
    file BLOB,
    entry BLOB NOT NULL,
    PRIMARY KEY (collection, record)
) STRICT, WITHOUT ROWID;
-- The server's rows that are larger than this device takes: see `Unreadable`.
CREATE TABLE too_large (
    collection BLOB NOT NULL,
    record BLOB NOT NULL,
    note TEXT NOT NULL,
    PRIMARY KEY (collection, record)
) STRICT, WITHOUT ROWID;
-- What is known of each file of a folder: see `Known` in `folder.rs`. It is here, so that it goes
-- with the account: a file that was deleted under one account deletes nothing in the next one.
CREATE TABLE files (
    collection TEXT NOT NULL,
    name TEXT NOT NULL,
    -- Another number each time that something changes.
    change INTEGER NOT NULL,
    known TEXT NOT NULL,
    PRIMARY KEY (collection, name)
) STRICT, WITHOUT ROWID;
-- The large files that stay on the server: see `WaitingFile`.
CREATE TABLE left_files (
    collection TEXT NOT NULL,
    name TEXT NOT NULL,
    known TEXT NOT NULL,
    PRIMARY KEY (collection, name)
) STRICT, WITHOUT ROWID;
";

pub const ON: &str = "on";
pub const BEGUN: &str = "begun";
const STAND: &str = "INSERT INTO status VALUES (1, ?1)
                     ON CONFLICT DO UPDATE SET standing = excluded.standing";

/// Why Bellhop cannot use one of its files.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    /// SQLite failed, such as on a full disk.
    #[error("a file of Bellhop cannot be used: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// The disk failed.
    #[error("a file or folder of Bellhop cannot be made or removed: {0}")]
    File(#[source] std::io::Error),
    /// The user has gone back to an older version of the app.
    #[error("a file of Bellhop is from a newer version of the app, so this app needs an update")]
    NewerVersion,
    /// This version does not read it any more.
    #[error("the state file is from an older version, so sync has to be set up again")]
    OlderVersion,
    /// What is inside makes no sense.
    #[error("the state file is damaged")]
    Damaged,
}

impl StateError {
    /// Whether the same can work later, once the disk is as it should be.
    pub(crate) fn is_of_the_disk(&self) -> bool {
        use rusqlite::ErrorCode::{
            CannotOpen, DatabaseBusy, DatabaseLocked, DiskFull, OutOfMemory, PermissionDenied,
            ReadOnly, SystemIoFailure,
        };
        let code = match self {
            Self::Sqlite(error) => error.sqlite_error_code(),
            Self::File(_) => return true,
            Self::NewerVersion | Self::OlderVersion | Self::Damaged => None,
        };
        let of_the_disk = [
            CannotOpen,
            DatabaseBusy,
            DatabaseLocked,
            DiskFull,
            OutOfMemory,
            PermissionDenied,
            ReadOnly,
            SystemIoFailure,
        ];
        code.is_some_and(|code| of_the_disk.contains(&code))
    }
}

type Result<T, E = StateError> = std::result::Result<T, E>;

fn time(seconds: Option<i64>) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds?.try_into().ok()?))
}

/// A record as this device knows it, without the ciphertext.
#[derive(Clone, Debug)]
pub struct Held {
    pub record: RecordId,
    pub write_id: WriteId,
    pub key_epoch: u32,
    pub deleted: bool,
    /// What the server's row names. It is nothing while the server does not have the file.
    pub file_id: Option<FileId>,
    /// What the record itself names.
    pub file: Option<FileId>,
    /// What it named before this device's last write.
    pub let_go: Option<FileId>,
    /// The keyed hash of the content, or nothing for a deleted record.
    pub mark: Option<ContentMark>,
    /// What this version and everything merged with it here have seen.
    pub history: History,
    /// The server's row, or nothing when the server has none.
    pub row: Option<Version>,
    /// The server's row is older than this version, because of a restore.
    pub repair: bool,
    /// This device sent it, and does not know whether the server ever had it.
    pub unanswered: bool,
}

/// What the state must remember about a write until its result is known.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Note {
    pub mark: Option<ContentMark>,
    pub file: Option<FileId>,
    pub let_go: Option<FileId>,
    pub history: History,
}

/// What a version is. The same content can be in another file, such as after the server lost a
/// part of the first one.
pub type What = (Option<ContentMark>, Option<FileId>);

impl Held {
    pub fn what(&self) -> What {
        (self.mark, self.file)
    }

    /// The file that the record names, when the server did not have it.
    pub fn file_not_on_server(&self) -> Option<FileId> {
        self.file.filter(|_| self.file_id.is_none())
    }

    /// The file that the server knows from this record. After a restore it can know none.
    pub fn said(&self) -> Option<FileId> {
        self.file.filter(|_| self.row.is_some() && !self.repair)
    }

    /// What the device holds once a write of its own counts as done.
    pub fn written(write: &Write, note: &Note, row: Option<Version>) -> Self {
        Self {
            record: write.record,
            write_id: write.write_id,
            key_epoch: write.key_epoch,
            deleted: write.deleted,
            file_id: write.file_id,
            file: note.file,
            let_go: note.let_go,
            mark: note.mark,
            history: note.history.clone(),
            row,
            repair: false,
            unanswered: row.is_none(),
        }
    }
}

/// A row that was downloaded and not applied yet.
#[derive(Clone, Copy)]
pub struct Incoming {
    pub record: RecordId,
    pub key_epoch: u32,
    pub deleted: bool,
}

/// A row of the server that this device does not have.
#[derive(Serialize, Deserialize)]
pub struct Unreadable {
    pub row: Version,
    pub key_epoch: u32,
    pub hash: RowHash,
    /// The limit of this device, for a row that is larger.
    pub above: Option<usize>,
}

pub struct Progress {
    /// Names the versions that go into the next batch.
    pub next: (Author, u64),
    pub generation: Option<Generation>,
    pub cursor: u64,
    /// The device is reading every row from the start.
    pub listing: bool,
    pub last_batch: Option<BatchId>,
}

pub struct State {
    db: Connection,
}

fn id<const N: usize>(bytes: &[u8]) -> rusqlite::Result<[u8; N]> {
    bytes.try_into().map_err(|_| rusqlite::Error::InvalidQuery)
}

pub(crate) fn json<T: for<'a> Deserialize<'a>>(text: &str) -> rusqlite::Result<T> {
    serde_json::from_str(text).map_err(|_| rusqlite::Error::InvalidQuery)
}

pub(crate) fn text<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|_| StateError::Damaged)
}

/// In the column `repair`.
const UNANSWERED: u8 = 2;
const HELD: &str = "record, write_id, key_epoch, deleted, mark, history, row_seq, row_write_id, \
                    repair, file_id, file, let_go";

fn held(row: &rusqlite::Row<'_>) -> rusqlite::Result<Held> {
    let seq: Option<u64> = row.get(6)?;
    let write_id: Option<Vec<u8>> = row.get(7)?;
    Ok(Held {
        record: RecordId(id(row.get_ref(0)?.as_blob()?)?),
        write_id: WriteId(id(row.get_ref(1)?.as_blob()?)?),
        key_epoch: row.get(2)?,
        deleted: row.get(3)?,
        mark: match row.get::<_, Option<Vec<u8>>>(4)? {
            Some(mark) => Some(ContentMark(id(&mark)?)),
            None => None,
        },
        history: json(row.get_ref(5)?.as_str()?)?,
        row: match (seq, write_id) {
            (Some(seq), Some(write_id)) => Some(Version {
                seq,
                write_id: WriteId(id(&write_id)?),
            }),
            _ => None,
        },
        repair: row.get(8)?,
        unanswered: row.get::<_, u8>(8)? == UNANSWERED,
        file_id: row.get::<_, Option<_>>(9)?.map(FileId),
        file: row.get::<_, Option<_>>(10)?.map(FileId),
        let_go: row.get::<_, Option<_>>(11)?.map(FileId),
    })
}

/// Makes the file when there is none, and its folder. What it says is stored is stored.
pub fn connect(path: &Path) -> Result<Connection> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(StateError::File)?;
    }
    let db = kept(Connection::open(path)?)?;
    db.pragma_update(None, "journal_mode", "wal")?;
    Ok(db)
}

fn kept(db: Connection) -> Result<Connection> {
    db.busy_timeout(Duration::from_secs(10))?;
    db.pragma_update(None, "synchronous", "full")?;
    Ok(db)
}

impl State {
    /// Makes the file when there is none, and its folder.
    pub fn open(path: &Path) -> Result<Self> {
        if !path.try_exists().map_err(StateError::File)? {
            connect(path)?;
        }
        Self::there(path).map(|db| Self { db })
    }

    /// Only for the last look before the file goes. The rows can have another form.
    pub fn of_any_version(path: &Path) -> Result<Connection> {
        let read_write = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE;
        kept(Connection::open_with_flags(path, read_write)?)
    }

    /// The only way into the file for all else, so nobody uses one of another version, and each
    /// one has all tables. It makes no file, because that would bring an account back that is
    /// over.
    pub fn there(path: &Path) -> Result<Connection> {
        let mut db = Self::of_any_version(path)?;
        let version = |db: &Connection| {
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        };
        // Without a write, because the caller can have begun one.
        if version(&db)? == 0 {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            // Another thread can have been faster.
            if version(&tx)? == 0 {
                tx.execute_batch(SCHEMA)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            tx.commit()?;
        }
        match version(&db)?.cmp(&SCHEMA_VERSION) {
            Ordering::Less => Err(StateError::OlderVersion),
            Ordering::Equal => Ok(db),
            Ordering::Greater => Err(StateError::NewerVersion),
        }
    }

    /// Notes that the keychain has the account, and where that is. The server comes first, so
    /// that a stop in between costs only a look into the keychain.
    pub fn is_on(&self, server: &str) -> Result<()> {
        let note = "INSERT OR REPLACE INTO server VALUES (1, ?1)";
        self.db.execute(note, [server])?;
        self.db.execute(STAND, [ON])?;
        Ok(())
    }

    /// The last note, with the time of the last sync and the server, or nothing without a file.
    /// It makes no file, and the note is empty when it cannot read one.
    pub fn noted(path: &Path) -> Option<(String, Option<SystemTime>, Option<String>)> {
        let read = |db: Connection| {
            let note = "SELECT standing, (SELECT at FROM last_sync), (SELECT address FROM server)
                        FROM status";
            Ok(db.query_row(note, [], |row| {
                Ok((row.get(0)?, time(row.get(1)?), row.get(2)?))
            })?)
        };
        let there = path.exists();
        there.then(|| Self::there(path).and_then(read).unwrap_or_default())
    }

    pub fn last_sync(&self) -> Option<SystemTime> {
        let read = |row: &rusqlite::Row<'_>| row.get(0);
        time((self.db.query_row("SELECT at FROM last_sync", [], read)).ok()?)
    }

    pub fn synced(&self, at: SystemTime) -> Result<()> {
        let seconds = at.duration_since(UNIX_EPOCH).map_or(0, |it| it.as_secs());
        self.db.execute(
            "INSERT OR REPLACE INTO last_sync VALUES (1, ?1)",
            [seconds.cast_signed()],
        )?;
        Ok(())
    }

    /// Returns whether that is new.
    pub fn note_replaced(&self, by: &Row) -> Result<bool> {
        let sql = "INSERT OR IGNORE INTO replaced VALUES (?1, ?2, ?3)";
        let of = params![by.collection.0, by.record.0, text(by)?];
        Ok(self.db.execute(sql, of)? > 0)
    }

    pub fn replaced(&self) -> Result<Vec<(CollectionId, RecordId)>> {
        let mut rows = self.db.prepare("SELECT collection, record FROM replaced")?;
        let read = |row: &rusqlite::Row<'_>| Ok((CollectionId(row.get(0)?), RecordId(row.get(1)?)));
        Ok(rows.query_map([], read)?.collect::<rusqlite::Result<_>>()?)
    }

    /// One at a time, because all of them together can be larger than the memory of a phone.
    pub fn replaced_by(&self, of: (CollectionId, RecordId)) -> Result<Row> {
        let query = "SELECT by_row FROM replaced WHERE collection = ?1 AND record = ?2";
        let read = |row: &rusqlite::Row<'_>| json(row.get_ref(0)?.as_str()?);
        Ok(self.db.query_row(query, [of.0.0, of.1.0], read)?)
    }

    /// Notes that the keychain item goes now. Another thread can have the file open.
    pub fn ends(path: &Path) {
        let _ = Self::there(path).and_then(|db| Ok(db.execute(STAND, ["ending"])?));
    }

    /// Forgets everything. The file is Bellhop's own.
    pub fn remove(path: &Path) -> Result<()> {
        crate::folder::put_back_all(path);
        crate::engine::forget_all(path);
        for suffix in ["-wal", "-shm", ""] {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            match std::fs::remove_file(file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(StateError::File(error));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn change<T>(&self, work: impl FnOnce(&Change<'_>) -> Result<T>) -> Result<T> {
        let tx = self.db.unchecked_transaction()?;
        let change = Change(tx);
        let value = work(&change)?;
        change.0.commit()?;
        Ok(value)
    }

    pub fn progress(&self) -> Result<Progress> {
        Ok(self.db.query_row(
            "SELECT generation, cursor, listing, last_batch, author, revision FROM sync",
            [],
            |row| {
                let generation: Option<Vec<u8>> = row.get(0)?;
                let last: Option<Vec<u8>> = row.get(3)?;
                Ok(Progress {
                    generation: generation.map(|g| id(&g)).transpose()?.map(Generation),
                    cursor: row.get(1)?,
                    listing: row.get(2)?,
                    last_batch: last.map(|b| id(&b)).transpose()?.map(BatchId),
                    next: (Author(id(row.get_ref(4)?.as_blob()?)?), row.get(5)?),
                })
            },
        )?)
    }

    /// The sum of the server's rows, as far as this device knows them.
    pub fn rows_sum(&self) -> Result<RowsSum> {
        let mut query = self.db.prepare_cached(
            "SELECT seq, write_id FROM incoming UNION ALL
             SELECT row_seq, row_write_id FROM records r WHERE row_seq IS NOT NULL AND NOT EXISTS
                 (SELECT 1 FROM incoming i WHERE i.collection = r.collection AND i.record = r.record)",
        )?;
        let rows = query.query_map([], |row| {
            Ok(Version {
                seq: row.get(0)?,
                write_id: WriteId(id(row.get_ref(1)?.as_blob()?)?),
            })
        })?;
        let mut sum = RowsSum::default();
        for row in rows {
            sum.toggle(row?);
        }
        Ok(sum)
    }

    /// The epoch of each row that the server has, as far as this device knows. It
    /// is 0 when an older version is there, because its key was not noted.
    pub fn row_epochs(&self) -> Result<HashMap<(CollectionId, RecordId), u32>> {
        let mut query = self.db.prepare_cached(
            "SELECT collection, record, key_epoch FROM incoming UNION ALL
             SELECT collection, record, iif(repair, 0, key_epoch) FROM records r WHERE row_seq IS NOT NULL AND NOT EXISTS
                 (SELECT 1 FROM incoming i WHERE i.collection = r.collection AND i.record = r.record)",
        )?;
        let epochs = query.query_map([], |row| {
            let of = (
                CollectionId(id(row.get_ref(0)?.as_blob()?)?),
                RecordId(id(row.get_ref(1)?.as_blob()?)?),
            );
            Ok((of, row.get(2)?))
        })?;
        Ok(epochs.collect::<Result<_, _>>()?)
    }

    /// The batch whose result this device does not know yet.
    pub fn batch(&self) -> Result<Option<(WriteBatch, Vec<Note>)>> {
        Ok(self
            .db
            .query_row("SELECT batch, batch_notes FROM sync", [], |row| {
                match (
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ) {
                    (Some(batch), Some(notes)) => Ok(Some((json(&batch)?, json(&notes)?))),
                    _ => Ok(None),
                }
            })?)
    }

    pub fn held(&self, collection: CollectionId, record: RecordId) -> Result<Option<Held>> {
        Ok(self
            .db
            .prepare_cached(&format!(
                "SELECT {HELD} FROM records WHERE collection = ?1 AND record = ?2"
            ))?
            .query_row(params![collection.0, record.0], held)
            .optional()?)
    }

    pub fn all_held(&self, collection: CollectionId) -> Result<Vec<Held>> {
        let mut query = self
            .db
            .prepare_cached(&format!("SELECT {HELD} FROM records WHERE collection = ?1"))?;
        let rows = query.query_map(params![collection.0], held)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The records that name this file, or did before this device's last write.
    pub fn names_of(&self, collection: CollectionId, file: FileId) -> Result<Vec<Held>> {
        // The plus keeps SQLite from the primary key, so that it takes the two indexes.
        let query = format!(
            "SELECT {HELD} FROM records WHERE +collection = ?1 AND (file = ?2 OR let_go = ?2)"
        );
        let mut query = self.db.prepare_cached(&query)?;
        let rows = query.query_map(params![collection.0, file.0], held)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn ciphertext(&self, collection: CollectionId, record: RecordId) -> Result<Bytes> {
        Ok(Bytes(self.db.query_row(
            "SELECT ciphertext FROM records WHERE collection = ?1 AND record = ?2",
            params![collection.0, record.0],
            |row| row.get(0),
        )?))
    }

    /// The content of each large file, and the file that it is at the server.
    pub fn files_here(
        &self,
        of: CollectionId,
    ) -> Result<HashMap<RecordId, (ContentMark, Option<FileId>)>> {
        let query = "SELECT record, mark, file FROM files_here WHERE collection = ?1";
        let mut query = self.db.prepare_cached(query)?;
        let rows = query.query_map([of.0], |row| {
            let what = (ContentMark(row.get(1)?), row.get::<_, Option<_>>(2)?);
            Ok((RecordId(row.get(0)?), (what.0, what.1.map(FileId))))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn file_entry(&self, of: (CollectionId, RecordId)) -> Result<Option<Vec<u8>>> {
        let query = "SELECT entry FROM files_here WHERE collection = ?1 AND record = ?2";
        let entry = |row: &rusqlite::Row<'_>| row.get(0);
        Ok((self.db.query_row(query, [of.0.0, of.1.0], entry)).optional()?)
    }

    /// Each file that some version here names.
    pub fn known_files(&self) -> Result<HashSet<FileId>> {
        let query = "SELECT file_id FROM incoming WHERE file_id IS NOT NULL UNION
                     SELECT file FROM records WHERE file IS NOT NULL";
        let mut query = self.db.prepare(query)?;
        let files = query.query_map([], |row| row.get(0).map(FileId))?;
        Ok(files.collect::<rusqlite::Result<_>>()?)
    }

    /// The downloaded records of a collection, each with its deleted flag.
    pub fn incoming(&self, collection: CollectionId) -> Result<Vec<Incoming>> {
        let mut query = self.db.prepare_cached(
            "SELECT record, key_epoch, deleted FROM incoming WHERE collection = ?1 ORDER BY seq",
        )?;
        let rows = query.query_map(params![collection.0], |row| {
            Ok(Incoming {
                record: RecordId(id(row.get_ref(0)?.as_blob()?)?),
                key_epoch: row.get(1)?,
                deleted: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn settled(&self, collection: CollectionId) -> Result<u32> {
        let query = "SELECT key_epoch FROM settled WHERE collection = ?1";
        let mut query = self.db.prepare_cached(query)?;
        let epoch = query.query_row(params![collection.0], |row| row.get(0));
        Ok(epoch.optional()?.unwrap_or(0))
    }

    pub fn too_large(&self) -> Result<Vec<((CollectionId, RecordId), Unreadable)>> {
        let mut query = self.db.prepare_cached("SELECT * FROM too_large")?;
        let rows = query.query_map([], |row| {
            let collection = CollectionId(id(row.get_ref(0)?.as_blob()?)?);
            let record = RecordId(id(row.get_ref(1)?.as_blob()?)?);
            Ok(((collection, record), json(row.get_ref(2)?.as_str()?)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn left_over(&self, of: CollectionId, record: RecordId) -> Result<Option<RowHash>> {
        let query = "SELECT row_hash FROM left_over WHERE collection = ?1 AND record = ?2";
        let hash = (self.db.prepare_cached(query)?)
            .query_row(params![of.0, record.0], |row| {
                id(row.get_ref(0)?.as_blob()?)
            })
            .optional()?;
        Ok(hash.map(RowHash))
    }

    pub fn sent(&self, collection: CollectionId, record: RecordId) -> Result<History> {
        let query = "SELECT history FROM sent WHERE collection = ?1 AND record = ?2";
        let of = params![collection.0, record.0];
        let sent: Option<String> = self.db.query_row(query, of, |row| row.get(0)).optional()?;
        Ok(sent.map_or(Ok(History::default()), |sent| json(&sent))?)
    }

    pub fn incoming_row(&self, collection: CollectionId, record: RecordId) -> Result<Option<Row>> {
        Ok(self
            .db
            .query_row(
                "SELECT seq, write_id, key_epoch, deleted, ciphertext, generation, file_id
                 FROM incoming WHERE collection = ?1 AND record = ?2",
                params![collection.0, record.0],
                |row| {
                    Ok(Row {
                        collection,
                        record,
                        seq: row.get(0)?,
                        write_id: WriteId(id(row.get_ref(1)?.as_blob()?)?),
                        key_epoch: row.get(2)?,
                        deleted: row.get(3)?,
                        ciphertext: Bytes(row.get(4)?),
                        left_out: None,
                        generation: Generation(id(row.get_ref(5)?.as_blob()?)?),
                        file_id: row.get::<_, Option<_>>(6)?.map(FileId),
                    })
                },
            )
            .optional()?)
    }
}

/// Changes that reach the disk together or not at all.
pub struct Change<'a>(Transaction<'a>);

impl Change<'_> {
    /// Starts to read every row again, at the first sync, after a restore, and
    /// when the server has other rows than this device thinks.
    pub fn start_listing(&self, generation: Generation) -> Result<()> {
        self.0.execute(
            "UPDATE sync SET generation = ?1, cursor = 0, listing = 1",
            params![generation.0],
        )?;
        self.0.execute("DELETE FROM incoming", [])?;
        self.0.execute("DELETE FROM too_large", [])?;
        self.0.execute("UPDATE records SET seen = 0", [])?;
        Ok(())
    }

    /// Ends the listing. A record that no row came for is gone from the server
    /// and not deleted, so this device uploads its copy again.
    pub fn finish_listing(&self) -> Result<()> {
        self.0.execute("UPDATE sync SET listing = 0", [])?;
        self.0.execute(
            "UPDATE records SET row_seq = NULL, row_write_id = NULL, repair = max(repair, 1) WHERE seen = 0",
            [],
        )?;
        Ok(())
    }

    pub fn set_cursor(&self, cursor: u64) -> Result<()> {
        self.0
            .execute("UPDATE sync SET cursor = ?1", params![cursor])?;
        Ok(())
    }

    /// Notes a row that is too large, so that no sync asks for it again until the app
    /// allows more. Or takes out what was noted before.
    pub fn too_large(&self, of: (CollectionId, RecordId), it: Option<&Unreadable>) -> Result<()> {
        let note = it.filter(|it| it.above.is_some()).map(text).transpose()?;
        let change = if note.is_some() {
            "INSERT OR REPLACE INTO too_large VALUES (?1, ?2, ?3)"
        } else {
            "DELETE FROM too_large WHERE collection = ?1 AND record = ?2 AND ?3 IS NULL"
        };
        let of = params![of.0.0, of.1.0, note];
        self.0.prepare_cached(change)?.execute(of)?;
        Ok(())
    }

    pub fn receive(&self, row: &Row) -> Result<()> {
        self.0
            .prepare_cached(
                "INSERT OR REPLACE INTO incoming VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?
            .execute(params![
                row.collection.0,
                row.record.0,
                row.seq,
                row.write_id.0,
                row.key_epoch,
                row.deleted,
                row.ciphertext.0,
                row.generation.0,
                row.file_id.map(|file| file.0),
            ])?;
        self.0
            .prepare_cached("UPDATE records SET seen = 1 WHERE collection = ?1 AND record = ?2")?
            .execute(params![row.collection.0, row.record.0])?;
        Ok(())
    }

    /// Records the version that this device holds from now on.
    pub fn hold(&self, collection: CollectionId, held: &Held, ciphertext: &Bytes) -> Result<()> {
        self.0
            .prepare_cached(
                "INSERT OR REPLACE INTO records
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?14)",
            )?
            .execute(params![
                collection.0,
                held.record.0,
                held.write_id.0,
                held.key_epoch,
                held.deleted,
                ciphertext.0,
                held.mark.map(|mark| mark.0),
                text(&held.history)?,
                held.row.map(|row| row.seq),
                held.row.map(|row| row.write_id.0),
                if held.unanswered {
                    UNANSWERED
                } else {
                    held.repair.into()
                },
                held.file_id.map(|file| file.0),
                held.file.map(|file| file.0),
                held.let_go.map(|file| file.0),
            ])?;
        Ok(())
    }

    /// The server's row is older than ours. The next upload puts ours back.
    pub fn needs_repair(
        &self,
        collection: CollectionId,
        record: RecordId,
        row: Option<Version>,
    ) -> Result<()> {
        self.0.execute(
            "UPDATE records SET row_seq = ?3, row_write_id = ?4, repair = 1
             WHERE collection = ?1 AND record = ?2",
            params![
                collection.0,
                record.0,
                row.map(|row| row.seq),
                row.map(|row| row.write_id.0),
            ],
        )?;
        Ok(())
    }

    /// Leaves out a row that nobody here can read. The next sync asks for it again,
    /// since it can be right then: what stays here has a number that no server
    /// gives, so the sums differ. One that is too large is in a table for that.
    pub fn read_again(&self, collection: CollectionId, record: RecordId) -> Result<()> {
        for change in [
            "DELETE FROM incoming WHERE collection = ?1 AND record = ?2",
            "UPDATE records SET seen = 1, row_seq = 0, row_write_id = write_id
             WHERE collection = ?1 AND record = ?2",
        ] {
            self.0
                .prepare_cached(change)?
                .execute(params![collection.0, record.0])?;
        }
        Ok(())
    }

    pub fn note_file(
        &self,
        of: (CollectionId, RecordId),
        mark: ContentMark,
        file: Option<FileId>,
        entry: &[u8],
    ) -> Result<()> {
        let note = "INSERT OR REPLACE INTO files_here VALUES (?1, ?2, ?3, ?4, ?5)";
        let file = file.map(|it| it.0);
        self.0
            .execute(note, params![of.0.0, of.1.0, mark.0, file, entry])?;
        Ok(())
    }

    pub fn finish_replaced(&self, of: (CollectionId, RecordId)) -> Result<()> {
        let sql = "DELETE FROM replaced WHERE collection = ?1 AND record = ?2";
        self.0.execute(sql, params![of.0.0, of.1.0])?;
        Ok(())
    }

    /// The downloaded row needs no more work.
    pub fn finish_incoming(&self, collection: CollectionId, record: RecordId) -> Result<()> {
        self.0.execute(
            "DELETE FROM incoming WHERE collection = ?1 AND record = ?2",
            params![collection.0, record.0],
        )?;
        Ok(())
    }

    pub fn settle(
        &self,
        collection: CollectionId,
        key_epoch: u32,
        left: &[(RecordId, RowHash)],
    ) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO settled VALUES (?1, ?2)",
            params![collection.0, key_epoch],
        )?;
        let old = "DELETE FROM left_over WHERE collection = ?1";
        self.0.execute(old, params![collection.0])?;
        for (record, hash) in left {
            let of = params![collection.0, record.0, hash.0];
            let new = "INSERT OR REPLACE INTO left_over VALUES (?1, ?2, ?3)";
            self.0.prepare_cached(new)?.execute(of)?;
        }
        Ok(())
    }

    /// Another device can see a write whose result never arrives here. So the
    /// next batch gets another revision, whatever becomes of this one, and what
    /// is written on top of it has seen it. A repair is no new version, and its
    /// history can be older than what was sent.
    pub fn save_batch(&self, batch: &WriteBatch, notes: &[Note]) -> Result<()> {
        self.0.execute(
            "UPDATE sync SET batch = ?1, batch_notes = ?2, revision = revision + 1",
            params![text(batch)?, text(&notes)?],
        )?;
        for (write, note) in batch.writes.iter().zip(notes) {
            let seen = text(&note.history)?;
            self.0.execute(
                "INSERT OR REPLACE INTO sent SELECT ?1, ?2, ?3 WHERE NOT EXISTS (SELECT 1
                     FROM records WHERE collection = ?1 AND record = ?2 AND write_id = ?4)",
                params![write.collection.0, write.record.0, seen, write.write_id.0],
            )?;
        }
        Ok(())
    }

    /// Forgets the unfinished batch and names the last one the server took.
    pub fn finish_batch(&self, last: Option<BatchId>) -> Result<()> {
        self.0.execute(
            "UPDATE sync SET batch = NULL, batch_notes = NULL, last_batch = ?1",
            params![last.map(|id| id.0)],
        )?;
        Ok(())
    }

    /// Continues after the batch that the server names, because the server or
    /// this state file went back. An old state file would use revisions again
    /// that others have seen, so the device goes on as another author.
    pub fn follow(&self, last: Option<BatchId>) -> Result<()> {
        self.finish_batch(last)?;
        self.new_author()
    }

    pub fn new_author(&self) -> Result<()> {
        self.0
            .execute("UPDATE sync SET author = randomblob(16)", [])?;
        Ok(())
    }
}
