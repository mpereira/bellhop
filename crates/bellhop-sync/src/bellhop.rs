//! What an app has from its start to its end, with an account or without one.

use std::fmt;
use std::mem::{Discriminant, discriminant};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use bellhop_protocol::bundle::{KeyBundle, KeyError};
use bellhop_protocol::ids::{AccountId, DeviceId, Token, TokenHash};
use bellhop_protocol::keys::{Keys, Secret};
use bellhop_protocol::pairing::PairingCode;
use bellhop_protocol::wire::{Call, NewAccount, NewDevice, Refusal};

use crate::access::{Access, Item, SecretStore, member};
use crate::account::Account;
use crate::config::Config;
use crate::door::{CurrentAccount, Door, Keychain, lock};
use crate::engine::{CancelToken, PausedDeletes, SyncReport};
use crate::error::{Cause, Error};
use crate::keep::{Keeper, after};
use crate::pairing::{Joining, PAUSE, Pairing, SetupProgress};
use crate::recovery::{Found, Recovery};
use crate::state::{self, State, StateError};
use crate::status::{Status, SyncState};
use crate::store::RecordStore;
use crate::transport::{CallError, Transport, Way};
use crate::words::{PendingRecoveryWords, RecoveryWords};

/// Sync on this device. Your app has one from its start to its end, also while there
/// is no account, and nothing else touches the keychain item and the state file. A
/// clone is the same one.
///
/// Without an account, five calls answer: [`Bellhop::setup_stage`], [`Bellhop::is_on`],
/// [`Bellhop::status`], and with `None` [`Bellhop::current_account`] and
/// [`Bellhop::sync_if_on`]. Every other call that needs one fails with
/// [`ErrorAction::Ignore`](crate::ErrorAction::Ignore). So does what is left of an account
/// that this device has left: a pairing, a sync, a recovery.
///
/// A method of a [`RecordStore`] or a [`FolderStore`](crate::FolderStore) must not call it, and
/// neither must the function of [`ConflictPolicy::merge_with`](crate::ConflictPolicy::merge_with),
/// because [`Bellhop::disconnect`] waits for the sync.
#[derive(Clone)]
pub struct Bellhop(Arc<Device>);

impl fmt::Debug for Bellhop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Bellhop(..)")
    }
}

struct Device {
    config: Config,
    transport: Arc<dyn Transport>,
    keychain: Arc<Keychain>,
    now: Mutex<Now>,
    /// Only who holds `now` changes it.
    known: Mutex<Known>,
    /// The last recovery that has not worked yet, and how many there were. A late answer to
    /// an older one must not take its place.
    recovery: Mutex<(u64, Option<Arc<Found>>)>,
    /// How many of [`Bellhop::start_recovery`] wait for an answer.
    looks: AtomicU64,
    /// How often [`Bellhop::cancel_setup`] was called.
    cancels: AtomicU64,
    /// Who holds `now` can take it, and nobody waits the other way around.
    first_words: Mutex<Option<FirstWords>>,
}

/// The words of an account that is not there yet. They are nowhere else.
struct FirstWords {
    new: PendingRecoveryWords,
    /// The first account that they were sent for. The server can have it.
    account: Option<AccountId>,
}

/// Whether a setup has its account, and whether the server refused it.
type Outcome = (bool, bool);

/// What this device knows without a look into the keychain.
#[derive(Clone, Default)]
pub(crate) struct Known {
    pub standing: Standing,
    /// Something was not finished, so only the keychain knows.
    pub ask: bool,
    /// That of the account, once it is open.
    pub status: Arc<Mutex<Status>>,
    /// When [`Bellhop::start_sync`] tries the new account once more, and the pause before that.
    pub again: Option<(Instant, Duration)>,
    /// The server gave an answer that only your user can change, so nothing tries again.
    is_refused: bool,
}

impl Known {
    fn outcome(&self) -> Outcome {
        (self.is_on(), self.is_refused)
    }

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
            again: None,
            is_refused: false,
        }
    }

    pub fn is_on(&self) -> bool {
        matches!(self.standing, Standing::On(_))
    }
}

/// Each for its beginning. When that has ended, only the keychain knows.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Standing {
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
    /// The setup that is not finished, with its beginning. It asks again and again, and a system
    /// can ask the user about each look into the keychain. This is what the keychain has.
    setup: Option<(u64, Item)>,
    /// The beginning and the kind of step that [`Bellhop::wait_setup`] heard last, and when it
    /// may ask again.
    shown: Option<(u64, Discriminant<SetupProgress>, Instant, Outcome)>,
}

impl Now {
    /// Another thread or window can have ended it since.
    fn open_account(&self) -> Option<&Arc<Account>> {
        self.account.as_ref().filter(|it| it.look().is_ok())
    }

    /// Waits until a sync that is running has stopped.
    fn close(&mut self) {
        self.setup = None;
        if let Some(account) = self.account.take() {
            account.close();
        }
    }
}

/// How far this device is with its account.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SetupStage {
    /// There is no account.
    Off,
    /// [`Bellhop::create_account`] has no yes from the server yet.
    Creating {
        /// Its address, as your user typed it.
        server: String,
    },
    /// After [`Bellhop::join_account`], the user has not said yes on the other device, or this
    /// one does not know it yet.
    Joining {
        /// The address from the code.
        server: String,
    },
    /// An account from before your app was installed again, because a keychain can outlive an
    /// app. Ask your user: [`Bellhop::resume_account`] goes on with it, and
    /// [`Bellhop::disconnect`] does not. Until then no other setup begins. A setup that was not
    /// finished by then is over.
    Leftover {
        /// Where the account is. Name it when you ask your user.
        server: String,
    },
    /// The device has an account.
    On {
        /// Where the account is.
        server: String,
    },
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
    /// Opens Bellhop with its own HTTP client. It needs no network, and fails only when the
    /// config cannot work.
    ///
    /// Makes no file where there is none. It reads the keychain only after a crash or a restart
    /// during a setup or in [`Bellhop::disconnect`], so [`Bellhop::is_on`] is right at once. An
    /// error of that is in [`Bellhop::status`].
    ///
    /// `YourKeychain` is your [`SecretStore`]:
    ///
    /// ```
    /// # use bellhop_sync::testing::example::YourKeychain;
    /// # let folder = tempfile::tempdir()?;
    /// # let data_folder = folder.path();
    /// use bellhop_sync::{Bellhop, Config};
    ///
    /// let mut config = Config::new(data_folder.join("sync"));
    /// config.device_name = "Kitchen tablet".into();
    /// let bellhop = Bellhop::open(config, YourKeychain)?;
    /// assert!(!bellhop.is_on()); // no account yet
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[cfg(feature = "http")]
    pub fn open(config: Config, secrets: impl SecretStore + 'static) -> Result<Self, Error> {
        Self::open_with(config, crate::client::Client::new(), secrets)
    }

    /// The same with the HTTP client of your app.
    ///
    /// A test of your app needs no network, with the server of the feature `testing`:
    ///
    /// ```
    /// # let folder = tempfile::tempdir()?;
    /// use bellhop_sync::testing::MemoryServer;
    /// use bellhop_sync::{Bellhop, Config, MemorySecretStore};
    ///
    /// let server = MemoryServer::new();
    /// let config = Config::new(folder.path());
    /// let bellhop = Bellhop::open_with(config, server.clone(), MemorySecretStore::default())?;
    /// # assert!(!bellhop.is_on());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn open_with(
        config: Config,
        transport: impl Transport + 'static,
        secrets: impl SecretStore + 'static,
    ) -> Result<Self, Error> {
        config.check()?;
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
            transport: Arc::new(transport),
            keychain: Arc::new(Keychain::new(Box::new(secrets))),
            now: Mutex::default(),
            known: Mutex::new(known),
            recovery: Mutex::default(),
            looks: AtomicU64::default(),
            cancels: AtomicU64::default(),
            first_words: Mutex::default(),
        }));
        // The next sync looks again.
        if ask && let Err(error) = bellhop.account() {
            let fails = Status::fails(&error);
            fails(&mut lock(&bellhop.known().status));
        }
        Ok(bellhop)
    }

    /// Brings this device and the server to the same state, for the stores in the list and no
    /// others. It blocks. Returns nothing when this device has no account, or when your user
    /// turned sync off meanwhile, so a timer calls it without a check before.
    /// [`Bellhop::start_sync`] calls it for you.
    ///
    /// After an error, call it again later. Nothing is lost. A name that two stores have is an
    /// error, as in [`Bellhop::start_sync`].
    ///
    /// Without an account it leaves the keychain alone, except for one look after an error of
    /// the keychain.
    pub fn sync_if_on(
        &self,
        stores: &[&dyn RecordStore],
        cancel: &CancelToken,
    ) -> Result<Option<SyncReport>, Error> {
        let Some(account) = self.open_if_on()? else {
            return Ok(None);
        };
        match account.sync_if(true, stores, cancel) {
            Err(Cause::Left) => Ok(None),
            report => Ok(Some(report?)),
        }
    }

    /// Lets the next sync make deletions that the last report named in
    /// [`SyncReport::paused`]. The yes is for exactly those records, in that direction. It counts
    /// for nothing when the last report or the next sync finds other ones, also as many. Then the
    /// next report asks again.
    ///
    /// It fails with [`ErrorAction::Ignore`](crate::ErrorAction::Ignore) when the deletions are
    /// from an account that this device has left.
    pub fn approve_deletes(&self, deletes: &PausedDeletes) -> Result<(), Error> {
        Ok(self.on()?.approve(deletes)?)
    }

    /// The account that this device has now. Take it before you ask your user about
    /// [`Bellhop::delete_account`].
    pub fn current_account(&self) -> Result<Option<CurrentAccount>, Error> {
        let account = self.open_if_on()?;
        Ok(account.map(|it| it.connection.door.current()))
    }

    /// Makes a code that lets one more device in, at the server of this account. Show it with
    /// [`Pairing::code`], and wait for the device with [`Pairing::wait`]. Without an answer from
    /// the server it fails, and there is no code yet.
    ///
    /// ```
    /// # use bellhop_sync::CancelToken;
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, _) = example::first_device(&server, &data.path().join("laptop"));
    /// # let phone = example::new_device(&server, &data.path().join("phone"));
    /// # let cancel = CancelToken::new();
    /// # let show_as_qr_code = |code: &str| {
    /// #     phone.join_account(code).unwrap();
    /// #     phone.poll_setup(&cancel).unwrap();
    /// # };
    /// # let ask_if_the_same = |_: &str, _: &str| true;
    /// let pairing = bellhop.start_pairing(&cancel)?;
    /// show_as_qr_code(&pairing.code());
    /// let joiner = pairing.wait(&cancel)?; // the new device has read the code
    /// if ask_if_the_same(joiner.name(), joiner.digits()) {
    ///     joiner.confirm(&cancel)?;
    /// }
    /// # phone.wait_setup(&cancel)?;
    /// # phone.wait_setup(&cancel)?;
    /// # assert!(phone.is_on());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn start_pairing(&self, cancel: &CancelToken) -> Result<Pairing, Error> {
        Ok(Pairing::open(self.on()?.connection.clone(), cancel)?)
    }

    pub(crate) fn on(&self) -> Result<Arc<Account>, Cause> {
        self.open_if_on()?.ok_or(Cause::Left)
    }

    fn open_if_on(&self) -> Result<Option<Arc<Account>>, Cause> {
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
    pub(crate) fn look(&self, known: &Known) -> Result<Option<Arc<Account>>, Cause> {
        let looked = match known.ask {
            true => self.stage().map(|_| None),
            false => self.account(),
        };
        if let Err(error) = &looked {
            let fails = Status::fails(error);
            fails(&mut lock(&known.status));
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

    /// Whether this device has an account, for an icon or a menu: [`SetupStage::On`], from
    /// memory. It never waits and leaves the keychain alone. After an error of the keychain it can say no until
    /// [`Bellhop::setup_stage`] or [`Bellhop::sync_if_on`] has looked, so a timer calls
    /// [`Bellhop::sync_if_on`] without asking this first. When the disk was full or
    /// somebody else deleted the keychain item, it can say yes until then.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.known().is_on()
    }

    pub(crate) fn keeper(&self) -> &Arc<Keeper> {
        &self.0.keychain.keeper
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
        (known.ask, known.again) = (ask, None);
        self.keeper().ring();
    }

    /// The setup that is not finished, without a look into the keychain.
    fn open_setup<'a>(&self, now: &'a Now) -> Option<&'a (u64, Item)> {
        (now.setup.as_ref()).filter(|(beginning, _)| *beginning == self.0.keychain.beginning())
    }

    /// An account without one is not this installation's.
    fn has_file(&self) -> bool {
        self.0.config.state_file().exists()
    }

    /// What this installation has saved. A setup that an earlier one began is over, because
    /// another person may use the app by now, and there is nothing in it to keep. For an account
    /// there is [`SetupStage::Leftover`].
    pub(crate) fn load(&self) -> Result<(u64, Option<Item>), Cause> {
        let (beginning, item) = self.0.keychain.load()?;
        // The file is there before the item, so in this order nothing new counts as old.
        // When the disk does not answer, that is an error, and the item stays.
        let file = self.0.config.state_file();
        let has_file = item.is_some() && file.try_exists().map_err(StateError::File)?;
        let is_ours = |item: &Item| matches!(item, Item::On { .. }) || has_file;
        Ok((beginning, item.filter(is_ours)))
    }

    fn stand_by(&self, now: &mut Now, beginning: u64, item: Option<&Item>) {
        let standing = match item {
            Some(Item::On { .. }) if self.has_file() => Standing::On(beginning),
            Some(Item::Creating { .. } | Item::Joining(_)) => Standing::SettingUp(beginning),
            _ => Standing::Off,
        };
        self.stand(now, standing, false);
        let setup = item.filter(|_| matches!(standing, Standing::SettingUp(_)));
        now.setup = setup.map(|item| (beginning, item.clone()));
        // No try for one that your user has cancelled, and that the keychain did not delete.
        if let Some(Item::Creating { .. }) = item
            && self.0.keychain.is_of(beginning)
        {
            lock(&self.0.known).again = Some((Instant::now(), Duration::ZERO));
            self.keeper().ring();
        }
    }

    /// How far this device is. It reads the keychain, so ask when the user opens the settings
    /// of sync.
    ///
    /// [`ErrorAction::ResetSync`](crate::ErrorAction::ResetSync) says that nobody can read what
    /// is there, and [`Bellhop::disconnect`] deletes it. After
    /// [`ErrorAction::UpdateApp`](crate::ErrorAction::UpdateApp) never do that: a newer version
    /// of your app saved it, and the account is good.
    pub fn setup_stage(&self) -> Result<SetupStage, Error> {
        Ok(self.stage()?)
    }

    fn stage(&self) -> Result<SetupStage, Cause> {
        // Whoever has the lock may have made the file, and not saved the item yet. It
        // stays locked until the file is gone.
        let now = self.0.now.try_lock();
        let (beginning, item) = self.load()?;
        if let Ok(mut now) = now
            && now.open_account().is_none()
        {
            // A setup that is open knows more, such as an invite that the server refused.
            if item.is_none() || self.open_setup(&now).is_none() {
                self.stand_by(&mut now, beginning, item.as_ref());
            }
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
            Some(Item::On { server, .. }) if self.is_on() || self.has_file() => {
                SetupStage::On { server }
            }
            Some(Item::On { server, .. }) => SetupStage::Leftover { server },
            None => SetupStage::Off,
        })
    }

    /// Goes on with an account of [`SetupStage::Leftover`].
    pub fn resume_account(&self) -> Result<(), Error> {
        let account = self.opened(&mut self.turn(), true)?;
        account.map(drop).ok_or(Cause::Left.into())
    }

    /// The account, when this device has one. It is the same one each time.
    fn account(&self) -> Result<Option<Arc<Account>>, Cause> {
        self.opened(&mut self.turn(), false)
    }

    fn opened(&self, now: &mut Now, is_leftover: bool) -> Result<Option<Arc<Account>>, Cause> {
        if let Some(account) = now.open_account() {
            return Ok(Some(account.clone()));
        }
        // A setup under way is no account, and needs no look into the keychain.
        if self.open_setup(now).is_some() {
            return Ok(None);
        }
        now.close();
        let (beginning, item) = self.load()?;
        if item.is_none() {
            self.clean();
        }
        // Before anything fails, or a later look would hide the error.
        self.stand_by(now, beginning, item.as_ref());
        let Some(Item::On { server, access }) = item else {
            return Ok(None);
        };
        // Only the user says whether it goes on.
        if !is_leftover && !self.has_file() {
            return Ok(None);
        }
        let door = self.saved_door(&server, beginning)?;
        let state = State::open(&self.0.config.state_file())?;
        now.beginning = beginning;
        Ok(Some(self.keep(now, door, access, state)))
    }

    /// Turns sync off on this device, at any time. The app's records stay as they are,
    /// and the account goes on at the server and on the other devices.
    ///
    /// It stops a sync that runs, and waits for the step under way, such as a request, a part of
    /// a file, or a backup. The first reading of a large file stops too. In a sync that your app
    /// called itself, only your app can stop that, with its [`CancelToken`].
    ///
    /// After an error, call it again. When the keychain was locked, [`Bellhop::setup_stage`]
    /// says whether it deleted the item.
    ///
    /// It also deletes a keychain item that cannot be read. Do not offer it after
    /// [`ErrorAction::UpdateApp`](crate::ErrorAction::UpdateApp): the account is good, and an
    /// update of your app opens it. For a button that ends only what is not finished, there is
    /// [`Bellhop::cancel_setup`].
    ///
    /// ```
    /// # use bellhop_sync::ConflictPolicy;
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, _) = example::first_device(&server, data.path());
    /// # let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
    /// # notes.put("shopping", b"milk")?;
    /// bellhop.disconnect()?;
    /// assert!(!bellhop.is_on());
    /// assert!(notes.get("shopping")?.is_some()); // the notes are still here
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn disconnect(&self) -> Result<(), Error> {
        let (ended, deleted) = self.0.keychain.end(|| self.ends());
        Ok(self.close(ended, deleted)?)
    }

    /// After a crash between the keychain and the file, the file says what came last.
    fn ends(&self) {
        State::ends(&self.0.config.state_file());
    }

    /// Waits for the sync, and removes the file of what has ended. When the keychain said
    /// no, the account can still be there, and the file stays.
    fn close(&self, ended: u64, deleted: Result<(), Cause>) -> Result<(), Cause> {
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
        self.end_setup(|_| false)?;
        self.setup_stage()
    }

    fn end_setup(&self, stays: impl Fn(&Item) -> bool) -> Result<bool, Cause> {
        self.0.cancels.fetch_add(1, Ordering::Relaxed);
        self.no_recovery();
        self.0.keychain.end_setup(stays)
    }

    /// Deletes the account and all its records at the server, for all devices, and turns
    /// sync off here. What the devices have stays on them.
    ///
    /// `account` is the one that your user said yes to, from [`Bellhop::current_account`]. It
    /// never deletes another one: when this device has left it since, also to join it again, it
    /// fails with [`ErrorAction::Ignore`](crate::ErrorAction::Ignore). After any other error,
    /// call it again. After a lost answer the second call returns
    /// [`DeleteAccountOutcome::GoneOrRemoved`].
    pub fn delete_account(
        &self,
        account: &CurrentAccount,
        cancel: &CancelToken,
    ) -> Result<DeleteAccountOutcome, Error> {
        let on = self.on()?;
        let door = &on.connection.door;
        if door.current() != *account {
            return Err(Cause::Left.into());
        }
        let ended = match on.connection.ask_last::<()>(cancel, &Call::DeleteAccount) {
            Err(Cause::Call(CallError::Refused(Refusal::Unauthorized))) => {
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

    /// Words to show to your user, for [`Bellhop::create_account`]. Have them written down, so
    /// that no account is ever without them.
    ///
    /// Call it each time the page with the words opens. They are the same ones until their account
    /// is on, also after an invite that the server refused or a lost answer. The next
    /// [`Bellhop::create_account`] at the same server then goes on with the same account.
    ///
    /// They are other ones after a restart of your app, after
    /// [`PromptReason::WordsInUse`](crate::PromptReason::WordsInUse), and when
    /// [`Bellhop::create_account`] has sent them and [`Bellhop::cancel_setup`] or another setup
    /// ended that. An account that nobody uses can have the ones from before.
    ///
    /// It first ends any other setup that is not finished, as [`Bellhop::cancel_setup`] does. When
    /// it cannot, it fails and shows no words. That is also a new account from before a restart, so
    /// do not call it when your app starts and [`Bellhop::setup_stage`] says
    /// [`SetupStage::Creating`]. With an account it fails with
    /// [`PromptReason::AlreadyOn`](crate::PromptReason::AlreadyOn).
    pub fn prepare_first_recovery_words(&self) -> Result<PendingRecoveryWords, Error> {
        // Until the end, or `create_account` could begin with the words that go now.
        let mut first = self.first_words();
        // The paper stays good while no other account can have these.
        let stays = self.end_setup(|item| match (&*first, item) {
            (Some(first), Item::Creating { access, .. }) => {
                (first.account).is_none_or(|account| account == access.bundle.keys.account)
            }
            _ => false,
        })?;
        if !stays && self.setup_stage()? != SetupStage::Off {
            return Err(Cause::HasAccount.into());
        }
        let first = match &mut *first {
            Some(first) if stays || first.account.is_none() => first,
            none => none.insert(FirstWords {
                new: PendingRecoveryWords::random(),
                account: None,
            }),
        };
        Ok(first.new.clone())
    }

    fn first_words(&self) -> MutexGuard<'_, Option<FirstWords>> {
        lock(&self.0.first_words)
    }

    /// Nobody needs them again. Others that were only shown stay good.
    fn forget_sent_words(&self) {
        self.first_words().take_if(|first| first.account.is_some());
    }

    /// Makes a new account with this device in it. `server` is an address such as
    /// `https://sync.example.com`.
    ///
    /// Its recovery words are the last ones from [`Bellhop::prepare_first_recovery_words`].
    /// `typed` is what the user typed for [`PendingRecoveryWords::asked`] or picked from
    /// [`PendingRecoveryWords::choices`]. With a wrong one, or without such words, it fails with
    /// [`PromptReason::Answers`](crate::PromptReason::Answers), and nothing is sent or saved.
    ///
    /// When the disk is full or the keychain is locked, nothing was sent, or the account
    /// is there and not saved. Make the same call again, with what the user typed before.
    /// [`PromptReason::AlreadyOn`](crate::PromptReason::AlreadyOn) then says that it had worked.
    ///
    /// Without an answer, [`Bellhop::start_sync`] goes on by itself, also after a restart of your
    /// app. Without that, [`Bellhop::wait_setup`] does.
    /// After [`PromptReason::NewInvite`](crate::PromptReason::NewInvite) there is no account, so
    /// ask for another invite and call [`Bellhop::retry_with_invite`]. In both cases the
    /// same words stay in use.
    ///
    /// When the user gives up, call anything else that begins, or [`Bellhop::cancel_setup`]. A
    /// lost answer can have left an empty account at the server. Its words then open only that
    /// one, and fail here with [`PromptReason::WordsInUse`](crate::PromptReason::WordsInUse).
    ///
    /// ```
    /// # use bellhop_sync::{CancelToken, PendingRecoveryWords};
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let bellhop = example::new_device(&server, data.path());
    /// # let (invite, server, cancel) = (server.invite(), server.address(), CancelToken::new());
    /// # let show = |words: &PendingRecoveryWords| assert_eq!(words.words().to_text().split(' ').count(), 24);
    /// # let ask_for = |_: [usize; 3]| example::three_words(&bellhop.prepare_first_recovery_words().unwrap());
    /// let words = bellhop.prepare_first_recovery_words()?;
    /// show(&words);                       // your user writes all 24 down
    /// let typed = ask_for(words.asked()); // and types three of them, such as numbers 3, 12 and 20
    /// bellhop.create_account(server, &invite, &typed, &cancel)?;
    /// assert!(bellhop.is_on());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn create_account(
        &self,
        server: &str,
        invite: &str,
        typed: &[impl AsRef<str>; 3],
        cancel: &CancelToken,
    ) -> Result<(), Error> {
        cancel.step()?;
        // Before the wait for a page that opens, so that a cancel meanwhile counts.
        let asked = self.asked();
        let new = self.first_words().as_ref().map(|it| it.new.clone());
        let Some(new) = new else {
            // This account can have used them.
            return Err(match self.load()?.1 {
                Some(Item::On { .. }) => Cause::HasAccount.into(),
                _ => Cause::OtherWords.into(),
            });
        };
        if !new.confirmed_by(typed) {
            return Err(Cause::OtherWords.into());
        }
        Ok(self.create_with(asked, server, invite, new.words(), Keys::random())?)
    }

    pub(crate) fn create_with(
        &self,
        asked: u64,
        server: &str,
        invite: &str,
        words: &RecoveryWords,
        keys: Keys,
    ) -> Result<(), Cause> {
        let words = &words.0;
        let way = self.way(server)?;
        let mut now = self.turn();
        let hash = words.token().hash();
        let (beginning, item) = self.load()?;
        match item {
            Some(Item::On { .. }) => return Err(Cause::HasAccount),
            // The server can have this account already.
            Some(Item::Creating {
                server: at,
                access,
                words,
                ..
            }) if (&*at, words) == (server, hash) => {
                let door = self.door(way, beginning);
                return self.make(now, door, access, invite, hash, false);
            }
            _ => {}
        }
        let (id, seed) = (DeviceId::random(), Secret::random());
        let this = member(id, self.0.config.name(), &seed);
        let bundle = KeyBundle {
            keys,
            members: vec![this, words.member()],
            exposed: false,
        };
        let access = Access::new(id, Token::random(), seed, bundle);
        let door = self.begin(&mut now, way, asked)?;
        self.new_state(&now, &door)?;
        self.make(now, door, access, invite, hash, false)
    }

    /// Goes on with what this device has begun, also after a restart of your app, and returns
    /// when there is something new to show. Call it when [`Bellhop::setup_stage`] says
    /// [`SetupStage::Creating`] or [`SetupStage::Joining`], until it says [`SetupProgress::Done`].
    ///
    /// It asks twice a second, or when a busy server says. Without an answer it says
    /// [`SetupProgress::Retrying`] and goes on. For a new account the pause then grows, up to
    /// [`Config::background_interval`]. [`Bellhop::start_sync`] finishes that one by itself, and
    /// this returns when it has. When the keychain is locked or the disk is full,
    /// it fails, and you call it again. [`PromptReason::NewCode`](crate::PromptReason::NewCode)
    /// says that this device is not in the account and never will be with this code, so join
    /// with a new one.
    ///
    /// After an error, such as when your user closed the page, the next call returns what holds
    /// then, also when it is nothing new. Without a beginning, and when this one ends meanwhile,
    /// it fails with [`ErrorAction::Ignore`](crate::ErrorAction::Ignore).
    pub fn wait_setup(&self, cancel: &CancelToken) -> Result<SetupProgress, Error> {
        let step = self.next_step(cancel);
        if step.is_err() {
            self.turn().shown = None; // The page that opens next has seen nothing.
        }
        Ok(step?)
    }

    fn next_step(&self, cancel: &CancelToken) -> Result<SetupProgress, Cause> {
        let beginning = self.0.keychain.beginning();
        loop {
            // Also between two calls, or a bad network would get requests without a pause.
            let last = self.turn().shown;
            if let Some((_, _, at, before)) = last.filter(|(it, ..)| *it == beginning) {
                let at = self.known().again.map_or(at, |(next, _)| next);
                cancel.pause(at.saturating_duration_since(Instant::now()), || {
                    self.0.keychain.beginning() == beginning && self.known().outcome() == before
                });
            }
            // From before the request, because the thread of `start_sync` can have the account or
            // a refusal during it. Then nobody waits.
            let before = self.known().outcome();
            let mut pause = PAUSE;
            let step = match self.go_on(None, Some(beginning), false, cancel) {
                Err(error) if error.can_retry() => {
                    pause = error.retry_after().unwrap_or(PAUSE);
                    SetupProgress::Retrying
                }
                step => step?,
            };
            if step == SetupProgress::Done {
                return Ok(step);
            }
            cancel.step()?;
            let mut now = self.turn();
            if self.0.keychain.beginning() != beginning {
                return Err(Cause::Left);
            }
            // The digits of a beginning never change, so its kind is enough. Another wait can
            // have ended since the request, and then nobody has seen it.
            let kind = discriminant(&step);
            let next = Instant::now() + pause;
            let last = now.shown.replace((beginning, kind, next, before));
            if last.is_none_or(|(at, last, ..)| (at, last) != (beginning, kind)) {
                return Ok(step);
            }
        }
    }

    /// Asks once, for an app with a loop of its own. Call it about every half second, and
    /// again after [`ErrorAction::RetryLater`](crate::ErrorAction::RetryLater). The rest is as
    /// in [`Bellhop::wait_setup`].
    pub fn poll_setup(&self, cancel: &CancelToken) -> Result<SetupProgress, Error> {
        Ok(self.go_on(None, None, false, cancel)?)
    }

    /// Goes on with another invite, after the server refused the one from
    /// [`Bellhop::create_account`]. The words are the same.
    ///
    /// The server is the one of [`SetupStage::Creating`]. When your user begins an account at
    /// another one meanwhile, this fails with [`ErrorAction::Ignore`](crate::ErrorAction::Ignore),
    /// and no server gets an invite that is not its own.
    /// At the same one, it goes on with the account that was begun last, with its words.
    pub fn retry_with_invite(
        &self,
        server: &str,
        invite: &str,
        cancel: &CancelToken,
    ) -> Result<(), Error> {
        // With an invite it is done, or an error.
        self.go_on(Some((server, invite)), None, false, cancel)?;
        Ok(())
    }

    /// With another invite, and only for this beginning, if there is one. `is_alone` says that
    /// no call of your app asked for it.
    fn go_on(
        &self,
        other: Option<(&str, &str)>,
        beginning: Option<u64>,
        is_alone: bool,
        cancel: &CancelToken,
    ) -> Result<SetupProgress, Cause> {
        cancel.step()?;
        let mut now = self.turn();
        if beginning.is_some_and(|it| it != self.0.keychain.beginning()) {
            return Err(Cause::Left);
        }
        if let Some(account) = self.opened(&mut now, false)? {
            let is_other = |(at, _)| at != &*account.connection.door.way.server;
            return match other.is_some_and(is_other) {
                true => Err(Cause::Left),
                false => Ok(SetupProgress::Done),
            };
        }
        let (door, joining) = match self.open_setup(&now).cloned() {
            Some((beginning, Item::Joining(joining))) if other.is_none() => (
                self.door(self.way(&joining.code.server)?, beginning),
                joining,
            ),
            Some((
                beginning,
                Item::Creating {
                    server,
                    access,
                    invite,
                    words,
                },
            )) => {
                let (at, invite) = other.unwrap_or((&server, &invite));
                if at != server {
                    return Err(Cause::Left);
                }
                if other.is_some() {
                    self.load()?; // An item that this app cannot read stays as it is.
                }
                let way = self.way(&server).map_err(Cause::Call);
                let way = way.inspect_err(|error| self.try_later(beginning, error))?;
                let door = self.door(way, beginning);
                self.make(now, door, access, invite, words, is_alone)?;
                return Ok(SetupProgress::Done);
            }
            _ => return Err(Cause::Left),
        };
        // Nobody waits for this request, such as a `disconnect`.
        drop(now);
        let answer = joining.step(&door, cancel);
        let mut now = self.turn();
        door.look()?;
        // Another thread was faster, and then the server knows no pairing any more.
        if now.account.is_some() {
            return Ok(SetupProgress::Done);
        }
        Ok(match answer? {
            ControlFlow::Break(access) => {
                self.turn_on(&mut now, door, access)?;
                SetupProgress::Done
            }
            ControlFlow::Continue(step) => step,
        })
    }

    /// Asks the server for the account, which it can have already. After an error it says when
    /// [`Bellhop::start_sync`] tries again, with the lock still held, or the error could count
    /// for the invite that comes next.
    fn make(
        &self,
        mut now: MutexGuard<'_, Now>,
        door: Door,
        access: Access,
        invite: &str,
        words: TokenHash,
        is_alone: bool,
    ) -> Result<(), Cause> {
        let beginning = door.beginning;
        let new = self.begin_making(&mut now, &door, &access, invite, words);
        let new = new.inspect_err(|error| self.try_later(beginning, error))?;
        // Nobody waits for this request, such as a `join_account`.
        drop(now);
        let made = door.ask::<()>(None, &Call::CreateAccount(new));
        let mut now = self.turn();
        let made = self.finish_making(&mut now, door, access, invite, is_alone, made.map(drop));
        made.inspect_err(|error| self.try_later(beginning, error))
    }

    /// Within one beginning, only the invite changes.
    fn has_invite(&self, now: &Now, invite: &str) -> bool {
        let setup = self.open_setup(now).map(|(_, item)| item);
        matches!(setup, Some(Item::Creating { invite: saved, .. }) if saved == invite)
    }

    fn begin_making(
        &self,
        now: &mut Now,
        door: &Door,
        access: &Access,
        invite: &str,
        words: TokenHash,
    ) -> Result<NewAccount, Cause> {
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
        if !self.has_invite(now, invite) {
            let item = Item::Creating {
                server: door.way.server.to_string(),
                access: access.clone(),
                invite: invite.to_owned(),
                words,
            };
            self.save(now, door, &item)?;
            now.setup = Some((door.beginning, item));
            *lock(&self.0.known) = Known::new(Standing::SettingUp(door.beginning), false);
            self.keeper().ring();
        }
        if let Some(first) = &mut *self.first_words() {
            // Whoever ends this beginning looks at them after that.
            door.look()?;
            first.account.get_or_insert(bundle.keys.account);
        }
        Ok(new)
    }

    fn finish_making(
        &self,
        now: &mut Now,
        door: Door,
        access: Access,
        invite: &str,
        is_alone: bool,
        made: Result<(), Cause>,
    ) -> Result<(), Cause> {
        door.look()?;
        // Another thread was faster.
        if now.account.is_some() {
            return Ok(());
        }
        // What the server says about an older invite is over.
        if made.is_err() && !self.has_invite(now, invite) {
            return Err(Cause::Left);
        }
        if let Err(Cause::Call(CallError::Refused(Refusal::WordsInUse))) = made {
            // The page that opens next has others.
            self.forget_sent_words();
        }
        made?;
        // Your user recovers an account, which this one must not end. The server has it already.
        if is_alone && self.recovers() {
            return Err(Cause::Left);
        }
        self.turn_on(now, door, access).map(drop)
    }

    /// Says when [`Bellhop::start_sync`] tries a new account once more: after a longer pause each
    /// time, up to [`Config::background_interval`]. It never does when only your user can help.
    fn try_later(&self, beginning: u64, error: &Cause) {
        use crate::error::{ErrorAction, PromptReason};
        let mut known = lock(&self.0.known);
        if known.standing != Standing::SettingUp(beginning) || known.is_refused {
            return;
        }
        let (now, most) = (Instant::now(), self.config().background_interval);
        let (next, last) = known.again.unwrap_or((now, Duration::ZERO));
        let pause = match error.action() {
            ErrorAction::Ignore => return,
            // Another thread has failed at the same time, and that counts once.
            ErrorAction::RetryLater(_) if error.retry_after().is_none() && next > now => return,
            ErrorAction::RetryLater(_) => {
                let longer = (last * 2).max(PAUSE).min(most);
                Some(error.retry_after().unwrap_or(longer))
            }
            ErrorAction::UpdateServer
            | ErrorAction::Fatal
            | ErrorAction::PromptUser(PromptReason::Storage) => Some(most),
            _ => None,
        };
        known.is_refused = pause.is_none();
        known.again = pause.map(|pause| (after(now, pause), pause));
        self.keeper().ring();
    }

    /// When [`Bellhop::start_sync`] tries a new account. It waits while your user looks at the
    /// devices of an account that recovery words open.
    pub(crate) fn next_try(&self, known: &Known) -> Option<Instant> {
        let at = known.again.filter(|_| !known.ask)?.0;
        (!self.recovers()).then_some(at)
    }

    /// Whether your user looks at an account that recovery words open, or waits for it.
    fn recovers(&self) -> bool {
        self.0.looks.load(Ordering::Relaxed) > 0 || self.pending_recovery().is_some()
    }

    /// One try with a new account, for [`Bellhop::start_sync`]. Nobody hears of an error but
    /// through the status.
    pub(crate) fn try_alone(&self, known: &Known, cancel: &CancelToken) {
        let Standing::SettingUp(beginning) = known.standing else {
            return;
        };
        let says = match self.go_on(None, Some(beginning), true, cancel) {
            Ok(_) | Err(Cause::Left | Cause::Cancelled) => return,
            Err(error) if error.can_retry() => None,
            Err(error) => Some(Status::fails(&error)),
        };
        let mut status = lock(&known.status);
        (status.state, status.error) = (SyncState::SettingUp, None);
        if let Some(fails) = says {
            fails(&mut status);
        }
    }

    /// Begins to join the account of the device that shows this code, at the server that
    /// the code names. It asks the server for nothing yet: call [`Bellhop::wait_setup`] until
    /// the device has joined. The same code again changes nothing, and another one takes its
    /// place.
    ///
    /// After [`PromptReason::Code`](crate::PromptReason::Code) this is no code, and after
    /// [`ErrorAction::UpdateApp`](crate::ErrorAction::UpdateApp) one of the two apps needs an
    /// update. When your app cannot use the server of the code, it is
    /// [`PromptReason::Address`](crate::PromptReason::Address). Each of these replaces nothing.
    ///
    /// This device must have no account: one that was removed calls
    /// [`Bellhop::disconnect`] first. For its changes that it had not sent, see "A recovery" in
    /// `FORMAT.md`.
    ///
    /// ```
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (laptop, _) = example::first_device(&server, &data.path().join("laptop"));
    /// # let bellhop = example::new_device(&server, &data.path().join("phone"));
    /// # let cancel = CancelToken::new();
    /// # let pairing = laptop.start_pairing(&cancel)?;
    /// # let code = pairing.code();
    /// # let other = cancel.clone();
    /// # let laptop = std::thread::spawn(move || pairing.wait(&other)?.confirm(&other));
    /// # let show = |digits: &str| assert!(!digits.is_empty());
    /// use bellhop_sync::{CancelToken, SetupProgress};
    ///
    /// bellhop.join_account(&code)?; // the text of the QR code
    /// loop {
    ///     match bellhop.wait_setup(&cancel)? {
    ///         SetupProgress::Compare(digits) => show(&digits), // the other device has them too
    ///         SetupProgress::Waiting | SetupProgress::Retrying => {}
    ///         SetupProgress::Done => break,
    ///     }
    /// }
    /// # laptop.join().unwrap()?;
    /// assert!(bellhop.is_on());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn join_account(&self, code: &str) -> Result<(), Error> {
        let code = PairingCode::parse(code).map_err(Cause::Keys)?;
        let asked = self.asked();
        let way = self.way(&code.server).map_err(Cause::Call)?;
        let mut now = self.turn();
        match self.load()?.1 {
            Some(Item::On { .. }) => return Err(Cause::HasAccount.into()),
            Some(Item::Joining(joining)) if joining.code == code => {
                now.shown = None;
                return Ok(());
            }
            _ => {}
        }
        let joining = Joining::new(code, self.0.config.name());
        let door = self.begin(&mut now, way, asked)?;
        self.new_state(&now, &door)?;
        self.save(&mut now, &door, &Item::Joining(joining.clone()))?;
        now.setup = Some((door.beginning, Item::Joining(joining)));
        Ok(())
    }

    /// Looks into the account of these recovery words, at this server.
    /// [`PromptReason::UnknownWords`](crate::PromptReason::UnknownWords) says that the server
    /// has none for them.
    ///
    /// Nothing changes before [`Recovery::finish_keeping`], so this also works on a device that
    /// still has an account, such as one that was removed. After [`Bellhop::cancel_setup`]
    /// or another call of this, a late answer is
    /// [`ErrorAction::Ignore`](crate::ErrorAction::Ignore).
    ///
    /// ```
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (laptop, typed) = example::first_device(&server, &data.path().join("laptop"));
    /// # let bellhop = example::new_device(&server, &data.path().join("phone"));
    /// # let (server, cancel) = (server.address(), CancelToken::new());
    /// # let ask_which_to_keep = |all: &[Device]| (all.len() == 1).then(Vec::<DeviceId>::new);
    /// # let mut asked = false;
    /// # let mut ask_for_new_words = || asked = true;
    /// use bellhop_sync::{CancelToken, Device, DeviceId, RecoveryWords, WordsState};
    ///
    /// let words = RecoveryWords::parse(&typed)?; // what your user typed from the paper
    /// let recovery = bellhop.start_recovery(server, &words, &cancel)?;
    /// // `None` when your user does not know one of the devices. Then stop: nothing has changed.
    /// if let Some(keep) = ask_which_to_keep(recovery.devices()) {
    ///     let words = recovery.finish_keeping(&keep, &cancel)?; // the other devices are out
    ///     if words.state == WordsState::Exposed {
    ///         ask_for_new_words(); // a device that is out can know the old ones
    ///     }
    /// }
    /// # assert!(asked && bellhop.is_on());
    /// # assert_eq!(bellhop.devices()?.len(), 1);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn start_recovery(
        &self,
        server: &str,
        words: &RecoveryWords,
        cancel: &CancelToken,
    ) -> Result<Recovery, Error> {
        self.0.looks.fetch_add(1, Ordering::Relaxed);
        let recovery = self.look_for(server, words, cancel);
        self.0.looks.fetch_sub(1, Ordering::Relaxed);
        self.keeper().ring();
        recovery
    }

    fn look_for(
        &self,
        server: &str,
        words: &RecoveryWords,
        cancel: &CancelToken,
    ) -> Result<Recovery, Error> {
        let beginning = self.0.keychain.beginning();
        let number = self.no_recovery();
        let cancels = self.cancels();
        let way = self.way(server).map_err(Cause::Call);
        let found =
            way.and_then(|it| Found::look(self.door(it, beginning), words, cancels, cancel));
        let mut last = lock(&self.0.recovery);
        if last.0 != number {
            return Err(Cause::Left.into());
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

    /// The last [`Bellhop::start_recovery`] that has not worked yet, for a window that your user
    /// closed and opened again. Show its devices once more: only the [`Recovery`] whose devices
    /// your user saw knows what a yes was about. It is gone when your app ends,
    /// after [`Bellhop::cancel_setup`], and when a try has begun and sync was turned off.
    #[must_use]
    pub fn pending_recovery(&self) -> Option<Recovery> {
        let found = lock(&self.0.recovery).1.clone()?;
        let is_open = found.is_open();
        is_open.then(|| Recovery::new(self.clone(), found))
    }

    pub(crate) fn turn(&self) -> MutexGuard<'_, Now> {
        lock(&self.0.now)
    }

    /// Without an account the state file says nothing. It has no keys in it, and the
    /// next one to look tries again.
    fn clean(&self) {
        let _ = State::remove(&self.0.config.state_file());
    }

    /// To an address that has worked before, so nobody can type a better one.
    fn saved_door(&self, server: &str, beginning: u64) -> Result<Door, Cause> {
        let refused = "the transport refuses the address that is saved";
        let way = self.way(server).map_err(|_| Cause::Config(refused))?;
        Ok(self.door(way, beginning))
    }

    fn way(&self, server: &str) -> Result<Way, CallError> {
        let (config, transport) = (&self.0.config, self.0.transport.clone());
        let limits = (config.request_timeout, config.max_answer_bytes);
        Way::new(transport, server, limits.0, limits.1)
    }

    fn door(&self, way: Way, beginning: u64) -> Door {
        Door {
            way,
            keychain: self.0.keychain.clone(),
            beginning,
            saves: true,
        }
    }

    /// [`Keychain::ends`], for [`Bellhop::begin`]. Ask before anything that waits.
    pub(crate) fn asked(&self) -> u64 {
        self.0.keychain.ends()
    }

    /// Ends what came before, and deletes what is not finished. That must not come back
    /// when this beginning fails.
    pub(crate) fn begin(&self, now: &mut Now, way: Way, asked: u64) -> Result<Door, Cause> {
        let door = self.door(way, self.0.keychain.begin(asked)?);
        now.beginning = door.beginning;
        now.close();
        self.stand(now, Standing::Off, false);
        State::remove(&self.0.config.state_file())?;
        Ok(door)
    }

    /// Starts with a new keychain item, and without what an earlier account left in the
    /// state file. The file comes first, so there is no item without one.
    pub(crate) fn turn_on(
        &self,
        now: &mut Now,
        door: Door,
        access: Access,
    ) -> Result<Arc<Account>, Cause> {
        door.look()?;
        // A keychain can say no and have the item, and the app can have the account
        // open by now. A new state file would pull the open one away.
        let setup = now.setup.take();
        let opened = self.opened(now, true).inspect_err(|_| now.setup = setup);
        let account = if let Some(account) = opened? {
            account
        } else {
            let state = self.new_state(now, &door)?;
            self.save(now, &door, &access.item(&door))?;
            self.keep(now, door, access, state)
        };
        self.no_recovery();
        Ok(account)
    }

    /// A keychain can say no and have the item.
    fn save(&self, now: &mut Now, door: &Door, item: &Item) -> Result<(), Cause> {
        let saved = door.save(item);
        if saved.is_err() {
            now.setup = None;
            self.stand(now, Standing::SettingUp(door.beginning), true);
        }
        saved
    }

    /// The file that [`Self::begin`] has emptied. From here on it stays, or a crash would make
    /// a setup look like one of an earlier installation.
    fn new_state(&self, now: &Now, door: &Door) -> Result<State, Cause> {
        let state = State::open(&self.0.config.state_file())?;
        self.stand(now, Standing::SettingUp(door.beginning), false);
        Ok(state)
    }

    fn keep(&self, now: &mut Now, door: Door, access: Access, state: State) -> Arc<Account> {
        // The next look corrects the file when the disk says no.
        door.note(|| drop(state.is_on(&door.way.server)));
        let standing = Standing::On(door.beginning);
        let account = Arc::new(Account::new(self.0.config.clone(), door, access, state));
        *lock(&self.0.known) = Known {
            standing,
            ask: false,
            again: None,
            is_refused: false,
            status: account.connection.status.clone(),
        };
        self.keeper().ring();
        self.forget_sent_words();
        now.setup = None;
        now.account = Some(account.clone());
        account
    }
}
