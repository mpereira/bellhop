//! Requests and answers. Every body is JSON.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ids::{
    BatchDigest, BatchId, Bytes, CollectionId, DeviceId, Generation, RecordId, WriteId,
};

/// The state of a stored row that a write names as its base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub seq: u64,
    pub write_id: WriteId,
}

/// One record as the server stores it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub collection: CollectionId,
    pub record: RecordId,
    pub seq: u64,
    pub write_id: WriteId,
    pub key_epoch: u32,
    pub deleted: bool,
    pub ciphertext: Bytes,
    /// The generation in which the server accepted this row.
    pub generation: Generation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Write {
    pub collection: CollectionId,
    pub record: RecordId,
    /// The row this write replaces, or nothing when there must be none.
    pub base: Option<Version>,
    pub write_id: WriteId,
    pub key_epoch: u32,
    pub deleted: bool,
    pub ciphertext: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteBatch {
    pub id: BatchId,
    /// The batch that this device sent before this one.
    pub previous: Option<BatchId>,
    pub generation: Generation,
    pub writes: Vec<Write>,
}

impl WriteBatch {
    /// The hash that tells a repeated batch from another one with the same id.
    #[must_use]
    pub fn digest(&self) -> BatchDigest {
        let mut hash = Sha256::new();
        hash.update(b"bellhop/v1/batch");
        hash.update(self.id.0);
        hash.update([u8::from(self.previous.is_some())]);
        hash.update(self.previous.map_or([0; 16], |id| id.0));
        hash.update(self.generation.0);
        for write in &self.writes {
            hash.update(write.collection.0);
            hash.update(write.record.0);
            let base = write.base.unwrap_or(Version {
                seq: 0,
                write_id: WriteId([0; 16]),
            });
            hash.update([u8::from(write.base.is_some()), u8::from(write.deleted)]);
            hash.update(base.seq.to_be_bytes());
            hash.update(base.write_id.0);
            hash.update(write.write_id.0);
            hash.update(write.key_epoch.to_be_bytes());
            hash.update((write.ciphertext.0.len() as u64).to_be_bytes());
            hash.update(&write.ciphertext.0);
        }
        BatchDigest(hash.finalize().into())
    }
}

/// What became of one write. It never holds a ciphertext, because the server
/// keeps it on the device's row, where nothing would delete it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteResult {
    Accepted {
        seq: u64,
    },
    /// The stored row is not the one that the write is based on.
    Stale {
        current: Option<Version>,
    },
    /// The account has moved on to a newer key.
    OldEpoch,
    /// The account has no room for it.
    Full,
}

/// The last batch that the server took from a device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastBatch {
    pub id: BatchId,
    pub digest: BatchDigest,
    pub results: Vec<WriteResult>,
}

/// Every answer to a device that has signed in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer<T> {
    pub generation: Generation,
    pub key_epoch: u32,
    pub value: T,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    pub rows: Vec<Row>,
    /// Where the next page starts.
    pub next: u64,
    pub more: bool,
    /// The account's counter. Below a device's cursor, the server went back.
    pub head: u64,
}

/// What a request may hold at this server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub batch_writes: usize,
    pub batch_bytes: usize,
    pub record_bytes: usize,
}

/// What a device asks for before it does anything else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceState {
    pub device: DeviceId,
    pub last_batch: Option<LastBatch>,
    pub limits: Limits,
}

/// One request, before it becomes HTTP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// `GET /v1/device`
    DeviceState,
    /// `GET /v1/changes?after=`
    Changes { after: u64 },
    /// `POST /v1/records`
    Write(WriteBatch),
}

/// Why the server refused a whole request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    #[error("the server does not know this device")]
    Unauthorized,
    #[error("the server does not understand the request")]
    BadRequest,
    #[error("the request is larger than the server allows")]
    TooLarge,
    #[error("too many requests, try again later")]
    RateLimited,
    #[error("the server's database was restored")]
    GenerationChanged,
    #[error("the batch does not follow the device's last one")]
    BatchOutOfOrder,
    #[error("the batch id was used for another batch")]
    BatchReused,
    #[error("the server cannot answer now")]
    Unavailable,
}

impl Refusal {
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::Unauthorized => 401,
            Self::GenerationChanged | Self::BatchOutOfOrder | Self::BatchReused => 409,
            Self::TooLarge => 413,
            Self::RateLimited => 429,
            Self::Unavailable => 503,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: Refusal,
}
