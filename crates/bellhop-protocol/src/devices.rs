//! The requests that pair and remove devices.

use serde::{Deserialize, Serialize};

use crate::ids::{Bytes, DeviceId, SlotId};
use crate::wire::NewDevice;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddDevice {
    pub device: NewDevice,
    /// The epoch of the bundle, which must be the current one.
    pub key_epoch: u32,
}

/// Removes devices and moves the account to the next key, in one step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaiseEpoch {
    pub from: u32,
    pub to: u32,
    pub remove: Vec<DeviceId>,
    /// One for each device that stays, and no other.
    pub bundles: Vec<(DeviceId, Bytes)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    pub id: SlotId,
    pub seconds: u64,
}

/// The messages of a pairing so far.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotState {
    pub join: Option<Bytes>,
    pub answer: Option<Bytes>,
    pub finish: Option<Bytes>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishPairing {
    pub add: AddDevice,
    pub message: Bytes,
}
