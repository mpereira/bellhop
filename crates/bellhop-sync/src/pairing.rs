//! Pairing, from the side of the old device and of the new one.

use std::fmt;
use std::ops::ControlFlow::{self, Break, Continue};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bellhop_protocol::bundle::KeyPair;
use bellhop_protocol::ids::{Bytes, DeviceId, PairingId, Token};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::pairing::{Join, Opening, PairingCode, open_finish, seal_finish};
use bellhop_protocol::wire::{Answer, Call, FinishPairing, OpenedPairing, PairingState, Refusal};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use crate::access::{Access, Change, Connection, member};
use crate::door::{Door, lock};
use crate::engine::CancelToken;
use crate::error::{Cause, Error};
use crate::transport::CallError;

/// The time between two requests of a wait.
pub(crate) const PAUSE: Duration = Duration::from_millis(500);

/// This needs no token. The pairing's id is a secret of the two devices.
fn read(door: &Door, pairing: PairingId) -> Result<PairingState, Cause> {
    Ok(door.ask(None, &Call::ReadPairing(pairing))?.value)
}

/// The device that read the code of a [`Pairing`]. Ask your user whether it shows the same
/// digits, and [`Joiner::confirm`] lets it in.
pub struct Joiner {
    offer: Arc<Offer>,
    name: String,
    digits: String,
}

/// The side of the device that is in the account, from
/// [`Bellhop::start_pairing`](crate::Bellhop::start_pairing). Show the code, and
/// [`Pairing::wait`] until a device has read it. Each call can be made again after an error, and
/// nothing is lost.
pub struct Pairing(Arc<Offer>);

struct Offer {
    connection: Arc<Connection>,
    voucher: Secret,
    opening: Opening,
    code: PairingCode,
    valid_for: Duration,
    opened: Instant,
    join: Mutex<Option<(Join, Bytes)>>,
}

impl fmt::Debug for Pairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pairing(..)")
    }
}

impl fmt::Debug for Joiner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Joiner({:?}, ..)", self.name)
    }
}

impl Pairing {
    pub(crate) fn open(connection: Arc<Connection>, cancel: &CancelToken) -> Result<Self, Cause> {
        let pairing: Answer<OpenedPairing> = connection.ask(cancel, &Call::OpenPairing)?;
        let voucher = Secret::random();
        let opening = Opening::new(&voucher);
        let server = connection.door.way.server.to_string();
        Ok(Self(Arc::new(Offer {
            connection,
            voucher,
            opening,
            code: PairingCode {
                server,
                pairing: pairing.value.id,
                secret: Secret::random(),
                commitment: opening.commitment(),
            },
            valid_for: Duration::from_secs(pairing.value.seconds),
            opened: Instant::now(),
            join: Mutex::default(),
        })))
    }

    /// The text for the new device, for example as a QR code.
    #[must_use]
    pub fn code(&self) -> String {
        self.0.code.to_text()
    }

    /// How long the server keeps the code.
    #[must_use]
    pub fn valid_for(&self) -> Duration {
        self.0.valid_for
    }

    /// Waits until a device has read the code. It asks twice a second, or when a busy server
    /// says, and goes on when there is no answer, until the server lets go of the code. Then it
    /// returns the last error, or one with
    /// [`PromptReason::NewCode`](crate::PromptReason::NewCode).
    pub fn wait(&self, cancel: &CancelToken) -> Result<Joiner, Error> {
        Ok(self.0.ask(cancel, || self.look(cancel))?)
    }

    /// Asks once whether a device has read the code, for an app with a loop of its own.
    pub fn poll(&self, cancel: &CancelToken) -> Result<Option<Joiner>, Error> {
        Ok(self.look(cancel)?)
    }

    fn look(&self, cancel: &CancelToken) -> Result<Option<Joiner>, Cause> {
        let offer = &self.0;
        let mut known = lock(&offer.join);
        if known.is_none() {
            cancel.step()?;
            let state = read(&offer.connection.door, offer.code.pairing)?;
            let Some(message) = state.join else {
                return Ok(None);
            };
            let join = Join::open(&message, &offer.code).map_err(Cause::Pairing)?;
            // From here on the first message is fixed, so the number may go out.
            *known = Some((join, message));
        }
        let Some((join, message)) = &*known else {
            return Ok(None);
        };
        let answer = Call::AnswerPairing(offer.code.pairing, offer.opening.message());
        offer.connection.ask::<()>(cancel, &answer)?;
        Ok(Some(Joiner {
            offer: offer.clone(),
            name: join.member.name.clone(),
            digits: offer.code.digits(message, &offer.opening),
        }))
    }
}

impl Joiner {
    /// What the new device calls itself.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The new device has to show the same digits.
    #[must_use]
    pub fn digits(&self) -> &str {
        &self.digits
    }

    /// Lets the device in, after your user said that the digits are the same. It asks again as
    /// [`Pairing::wait`] does. When it was cancelled or the answer was lost, the device can be in
    /// the account, and then it is in the list after the next sync.
    pub fn confirm(&self, cancel: &CancelToken) -> Result<(), Error> {
        let offer = &self.offer;
        Ok(offer.ask(cancel, || match offer.finish(cancel) {
            // An earlier request can have come late. Then the device is in the list now.
            Err(Cause::Call(CallError::Refused(Refusal::PairingClosed))) => {
                offer.finish(cancel).map(Some)
            }
            result => result.map(Some),
        })?)
    }
}

impl Offer {
    /// It asks at least once, because your user can take long with the digits.
    fn ask<T>(
        &self,
        cancel: &CancelToken,
        mut once: impl FnMut() -> Result<Option<T>, Cause>,
    ) -> Result<T, Cause> {
        loop {
            let answer = once();
            let busy = answer.as_ref().err().and_then(Cause::retry_after);
            let next = self.opened.elapsed() + busy.unwrap_or_default();
            let is_over = next >= self.valid_for;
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

    fn finish(&self, cancel: &CancelToken) -> Result<(), Cause> {
        let known = lock(&self.join);
        let (join, message) = known.as_ref().ok_or(Cause::Left)?;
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

/// What a device shows while it is set up, from
/// [`Bellhop::wait_setup`](crate::Bellhop::wait_setup).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupProgress {
    /// The other device has not answered yet.
    Waiting,
    /// Show these digits, and keep them on the screen until the device has joined.
    /// They never change.
    Compare(String),
    /// The server gives no answer, or it is busy. Bellhop goes on asking, and the digits stay
    /// right. Only [`Bellhop::wait_setup`](crate::Bellhop::wait_setup) says it.
    Retrying,
    /// This device is in the account.
    Done,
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
            member: member(id, name, &seed),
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
    ) -> Result<ControlFlow<Access, SetupProgress>, Cause> {
        cancel.step()?;
        let state = read(door, self.code.pairing)?;
        let Some(first) = state.join else {
            let join = Call::JoinPairing(self.code.pairing, self.message.clone());
            cancel.step()?;
            door.ask::<()>(None, &join)?;
            return Ok(Continue(SetupProgress::Waiting));
        };
        if first != self.message {
            // Another device has read the code.
            return Err(Refusal::PairingClosed.into());
        }
        let Some(answer) = state.answer else {
            return Ok(Continue(SetupProgress::Waiting));
        };
        let opening = Opening::check(&answer, &self.code).map_err(Cause::Pairing)?;
        let Some(finish) = state.finish else {
            let digits = self.code.digits(&self.message, &opening);
            return Ok(Continue(SetupProgress::Compare(digits)));
        };
        let pair = KeyPair::from_seed(&self.seed);
        let bundle = open_finish(&finish, &self.code, &self.message, &opening, &pair)
            .map_err(Cause::Pairing)?;
        let (token, seed) = (self.token.clone(), self.seed.clone());
        Ok(Break(Access::new(self.id, token, seed, bundle)))
    }
}
