//! What an app has from its start to its end, with an account or without one.

use std::collections::HashSet;
use std::mem::{Discriminant, discriminant};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime};

use bellhop_protocol::bundle::{KeyBundle, KeyError, KeyPair, Member};
use bellhop_protocol::ids::{DeviceId, Token, TokenHash};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::pairing::PairingCode;
use bellhop_protocol::recovery::{PendingRecoveryWords, RecoveryWords};
use bellhop_protocol::wire::{Call, NewAccount, NewDevice, Refusal};

use crate::access::{Access, Item, SecretStore};
use crate::account::Account;
use crate::config::Config;
use crate::devices::{self, RecoveryWordsStatus, tidy};
use crate::door::{Door, Keychain, lock};
use crate::engine::{CancelToken, SyncReport};
use crate::error::Error;
use crate::keep::Keeper;
use crate::pairing::{Joining, PAUSE, Pairing, SetupProgress};
use crate::recovery::{Found, Recovery};
use crate::state::{self, State};
use crate::status::{Status, SyncState};
use crate::store::RecordStore;
use crate::transport::{CallError, Transport};

type Connect = dyn Fn(&str) -> Result<Arc<dyn Transport>, CallError> + Send + Sync;

/// Sync on this device. Your app has one from its start to its end, also while there
/// is no account, and nothing else touches the keychain item and the state file. A
/// clone is the same one.
///
/// A method of a [`RecordStore`] must not call it, because
/// [`Bellhop::disconnect`] waits for the sync.
#[derive(Clone)]
pub struct Bellhop(Arc<Device>);

struct Device {
    config: Config,
    connect: Box<Connect>,
    keychain: Arc<Keychain>,
    now: Mutex<Now>,
    /// Only who holds `now` changes it.
    known: Mutex<Known>,
    /// The last recovery that has not worked yet, and how many there were. A late answer to
    /// an older one must not take its place.
    recovery: Mutex<(u64, Option<Arc<Found>>)>,
    /// How often [`Bellhop::cancel_setup`] was called.
    cancels: AtomicU64,
    /// Of the collections that Bellhop made and that are not dropped.
    names: Arc<Mutex<HashSet<String>>>,
}

/// What this device knows without a look into the keychain.
#[derive(Clone, Default)]
pub(crate) struct Known {
    standing: Standing,
    /// Something was not finished, so only the keychain knows.
    pub ask: bool,
    /// That of the account, once it is open.
    pub status: Arc<Mutex<Status>>,
}

impl Known {
    fn new(standing: Standing, ask: bool) -> Self {
        let status = Status {
            state: match standing {
                Standing::Off => SyncState::Off,
                Standing::SettingUp(_) => SyncState::SettingUp,
                Standing::On(_) => SyncState::Idle,
            },
            ..Status::default()
        };
        Self {
            standing,
            ask,
            status: Arc::new(Mutex::new(status)),
        }
    }

    pub fn is_on(&self) -> bool {
        matches!(self.standing, Standing::On(_))
    }
}

/// Each for its beginning. When that has ended, only the keychain knows.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Standing {
    /// No account, or one that an app from before a new installation left behind.
    #[default]
    Off,
    SettingUp(u64),
    On(u64),
}

/// Whoever begins or ends something holds the lock, so these take turns.
#[derive(Default)]
pub(crate) struct Now {
    beginning: u64,
    account: Option<Arc<Account>>,
    /// The pairing that is not finished. It asks twice a second, and a system can ask
    /// the user about each look into the keychain. The item stays as it is until the end.
    pairing: Option<(Door, Joining)>,
    /// The beginning and the kind of step that [`Bellhop::wait_setup`] heard last, and when it
    /// may ask again.
    shown: Option<(u64, Discriminant<SetupProgress>, Instant)>,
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
pub enum SetupStage {
    /// There is no account.
    Off,
    /// [`Bellhop::create_account`] has no yes from the server yet.
    Creating { server: String },
    /// After [`Bellhop::join_account`], the user has not said yes on the other device, or this
    /// one does not know it yet.
    Joining { server: String },
    /// The device has an account.
    On { server: String },
}

/// How [`Bellhop::delete_account`] ended. Sync is off on this device in both cases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteAccountOutcome {
    /// The account and all its records are gone from the server.
    Deleted,
    /// The account was gone already, or somebody removed this device from it. The server
    /// says the same for both, so tell your user of both.
    GoneOrRemoved,
}

impl Bellhop {
    /// Makes no file where there is none, and fails only with [`Error::Config`]. It reads the
    /// keychain only after a crash or a restart during a setup, and an error of that is in
    /// [`Bellhop::status`].
    #[cfg(feature = "http")]
    pub fn open(config: Config, store: impl SecretStore + 'static) -> Result<Self, Error> {
        let (timeout, most) = (config.request_timeout, config.max_answer_bytes);
        let connect = move |server: &str| crate::HttpTransport::new(server, timeout, most);
        Self::open_with(config, connect, store)
    }

    /// The same for an app with its own HTTP. `connect` makes a transport from a server's
    /// address. It has to refuse a bad address, because the address is saved right after
    /// it, and to keep to [`Config::request_timeout`] and [`Config::max_answer_bytes`].
    pub fn open_with<T: Transport + 'static>(
        config: Config,
        connect: impl Fn(&str) -> Result<T, CallError> + Send + Sync + 'static,
        store: impl SecretStore + 'static,
    ) -> Result<Self, Error> {
        config.check()?;
        let connect = move |server: &str| Ok(Arc::new(connect(server)?) as Arc<dyn Transport>);
        let known = match State::noted(&config.state_file()) {
            None => Known::default(),
            Some((note, last_sync, server)) => match &*note {
                state::ON => {
                    let known = Known::new(Standing::On(0), false);
                    let mut status = lock(&known.status);
                    (status.last_sync, status.server) = (last_sync, server);
                    drop(status);
                    known
                }
                state::BEGUN => Known::new(Standing::SettingUp(0), true),
                _ => Known::new(Standing::Off, true),
            },
        };
        let ask = known.ask;
        let bellhop = Self(Arc::new(Device {
            config,
            connect: Box::new(connect),
            keychain: Arc::new(Keychain::new(Box::new(store))),
            now: Mutex::default(),
            known: Mutex::new(known),
            recovery: Mutex::default(),
            cancels: AtomicU64::default(),
            names: Arc::default(),
        }));
        // The next sync looks again.
        if ask && let Err(error) = bellhop.account() {
            lock(&bellhop.known().status).state = SyncState::Failed(error.action());
        }
        Ok(bellhop)
    }

    /// Syncs when this device has an account, and returns nothing when it has none, or
    /// when your user turned sync off meanwhile. [`Bellhop::start_sync`] calls it for you.
    /// See [`Account::sync`].
    ///
    /// While sync is off it leaves the keychain alone, except for one look after an error of
    /// the keychain. It does not open an account that
    /// [`Bellhop::is_on`] does not know.
    pub fn sync_if_on(
        &self,
        collections: &[&dyn RecordStore],
        cancel: &CancelToken,
    ) -> Result<Option<SyncReport>, Error> {
        let Some(account) = self.open_if_on()? else {
            return Ok(None);
        };
        match account.sync(collections, cancel) {
            Err(Error::Left) => Ok(None),
            report => report.map(Some),
        }
    }

    /// The devices of the account, fresh from the server. Without a network,
    /// [`Account::devices`] has the list from before. Fails with [`Error::Left`] when sync
    /// is off.
    pub fn refresh_devices(&self, cancel: &CancelToken) -> Result<Vec<devices::Device>, Error> {
        let account = self.on()?;
        account.connection.renew(cancel)?;
        Ok(account.devices())
    }

    /// [`Account::start_pairing`], or [`Error::Left`] when sync is off.
    pub fn start_pairing(&self) -> Result<Pairing, Error> {
        self.on()?.start_pairing()
    }

    /// [`Account::prepare_recovery_words`], or [`Error::Left`] when sync is off.
    pub fn prepare_recovery_words(&self) -> Result<Arc<PendingRecoveryWords>, Error> {
        self.on()?.prepare_recovery_words()
    }

    /// [`Account::replace_recovery_words`], or [`Error::Left`] when sync is off.
    pub fn replace_recovery_words(
        &self,
        typed: &[impl AsRef<str>; 3],
        cancel: &CancelToken,
    ) -> Result<(), Error> {
        self.on()?.replace_recovery_words(typed, cancel)
    }

    /// [`Account::recovery_words_status`], or [`Error::Left`] when sync is off. It waits for no
    /// sync.
    pub fn recovery_words_status(&self) -> Result<RecoveryWordsStatus, Error> {
        Ok(self.on()?.recovery_words_status())
    }

    /// Your user has read what [`Bellhop::recovery_words_status`] says of the words with this
    /// id, and has them.
    pub fn acknowledge_recovery_words(&self, id: DeviceId) -> Result<(), Error> {
        self.on()?.acknowledge_devices(&[id])
    }

    fn on(&self) -> Result<Arc<Account>, Error> {
        self.open_if_on()?.ok_or(Error::Left)
    }

    fn open_if_on(&self) -> Result<Option<Arc<Account>>, Error> {
        let mut known = self.known();
        if known.ask {
            self.look(&known)?;
            known = self.known();
        }
        if known.is_on() {
            self.look(&known)
        } else {
            Ok(None)
        }
    }

    /// Asks the keychain what holds when only that knows, or opens the account that is on. An
    /// error shows only where it belongs: another account can be on by now.
    pub(crate) fn look(&self, known: &Known) -> Result<Option<Arc<Account>>, Error> {
        let looked = match known.ask {
            true => self.setup_stage().map(|_| None),
            false => self.account(),
        };
        if let Err(error) = &looked {
            lock(&known.status).state = SyncState::Failed(error.action());
            self.keeper().ring();
        }
        looked
    }

    /// What sync does here, for a window or an icon. It never waits, also not for a sync, and
    /// leaves the keychain alone. When only the keychain knows, it says what
    /// [`Bellhop::is_on`] says.
    #[must_use]
    pub fn status(&self) -> Status {
        let mut status = lock(&self.known().status).clone();
        // Somebody has set the clock back.
        status.last_sync.take_if(|at| *at > SystemTime::now());
        status
    }

    /// Whether sync is on here, for an icon or a menu. It never waits and leaves the
    /// keychain alone. After an error of the keychain it can say no until
    /// [`Bellhop::setup_stage`] or [`Bellhop::sync_if_on`] has looked, so a timer calls
    /// [`Bellhop::sync_if_on`] without asking this first. When the disk was full or
    /// somebody else deleted the keychain item, it can say yes until then.
    ///
    /// When [`Bellhop::setup_stage`] says [`SetupStage::On`] and this says no, the account is from
    /// before your app was installed again, because a keychain can outlive an app. Ask your
    /// user: [`Bellhop::account`] goes on with it, and [`Bellhop::disconnect`] does not.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.known().is_on()
    }

    pub(crate) fn keeper(&self) -> &Keeper {
        &self.0.keychain.keeper
    }

    pub(crate) fn names(&self) -> &Arc<Mutex<HashSet<String>>> {
        &self.0.names
    }

    pub(crate) fn config(&self) -> &Config {
        &self.0.config
    }

    pub(crate) fn known(&self) -> Known {
        let mut known = lock(&self.0.known);
        if let Standing::On(it) | Standing::SettingUp(it) = known.standing
            && it != self.0.keychain.beginning()
        {
            *known = Known::new(Standing::Off, true);
        }
        known.clone()
    }

    /// Nothing from before stays, unless it is the same. So a look hides no error, but for one
    /// of the look before.
    fn stand(&self, _now: &Now, standing: Standing, ask: bool) {
        let mut known = lock(&self.0.known);
        if known.ask || known.standing != standing {
            *known = Known::new(standing, ask);
        }
        known.ask = ask;
        self.keeper().ring();
    }

    /// An account without a file is not this installation's, so no timer opens it.
    fn stand_by(&self, now: &Now, beginning: u64, item: Option<&Item>) {
        let standing = match item {
            Some(Item::On { .. }) if self.0.config.state_file().exists() => Standing::On(beginning),
            Some(Item::Creating { .. } | Item::Joining(_)) => Standing::SettingUp(beginning),
            _ => Standing::Off,
        };
        self.stand(now, standing, false);
    }

    /// What the keychain says. Ask when the user opens the settings of sync.
    ///
    /// [`Error::OldFormat`] and [`Error::NewFormat`] say that another version of your
    /// app saved the item.
    pub fn setup_stage(&self) -> Result<SetupStage, Error> {
        // Whoever has the lock may have made the file, and not saved the item yet. It
        // stays locked until the file is gone.
        let now = self.0.now.try_lock();
        let (beginning, item) = self.0.keychain.load()?;
        if let Ok(now) = &now
            && (now.account.as_ref()).is_none_or(|it| it.look().is_err())
        {
            self.stand_by(now, beginning, item.as_ref());
            if item.is_none() && now.account.is_none() {
                self.clean();
            } else if item.is_none() {
                self.ends(); // A sync can still have the file, and nobody waits for it here.
            }
        }
        Ok(match item {
            Some(Item::Creating { server, .. }) => SetupStage::Creating { server },
            Some(Item::Joining(joining)) => SetupStage::Joining {
                server: joining.code.server,
            },
            Some(Item::On { server, .. }) => SetupStage::On { server },
            None => SetupStage::Off,
        })
    }

    /// The account, when this device has one, and nothing before [`SetupStage::On`].
    /// It is the same one each time.
    pub fn account(&self) -> Result<Option<Arc<Account>>, Error> {
        self.opened(&mut self.turn())
    }

    pub(crate) fn opened(&self, now: &mut Now) -> Result<Option<Arc<Account>>, Error> {
        if let Some(account) = now.account.as_ref().filter(|it| it.look().is_ok()) {
            return Ok(Some(account.clone()));
        }
        // A pairing under way is no account, and needs no look into the keychain.
        if (now.pairing.as_ref()).is_some_and(|(door, _)| door.look().is_ok()) {
            return Ok(None);
        }
        now.close();
        let (beginning, item) = self.0.keychain.load()?;
        if item.is_none() {
            self.clean();
        }
        // Before anything fails, or a later look would hide the error.
        self.stand_by(now, beginning, item.as_ref());
        let Some(Item::On { server, access }) = item else {
            return Ok(None);
        };
        let door = self.saved_door(&server, beginning)?;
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
    /// After an error, call it again. After [`Error::SecretStore`], [`Bellhop::setup_stage`]
    /// says whether the keychain deleted the item.
    ///
    /// It also deletes a keychain item that cannot be read. Do not offer it after
    /// [`Error::NewFormat`]: the account is good, and an update of your app opens it. For a
    /// button that ends only what is not finished, there is [`Bellhop::cancel_setup`].
    pub fn disconnect(&self) -> Result<(), Error> {
        let (ended, deleted) = self.0.keychain.end(|| self.ends());
        self.close(ended, deleted)
    }

    /// After a crash between the keychain and the file, the file says what came last.
    fn ends(&self) {
        State::ends(&self.0.config.state_file());
    }

    /// Waits for the sync, and removes the file of what has ended. When the keychain said
    /// no, the account can still be there, and the file stays.
    fn close(&self, ended: u64, deleted: Result<(), Error>) -> Result<(), Error> {
        let mut now = self.turn();
        if now.beginning >= ended {
            return deleted; // This was begun or opened again since.
        }
        now.close();
        deleted?;
        self.stand(&now, Standing::Off, false);
        Ok(State::remove(&self.0.config.state_file())?)
    }

    /// Ends what is not finished: a [`Bellhop::create_account`], a [`Bellhop::join_account`] or a
    /// recovery. It never ends an account, so a button "Cancel" can always call it. It
    /// waits for no request.
    ///
    /// Returns where this device stands then. That is [`SetupStage::On`] when the yes was
    /// faster than your user. After a cancelled join or recovery, the list of devices can
    /// have an entry that nobody uses.
    pub fn cancel_setup(&self) -> Result<SetupStage, Error> {
        self.0.cancels.fetch_add(1, Ordering::Relaxed);
        self.no_recovery();
        self.0.keychain.end_setup()?;
        self.setup_stage()
    }

    /// Deletes the account and all its records at the server, for all devices, and turns
    /// sync off here. What the devices have stays on them.
    ///
    /// `account` is the one that your user said yes to. After an error, call it again with
    /// the same one: it never deletes an account that came later, and says [`Error::Left`]
    /// then. After a lost answer the second call returns [`DeleteAccountOutcome::GoneOrRemoved`].
    pub fn delete_account(
        &self,
        account: &Account,
        cancel: &CancelToken,
    ) -> Result<DeleteAccountOutcome, Error> {
        let door = &account.connection.door;
        if !Arc::ptr_eq(&door.keychain, &self.0.keychain) {
            return Err(Error::Left);
        }
        let ended = match account
            .connection
            .ask_last::<()>(cancel, &Call::DeleteAccount)
        {
            Err(Error::Call(CallError::Refused(Refusal::Unauthorized))) => {
                DeleteAccountOutcome::GoneOrRemoved
            }
            answer => answer.map(|_| DeleteAccountOutcome::Deleted)?,
        };
        if let Some(number) = (self.0.keychain).end_this(door.beginning, || self.ends())? {
            // The item is gone, so the next look removes a file that stays now.
            let _ = self.close(number, Ok(()));
        }
        Ok(ended)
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
    /// Without an answer, [`Bellhop::poll_setup`] goes on, also after a restart of your app.
    /// After [`Refusal::BadInvite`] there is no account, so
    /// ask for another invite and call [`Bellhop::retry_with_invite`]. In both cases the
    /// same words stay in use.
    ///
    /// When the user gives up, call anything else that begins, or [`Bellhop::cancel_setup`].
    /// Before you show other words, call that until it has worked. Else a restart
    /// could go on with the first words, after the user has thrown them away. A lost
    /// answer can have left an empty account at the server. Its words then open only
    /// that one, and a new account needs new words, or it gets
    /// [`Refusal::WordsInUse`].
    pub fn create_account(
        &self,
        invite: &str,
        words: &RecoveryWords,
    ) -> Result<Arc<Account>, Error> {
        self.create_account_at(&self.0.config.server, invite, words)
    }

    /// [`Bellhop::create_account`] for an app whose user types the address of the server.
    pub fn create_account_at(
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
        let asked = self.asked();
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
            papers: Vec::new(),
        };
        let door = self.begin(&mut now, server, asked)?;
        self.new_state(&now, &door)?;
        self.make(&mut now, door, access, invite, hash)
    }

    /// Goes on with what this device has begun, also after a restart of your app, and returns
    /// when there is something new to show. Call it when [`Bellhop::setup_stage`] says
    /// [`SetupStage::Creating`] or [`SetupStage::Joining`], until it says [`SetupProgress::Done`].
    ///
    /// It asks twice a second, or when a busy server says. Without an answer it says
    /// [`SetupProgress::Retrying`] and goes on. After [`Error::SecretStore`] or
    /// [`Error::State`], call it again when the keychain or the disk works.
    /// [`Refusal::PairingClosed`] says that this device is not in the account and never will be
    /// with this code, so join with a new one.
    ///
    /// After an error, such as [`Error::Cancelled`] when your user closed the page, the next call
    /// returns what holds then, also when it is nothing new. Without a beginning, and when this
    /// one ends meanwhile, it fails with [`Error::Left`].
    pub fn wait_setup(&self, cancel: &CancelToken) -> Result<SetupProgress, Error> {
        let step = self.next_step(cancel);
        if step.is_err() {
            self.turn().shown = None; // The page that opens next has seen nothing.
        }
        step
    }

    fn next_step(&self, cancel: &CancelToken) -> Result<SetupProgress, Error> {
        let beginning = self.0.keychain.beginning();
        loop {
            // Also between two calls, or a bad network would get requests without a pause.
            let last = self.turn().shown;
            if let Some((.., at)) = last.filter(|(it, ..)| *it == beginning) {
                cancel.pause(at.saturating_duration_since(Instant::now()), || {
                    self.0.keychain.beginning() == beginning
                });
            }
            let mut pause = PAUSE;
            let step = match self.go_on(None, Some(beginning), cancel) {
                Err(error) if error.can_retry() => {
                    pause = error.retry_after().unwrap_or(PAUSE);
                    SetupProgress::Retrying
                }
                step => step?,
            };
            if let SetupProgress::Done(_) = step {
                return Ok(step);
            }
            cancel.step()?;
            let mut now = self.turn();
            if self.0.keychain.beginning() != beginning {
                return Err(Error::Left);
            }
            // The digits of a beginning never change, so its kind is enough. Another wait can
            // have ended since the request, and then nobody has seen it.
            let kind = discriminant(&step);
            let last = now.shown.replace((beginning, kind, Instant::now() + pause));
            if last.is_none_or(|(at, last, _)| (at, last) != (beginning, kind)) {
                return Ok(step);
            }
        }
    }

    /// Asks once, for an app with a loop of its own. Call it about every half second, and
    /// again after an error for which [`Error::can_retry`] says yes. The rest is as in
    /// [`Bellhop::wait_setup`].
    pub fn poll_setup(&self) -> Result<SetupProgress, Error> {
        self.go_on(None, None, &CancelToken::default())
    }

    /// Goes on with another invite, after the server refused the one from
    /// [`Bellhop::create_account`]. The words are the same.
    pub fn retry_with_invite(&self, invite: &str) -> Result<Arc<Account>, Error> {
        match self.go_on(Some(invite), None, &CancelToken::default())? {
            SetupProgress::Done(account) => Ok(account),
            _ => Err(Error::Left),
        }
    }

    /// With another invite, and only for this beginning, if there is one.
    fn go_on(
        &self,
        other: Option<&str>,
        beginning: Option<u64>,
        cancel: &CancelToken,
    ) -> Result<SetupProgress, Error> {
        cancel.step()?;
        let mut now = self.turn();
        if beginning.is_some_and(|it| it != self.0.keychain.beginning()) {
            return Err(Error::Left);
        }
        let open = now.pairing.clone().filter(|(door, _)| door.look().is_ok());
        let (door, joining) = if let Some(pairing) = open {
            pairing
        } else {
            if let Some(account) = self.opened(&mut now)? {
                return Ok(SetupProgress::Done(account));
            }
            let (beginning, item) = self.0.keychain.load()?;
            match item {
                Some(Item::Creating {
                    server,
                    access,
                    invite,
                    words,
                }) => {
                    let (door, invite) = (
                        self.saved_door(&server, beginning)?,
                        other.unwrap_or(&invite),
                    );
                    let account = self.make(&mut now, door, access, invite, words)?;
                    return Ok(SetupProgress::Done(account));
                }
                Some(Item::Joining(joining)) => {
                    (self.saved_door(&joining.code.server, beginning)?, joining)
                }
                _ => return Err(Error::Left),
            }
        };
        if other.is_some() {
            return Err(Error::Left);
        }
        now.pairing = Some((door.clone(), joining.clone()));
        // Nobody waits for this request, such as a `disconnect`.
        drop(now);
        let answer = joining.step(&door, cancel);
        let mut now = self.turn();
        door.look()?;
        // Another thread was faster, and then the server knows no pairing any more.
        if let Some(account) = &now.account {
            return Ok(SetupProgress::Done(account.clone()));
        }
        Ok(match answer? {
            ControlFlow::Break(access) => {
                SetupProgress::Done(self.turn_on(&mut now, door, access)?)
            }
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
        let item = Item::Creating {
            server: door.server.to_string(),
            access: access.clone(),
            invite: invite.to_owned(),
            words,
        };
        self.save(now, &door, &item)?;
        door.ask::<()>(None, &Call::CreateAccount(new))?;
        self.turn_on(now, door, access)
    }

    /// Begins to join the account of the device that shows this code, at the server that
    /// the code names. It asks the server for nothing yet: call [`Bellhop::poll_setup`] until the
    /// device has joined. The same code again changes nothing, and another one takes its
    /// place. [`KeyError::Code`] says that this is no code, and [`KeyError::OtherFormat`]
    /// that one of the two apps needs an update.
    ///
    /// This device must have no account: one that was removed calls
    /// [`Bellhop::disconnect`] first. For its changes that it had not sent, see "A recovery" in
    /// `FORMAT.md`.
    pub fn join_account(&self, code: &str) -> Result<(), Error> {
        let code = PairingCode::parse(code)?;
        let asked = self.asked();
        let mut now = self.turn();
        match self.0.keychain.load()?.1 {
            Some(Item::On { .. }) => return Err(Error::HasAccount),
            Some(Item::Joining(joining)) if joining.code == code => {
                now.shown = None;
                return Ok(());
            }
            _ => {}
        }
        let joining = Joining::new(code, tidy(self.name())?);
        let door =
            (self.begin(&mut now, &joining.code.server, asked)).map_err(|error| match error {
                Error::Call(CallError::Address) => Error::Keys(KeyError::Code),
                error => error,
            })?;
        self.new_state(&now, &door)?;
        self.save(&now, &door, &Item::Joining(joining.clone()))?;
        now.pairing = Some((door, joining));
        Ok(())
    }

    /// Looks into the account of these recovery words, at [`Config::server`].
    /// [`Error::UnknownWords`] says that the server has none for them.
    ///
    /// Nothing changes before [`Recovery::finish_keeping`], so this also works on a device that
    /// still has an account, such as one that was removed. After [`Bellhop::cancel_setup`]
    /// or another call of this, a late answer is [`Error::Left`].
    pub fn start_recovery(&self, words: &RecoveryWords) -> Result<Recovery, Error> {
        self.start_recovery_at(&self.0.config.server, words)
    }

    /// [`Bellhop::start_recovery`] for an app whose user types the address of the server.
    pub fn start_recovery_at(
        &self,
        server: &str,
        words: &RecoveryWords,
    ) -> Result<Recovery, Error> {
        let beginning = self.0.keychain.beginning();
        let number = self.no_recovery();
        let cancels = self.cancels();
        let found = (self.door(server, beginning)).and_then(|it| Found::look(it, words, cancels));
        let mut last = lock(&self.0.recovery);
        if last.0 != number {
            return Err(Error::Left);
        }
        let found = Arc::new(found?);
        last.1 = Some(found.clone());
        Ok(Recovery::new(self.clone(), found))
    }

    pub(crate) fn cancels(&self) -> u64 {
        self.0.cancels.load(Ordering::Relaxed)
    }

    /// Lets go of the last recovery, and of one that still waits for its answer.
    fn no_recovery(&self) -> u64 {
        let mut last = lock(&self.0.recovery);
        *last = (last.0 + 1, None);
        last.0
    }

    /// The last [`Bellhop::start_recovery`] that has not worked yet, so your app does not have to
    /// keep it between the list of devices and each try. It is gone when your app ends,
    /// after [`Bellhop::cancel_setup`], and when a try has begun and sync was turned off.
    #[must_use]
    pub fn pending_recovery(&self) -> Option<Recovery> {
        let found = lock(&self.0.recovery).1.clone()?;
        let is_open = found.is_open();
        is_open.then(|| Recovery::new(self.clone(), found))
    }

    pub(crate) fn name(&self) -> &str {
        &self.0.config.device_name
    }

    pub(crate) fn turn(&self) -> MutexGuard<'_, Now> {
        lock(&self.0.now)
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

    /// To an address that has worked before, so nobody can type a better one.
    fn saved_door(&self, server: &str, beginning: u64) -> Result<Door, Error> {
        let refused = "the transport refuses the address that is saved";
        (self.door(server, beginning)).map_err(|error| match error {
            Error::Call(CallError::Address) => Error::Config(refused),
            error => error,
        })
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

    /// [`Keychain::ends`], for [`Bellhop::begin`]. Ask before anything that waits.
    pub(crate) fn asked(&self) -> u64 {
        self.0.keychain.ends()
    }

    /// Ends what came before, and deletes what is not finished. That must not come back
    /// when this beginning fails. A bad address ends nothing.
    pub(crate) fn begin(&self, now: &mut Now, server: &str, asked: u64) -> Result<Door, Error> {
        let mut door = self.door(server, 0)?;
        door.beginning = self.0.keychain.begin(asked)?;
        now.beginning = door.beginning;
        now.close();
        self.stand(now, Standing::Off, false);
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
        now.pairing = None;
        let account = if let Some(account) = self.opened(now)? {
            account
        } else {
            let state = self.new_state(now, &door)?;
            if let Err(error) = access.save(&door) {
                self.stand(now, Standing::SettingUp(door.beginning), true);
                return Err(error);
            }
            self.keep(now, door, access, state)
        };
        self.no_recovery();
        Ok(account)
    }

    /// A keychain can say no and have the item.
    fn save(&self, now: &Now, door: &Door, item: &Item) -> Result<(), Error> {
        let saved = door.save(item);
        if saved.is_err() {
            self.stand(now, Standing::SettingUp(door.beginning), true);
        }
        saved
    }

    fn new_state(&self, now: &Now, door: &Door) -> Result<State, Error> {
        State::remove(&self.0.config.state_file())?;
        let state = State::open(&self.0.config.state_file())?;
        self.stand(now, Standing::SettingUp(door.beginning), false);
        Ok(state)
    }

    fn keep(&self, now: &mut Now, door: Door, access: Access, state: State) -> Arc<Account> {
        // The next look corrects the file when the disk says no.
        door.note(|| drop(state.is_on(&door.server)));
        let standing = Standing::On(door.beginning);
        let account = Arc::new(Account::new(self.0.config.clone(), door, access, state));
        *lock(&self.0.known) = Known {
            standing,
            ask: false,
            status: account.connection.status.clone(),
        };
        self.keeper().ring();
        now.account = Some(account.clone());
        account
    }
}
