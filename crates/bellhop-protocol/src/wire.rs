//! Requests and answers. Every body is JSON.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use crate::devices::{FinishPairing, RaiseEpoch, Slot, SlotState};
use crate::ids::{
    AccountId, BatchDigest, BatchId, Bytes, CollectionId, DeviceId, FileId, Generation, RecordId,
    RowsSum, SlotId, TokenHash, WriteId, optional,
};

/// The state of a stored row that a write names as its base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub seq: u64,
    pub write_id: WriteId,
}

impl RowsSum {
    /// Adds a row, or takes out one that is in it. A repair keeps the write id
    /// and gets another number, so both count.
    pub fn toggle(&mut self, row: Version) {
        let row = [&row.seq.to_be_bytes()[..], &row.write_id.0].concat();
        let hash = Sha256::digest([&b"bellhop/v2/row"[..], &row].concat());
        self.0
            .iter_mut()
            .zip(hash)
            .for_each(|(sum, byte)| *sum ^= byte);
    }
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
    pub file_id: Option<FileId>,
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
    pub file_id: Option<FileId>,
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
        hash.update(b"bellhop/v2/batch");
        hash.update(self.id.0);
        hash.update(optional(self.previous.map(|id| id.0)));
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
            hash.update(optional(write.file_id.map(|id| id.0)));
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
    /// The write names a file that the server does not have.
    NoFile,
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
    /// All rows that the server has now. When a device that has read every page
    /// knows other rows, the server went back.
    pub sum: RowsSum,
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
    /// The keys that another device wrapped for this one.
    pub bundle: Bundle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bundle {
    pub key_epoch: u32,
    pub sealed: Bytes,
}

/// A device that the server gets to know.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewDevice {
    pub id: DeviceId,
    pub token: TokenHash,
    /// Whether it stands for the recovery words. They survive a restore of the
    /// server in which every other device has to join again.
    pub recovery: bool,
    pub bundle: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAccount {
    pub invite: String,
    pub account: AccountId,
    /// The first one makes the account. The others can sign in as well, and
    /// the recovery words are one of them.
    pub devices: Vec<NewDevice>,
}

/// One request, before it becomes HTTP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// Without a token. Repeating it with the same devices is no error.
    CreateAccount(NewAccount),
    DeleteAccount,
    DeviceState,
    Devices,
    RaiseEpoch(RaiseEpoch),
    Changes {
        after: u64,
    },
    Write(WriteBatch),
    OpenPairing,
    /// Without a token, like `JoinPairing`: who knows the slot's id may.
    ReadPairing(SlotId),
    JoinPairing(SlotId, Bytes),
    AnswerPairing(SlotId, Bytes),
    FinishPairing(SlotId, FinishPairing),
}

impl Call {
    /// The HTTP method and the path with its query.
    #[must_use]
    pub fn route(&self) -> (&'static str, String) {
        let slot = |id: &SlotId, part: &str| format!("/v1/pairings/{}{part}", id.to_text());
        match self {
            Self::CreateAccount(_) => ("POST", "/v1/accounts".into()),
            Self::DeleteAccount => ("DELETE", "/v1/account".into()),
            Self::DeviceState => ("GET", "/v1/device".into()),
            Self::Devices => ("GET", "/v1/devices".into()),
            Self::RaiseEpoch(_) => ("POST", "/v1/epochs".into()),
            Self::Changes { after } => ("GET", format!("/v1/changes?after={after}")),
            Self::Write(_) => ("POST", "/v1/records".into()),
            Self::OpenPairing => ("POST", "/v1/pairings".into()),
            Self::ReadPairing(id) => ("GET", slot(id, "")),
            Self::JoinPairing(id, _) => ("PUT", slot(id, "/join")),
            Self::AnswerPairing(id, _) => ("PUT", slot(id, "/answer")),
            Self::FinishPairing(id, _) => ("PUT", slot(id, "/finish")),
        }
    }

    /// The call that a method, a path with its query, and a body stand for.
    pub fn parse(method: &str, path: &str, body: &[u8]) -> Result<Self, Refusal> {
        fn json<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, Refusal> {
            serde_json::from_slice(body).map_err(|_| Refusal::BadRequest)
        }
        let slot = |text: &str| SlotId::from_text(text).ok_or(Refusal::BadRequest);
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        Ok(match (method, parts.as_slice()) {
            ("POST", ["v1", "accounts"]) => Self::CreateAccount(json(body)?),
            ("DELETE", ["v1", "account"]) => Self::DeleteAccount,
            ("GET", ["v1", "device"]) => Self::DeviceState,
            ("GET", ["v1", "devices"]) => Self::Devices,
            ("POST", ["v1", "epochs"]) => Self::RaiseEpoch(json(body)?),
            ("GET", ["v1", "changes"]) => {
                let after = query.strip_prefix("after=").and_then(|n| n.parse().ok());
                Self::Changes {
                    after: after.ok_or(Refusal::BadRequest)?,
                }
            }
            ("POST", ["v1", "records"]) => Self::Write(json(body)?),
            ("POST", ["v1", "pairings"]) => Self::OpenPairing,
            ("GET", ["v1", "pairings", id]) => Self::ReadPairing(slot(id)?),
            ("PUT", ["v1", "pairings", id, "join"]) => Self::JoinPairing(slot(id)?, json(body)?),
            ("PUT", ["v1", "pairings", id, "answer"]) => {
                Self::AnswerPairing(slot(id)?, json(body)?)
            }
            ("PUT", ["v1", "pairings", id, "finish"]) => {
                Self::FinishPairing(slot(id)?, json(body)?)
            }
            _ => return Err(Refusal::BadRequest),
        })
    }

    /// The JSON body, or nothing for a call that has none.
    pub fn body(&self) -> Result<Option<Vec<u8>>, serde_json::Error> {
        match self {
            Self::CreateAccount(body) => serde_json::to_vec(body).map(Some),
            Self::RaiseEpoch(body) => serde_json::to_vec(body).map(Some),
            Self::Write(body) => serde_json::to_vec(body).map(Some),
            Self::JoinPairing(_, body) | Self::AnswerPairing(_, body) => {
                serde_json::to_vec(body).map(Some)
            }
            Self::FinishPairing(_, body) => serde_json::to_vec(body).map(Some),
            Self::DeleteAccount
            | Self::DeviceState
            | Self::Devices
            | Self::Changes { .. }
            | Self::OpenPairing
            | Self::ReadPairing(_) => Ok(None),
        }
    }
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
    #[error("the invite is not valid or was used")]
    BadInvite,
    #[error("the account has moved on to another key")]
    EpochChanged,
    #[error("the account's devices are not the ones that the request names")]
    DevicesChanged,
    #[error("the pairing does not exist, has expired or has gone further")]
    PairingClosed,
    #[error("the account has as many devices as the server allows")]
    TooManyDevices,
    #[error("the server cannot answer now")]
    Unavailable,
}

impl Refusal {
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::Unauthorized => 401,
            Self::BadInvite | Self::TooManyDevices => 403,
            Self::PairingClosed => 404,
            Self::GenerationChanged
            | Self::BatchOutOfOrder
            | Self::BatchReused
            | Self::EpochChanged
            | Self::DevicesChanged => 409,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_call_survives_the_way_through_http() {
        let slot = SlotId([1; 16]);
        let device = NewDevice {
            id: DeviceId([2; 16]),
            token: TokenHash([3; 32]),
            recovery: false,
            bundle: Bytes(vec![4; 5]),
        };
        let raise = RaiseEpoch {
            from: 1,
            to: 2,
            add: Some(device.clone()),
            remove: vec![DeviceId([8; 16])],
            bundles: vec![(DeviceId([2; 16]), Bytes(vec![9]))],
        };
        let calls = [
            Call::CreateAccount(NewAccount {
                invite: "code".into(),
                account: AccountId([7; 16]),
                devices: vec![device],
            }),
            Call::DeleteAccount,
            Call::DeviceState,
            Call::Devices,
            Call::RaiseEpoch(raise.clone()),
            Call::Changes { after: 10 },
            Call::Write(WriteBatch {
                id: BatchId([11; 16]),
                previous: None,
                generation: Generation([12; 16]),
                writes: Vec::new(),
            }),
            Call::OpenPairing,
            Call::ReadPairing(slot),
            Call::JoinPairing(slot, Bytes(vec![13])),
            Call::AnswerPairing(slot, Bytes(vec![14])),
            Call::FinishPairing(
                slot,
                FinishPairing {
                    raise,
                    message: Bytes(vec![15]),
                },
            ),
        ];
        for call in calls {
            let (method, path) = call.route();
            let body = call.body().unwrap().unwrap_or_default();
            assert_eq!(Call::parse(method, &path, &body), Ok(call));
        }
        for path in ["/v1/changes", "/v1/changes?after=x", "/v1/pairings/x", "/"] {
            assert_eq!(Call::parse("GET", path, b""), Err(Refusal::BadRequest));
        }
    }
}
