//! One value for the window of an app.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use crate::devices::RecoveryWordsStatus;
use crate::engine::{PausedDeletes, SyncReport};
use crate::error::{Cause, ErrorAction};

/// What sync does on this device, from [`Bellhop::status`](crate::Bellhop::status).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Status {
    /// What to show first, such as an icon. The other fields say more.
    pub state: SyncState,
    /// When the last sync began that came to its end. An edit since then has not gone out, so
    /// show it as a time, and never as "all synced".
    pub last_sync: Option<SystemTime>,
    /// The address of the account's server, also before the first sync after a start.
    pub server: Option<String>,
    /// The text of the error behind [`SyncState::Failed`], for a report and not for your user.
    pub error: Option<String>,
    /// Of the last sync without an error, since the start of your app.
    pub report: Option<Arc<SyncReport>>,
    /// What the last sync wrote or deleted in your app, or tried to, also when it failed.
    pub changed: Arc<HashSet<RecordId>>,
    /// Once the account is open, from the first sync after a start.
    pub recovery_words: Option<RecoveryWordsStatus>,
    /// The server wants no call before this.
    pub(crate) busy_until: Option<Instant>,
}

/// What sync does now on this device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncState {
    /// Nothing syncs, because this device has no account or because your user has not said yet
    /// what becomes of an old one. [`Bellhop::setup_stage`](crate::Bellhop::setup_stage) tells
    /// the two apart. The app's records work as always.
    #[default]
    Off,
    /// A creation or a pairing has begun: [`Bellhop::start_sync`](crate::Bellhop::start_sync)
    /// goes on with the first, [`Bellhop::wait_setup`](crate::Bellhop::wait_setup) with both, and [`Bellhop::cancel_setup`](crate::Bellhop::cancel_setup) ends it.
    SettingUp,
    /// This device has an account, and no sync runs now. [`Status::last_sync`] says when the
    /// last one began that came to its end.
    Idle,
    /// A sync runs now. Most take a moment, so show it only after a second.
    Syncing,
    /// The last sync ended with an error, or the last try of
    /// [`Bellhop::start_sync`](crate::Bellhop::start_sync) to finish a new account. [`ErrorAction::sentence`] is for your user, and
    /// [`Status::error`] for you.
    Failed(ErrorAction),
}

/// A record and its collection. For a [`Kv`](crate::Kv), the name is the key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RecordId {
    /// The name of the collection, as your app gave it.
    pub collection: String,
    /// The name of the record in it.
    pub name: String,
}

/// A record that did not sync, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FailedRecord {
    /// The record that did not sync.
    pub record: RecordId,
    /// Why, in English. An error of your own store is here with its text.
    pub reason: String,
    /// Where the file of a synced folder is, or where it was when it is missing.
    pub path: Option<PathBuf>,
    /// Only when its folder is gone.
    pub(crate) server_has: Option<ServerHas>,
}

pub(crate) const LOST_FILE: &str = "the server does not have this file";
pub(crate) const TAKEN: &str = "something else has its place";
pub(crate) const FOLDER_GONE: &str = "its folder is not there";
pub(crate) const NOT_A_RECORD: &str = "its file is there, and is no record now";

impl FailedRecord {
    /// Whether the record is stored, and only its file is not on the server any more. A device
    /// that has the file can send it again.
    #[must_use]
    pub fn is_lost_file(&self) -> bool {
        self.reason == LOST_FILE
    }
}

/// Something that did not sync, or that waits for your user.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Problem {
    /// What it is, for a `match` in your app.
    pub kind: ProblemKind,
    /// The collection that it is about. There is none for a count over all collections.
    pub collection: Option<String>,
    /// The name of the record that it is about, when it is about one.
    pub record: Option<String>,
    /// Where the record's file is or was, for one of a synced folder.
    pub path: Option<PathBuf>,
    /// For your user, in English, when your app has no words of its own for this kind.
    pub sentence: String,
}

/// What [`SyncedFolder::bring_back`](crate::SyncedFolder::bring_back) can bring. Bellhop does not
/// know which other devices have it already, or what changed here after the last look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerHas {
    /// What this device has last read, or something newer.
    Latest,
    /// A version without an edit from this device.
    Older,
    /// Nothing, because the record was never sent, because the server has lost its file, or because
    /// another device deleted it without an edit from this one.
    /// [`SyncedFolder::mark_deleted`](crate::SyncedFolder::mark_deleted) ends the problem.
    Nothing,
}

/// For the words or a button of your app. The names are those in [`SyncReport`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProblemKind {
    /// Many deletions at once. Ask your user, and pass this value to
    /// [`Bellhop::approve_deletes`](crate::Bellhop::approve_deletes) after a yes.
    Paused(PausedDeletes),
    /// With the reason.
    Failed(String),
    /// [`Problem::path`] has a file of a synced folder, and `scan` does not name it any more.
    NotARecord,
    /// The folder of [`Problem::path`] is gone, or another one has its place. Ask your user, and
    /// call [`SyncedFolder::bring_back`](crate::SyncedFolder::bring_back) or
    /// [`SyncedFolder::mark_deleted`](crate::SyncedFolder::mark_deleted). It ends by itself when
    /// the folder is back.
    FolderGone(ServerHas),
    /// The record is larger than the server takes, or the account is full. Your user makes it
    /// smaller, or makes room.
    NoRoom,
    /// A newer version of your app wrote the record. Your user updates this one.
    NeedsUpdate,
    /// How many records.
    TooLarge(usize),
    /// How many versions.
    RefusedVersions(usize),
}

impl Status {
    /// The text is made here, before anybody has the lock: an error of the app writes it, and
    /// could ask for the status itself.
    pub(crate) fn fails(error: &Cause) -> impl FnOnce(&mut Self) + use<> {
        let (state, error) = (SyncState::Failed(error.action()), Some(error.to_string()));
        move |status| (status.state, status.error) = (state, error)
    }

    /// [`SyncReport::problems`] of the last report.
    ///
    /// ```
    /// # use bellhop_sync::PausedDeletes;
    /// # use bellhop_sync::testing::{MemoryServer, example};
    /// # let (server, data) = (MemoryServer::new(), tempfile::tempdir()?);
    /// # let (bellhop, _) = example::first_device(&server, &data.path().join("sync"));
    /// # let folder = data.path().join("notes");
    /// # let files = bellhop.synced_folder("notes", example::YourFiles::new(&folder))?;
    /// # std::fs::create_dir(folder.join("trips"))?;
    /// # std::fs::write(folder.join("trips/rome.md"), "by train")?;
    /// # let cancel = bellhop_sync::CancelToken::new();
    /// # bellhop.sync_if_on(&[&files], &cancel)?;
    /// # std::fs::remove_dir_all(folder.join("trips"))?;
    /// # bellhop.sync_if_on(&[&files], &cancel)?;
    /// # let your_user_agrees = |_: &PausedDeletes| true;
    /// # let mut gone = Vec::new();
    /// # let mut show_a_button_for = |_: Option<String>, name: Option<String>| gone.extend(name);
    /// # let show = |_: &str| unreachable!();
    /// use bellhop_sync::ProblemKind;
    ///
    /// for problem in bellhop.status().problems() {
    ///     match problem.kind {
    ///         ProblemKind::Paused(deletes) if your_user_agrees(&deletes) => {
    ///             bellhop.approve_deletes(&deletes)?;
    ///         }
    ///         ProblemKind::FolderGone(_) => show_a_button_for(problem.collection, problem.record),
    ///         _ => show(&problem.sentence),
    ///     }
    /// }
    /// # assert_eq!(gone, ["trips/rome.md"]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn problems(&self) -> Vec<Problem> {
        (self.report.as_ref()).map_or_else(Vec::new, |report| report.problems())
    }
}

impl SyncReport {
    /// One sentence for each thing that your user or your app has to do something about. The
    /// other fields need nobody.
    #[must_use]
    pub fn problems(&self) -> Vec<Problem> {
        let of = |kind, record: &RecordId, sentence: String, path| Problem {
            kind,
            collection: Some(record.collection.clone()),
            record: Some(record.name.clone()),
            path,
            sentence,
        };
        let some = |kind, collection, sentence: &str, count: usize| Problem {
            kind,
            collection,
            record: None,
            path: None,
            sentence: format!("{sentence}: {count}."),
        };
        let mut all = Vec::new();
        all.extend(self.paused.iter().map(|paused| {
            let sentence = match paused.outgoing {
                true => "Deletions on your other devices that wait for your yes",
                false => "Deletions on this device that wait for your yes",
            };
            let collection = Some(paused.collection.clone());
            let kind = ProblemKind::Paused(paused.clone());
            some(kind, collection, sentence, paused.count)
        }));
        all.extend(self.failed.iter().map(|it| {
            let sentence = format!("This does not sync now: {}.", it.reason);
            let kind = match (it.server_has, &*it.reason) {
                (Some(has), _) => ProblemKind::FolderGone(has),
                (_, NOT_A_RECORD) => ProblemKind::NotARecord,
                (_, reason) => ProblemKind::Failed(reason.into()),
            };
            of(kind, &it.record, sentence, it.path.clone())
        }));
        let no_room = "This is too large, or your account is full.";
        let no_room = |it| of(ProblemKind::NoRoom, it, no_room.into(), None);
        all.extend(self.no_room.iter().map(no_room));
        let update = "This needs a newer version of this app.";
        let update = |it| of(ProblemKind::NeedsUpdate, it, update.into(), None);
        all.extend(self.needs_update.iter().map(update));
        let mut versions = |count, kind: fn(usize) -> ProblemKind, sentence| {
            all.extend((count > 0).then(|| some(kind(count), None, sentence, count)));
        };
        let update = "Records that need a newer version of this app";
        versions(self.too_large, ProblemKind::TooLarge, update);
        let wrong = "Versions from the server that cannot be right";
        versions(self.refused_versions, ProblemKind::RefusedVersions, wrong);
        all
    }
}
