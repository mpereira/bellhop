//! Requests and answers. Every body is JSON.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use crate::devices::{FinishPairing, RaiseEpoch, Slot, SlotState};
use crate::file::Padded;
use crate::ids::{
    AccountId, BatchDigest, BatchId, Bytes, CollectionId, DeviceId, FileId, Generation, PartHash,
    RecordId, RowsSum, SlotId, TokenHash, WriteId, optional,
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
    /// The write names another epoch than the one of the account.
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
    /// The keys that another device encrypted for this one.
    pub bundle: Bundle,
    /// The day on which each device last asked for changes, in days since 1970 in
    /// UTC. The recovery words are no device. Servers up to 0.2.0 leave it out.
    #[serde(default)]
    pub last_synced: BTreeMap<DeviceId, u32>,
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
    /// server in which every other device has to pair again.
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

/// A call about one file. The bytes go straight to the store, by links. A server
/// without files knows none of these.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCall {
    /// Names a file, and asks which of its parts the store does not have.
    Reserve {
        file: FileId,
        size: Padded,
    },
    /// Asks whether the store has all of a file, also of one that the server forgot
    /// after a restore. Nothing is reserved. Servers up to 0.2.0 do not know it.
    IsWhole {
        file: FileId,
        size: Padded,
    },
    /// Asks for one link for each part, in the same order. There is none when the
    /// file is finished.
    Upload {
        file: FileId,
        parts: Vec<(u32, PartHash)>,
    },
    Download {
        file: FileId,
        parts: Vec<u32>,
    },
    /// Says that all parts are there. From then on a record may name the file.
    Finish {
        file: FileId,
    },
}

impl FileCall {
    #[must_use]
    pub fn file(&self) -> FileId {
        match self {
            Self::Reserve { file, .. }
            | Self::IsWhole { file, .. }
            | Self::Upload { file, .. }
            | Self::Download { file, .. }
            | Self::Finish { file } => *file,
        }
    }

    /// Checks a call before anything is read for it.
    pub fn check(&self) -> Result<(), Refusal> {
        // Each part once, or a short request could ask for a very long answer.
        let good = match self {
            Self::Reserve { size, .. } | Self::IsWhole { size, .. } => Padded::of(size.0) == *size,
            Self::Upload { parts, .. } => parts.is_sorted_by(|a, b| a.0 < b.0),
            Self::Download { parts, .. } => parts.is_sorted_by(|a, b| a < b),
            Self::Finish { .. } => true,
        };
        good.then_some(()).ok_or(Refusal::BadRequest)
    }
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
    File(FileCall),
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
            Self::File(_) => ("POST", "/v1/files".into()),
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
            ("POST", ["v1", "files"]) => Self::File(json(body)?),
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
            Self::File(body) => serde_json::to_vec(body).map(Some),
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
    #[error("the devices or the keys of the account have changed")]
    EpochChanged,
    #[error("the account's devices are not the ones that the request names")]
    DevicesChanged,
    #[error("the pairing does not exist, has expired or has gone further")]
    PairingClosed,
    #[error("the account has as many devices as the server allows")]
    TooManyDevices,
    #[error("the account has no room for this file")]
    AccountFull,
    #[error("the server does not have this file")]
    NoFile,
    #[error("the file store does not have all parts of the file")]
    Unfinished,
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
            Self::PairingClosed | Self::NoFile => 404,
            Self::GenerationChanged
            | Self::BatchOutOfOrder
            | Self::BatchReused
            | Self::EpochChanged
            | Self::DevicesChanged
            | Self::Unfinished => 409,
            Self::TooLarge => 413,
            Self::RateLimited => 429,
            Self::Unavailable => 503,
            Self::AccountFull => 507,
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
    fn a_call_about_a_file_names_each_part_once() {
        let file = FileId([1; 16]);
        let download = |parts: &[u32]| FileCall::Download {
            file,
            parts: parts.to_vec(),
        };
        let hash = PartHash([2; 32]);
        let upload = |parts: &[u32]| FileCall::Upload {
            file,
            parts: parts.iter().map(|part| (*part, hash)).collect(),
        };
        for parts in [&[][..], &[3], &[0, 1, 7]] {
            assert_eq!(download(parts).check(), Ok(()));
            assert_eq!(upload(parts).check(), Ok(()));
        }
        for parts in [&[1, 1][..], &[2, 1]] {
            assert_eq!(download(parts).check(), Err(Refusal::BadRequest));
            assert_eq!(upload(parts).check(), Err(Refusal::BadRequest));
        }
        let reserve = |size| FileCall::Reserve {
            file,
            size: Padded(size),
        };
        assert_eq!(reserve(4096).check(), Ok(()));
        // A size that no device makes, and that says more than it should.
        assert_eq!(reserve(4097).check(), Err(Refusal::BadRequest));
    }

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
            Call::File(FileCall::Upload {
                file: FileId([16; 16]),
                parts: vec![(0, PartHash([17; 32]))],
            }),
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
