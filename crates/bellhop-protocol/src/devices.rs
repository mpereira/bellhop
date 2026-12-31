//! The requests that pair and remove devices.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::ids::{Bytes, DeviceId, PairingId};
use crate::wire::{Call, NewDevice, Refusal};

/// Changes the devices of an account, in one step with their keys.
///
/// The epoch counts these changes. The request names the one that it knows, so
/// two devices cannot change the list at the same time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaiseEpoch {
    /// The epoch that the device knows. When the account has another one, the answer is
    /// [`Refusal::EpochChanged`].
    pub from: u32,
    /// The new epoch, which has to be higher.
    pub to: u32,
    /// The device that comes in, or nothing when none does.
    pub add: Option<NewDevice>,
    /// The devices that go out. The one that asks cannot be among them.
    pub remove: Vec<DeviceId>,
    /// One for each device that stays, and no other.
    pub bundles: Vec<(DeviceId, Bytes)>,
}

impl RaiseEpoch {
    /// Decides for every server whether the change may happen. `there` are the
    /// account's devices, and `asking` is the one that sent the request. In a full
    /// account a new device can still take the place of another one.
    pub fn check(
        &self,
        epoch: u32,
        there: &[DeviceId],
        asking: DeviceId,
        most_devices: usize,
        most_bytes: usize,
    ) -> Result<(), Refusal> {
        if self.from != epoch {
            return Err(Refusal::EpochChanged);
        }
        let new = self.add.as_ref();
        if self.to <= self.from
            || self.remove.contains(&asking)
            || new.is_some_and(|new| there.contains(&new.id) || self.remove.contains(&new.id))
        {
            return Err(Refusal::BadRequest);
        }
        let mut stay: HashSet<_> = there.iter().copied().collect();
        stay.retain(|id| !self.remove.contains(id));
        let named: HashSet<_> = self.bundles.iter().map(|(id, _)| *id).collect();
        if stay != named || named.len() != self.bundles.len() {
            return Err(Refusal::DevicesChanged);
        }
        if new.is_some() && stay.len() >= most_devices.max(there.len()) {
            return Err(Refusal::TooManyDevices);
        }
        let mut bundles = self.bundles.iter().map(|(_, bundle)| bundle);
        if bundles.any(|bundle| bundle.0.len() > most_bytes)
            || new.is_some_and(|new| new.bundle.0.len() > most_bytes)
        {
            return Err(Refusal::TooLarge);
        }
        Ok(())
    }
}

/// The server's answer to [`Call::OpenPairing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenedPairing {
    /// Names the pairing in every later call about it. The pairing code holds it.
    pub id: PairingId,
    /// How long the pairing stays open without a yes from your user.
    pub seconds: u64,
}

/// The messages of a pairing so far.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingState {
    /// Who the new device is: a sealed [`Join`](crate::pairing::Join). Nothing until it has
    /// read the code.
    pub join: Option<Bytes>,
    /// The [`Opening`](crate::pairing::Opening) of the old device. Nothing until it has seen
    /// the first message.
    pub answer: Option<Bytes>,
    /// The keys for the new device. Nothing until your user has said yes on the old one.
    pub finish: Option<Bytes>,
}

/// What the old device sends after your user said yes. The server does both parts or neither.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishPairing {
    /// Adds the new device.
    pub raise: RaiseEpoch,
    /// The keys for the new device, from [`seal_finish`](crate::pairing::seal_finish).
    pub message: Bytes,
}

impl Call {
    /// A message of a pairing may be as large as a record.
    pub fn check_message(&self, most_bytes: usize) -> Result<(), Refusal> {
        match self {
            Self::JoinPairing(_, message)
            | Self::AnswerPairing(_, message)
            | Self::FinishPairing(_, FinishPairing { message, .. })
                if message.0.len() > most_bytes =>
            {
                Err(Refusal::TooLarge)
            }
            _ => Ok(()),
        }
    }
}
