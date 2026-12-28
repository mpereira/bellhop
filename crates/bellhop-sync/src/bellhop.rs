//! What an app has from its start to its end, with an account or without one.

use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{DeviceId, Token, TokenHash};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::pairing::PairingCode;
use bellhop_protocol::recovery::RecoveryWords;
use bellhop_protocol::wire::{Call, NewAccount, NewDevice};

use crate::access::{Access, Item, SecretStore};
use crate::account::{Account, Error};
use crate::config::Config;
use crate::devices::tidy;
use crate::door::{Door, Keychain};
use crate::pairing::{Joining, Step};
use crate::recovery::Recovery;
use crate::state::State;
use crate::transport::{CallError, Transport};

type Connect = dyn Fn(&str) -> Result<Arc<dyn Transport>, CallError> + Send + Sync;

/// Sync on this device. Your app has one from its start to its end, also while there
/// is no account, and nothing else touches the keychain item and the state file. A
/// clone is the same one.
///
/// A method of a [`Collection`](crate::Collection) must not call it, because
/// [`Bellhop::forget`] waits for the sync.
#[derive(Clone)]
pub struct Bellhop(Arc<Device>);

struct Device {
    config: Config,
    connect: Box<Connect>,
    keychain: Arc<Keychain>,
    now: Mutex<Now>,
}

/// Whoever begins or ends something holds the lock, so these take turns.
#[derive(Default)]
pub(crate) struct Now {
    beginning: u64,
    account: Option<Arc<Account>>,
    /// The pairing that is not finished. It asks twice a second, and a system can ask
    /// the user about each look into the keychain. The item stays as it is until the end.
    pairing: Option<(Door, Joining)>,
}

impl Now {
    /// Waits until a sync that is running has stopped.
    fn close(&mut self) {
        self.pairing = None;
        if let Some(account) = self.account.take() {
            account.close();
        }
    }
}

/// Where this device stands. It comes from the keychain.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Stage {
    /// There is no account.
    Off,
    /// [`Bellhop::create`] has no yes from the server yet.
    Creating { server: String },
    /// After [`Bellhop::join`], the user has not said yes on the other device, or this
    /// one does not know it yet.
    Joining { server: String },
    /// The device has an account.
    On { server: String },
}

impl Bellhop {
    /// Reads no secret yet, and makes no file. Fails only with [`Error::Config`].
    #[cfg(feature = "http")]
    pub fn open(config: Config, store: impl SecretStore + 'static) -> Result<Self, Error> {
        let (timeout, most) = (config.request_timeout, config.answer_bytes);
        let connect = move |server: &str| crate::HttpTransport::new(server, timeout, most);
        Self::open_with(config, connect, store)
    }

    /// The same for an app with its own HTTP. `connect` makes a transport from a server's
    /// address. It has to refuse a bad address, because the address is saved right after
    /// it, and to keep to [`Config::request_timeout`] and [`Config::answer_bytes`].
    pub fn open_with<T: Transport + 'static>(
        config: Config,
        connect: impl Fn(&str) -> Result<T, CallError> + Send + Sync + 'static,
        store: impl SecretStore + 'static,
    ) -> Result<Self, Error> {
        config.check()?;
        let connect = move |server: &str| Ok(Arc::new(connect(server)?) as Arc<dyn Transport>);
        Ok(Self(Arc::new(Device {
            config,
            connect: Box::new(connect),
            keychain: Arc::new(Keychain::new(Box::new(store))),
            now: Mutex::default(),
        })))
    }

    /// Whether [`Bellhop::account`] is worth a call, such as by a timer. It looks for
    /// the state file and leaves the keychain alone, so it can be wrong. When somebody
    /// deleted the file, only [`Bellhop::stage`] knows of the account.
    #[must_use]
    pub fn looks_on(&self) -> bool {
        self.0.config.state_file().exists()
    }

    /// What the keychain says. Ask when the user opens the settings of sync.
    ///
    /// [`Error::OldFormat`] and [`Error::NewFormat`] say that another version of your
    /// app saved the item.
    pub fn stage(&self) -> Result<Stage, Error> {
        // Whoever has the lock may have made the file, and not saved the item yet.
        let now = self.0.now.try_lock();
        Ok(match self.0.keychain.load()?.1 {
            Some(Item::Creating { server, .. }) => Stage::Creating { server },
            Some(Item::Joining(joining)) => Stage::Joining {
                server: joining.code.server,
            },
            Some(Item::On { server, .. }) => Stage::On { server },
            None => {
                // It keeps the lock until the file is gone.
                if let Ok(now) = &now
                    && now.account.is_none()
                {
                    self.clean();
                }
                Stage::Off
            }
        })
    }

    /// The account, when this device has one, and nothing before [`Stage::On`].
    /// It is the same one each time.
    pub fn account(&self) -> Result<Option<Arc<Account>>, Error> {
        self.opened(&mut self.turn())
    }

    pub(crate) fn opened(&self, now: &mut Now) -> Result<Option<Arc<Account>>, Error> {
        if let Some(account) = now.account.as_ref().filter(|it| it.look().is_ok()) {
            return Ok(Some(account.clone()));
        }
        now.close();
        let (beginning, item) = self.0.keychain.load()?;
        let (server, access) = match item {
            Some(Item::On { server, access }) => (server, access),
            None => {
                self.clean();
                return Ok(None);
            }
            _ => return Ok(None),
        };
        let door = self.door(&server, beginning)?;
        let state = State::open(&self.0.config.state_file())?;
        now.beginning = beginning;
        Ok(Some(self.keep(now, door, access, state)))
    }

    /// Turns sync off on this device, at any time. The app's records stay as they are,
    /// and the account goes on at the server and on the other devices.
    ///
    /// Everything from before says [`Error::Left`] from then on: an [`Account`], a
    /// pairing, a sync. When this returns, no sync is running any more. A transfer of
    /// a file ends with the part under way, and this does not wait for it.
    ///
    /// After an error, call it again. After [`Error::SecretStore`], [`Bellhop::stage`]
    /// says whether the keychain deleted the item.
    ///
    /// It also deletes a keychain item that cannot be read. Do not offer it after
    /// [`Error::NewFormat`]: the account is good, and an update of your app opens it.
    pub fn forget(&self) -> Result<(), Error> {
        let ended = self.0.keychain.end()?;
        let mut now = self.turn();
        if now.beginning > ended {
            return Ok(()); // These are the files of a new beginning.
        }
        now.close();
        Ok(State::remove(&self.0.config.state_file())?)
    }

    /// Makes a new account with this device in it, at [`Config::server`].
    ///
    /// Show the words to the user first, and have them written down, so that no
    /// account is ever without them. Never use the words of another account: after a
    /// restore of the server, they may open only one of them.
    ///
    /// After [`Error::SecretStore`] and [`Error::State`] nothing was sent, or the account
    /// is there and not saved. Make the same call again, with the same words.
    /// [`Error::HasAccount`] then says that it had worked.
    ///
    /// Without an answer, [`Bellhop::step`] goes on, also after a restart of your app.
    /// After [`Refusal::BadInvite`](crate::Refusal::BadInvite) there is no account, so
    /// ask for another invite and call [`Bellhop::another_invite`]. In both cases the
    /// same words stay in use.
    ///
    /// When the user gives up, call anything else that begins, or [`Bellhop::forget`].
    /// Before you show other words, call `forget` until it has worked. Else a restart
    /// could go on with the first words, after the user has thrown them away. A lost
    /// answer can have left an empty account at the server. Its words then open only
    /// that one, and a new account needs new words, or it gets
    /// [`Refusal::WordsInUse`](crate::Refusal::WordsInUse).
    pub fn create(&self, invite: &str, words: &RecoveryWords) -> Result<Arc<Account>, Error> {
        self.create_at(&self.0.config.server, invite, words)
    }

    /// [`Bellhop::create`] for an app whose user types the address of the server.
    pub fn create_at(
        &self,
        server: &str,
        invite: &str,
        words: &RecoveryWords,
    ) -> Result<Arc<Account>, Error> {
        self.create_with(server, invite, words, Keys::random())
    }

    pub(crate) fn create_with(
        &self,
        server: &str,
        invite: &str,
        words: &RecoveryWords,
        keys: Keys,
    ) -> Result<Arc<Account>, Error> {
        let mut now = self.turn();
        let hash = words.token().hash();
        let (beginning, item) = self.0.keychain.load()?;
        match item {
            Some(Item::On { .. }) => return Err(Error::HasAccount),
            // The server can have this account already.
            Some(Item::Creating {
                server: at,
                access,
                words,
                ..
            }) if (&*at, words) == (server, hash) => {
                let door = self.door(server, beginning)?;
                return self.make(&mut now, door, access, invite, hash);
            }
            _ => {}
        }
        let (id, seed) = (DeviceId::random(), Secret::random());
        let this = Member {
            id,
            name: tidy(self.name())?,
            public_key: KeyPair::from_seed(&seed).public(),
            recovery: None,
        };
        let access = Access {
            id,
            token: Token::random(),
            seed,
            bundle: KeyBundle {
                keys,
                members: vec![this, words.member()],
                exposed: false,
            },
            known: [id, words.member().id].into(),
        };
        let door = self.begin(&mut now, server)?;
        self.new_state()?;
        self.make(&mut now, door, access, invite, hash)
    }

    /// Goes on with what this device has begun, also after a restart of your app. Call
    /// it when [`Bellhop::stage`] says [`Stage::Creating`] or [`Stage::Joining`]. After
    /// [`Bellhop::join`], call it about every half second.
    ///
    /// After an error for which [`Error::can_retry`] says yes, call it again, and leave
    /// the digits on the screen. Also call it again after [`Error::SecretStore`] or
    /// [`Error::State`], when the keychain or the disk works again.
    /// [`Refusal::PairingClosed`](crate::Refusal::PairingClosed) says that this device
    /// is not in the account and never will be with this code, so join with a new one.
    ///
    /// Without a beginning it fails with [`Error::Left`].
    pub fn step(&self) -> Result<Step, Error> {
        self.go_on(None)
    }

    /// Goes on with another invite, after the server refused the one from
    /// [`Bellhop::create`]. The words are the same.
    pub fn another_invite(&self, invite: &str) -> Result<Arc<Account>, Error> {
        match self.go_on(Some(invite))? {
            Step::On(account) => Ok(account),
            _ => Err(Error::Left),
        }
    }

    fn go_on(&self, other: Option<&str>) -> Result<Step, Error> {
        let mut now = self.turn();
        let open = now.pairing.clone().filter(|(door, _)| door.look().is_ok());
        let (door, joining) = if let Some(pairing) = open {
            pairing
        } else {
            if let Some(account) = self.opened(&mut now)? {
                return Ok(Step::On(account));
            }
            let (beginning, item) = self.0.keychain.load()?;
            match item {
                Some(Item::Creating {
                    server,
                    access,
                    invite,
                    words,
                }) => {
                    let (door, invite) = (self.door(&server, beginning)?, other.unwrap_or(&invite));
                    let account = self.make(&mut now, door, access, invite, words)?;
                    return Ok(Step::On(account));
                }
                Some(Item::Joining(joining)) => {
                    (self.door(&joining.code.server, beginning)?, joining)
                }
                _ => return Err(Error::Left),
            }
        };
        if other.is_some() {
            return Err(Error::Left);
        }
        now.pairing = Some((door.clone(), joining.clone()));
        Ok(match joining.step(&door)? {
            ControlFlow::Break(access) => Step::On(self.turn_on(&mut now, door, access)?),
            ControlFlow::Continue(step) => step,
        })
    }

    /// Asks the server for the account, which it can have already.
    fn make(
        &self,
        now: &mut Now,
        door: Door,
        access: Access,
        invite: &str,
        words: TokenHash,
    ) -> Result<Arc<Account>, Error> {
        let bundle = &access.bundle;
        // This device is the first one, and the server knows the account by it.
        let devices = bundle.members.iter().map(|member| {
            let recovery = member.recovery.is_some();
            Ok(NewDevice {
                id: member.id,
                token: if recovery { words } else { access.token.hash() },
                recovery,
                bundle: bundle.seal(member)?,
            })
        });
        let new = NewAccount {
            invite: invite.to_owned(),
            account: bundle.keys.account,
            devices: devices.collect::<Result<_, KeyError>>()?,
        };
        door.save(&Item::Creating {
            server: door.server.to_string(),
            access: access.clone(),
            invite: invite.to_owned(),
            words,
        })?;
        door.ask::<()>(None, &Call::CreateAccount(new))?;
        self.turn_on(now, door, access)
    }

    /// Begins to join the account of the device that shows this code, at the server that
    /// the code names. It asks the server for nothing yet: call [`Bellhop::step`] until the
    /// device has joined. The same code again changes nothing, and another one takes its
    /// place. [`KeyError::Code`] says that this is no code, and [`KeyError::OtherFormat`]
    /// that one of the two apps needs an update.
    ///
    /// This device must have no account: one that was removed calls
    /// [`Bellhop::forget`] first. For its changes that it had not sent, see "A recovery" in
    /// `FORMAT.md`.
    pub fn join(&self, code: &str) -> Result<(), Error> {
        let code = PairingCode::parse(code)?;
        let mut now = self.turn();
        match self.0.keychain.load()?.1 {
            Some(Item::On { .. }) => return Err(Error::HasAccount),
            Some(Item::Joining(joining)) if joining.code == code => return Ok(()),
            _ => {}
        }
        let joining = Joining::new(code, tidy(self.name())?);
        let door = self.begin(&mut now, &joining.code.server)?;
        self.new_state()?;
        door.save(&Item::Joining(joining.clone()))?;
        now.pairing = Some((door, joining));
        Ok(())
    }

    /// Looks into the account of these recovery words, at [`Config::server`].
    /// [`Error::UnknownWords`] says that the server has none for them.
    ///
    /// Nothing changes before [`Recovery::finish`], so this also works on a device that
    /// still has an account, such as one that was removed.
    pub fn recover(&self, words: &RecoveryWords) -> Result<Recovery, Error> {
        self.recover_at(&self.0.config.server, words)
    }

    /// [`Bellhop::recover`] for an app whose user types the address of the server.
    pub fn recover_at(&self, server: &str, words: &RecoveryWords) -> Result<Recovery, Error> {
        let beginning = self.0.keychain.beginning();
        Recovery::look(self.clone(), self.door(server, beginning)?, words)
    }

    pub(crate) fn name(&self) -> &str {
        &self.0.config.device_name
    }

    pub(crate) fn turn(&self) -> MutexGuard<'_, Now> {
        self.0.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The account in the keychain, without opening it.
    pub(crate) fn saved(&self) -> Result<Option<Access>, Error> {
        Ok(match self.0.keychain.load()?.1 {
            Some(Item::On { access, .. }) => Some(access),
            _ => None,
        })
    }

    /// Without an account the state file says nothing. It has no keys in it, and the
    /// next one to look tries again.
    fn clean(&self) {
        let _ = State::remove(&self.0.config.state_file());
    }

    fn door(&self, server: &str, beginning: u64) -> Result<Door, Error> {
        Ok(Door {
            server: server.into(),
            transport: (self.0.connect)(server)?,
            keychain: self.0.keychain.clone(),
            beginning,
            saves: true,
        })
    }

    /// Ends what came before, and deletes what is not finished. That must not come back
    /// when this beginning fails. A bad address ends nothing.
    pub(crate) fn begin(&self, now: &mut Now, server: &str) -> Result<Door, Error> {
        let mut door = self.door(server, 0)?;
        door.beginning = match self.0.keychain.load()?.1 {
            Some(Item::Creating { .. } | Item::Joining(_)) => self.0.keychain.end()?,
            _ => self.0.keychain.begin(),
        };
        now.beginning = door.beginning;
        now.close();
        Ok(door)
    }

    /// Starts with a new keychain item, and without what an earlier account left in the
    /// state file. The file comes first, so there is no item without one.
    pub(crate) fn turn_on(
        &self,
        now: &mut Now,
        door: Door,
        access: Access,
    ) -> Result<Arc<Account>, Error> {
        door.look()?;
        // A keychain can say no and have the item, and the app can have the account
        // open by now. A new state file would pull the open one away.
        if let Some(account) = self.opened(now)? {
            return Ok(account);
        }
        let state = self.new_state()?;
        access.save(&door)?;
        Ok(self.keep(now, door, access, state))
    }

    fn new_state(&self) -> Result<State, Error> {
        State::remove(&self.0.config.state_file())?;
        Ok(State::open(&self.0.config.state_file())?)
    }

    fn keep(&self, now: &mut Now, door: Door, access: Access, state: State) -> Arc<Account> {
        let account = Arc::new(Account::new(self.0.config.clone(), door, access, state));
        now.account = Some(account.clone());
        account
    }
}
