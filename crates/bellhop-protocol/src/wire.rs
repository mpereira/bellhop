//! Requests and answers. Every body is JSON.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use crate::devices::{FinishPairing, OpenedPairing, PairingState, RaiseEpoch};
use crate::file::Padded;
use crate::ids::{
    AccountId, BatchDigest, BatchId, Bytes, CollectionId, DeviceId, FileId, Generation, PairingId,
    PartHash, RecordId, RowHash, RowsSum, TokenHash, WriteId, optional,
};
use crate::{OLD_PROTOCOLS, PROTOCOL};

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

/// What a row takes in a page, beside its ciphertext.
pub const ROW: u64 = 320;

impl RowHash {
    #[must_use]
    pub fn of(key_epoch: u32, ciphertext: &Bytes) -> Self {
        let epoch = Sha256::new().chain_update(key_epoch.to_be_bytes());
        Self(epoch.chain_update(&ciphertext.0).finalize().into())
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
    /// The ciphertext is larger than the device takes, so it is not here. This is
    /// its hash.
    pub left_out: Option<RowHash>,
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
    /// Files that a record names and that the store has lost. A device that has one
    /// sends it again. Servers up to 0.2.0 leave it out.
    #[serde(default)]
    pub lost_files: Vec<FileId>,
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
        /// The most that the rows of the page may take, each with [`ROW`].
        bytes: u64,
    },
    Write(WriteBatch),
    OpenPairing,
    /// Without a token, like `JoinPairing`: who knows the pairing's id may.
    ReadPairing(PairingId),
    JoinPairing(PairingId, Bytes),
    AnswerPairing(PairingId, Bytes),
    FinishPairing(PairingId, FinishPairing),
    File(FileCall),
}

impl Call {
    /// The HTTP method and the path with its query.
    #[must_use]
    pub fn route(&self) -> (&'static str, String) {
        let pairing = |id: &PairingId, part: &str| format!("pairings/{}{part}", id.to_text());
        let (method, path) = match self {
            Self::CreateAccount(_) => ("POST", "accounts".into()),
            Self::DeleteAccount => ("DELETE", "account".into()),
            Self::DeviceState => ("GET", "device".into()),
            Self::Devices => ("GET", "devices".into()),
            Self::RaiseEpoch(_) => ("POST", "epochs".into()),
            Self::Changes { after, bytes } => {
                ("GET", format!("changes?after={after}&bytes={bytes}"))
            }
            Self::Write(_) => ("POST", "records".into()),
            Self::OpenPairing => ("POST", "pairings".into()),
            Self::ReadPairing(id) => ("GET", pairing(id, "")),
            Self::JoinPairing(id, _) => ("PUT", pairing(id, "/join")),
            Self::AnswerPairing(id, _) => ("PUT", pairing(id, "/answer")),
            Self::FinishPairing(id, _) => ("PUT", pairing(id, "/finish")),
            Self::File(_) => ("POST", "files".into()),
        };
        (method, format!("/api/{PROTOCOL}/{path}"))
    }

    /// The call that a method, a path with its query, and a body stand for.
    pub fn parse(method: &str, path: &str, body: &[u8]) -> Result<Self, Refusal> {
        fn json<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, Refusal> {
            serde_json::from_slice(body).map_err(|_| Refusal::BadRequest)
        }
        let pairing = |text: &str| PairingId::from_text(text).ok_or(Refusal::BadRequest);
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let path = path.strip_prefix("/api/").ok_or(Refusal::BadRequest)?;
        let (protocol, path) = path.split_once('/').unwrap_or((path, ""));
        // Two versions talk about versions with these, so they never change.
        if OLD_PROTOCOLS.contains(&protocol) {
            return Err(Refusal::DeviceTooOld);
        } else if protocol != PROTOCOL {
            let is_name = protocol.starts_with('v');
            return Err(if is_name {
                Refusal::ServerTooOld
            } else {
                Refusal::BadRequest
            });
        }
        let parts: Vec<&str> = path.split('/').collect();
        Ok(match (method, parts.as_slice()) {
            ("POST", ["accounts"]) => Self::CreateAccount(json(body)?),
            ("DELETE", ["account"]) => Self::DeleteAccount,
            ("GET", ["device"]) => Self::DeviceState,
            ("GET", ["devices"]) => Self::Devices,
            ("POST", ["epochs"]) => Self::RaiseEpoch(json(body)?),
            ("GET", ["changes"]) => {
                let query = query.strip_prefix("after=");
                let (after, bytes) = query
                    .and_then(|it| it.split_once("&bytes="))
                    .ok_or(Refusal::BadRequest)?;
                let number = |text: &str| text.parse().map_err(|_| Refusal::BadRequest);
                Self::Changes {
                    after: number(after)?,
                    bytes: number(bytes)?,
                }
            }
            ("POST", ["records"]) => Self::Write(json(body)?),
            ("POST", ["pairings"]) => Self::OpenPairing,
            ("GET", ["pairings", id]) => Self::ReadPairing(pairing(id)?),
            ("PUT", ["pairings", id, "join"]) => Self::JoinPairing(pairing(id)?, json(body)?),
            ("PUT", ["pairings", id, "answer"]) => Self::AnswerPairing(pairing(id)?, json(body)?),
            ("PUT", ["pairings", id, "finish"]) => Self::FinishPairing(pairing(id)?, json(body)?),
            ("POST", ["files"]) => Self::File(json(body)?),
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
    #[error("the server does not work with a version of the app that is this old")]
    DeviceTooOld,
    #[error("the server is too old for this version of the app")]
    ServerTooOld,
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
    #[error("the server already has an account with these recovery words")]
    WordsInUse,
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
            Self::BadRequest | Self::DeviceTooOld | Self::ServerTooOld => 400,
            Self::Unauthorized => 401,
            Self::BadInvite | Self::TooManyDevices => 403,
            Self::PairingClosed | Self::NoFile => 404,
            Self::GenerationChanged
            | Self::BatchOutOfOrder
            | Self::BatchReused
            | Self::EpochChanged
            | Self::DevicesChanged
            | Self::WordsInUse
            | Self::Unfinished => 409,
            Self::TooLarge => 413,
            Self::RateLimited => 429,
            Self::Unavailable => 503,
            Self::AccountFull => 507,
        }
    }
}

/// The answer that comes with a refusal. It has nothing else in any version, so that a
/// device can tell a new refusal from what another server on the way says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorBody {
    pub error: Refusal,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path without a name of a protocol is from before the names, or no call at all.
    #[test]
    fn each_side_hears_who_is_too_old() {
        let (method, path) = Call::DeviceState.route();
        assert_eq!((method, path.as_str()), ("GET", "/api/v1alpha1/device"));
        for (path, says) in [
            ("/api/v9/device", Refusal::ServerTooOld),
            ("/api/v1/anything/else", Refusal::ServerTooOld),
            ("/api/v2", Refusal::ServerTooOld),
            ("/v1/device", Refusal::BadRequest),
            ("/api/device", Refusal::BadRequest),
            ("/api/v1alpha1", Refusal::BadRequest),
            ("/api/v1alpha1//device", Refusal::BadRequest),
            ("/", Refusal::BadRequest),
        ] {
            assert_eq!(Call::parse(method, path, b""), Err(says), "{path}");
        }
        for (refusal, name) in [
            (Refusal::DeviceTooOld, r#"{"error":"device_too_old"}"#),
            (Refusal::ServerTooOld, r#"{"error":"server_too_old"}"#),
        ] {
            let body = serde_json::to_string(&ErrorBody { error: refusal }).unwrap();
            assert_eq!((body.as_str(), refusal.status()), (name, 400));
        }
    }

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
        let pairing = PairingId([1; 16]);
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
            Call::Changes {
                after: 10,
                bytes: 20,
            },
            Call::Write(WriteBatch {
                id: BatchId([11; 16]),
                previous: None,
                generation: Generation([12; 16]),
                writes: Vec::new(),
            }),
            Call::OpenPairing,
            Call::ReadPairing(pairing),
            Call::JoinPairing(pairing, Bytes(vec![13])),
            Call::AnswerPairing(pairing, Bytes(vec![14])),
            Call::FinishPairing(
                pairing,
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
        for path in [
            "changes",
            "changes?after=1",
            "changes?after=x&bytes=1",
            "changes?after=1&bytes=",
            "changes?bytes=1&after=1",
            "pairings/x",
            "",
        ] {
            let path = format!("/api/{PROTOCOL}/{path}");
            assert_eq!(Call::parse("GET", &path, b""), Err(Refusal::BadRequest));
        }
    }

    /// The server counts with [`ROW`], and JSON makes four bytes of three.
    #[test]
    fn no_row_takes_more_than_its_share() {
        let row = |ciphertext, left_out| Row {
            collection: CollectionId([255; 32]),
            record: RecordId([255; 32]),
            seq: u64::MAX,
            write_id: WriteId([255; 16]),
            key_epoch: u32::MAX,
            deleted: false,
            file_id: Some(FileId([255; 16])),
            ciphertext: Bytes(ciphertext),
            left_out,
            generation: Generation([255; 16]),
        };
        for size in 0..4 {
            for left_out in [None, Some(RowHash([255; 32]))] {
                let text = serde_json::to_vec(&row(vec![255; size], left_out)).unwrap();
                // With the comma after it.
                assert!((text.len() + 1) * 3 <= (usize::try_from(ROW).unwrap() + size) * 4);
            }
        }
    }
}
