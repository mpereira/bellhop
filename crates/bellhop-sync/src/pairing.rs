//! Pairing, from the side of the old device and of the new one.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bellhop_protocol::bundle::{KeyPair, Member};
use bellhop_protocol::ids::{Bytes, DeviceId, PairingId, Token};
use bellhop_protocol::keys::Secret;
use bellhop_protocol::pairing::{Join, Opening, PairingCode, open_finish, seal_finish};
use bellhop_protocol::wire::{Answer, Call, FinishPairing, OpenedPairing, PairingState};

use crate::access::{Access, Change, Connection, SecretStore};
use crate::account::{Account, Config, Error};
use crate::devices::tidy;
use crate::engine::CancelToken;
use crate::transport::Transport;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// This needs no token. The pairing's id is a secret of the two devices.
fn read(transport: &dyn Transport, pairing: PairingId) -> Result<PairingState, Error> {
    let answer = transport.send(None, &Call::ReadPairing(pairing))?;
    let answer: Answer<PairingState> =
        serde_json::from_slice(&answer).map_err(|_| Error::BadAnswer)?;
    Ok(answer.value)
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

/// The old device's side. Show the code, call [`Pairing::poll`] until a device
/// has read it, compare the digits, and confirm.
///
/// Each of these can be called again after an error, and nothing is lost. Do that
/// as long as [`Error::can_retry`] says yes, because the code stays valid, and
/// leave the digits on the screen once there are some. The pairing has ended only
/// with another error, such as
/// [`Refusal::PairingClosed`](crate::Refusal::PairingClosed).
pub struct Pairing {
    connection: Arc<Connection>,
    voucher: Secret,
    opening: Opening,
    code: PairingCode,
    /// How long the server keeps the code.
    pub seconds: u64,
    join: Mutex<Option<(Join, Bytes)>>,
}

impl Pairing {
    pub(crate) fn open(connection: Arc<Connection>, server: &str) -> Result<Self, Error> {
        let pairing: Answer<OpenedPairing> =
            connection.ask(&CancelToken::default(), &Call::OpenPairing)?;
        let voucher = Secret::random();
        let opening = Opening::new(&voucher);
        Ok(Self {
            connection,
            voucher,
            opening,
            code: PairingCode {
                server: server.to_owned(),
                pairing: pairing.value.id,
                secret: Secret::random(),
                commitment: opening.commitment(),
            },
            seconds: pairing.value.seconds,
            join: Mutex::default(),
        })
    }

    /// The text for the new device, for example as a QR code.
    #[must_use]
    pub fn code(&self) -> String {
        self.code.to_text()
    }

    /// Looks whether a device has read the code.
    pub fn poll(&self) -> Result<Option<Joiner>, Error> {
        let mut known = lock(&self.join);
        if known.is_none() {
            let state = read(&*self.connection.transport, self.code.pairing)?;
            let Some(message) = state.join else {
                return Ok(None);
            };
            let join = Join::open(&message, &self.code)?;
            // From here on the first message is fixed, so the number may go out.
            *known = Some((join, message));
        }
        let Some((join, message)) = &*known else {
            return Ok(None);
        };
        let answer = Call::AnswerPairing(self.code.pairing, self.opening.message());
        self.connection
            .ask::<()>(&CancelToken::default(), &answer)?;
        Ok(Some(Joiner {
            name: join.member.name.clone(),
            digits: self.code.digits(message, &self.opening),
        }))
    }

    /// Gives the keys to the device that [`Pairing::poll`] showed. After an
    /// error, call it again.
    pub fn confirm(&self) -> Result<(), Error> {
        let known = lock(&self.join);
        let (join, message) = known.as_ref().ok_or(Error::NoJoiner)?;
        let change = Change {
            add: Some((join.member.clone(), join.token)),
            ..Change::default()
        };
        self.connection.raise(&change, &|raise, bundle| {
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

/// How far a new device has come.
#[allow(clippy::large_enum_variant)] // There is one at a time.
pub enum Step {
    /// The old device has not answered yet.
    Waiting,
    /// Show these digits, and keep them on the screen until the device has joined.
    /// They never change, and [`Step::Waiting`] does not come back.
    Compare(String),
    /// The user has confirmed on the old device.
    Joined(Account),
}

/// The new device's side. Call [`Joining::step`] about every half second, until the
/// device has joined.
pub struct Joining {
    config: Config,
    transport: Arc<dyn Transport>,
    store: Arc<dyn SecretStore>,
    code: PairingCode,
    id: DeviceId,
    token: Token,
    seed: Secret,
    message: Bytes,
    progress: Mutex<Progress>,
}

/// What a joining device has learned.
enum Progress {
    Unanswered,
    Answered(Opening),
    /// The device is in the account, and has to save its secret.
    Confirmed(Box<Access>),
    Joined,
}

impl Joining {
    /// `transport` leads to [`PairingCode::server`]. The secret store must be empty: a
    /// device that was removed needs its old keychain item deleted by the app.
    pub fn new(
        config: Config,
        transport: impl Transport + 'static,
        store: impl SecretStore + 'static,
        code: PairingCode,
    ) -> Result<Self, Error> {
        if Access::load(&store)?.is_some() {
            return Err(Error::HasAccount);
        }
        let (id, token, seed) = (DeviceId::random(), Token::random(), Secret::random());
        let join = Join {
            member: Member {
                id,
                name: tidy(&config.device_name)?,
                public_key: KeyPair::from_seed(&seed).public(),
                recovery: None,
            },
            token: token.hash(),
        };
        Ok(Self {
            message: join.seal(&code),
            config,
            transport: Arc::new(transport),
            store: Arc::new(store),
            code,
            id,
            token,
            seed,
            progress: Mutex::new(Progress::Unanswered),
        })
    }

    /// Goes on as far as it can. It starts without a state file. For a device that
    /// was removed, `FORMAT.md` says under "A recovery" what becomes of the changes
    /// that it had not sent.
    ///
    /// After an error, call it again as long as [`Error::can_retry`] says yes, and
    /// leave the digits on the screen. Also call it again after [`Error::SecretStore`] or
    /// [`Error::State`], when the keychain or the disk works again. If the app ends
    /// before that, [`Account::open`] finds out whether the device has joined. After
    /// any other error the pairing is over.
    pub fn step(&self) -> Result<Step, Error> {
        let mut progress = lock(&self.progress);
        if let Progress::Unanswered = *progress {
            let join = Call::JoinPairing(self.code.pairing, self.message.clone());
            self.transport.send(None, &join)?;
        }
        if let Progress::Unanswered | Progress::Answered(_) = *progress {
            let state = read(&*self.transport, self.code.pairing)?;
            if let (Progress::Unanswered, Some(answer)) = (&*progress, &state.answer) {
                *progress = Progress::Answered(Opening::check(answer, &self.code)?);
            }
            let Progress::Answered(opening) = &*progress else {
                return Ok(Step::Waiting);
            };
            let Some(finish) = &state.finish else {
                return Ok(Step::Compare(self.code.digits(&self.message, opening)));
            };
            let pair = KeyPair::from_seed(&self.seed);
            let bundle = open_finish(finish, &self.code, &self.message, opening, &pair)?;
            *progress = Progress::Confirmed(Box::new(Access {
                id: self.id,
                token: self.token.clone(),
                seed: self.seed.clone(),
                known: bundle.ids(),
                bundle,
            }));
        }
        let Progress::Confirmed(access) = &*progress else {
            return Err(Error::HasAccount);
        };
        let account = Account::begin(
            self.config.clone(),
            self.transport.clone(),
            self.store.clone(),
            (**access).clone(),
        )?;
        *progress = Progress::Joined;
        Ok(Step::Joined(account))
    }
}
