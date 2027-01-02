//! The short examples of the readme and the guide, so that the compiler sees them. A test in
//! `readme.rs` finds each of them here, whatever its spaces are.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bellhop_sync::{
    ApplyOutcome, Bellhop, BoxError, CancelToken, Config, Conflict, ConflictPolicy, ContentHash,
    DeviceId, Error, ErrorAction, FolderStore, FoundFile, Kv, MergeOutcome, OldFile,
    PendingRecoveryWords, ProblemKind, PromptReason, RetryReason, SecretStore, ServerHas, Status,
    SyncState, SyncedFolder, WaitingFile,
};

struct YourKeychain;

impl SecretStore for YourKeychain {
    fn load(&self) -> Result<Option<Vec<u8>>, BoxError> {
        Ok(None)
    }

    fn save(&self, _: &[u8]) -> Result<(), BoxError> {
        Ok(())
    }

    fn delete(&self) -> Result<(), BoxError> {
        Ok(())
    }
}

struct Window;

impl Window {
    fn show(&self, _: &Status) {}
}

/// The first steps of the readme and the website, as one device would run them.
#[expect(unused_variables)]
fn sync_a_note(
    (folder, server, invite): (&Path, &str, &str),
    show: impl Fn(&Status) + Send + 'static,
) -> Result<(), Error> {
    let cancel = CancelToken::new();
    // Each time your app starts, on every device
    let bellhop = Bellhop::open(Config::new(folder), YourKeychain)?;
    let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
    let sync = bellhop.start_sync(vec![Arc::new(notes.clone())], show)?;

    // Once, on the first device. Your user writes the 24 recovery words
    // down, and gives three of them back
    let words = bellhop.prepare_first_recovery_words()?;
    let typed = ask_three_back(&words);
    bellhop.create_account(server, invite, &typed, &cancel)?;

    // On the laptop
    notes.put("shopping.md", b"milk\nbread")?;

    // On the phone
    let note = notes.get("shopping.md")?;

    // On the phone
    notes.put("shopping.md", b"milk\nbread\nbutter")?;

    // On the laptop
    let note = notes.get("shopping.md")?;
    Ok(())
}

/// The five below are Bellhop's side of the readme's comparison with Etebase.
#[expect(unused_variables)]
fn sync_the_notes(bellhop: &Bellhop, show: impl Fn(&Status) + Send + 'static) -> Result<(), Error> {
    let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
    let sync = bellhop.start_sync(vec![Arc::new(notes.clone())], show)?;
    Ok(())
}

#[expect(unused_variables)]
#[rustfmt::skip]
fn merge_two_edits(bellhop: &Bellhop) -> Result<(), Error> {
    fn merge(old: &[u8], mine: &[u8], theirs: &[u8]) -> Vec<u8> {
        let cut = |text| <[u8]>::split(text, |it| *it == b'\n').collect();
        let [old, mine, theirs]: [Vec<_>; 3] = [old, mine, theirs].map(cut);
        // For unique lines. What one added stays, what one deleted goes
        let kept = theirs.iter()
            .filter(|it| mine.contains(it) || !old.contains(it));
        let added = mine.iter()
            .filter(|it| !theirs.contains(it) && !old.contains(it));
        kept.chain(added).copied().collect::<Vec<_>>().join(&b'\n')
    }

    let notes = bellhop.kv("notes", ConflictPolicy::merge_with(|it| {
        Some(merge(it.base?, it.local, it.remote))
    }))?;
    Ok(())
}

fn survive_a_restored_server() {
    // Nothing to implement.
    // Bellhop handles it.
}

fn lock_out_a_stolen_phone(bellhop: &Bellhop, phone: DeviceId) -> Result<(), Error> {
    // The next syncs encrypt every note with a new key
    let cancel = CancelToken::new();
    bellhop.remove_device(phone, &cancel)?;

    // The phone could misuse the old recovery words
    let words = bellhop.prepare_recovery_words(&cancel)?;
    let typed = ask_three_back(&words);
    bellhop.replace_recovery_words(&typed, &cancel)?;
    Ok(())
}

struct Photos;

impl FolderStore for Photos {
    // In your FolderStore: a large file waits on the server
    fn auto_download(&self, file: &WaitingFile) -> bool {
        file.size < 50_000_000
    }

    fn path_of(&self, name: &str) -> Result<PathBuf, BoxError> {
        Ok(Path::new("photos").join(name))
    }

    fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
        Ok(Vec::new())
    }

    fn read(&self, _: &str) -> Result<Option<Vec<u8>>, BoxError> {
        Ok(None)
    }

    fn back_up(&self, _: &OldFile<'_>) -> Result<(), BoxError> {
        Ok(())
    }

    fn apply_write(
        &self,
        _: &str,
        _: &[u8],
        _: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        Ok(ApplyOutcome::ChangedLocally)
    }

    fn apply_delete(&self, _: &str, _: ContentHash) -> Result<ApplyOutcome, BoxError> {
        Ok(ApplyOutcome::ChangedLocally)
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        Ok(conflict.keep_both_suffixed())
    }
}

fn play_a_long_video(photos: &SyncedFolder<Photos>) -> Result<(), Error> {
    let play = |_: Option<Vec<u8>>| ();
    let range = 0..1_000_000;
    // When your user plays it
    let cancel = CancelToken::new();
    let waiting = photos.waiting_files()?;
    if let Some(video) = waiting.iter().find(|it| it.name == "beach.mov") {
        play(photos.read_range(video, range, &cancel)?);
    }
    Ok(())
}

#[rustfmt::skip]
fn create_an_account(
    (bellhop, server, invite): (&Bellhop, &str, &str),
    (show, typed): (impl Fn(&PendingRecoveryWords), [String; 3]),
) -> Result<(), Error> {
    let cancel = CancelToken::new();
    show(&bellhop.prepare_first_recovery_words()?);            // the page with the words opens
    bellhop.create_account(server, invite, &typed, &cancel)?;  // your user gives three words back
    Ok(())
}

fn leave_videos_on_the_server<F: FolderStore>(photos: &SyncedFolder<F>) -> Result<(), Error> {
    let cancel = CancelToken::new();
    // The videos that are on the server and not on this device
    let videos = photos.waiting_files()?;
    // The first bytes of one, for your player, without a download
    if let Some(video) = videos.iter().find(|it| it.name == "beach.mov") {
        photos.read_range(video, 0..1_000_000, &cancel)?;
    }
    // Asks for all of it. The next syncs bring it
    photos.download("beach.mov")?;
    // Frees its room here, once the server has all of it. When the file has to stay, it returns false
    photos.remove_download("beach.mov", &cancel)?;
    Ok(())
}

#[rustfmt::skip]
fn show_waiting_files<F: FolderStore>(notes: &SyncedFolder<F>) -> Result<(), Error> {
    let cancel = CancelToken::new();
    let waiting = notes.waiting_files()?;             // offline too, and it can go to a window as JSON
    let start = notes.read_range(&waiting[0], 0..1_000_000, &cancel)?; // for a player, on a thread of its own
    notes.download(&waiting[0].name)?;                // the next sync gets it, also after a restart
    if !notes.delete_waiting(&waiting[1])? {
        // Nothing was deleted: a newer version has come, or it no longer waits. Show the list again.
    }
    if !notes.remove_download("trip.mov", &cancel)? {  // frees its room here, on a thread of its own
        // The file stays, such as with changes that are not on the server yet. Try again after a sync.
    }
    drop(start);
    Ok(())
}

#[rustfmt::skip]
fn change_a_setting(data_folder: &Path, name_from_the_system: String) -> Result<Bellhop, Error> {
    let mut config = Config::new(data_folder.join("sync"));
    config.device_name = name_from_the_system;
    let bellhop = Bellhop::open(config, YourKeychain)?;
    Ok(bellhop)
}

#[rustfmt::skip]
fn sync_by_itself(bellhop: &Bellhop, notes: Kv, window: Window) -> Result<(), Error> {
    let sync = bellhop.start_sync(vec![Arc::new(notes)], move |status| window.show(status))?;

    sync.mark_edited();           // after an edit in a storage of your own
    sync.sync_now();              // "Sync now", or the network is back
    sync.set_foreground(false);   // your user leaves the app, and true when they come back
    sync.cancel_current_sync();   // stops the sync that runs
    Ok(())
}

fn ask_three_back(_: &PendingRecoveryWords) -> [String; 3] {
    Default::default()
}
fn show_off() {}
fn show_setup() {}
fn show_last_sync(_: Option<SystemTime>) {}
fn show_syncing() {}
fn show(_: &str, _: ErrorAction) {}
fn show_problem(_: Option<&str>, _: Option<&str>, _: &str) {}
fn show_waiting(_: RetryReason, _: Option<Duration>) {}
fn ask(_: PromptReason) {}

#[rustfmt::skip]
fn show_status(bellhop: &Bellhop) {
    let status = bellhop.status();
    match status.state {
        SyncState::Off => show_off(),
        SyncState::SettingUp => show_setup(), // setup_stage() says which one
        SyncState::Idle => show_last_sync(status.last_sync),
        SyncState::Syncing => show_syncing(),
        SyncState::Failed(action) => show(action.sentence(), action),
    }
    for problem in status.problems() {
        show_problem(problem.collection.as_deref(), problem.record.as_deref(), &problem.sentence);
    }
}

enum Answer {
    BringBack,
    DeleteEverywhere,
    Later,
}
fn ask_about(_: &[String], _: &[String]) -> Answer {
    Answer::Later
}

#[rustfmt::skip]
fn a_folder_is_gone<F: FolderStore>(bellhop: &Bellhop, notes: &SyncedFolder<F>) -> Result<(), Error> {
    let (mut comes, mut missing) = (Vec::new(), Vec::new());
    for problem in bellhop.status().problems() {
        match problem.kind { // with several folders, look at `problem.collection` too
            ProblemKind::FolderGone(ServerHas::Nothing) => missing.extend(problem.record),
            ProblemKind::FolderGone(_) => comes.extend(problem.record),
            _ => {}
        }
    }
    match ask_about(&comes, &missing) {
        Answer::BringBack => comes.iter().try_for_each(|name| notes.bring_back(name)),
        Answer::DeleteEverywhere => comes.iter().chain(&missing).try_for_each(|name| notes.mark_deleted(name)),
        Answer::Later => Ok(()), // the records wait
    }
}

struct Numbers;

#[rustfmt::skip]
impl Numbers {
    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        // Example for an app whose record names are numbers.
        let copy = (conflict.copy_number >> 64).to_string();
        Ok(MergeOutcome::KeepBoth { copy, content: conflict.remote.to_vec() })
    }
}

#[rustfmt::skip]
fn after_an_error(error: &Error) {
    match error.action() {
        ErrorAction::RetryLater(reason) => show_waiting(reason, error.retry_after()),
        ErrorAction::PromptUser(reason) => ask(reason),
        action => show(action.sentence(), action), // or one branch for each row below
    }
}
