//! The two decisions that keep edits from being lost. They are pure functions,
//! so every server makes them in the same way.

use crate::ids::BatchDigest;
use crate::wire::{LastBatch, Refusal, Version, Write, WriteBatch, WriteResult};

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
