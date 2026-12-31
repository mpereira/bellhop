//! The decisions that keep edits from being lost. They are pure functions, so
//! every server makes them in the same way.

use std::collections::{HashMap, HashSet};

use crate::ids::{BatchDigest, CollectionId, FileId, RecordId, RowsSum};
use crate::wire::{LastBatch, Limits, Refusal, Version, Write, WriteBatch, WriteResult};

/// What a server does with a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Decide each write, and store the results with them.
    New,
    /// The server has taken this batch before. These were the results.
    Repeated(Vec<WriteResult>),
}

/// Decides whether a batch is new, repeated, or must not be looked at.
///
/// A batch names the one before it. One that was delayed on the network and
/// arrives after its successor therefore changes nothing, and in particular
/// does not replace the results that the device may still ask for.
pub fn admit(
    last: Option<&LastBatch>,
    batch: &WriteBatch,
    digest: &BatchDigest,
) -> Result<Admission, Refusal> {
    if let Some(last) = last
        && last.id == batch.id
    {
        return if last.digest == *digest {
            Ok(Admission::Repeated(last.results.clone()))
        } else {
            Err(Refusal::BatchReused)
        };
    }
    if batch.previous == last.map(|last| last.id) {
        Ok(Admission::New)
    } else {
        Err(Refusal::BatchOutOfOrder)
    }
}

/// Decides one write against the row that is stored now. `Ok` means that it
/// takes the account's next sequence number.
///
/// Both halves of the version count. After a restore the counter gives out the
/// same numbers again, and then only the write id tells two rows apart.
pub fn accept(stored: Option<Version>, epoch: u32, write: &Write) -> Result<(), WriteResult> {
    if write.key_epoch != epoch {
        Err(WriteResult::OldEpoch)
    } else if write.base != stored {
        Err(WriteResult::Stale { current: stored })
    } else {
        Ok(())
    }
}

/// What an account may store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    /// The most records, with the deleted ones.
    pub records: u64,
    /// The most bytes that all ciphertexts of records may take together.
    pub bytes: u64,
}

/// The parts of an account that a batch changes. The caller holds a lock on
/// them until the rows are stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// The highest sequence number given out.
    pub counter: u64,
    /// The number of the account's keys. A write has to name the same one.
    pub key_epoch: u32,
    /// The records of the account, with the deleted ones.
    pub records: u64,
    /// The bytes that all ciphertexts of these records take together.
    pub bytes: u64,
    /// The sum of all rows, which each page of [`Changes`](crate::wire::Changes) has.
    pub rows: RowsSum,
}

/// A stored row, as far as a decision needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stored {
    /// What the next write of this record has to name as its base.
    pub version: Version,
    /// The length of its ciphertext.
    pub bytes: u64,
}

/// Checks a batch before anything is read for it.
pub fn check(batch: &WriteBatch, limits: &Limits) -> Result<(), Refusal> {
    let sizes = || batch.writes.iter().map(|write| write.ciphertext.0.len());
    if batch.writes.len() > limits.batch_writes
        || sizes().any(|size| size > limits.record_bytes)
        || (batch.writes.len() > 1 && sizes().sum::<usize>() > limits.batch_bytes)
    {
        return Err(Refusal::TooLarge);
    }
    let mut records = HashSet::new();
    let once = |write: &Write| records.insert((write.collection, write.record));
    if batch.writes.iter().all(once) {
        Ok(())
    } else {
        Err(Refusal::BadRequest)
    }
}

/// Decides every write of a new batch. The caller stores the accepted ones
/// under the numbers in their results, together with `account`. `files` are
/// the ones that the server has: none, for a server without files.
pub fn decide(
    account: &mut Usage,
    quota: &Quota,
    stored: &HashMap<(CollectionId, RecordId), Stored>,
    files: &HashSet<FileId>,
    writes: &[Write],
) -> Vec<WriteResult> {
    let mut decide = |write: &Write| {
        let old = stored.get(&(write.collection, write.record));
        accept(old.map(|old| old.version), account.key_epoch, write)?;
        if write.file_id.is_some_and(|file| !files.contains(&file)) {
            return Err(WriteResult::NoFile);
        }
        let size = write.ciphertext.0.len() as u64;
        let old_size = old.map_or(0, |old| old.bytes);
        let records = account.records + u64::from(old.is_none());
        let bytes = account.bytes.saturating_sub(old_size) + size;
        // A write that takes no more room always fits, or an account that is
        // full could not delete anything.
        if (old.is_none() && records > quota.records) || (size > old_size && bytes > quota.bytes) {
            return Err(WriteResult::Full);
        }
        account.records = records;
        account.bytes = bytes;
        account.counter += 1;
        let new = Version {
            seq: account.counter,
            write_id: write.write_id,
        };
        let rows = write.base.into_iter().chain([new]);
        rows.for_each(|row| account.rows.toggle(row));
        Ok(WriteResult::Accepted {
            seq: account.counter,
        })
    };
    writes
        .iter()
        .map(|write| decide(write).unwrap_or_else(|refused| refused))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{BatchId, Bytes, CollectionId, Generation, RecordId, WriteId};

    fn write(base: Option<Version>) -> Write {
        Write {
            collection: CollectionId([1; 32]),
            record: RecordId([2; 32]),
            base,
            write_id: WriteId([3; 16]),
            key_epoch: 1,
            deleted: false,
            file_id: None,
            ciphertext: Bytes(vec![4]),
        }
    }

    fn version(seq: u64, id: u8) -> Version {
        Version {
            seq,
            write_id: WriteId([id; 16]),
        }
    }

    #[test]
    fn a_write_needs_the_exact_row_it_is_based_on() {
        let stored = Some(version(5, 9));
        assert_eq!(accept(stored, 1, &write(stored)), Ok(()));
        assert_eq!(accept(None, 1, &write(None)), Ok(()));
        for base in [None, Some(version(4, 9)), Some(version(5, 8))] {
            assert_eq!(
                accept(stored, 1, &write(base)),
                Err(WriteResult::Stale { current: stored })
            );
        }
        assert_eq!(
            accept(None, 1, &write(stored)),
            Err(WriteResult::Stale { current: None })
        );
    }

    #[test]
    fn a_write_needs_the_current_epoch() {
        assert_eq!(accept(None, 2, &write(None)), Err(WriteResult::OldEpoch));
    }

    #[test]
    fn a_full_account_can_still_delete() {
        let mut account = Usage {
            counter: 5,
            key_epoch: 1,
            records: 1,
            bytes: 100,
            rows: RowsSum::default(),
        };
        let quota = Quota {
            records: 1,
            bytes: 100,
        };
        let version = version(5, 9);
        account.rows.toggle(version);
        let key = (CollectionId([1; 32]), RecordId([2; 32]));
        let stored = HashMap::from([(
            key,
            Stored {
                version,
                bytes: 100,
            },
        )]);
        let sized = |base, record: u8, bytes| Write {
            record: RecordId([record; 32]),
            ciphertext: Bytes(vec![0; bytes]),
            ..write(base)
        };
        let writes = [
            sized(None, 3, 1),
            sized(Some(version), 2, 101),
            sized(Some(version), 2, 40),
        ];
        assert_eq!(
            decide(&mut account, &quota, &stored, &HashSet::new(), &writes),
            [
                WriteResult::Full,
                WriteResult::Full,
                WriteResult::Accepted { seq: 6 }
            ]
        );
        assert_eq!((account.records, account.bytes), (1, 40));
        let mut rows = RowsSum::default();
        rows.toggle(Version {
            seq: 6,
            write_id: WriteId([3; 16]),
        });
        assert_eq!(account.rows, rows);
    }

    #[test]
    fn a_batch_is_taken_once_and_in_order() {
        let batch = |id: u8, previous: Option<u8>| WriteBatch {
            id: BatchId([id; 16]),
            previous: previous.map(|id| BatchId([id; 16])),
            generation: Generation([0; 16]),
            writes: vec![write(None)],
        };
        let first = batch(1, None);
        assert_eq!(admit(None, &first, &first.digest()), Ok(Admission::New));
        let last = LastBatch {
            id: first.id,
            digest: first.digest(),
            results: vec![WriteResult::Accepted { seq: 7 }],
        };
        assert_eq!(
            admit(Some(&last), &first, &first.digest()),
            Ok(Admission::Repeated(last.results.clone()))
        );
        let mut changed = first.clone();
        changed.writes[0].deleted = true;
        assert_eq!(
            admit(Some(&last), &changed, &changed.digest()),
            Err(Refusal::BatchReused)
        );
        let second = batch(2, Some(1));
        assert_eq!(
            admit(Some(&last), &second, &second.digest()),
            Ok(Admission::New)
        );
        for late in [batch(3, None), batch(3, Some(9))] {
            assert_eq!(
                admit(Some(&last), &late, &late.digest()),
                Err(Refusal::BatchOutOfOrder)
            );
        }
    }
}
