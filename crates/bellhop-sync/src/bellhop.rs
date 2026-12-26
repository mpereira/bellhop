//! What an app has from its start to its end, with an account or without one.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{DeviceId, Token};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::pairing::PairingCode;
use bellhop_protocol::recovery::RecoveryWords;
use bellhop_protocol::wire::{Call, NewAccount, NewDevice};

use crate::access::{Access, Item, SecretStore};
use crate::account::{Account, Config, Error};
use crate::devices::tidy;
use crate::door::{Door, Keychain};
use crate::pairing::Joining;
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
}

impl Now {
    /// Waits until a sync that is running has stopped.
    fn close(&mut self) {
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
    /// The device has an account.
    On { server: String },
}

impl Bellhop {
    /// Reads nothing yet, and makes no file.
    ///
    /// `connect` makes a transport from a server's address. That is
    /// [`HttpConfig::connect`](crate::HttpConfig::connect), or a function of your app
    /// that uses its own HTTP. It has to refuse a bad address, because the
    /// address is saved right after it.
    pub fn open<T: Transport + 'static>(
        config: Config,
        connect: impl Fn(&str) -> Result<T, CallError> + Send + Sync + 'static,
        store: impl SecretStore + 'static,
    ) -> Self {
        let connect = move |server: &str| Ok(Arc::new(connect(server)?) as Arc<dyn Transport>);
        Self(Arc::new(Device {
            config,
            connect: Box::new(connect),
            keychain: Arc::new(Keychain::new(Box::new(store))),
            now: Mutex::default(),
        }))
    }

    /// Whether [`Bellhop::account`] is worth a call, such as by a timer. It looks for
    /// the state file and leaves the keychain alone, so it can be wrong. When somebody
    /// deleted the file, only [`Bellhop::stage`] knows of the account.
    #[must_use]
    pub fn looks_on(&self) -> bool {
        self.0.config.state_file.exists()
    }

    /// What the keychain says. Ask when the user opens the settings of sync.
    ///
    /// [`Error::OldFormat`] and [`Error::NewFormat`] say that another version of your
    /// app saved the item.
    pub fn stage(&self) -> Result<Stage, Error> {
        // Whoever has the lock may have made the file, and not saved the item yet.
        let now = self.0.now.try_lock();
        Ok(match self.0.keychain.load()?.1 {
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

    /// The account, when this device has one. It is the same one each time.
    pub fn account(&self) -> Result<Option<Arc<Account>>, Error> {
        self.opened(&mut self.turn())
    }

    pub(crate) fn opened(&self, now: &mut Now) -> Result<Option<Arc<Account>>, Error> {
        if let Some(account) = now.account.as_ref().filter(|it| it.look().is_ok()) {
            return Ok(Some(account.clone()));
        }
        now.close();
        let (beginning, item) = self.0.keychain.load()?;
        let Some(Item::On { server, access }) = item else {
            self.clean();
            return Ok(None);
        };
        let door = self.door(&server, beginning)?;
        let state = State::open(&self.0.config.state_file)?;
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
        Ok(State::remove(&self.0.config.state_file)?)
    }

    /// Makes a new account with this device in it.
    ///
    /// Show the words to the user first, and have them written down, so that no
    /// account is ever without them. When this fails, call it again with the same
    /// words. After [`Refusal::BadInvite`](crate::Refusal::BadInvite) there is no
    /// account, so call it with another invite. Or give up: call [`Bellhop::forget`],
    /// and use new words the next time. Never use the words of another account: after a
    /// restore of the server, they may open only one of them.
    pub fn create(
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
        let account = if let Some(account) = self.opened(&mut now)? {
            account
        } else {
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
            self.turn_on(&mut now, door, access)?
        };
        let access = account.connection.access();
        let members = &access.bundle.members;
        let (Some(this), true, true) = (
            members.iter().find(|member| member.id == access.id),
            members.contains(&words.member()),
            account.server() == server,
        ) else {
            return Err(Error::HasAccount);
        };
        let device = |member: &Member, token: &Token| {
            Ok::<_, KeyError>(NewDevice {
                id: member.id,
                token: token.hash(),
                recovery: member.recovery.is_some(),
                bundle: access.bundle.seal(member)?,
            })
        };
        let new = NewAccount {
            invite: invite.to_owned(),
            account: access.bundle.keys.account,
            devices: vec![
                device(this, &access.token)?,
                device(&words.member(), &words.token())?,
            ],
        };
        let door = &account.connection.door;
        door.send(None, &Call::CreateAccount(new))?;
        door.look()?;
        Ok(account)
    }

    /// Joins the account of the device that shows this code. It asks the server for
    /// nothing yet. This device must have no account: one that was removed calls
    /// [`Bellhop::forget`] first.
    pub fn join(&self, code: &PairingCode) -> Result<Joining, Error> {
        let mut now = self.turn();
        if self.saved()?.is_some() {
            return Err(Error::HasAccount);
        }
        let name = tidy(self.name())?;
        let door = self.begin(&mut now, &code.server)?;
        Ok(Joining::new(self.clone(), door, code.clone(), name))
    }

    /// Looks into the account of these recovery words. [`Error::UnknownWords`] says
    /// that the server has none for them.
    ///
    /// Nothing changes before [`Recovery::finish`], so this also works on a device that
    /// still has an account, such as one that was removed.
    pub fn recover(&self, server: &str, words: &RecoveryWords) -> Result<Recovery, Error> {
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
        let item = self.0.keychain.load()?.1;
        Ok(item.map(|Item::On { access, .. }| access))
    }

    /// Without an account the state file says nothing. It has no keys in it, and the
    /// next one to look tries again.
    fn clean(&self) {
        let _ = State::remove(&self.0.config.state_file);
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

    /// Ends what came before. A bad address ends nothing.
    pub(crate) fn begin(&self, now: &mut Now, server: &str) -> Result<Door, Error> {
        let mut door = self.door(server, 0)?;
        door.beginning = self.0.keychain.begin();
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
        let file = &self.0.config.state_file;
        State::remove(file)?;
        let state = State::open(file)?;
        access.save(&door)?;
        Ok(self.keep(now, door, access, state))
    }

    fn keep(&self, now: &mut Now, door: Door, access: Access, state: State) -> Arc<Account> {
        let account = Arc::new(Account::new(self.0.config.clone(), door, access, state));
        now.account = Some(account.clone());
        account
    }
}
