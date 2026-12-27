//! Pairing, from the side of the old device and of the new one.

use std::ops::ControlFlow::{self, Break, Continue};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bellhop_protocol::bundle::{KeyPair, Member};
use bellhop_protocol::ids::{Bytes, DeviceId, PairingId, Token};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::pairing::{Join, Opening, PairingCode, open_finish, seal_finish};
use bellhop_protocol::wire::{Answer, Call, FinishPairing, OpenedPairing, PairingState, Refusal};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use crate::access::{Access, Change, Connection};
use crate::account::Account;
use crate::door::Door;
use crate::engine::CancelToken;
use crate::error::Error;
use crate::transport::CallError;

/// The time between two requests of a wait.
pub(crate) const PAUSE: Duration = Duration::from_millis(500);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// This needs no token. The pairing's id is a secret of the two devices.
fn read(door: &Door, pairing: PairingId) -> Result<PairingState, Error> {
    Ok(door.ask(None, &Call::ReadPairing(pairing))?.value)
}

/// A new device that wants to join.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Joiner {
    pub name: String,
    /// Ask the user whether the new device shows the same digits, before
    /// [`Pairing::confirm`].
    pub digits: String,
}

/// The old device's side. Show the code, [`Pairing::wait`] until a device has read it, let
/// your user compare the digits, and [`Pairing::confirm`]. Each of these can be called again
/// after an error, and nothing is lost.
pub struct Pairing {
    connection: Arc<Connection>,
    voucher: Secret,
    opening: Opening,
    code: PairingCode,
    /// How long the server keeps the code.
    pub seconds: u64,
    opened: Instant,
    join: Mutex<Option<(Join, Bytes)>>,
}

impl Pairing {
    pub(crate) fn open(connection: Arc<Connection>) -> Result<Self, Error> {
        let pairing: Answer<OpenedPairing> =
            connection.ask(&CancelToken::default(), &Call::OpenPairing)?;
        let voucher = Secret::random();
        let opening = Opening::new(&voucher);
        let server = connection.door.server.to_string();
        Ok(Self {
            connection,
            voucher,
            opening,
            code: PairingCode {
                server,
                pairing: pairing.value.id,
                secret: Secret::random(),
                commitment: opening.commitment(),
            },
            seconds: pairing.value.seconds,
            opened: Instant::now(),
            join: Mutex::default(),
        })
    }

    /// The text for the new device, for example as a QR code.
    #[must_use]
    pub fn code(&self) -> String {
        self.code.to_text()
    }

    /// Waits until a device has read the code. It asks twice a second, or when a busy server
    /// says, and goes on when there is no answer, until the server lets go of the code. Then it
    /// returns the last error, or [`Refusal::PairingClosed`]. After that, show a new code.
    pub fn wait(&self, cancel: &CancelToken) -> Result<Joiner, Error> {
        self.ask(cancel, || self.look(cancel))
    }

    /// It asks at least once, because your user can take long with the digits.
    fn ask<T>(
        &self,
        cancel: &CancelToken,
        mut once: impl FnMut() -> Result<Option<T>, Error>,
    ) -> Result<T, Error> {
        loop {
            let answer = once();
            let busy = answer.as_ref().err().and_then(Error::retry_after);
            let next = self.opened.elapsed() + busy.unwrap_or_default();
            let is_over = next >= Duration::from_secs(self.seconds);
            match answer {
                Ok(Some(it)) => return Ok(it),
                Err(error) if is_over || !error.can_retry() => return Err(error),
                Ok(None) if is_over => return Err(Refusal::PairingClosed.into()),
                _ => cancel.pause(busy.unwrap_or(PAUSE), || {
                    self.connection.door.look().is_ok()
                }),
            }
        }
    }

    /// Asks once whether a device has read the code, for an app with a loop of its own.
    pub fn poll(&self) -> Result<Option<Joiner>, Error> {
        self.look(&CancelToken::default())
    }

    fn look(&self, cancel: &CancelToken) -> Result<Option<Joiner>, Error> {
        let mut known = lock(&self.join);
        if known.is_none() {
            cancel.step()?;
            let state = read(&self.connection.door, self.code.pairing)?;
            let Some(message) = state.join else {
                return Ok(None);
            };
            let join = Join::open(&message, &self.code).map_err(Error::Pairing)?;
            // From here on the first message is fixed, so the number may go out.
            *known = Some((join, message));
        }
        let Some((join, message)) = &*known else {
            return Ok(None);
        };
        let answer = Call::AnswerPairing(self.code.pairing, self.opening.message());
        self.connection.ask::<()>(cancel, &answer)?;
        Ok(Some(Joiner {
            name: join.member.name.clone(),
            digits: self.code.digits(message, &self.opening),
        }))
    }

    /// Gives the keys to the device that [`Pairing::wait`] showed. It asks again like that.
    /// After [`Error::Cancelled`] or a lost answer the device can be in the account, and then
    /// it is in the list after the next sync.
    pub fn confirm(&self, cancel: &CancelToken) -> Result<(), Error> {
        self.ask(cancel, || match self.finish(cancel) {
            // An earlier request can have come late. Then the device is in the list now.
            Err(Error::Call(CallError::Refused(Refusal::PairingClosed))) => {
                self.finish(cancel).map(Some)
            }
            result => result.map(Some),
        })
    }

    fn finish(&self, cancel: &CancelToken) -> Result<(), Error> {
        let known = lock(&self.join);
        let (join, message) = known.as_ref().ok_or(Error::NoJoiner)?;
        let change = Change {
            add: Some((join.member.clone(), join.token)),
            ..Change::default()
        };
        self.connection.raise(cancel, &change, &|raise, bundle| {
            let message = seal_finish(
                bundle,
                &self.code,
                (join, message),
                &self.opening,
                &self.voucher,
            )?;
            let finish = FinishPairing { raise, message };
            Ok(Call::FinishPairing(self.code.pairing, finish))
        })
    }
}

/// How far the beginning has come.
#[allow(clippy::large_enum_variant)] // There is one at a time.
pub enum Step {
    /// The old device has not answered yet.
    Waiting,
    /// Show these digits, and keep them on the screen until the device has joined.
    /// They never change.
    Compare(String),
    /// The server gives no answer. Bellhop goes on asking, and the digits stay right. Only
    /// [`Bellhop::wait_step`](crate::Bellhop::wait_step) says it.
    Offline,
    /// This device is in the account.
    On(Arc<Account>),
}

/// What a new device needs until it is in the account, also after a restart.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Joining {
    #[serde(serialize_with = "to_text", deserialize_with = "from_text")]
    pub code: PairingCode,
    id: DeviceId,
    token: Token,
    seed: Secret,
    /// The digits come from exactly these bytes.
    message: Bytes,
}

fn to_text<S: Serializer>(code: &PairingCode, to: S) -> Result<S::Ok, S::Error> {
    code.to_text().serialize(to)
}

fn from_text<'de, D: Deserializer<'de>>(from: D) -> Result<PairingCode, D::Error> {
    let text = Zeroizing::new(String::deserialize(from)?);
    PairingCode::parse(&text).map_err(D::Error::custom)
}

impl Joining {
    pub fn new(code: PairingCode, name: String) -> Self {
        let (id, token, seed) = (DeviceId::random(), Token::random(), Secret::random());
        let join = Join {
            member: Member {
                id,
                name,
                public_key: KeyPair::from_seed(&seed).public(),
                recovery: None,
            },
            token: token.hash(),
        };
        Self {
            message: join.seal(&code),
            code,
            id,
            token,
            seed,
        }
    }

    /// Asks once, and says once more that this device wants to join, if the server does
    /// not know it. The server keeps the keys until the device signs in.
    pub fn step(
        &self,
        door: &Door,
        cancel: &CancelToken,
    ) -> Result<ControlFlow<Access, Step>, Error> {
        cancel.step()?;
        let state = read(door, self.code.pairing)?;
        let Some(first) = state.join else {
            let join = Call::JoinPairing(self.code.pairing, self.message.clone());
            cancel.step()?;
            door.ask::<()>(None, &join)?;
            return Ok(Continue(Step::Waiting));
        };
        if first != self.message {
            // Another device has read the code.
            return Err(Refusal::PairingClosed.into());
        }
        let Some(answer) = state.answer else {
            return Ok(Continue(Step::Waiting));
        };
        let opening = Opening::check(&answer, &self.code).map_err(Error::Pairing)?;
        let Some(finish) = state.finish else {
            let digits = self.code.digits(&self.message, &opening);
            return Ok(Continue(Step::Compare(digits)));
        };
        let pair = KeyPair::from_seed(&self.seed);
        let bundle = open_finish(&finish, &self.code, &self.message, &opening, &pair)
            .map_err(Error::Pairing)?;
        Ok(Break(Access {
            id: self.id,
            token: self.token.clone(),
            seed: self.seed.clone(),
            known: bundle.ids(),
            papers: Vec::new(),
            bundle,
        }))
    }
}
