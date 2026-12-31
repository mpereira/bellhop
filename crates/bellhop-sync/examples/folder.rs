//! Keeps a folder in sync, as an example of a collection. An image is a large file,
//! which goes to the server's store for files, and everything else is a note.
//!
//! ```text
//! folder create <folder> <server> <invite>
//! folder pair <folder>
//! folder join <another folder> <code>
//! folder sync <folder>
//!
//! folder devices <folder>                  the list, and when each one last synced
//! folder remove <folder> <name or code>    takes a device out
//! folder new-words <folder>                replaces the recovery words
//! folder recover <new folder> <server>     asks for the recovery words
//! folder off <folder>                      turns sync off here
//! folder delete-account <folder>           for all devices
//! ```
//!
//! **The keys lie in a plain file.** An app must keep them in the system's
//! keychain.

#[path = "folder/devices.rs"]
mod devices;

use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use bellhop_sync::{
    ApplyOutcome, BackupDir, Bellhop, BoxError, CancelToken, Config, Conflict, ContentHash,
    DeleteAccountOutcome, Device, ErrorAction, FolderStore, FoundFile, Joiner, MergeOutcome,
    OldFile, PendingRecoveryWords, PromptReason, RecordState, RecordStore, RecoveryWords,
    RecoveryWordsStatus, SecretStore, SetupProgress, SetupStage, SyncReport, WordsState,
    WrittenWords,
};
pub use devices::{delete_account, devices, new_words, off, recover, remove, typed_back};

type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

/// Holds the example's own files. Names that start with a dot do not sync.
const OWN: &str = ".bellhop";

/// An editor that saves can take a file away for a moment. After this time it is deleted.
const MISSING_TIME: Duration = Duration::from_secs(2);

/// For this long, a user can get back what another device replaced or deleted.
const KEEP_FOR: Duration = Duration::from_secs(30 * 86_400);

/// The files of a folder. A file's name is its path in the folder.
pub struct Texts(pub PathBuf);

/// Each file with its name. One that is not Unicode gets a name such as `./"\xFF.md"`, which no
/// file that syncs can have. Bellhop refuses its path, and names it in each report.
pub fn files_in(path: &Path) -> Result<Vec<(String, PathBuf)>> {
    // An unmounted folder is an error, and not a folder without files.
    fs::metadata(path.join(OWN))?;
    let mut files = Vec::new();
    let mut folders = vec![path.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                let file = entry.path();
                let name = file.strip_prefix(path)?;
                let name = name.to_str().map_or(format!("./{name:?}"), str::to_owned);
                files.push((name, file));
            }
        }
    }
    Ok(files)
}

/// Whether a file goes to the store for files, without a limit for its size.
fn is_image(name: &str) -> bool {
    let end = Path::new(name).extension().unwrap_or_default();
    let ends = ["gif", "heic", "jpeg", "jpg", "png", "webp"];
    ends.iter().any(|it| end.eq_ignore_ascii_case(it))
}

/// The name came from another device, and must not lead out of the folder: not with "..",
/// and not through a link. Nor to another file that the system takes for the same, such as
/// "Plan.md" for "plan.md".
fn file_in(folder: &Path, name: &str) -> Result<PathBuf> {
    let safe = Path::new(name).components().all(|part| match part {
        Component::Normal(part) => !part.to_string_lossy().starts_with('.'),
        _ => false,
    });
    if !safe || name.is_empty() {
        return Err(format!("{name:?} is not a name for a file here").into());
    }
    let mut parts = Path::new(name).ancestors();
    let there = parts.find(|part| folder.join(part).symlink_metadata().is_ok());
    let there = there.ok_or("the folder is not there")?;
    if folder.join(there).canonicalize()? != folder.canonicalize()?.join(there) {
        return Err(
            format!("the folder has another file or a link in the place of {name:?}").into(),
        );
    }
    Ok(folder.join(name))
}

fn read_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Replaces a file in one step, so that a crash leaves the old or the new one.
fn write_file(path: &Path, content: &[u8]) -> Result<()> {
    let folder = path.parent().ok_or("the file has no folder")?;
    fs::create_dir_all(folder)?;
    let file = path.file_name().ok_or("the file has no name")?;
    let new = folder.join(format!(".{}.new", file.to_string_lossy()));
    let mut out = fs::File::create(&new)?;
    out.write_all(content)?;
    out.sync_all()?;
    fs::rename(&new, path)?;
    Ok(fs::File::open(folder)?.sync_all()?)
}

impl FolderStore for Texts {
    fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
        let found = |(name, path): (String, PathBuf)| {
            let mut found = FoundFile::new(&*name, path);
            found.large = is_image(&name);
            found
        };
        Ok(files_in(&self.0)?.into_iter().map(found).collect())
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, BoxError> {
        Ok(read_file(&file_in(&self.0, name)?)?)
    }

    fn path_of(&self, name: &str) -> Result<PathBuf, BoxError> {
        file_in(&self.0, name)
    }

    fn back_up(&self, old: &OldFile<'_>) -> Result<(), BoxError> {
        BackupDir::new(self.0.join(OWN).join("backups"), KEEP_FOR, 0).save(old)
    }

    fn apply_write(
        &self,
        name: &str,
        content: &[u8],
        expected: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        self.apply(name, expected, |file| write_file(file, content))
    }

    fn apply_delete(&self, name: &str, expected: ContentHash) -> Result<ApplyOutcome, BoxError> {
        self.apply(name, Some(expected), |file| Ok(fs::remove_file(file)?))
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        // Two devices changed one file, and both versions stay.
        Ok(conflict.keep_both_suffixed())
    }

    fn delete_after(&self) -> Duration {
        MISSING_TIME
    }
}

impl Texts {
    /// Another program can still write between this look and the change. An app that owns its
    /// storage does both in one transaction.
    fn apply(
        &self,
        name: &str,
        expected: Option<ContentHash>,
        change: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<ApplyOutcome, BoxError> {
        let file = file_in(&self.0, name)?;
        let now = read_file(&file)?.map(|content| ContentHash::of(&content));
        if now != expected {
            return Ok(ApplyOutcome::ChangedLocally);
        }
        change(&file)?;
        Ok(ApplyOutcome::Applied)
    }
}

/// The device's secret in a plain file. An app uses the keychain instead.
struct SecretFile(PathBuf);

impl SecretStore for SecretFile {
    fn load(&self) -> Result<Option<Vec<u8>>, BoxError> {
        Ok(read_file(&self.0)?)
    }

    fn save(&self, secret: &[u8]) -> Result<(), BoxError> {
        write_file(&self.0, secret)
    }

    fn delete(&self) -> Result<(), BoxError> {
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

fn bellhop(folder: &Path) -> Result<Bellhop> {
    let name = fs::canonicalize(folder)?;
    let name = name.file_name().unwrap_or_default().to_string_lossy();
    let mut config = Config::new(folder.join(OWN));
    config.device_name = name.into_owned();
    config.max_record_bytes = 50_000_000;
    config.max_answer_bytes = 140_000_000;
    // No other sync comes soon, so this one moves all large files.
    config.file_time = Duration::from_hours(24);
    let secret = SecretFile(folder.join(OWN).join("secret.json"));
    Ok(Bellhop::open(config, secret)?)
}

/// The same for a folder that need not be there yet.
fn new(folder: &Path) -> Result<Bellhop> {
    fs::create_dir_all(folder)?;
    bellhop(folder)
}

/// Opens a folder that `create` or `join` made. It also goes on with one of them that
/// got no answer.
fn open(folder: &Path) -> Result<Bellhop> {
    let bellhop = bellhop(folder)?;
    match bellhop.setup_stage()? {
        SetupStage::Off => return Err("the folder has no account".into()),
        // Somebody deleted Bellhop's own files. An app asks its user here.
        SetupStage::Leftover { .. } => bellhop.resume_account()?,
        _ => {}
    }
    match bellhop.poll_setup(&CancelToken::new())? {
        SetupProgress::Done => Ok(bellhop),
        _ => Err("nobody has said yes in the other folder yet".into()),
    }
}

/// Makes an account. When the server refuses the invite, it asks for another one
/// and tries again with the same words and keys. A user has written the words
/// down, and two accounts must never have the same ones.
pub fn create(
    folder: &Path,
    server: &str,
    invite: &str,
    words: &PendingRecoveryWords,
    typed: &[String; 3],
    another: impl FnMut() -> Result<String>,
) -> Result<()> {
    let bellhop = new(folder)?;
    let result = bellhop.create_account(server, invite, words, typed, &CancelToken::new());
    until_accepted(&bellhop, server, result, another)
}

/// Goes on with an account that this folder began to make, with a new invite.
pub fn create_again(
    folder: &Path,
    invite: &str,
    another: impl FnMut() -> Result<String>,
) -> Result<()> {
    let bellhop = bellhop(folder)?;
    let SetupStage::Creating { server } = bellhop.setup_stage()? else {
        return Err("this folder began no account".into());
    };
    let result = bellhop.retry_with_invite(&server, invite, &CancelToken::new());
    until_accepted(&bellhop, &server, result, another)
}

fn until_accepted(
    bellhop: &Bellhop,
    server: &str,
    mut result: Result<(), bellhop_sync::Error>,
    mut another: impl FnMut() -> Result<String>,
) -> Result<()> {
    let is_refused = |error: &bellhop_sync::Error| {
        error.action() == ErrorAction::PromptUser(PromptReason::NewInvite)
    };
    while result.as_ref().is_err_and(is_refused) {
        let invite = another().or_else(|error| {
            // Else the folder would count as one with an account.
            bellhop.disconnect()?;
            Err(error)
        })?;
        result = bellhop.retry_with_invite(server, &invite, &CancelToken::new());
    }
    Ok(result?)
}

/// Shows a code, waits for another folder to read it, and asks for a yes.
pub fn pair(
    folder: &Path,
    show: impl FnOnce(&str),
    same: impl FnOnce(&Joiner) -> Result<bool>,
) -> Result<()> {
    let cancel = CancelToken::new();
    let pairing = open(folder)?.start_pairing(&cancel)?;
    show(&pairing.code());
    let joiner = pairing.wait(&cancel)?;
    if same(&joiner)? {
        joiner.confirm(&cancel)?;
    }
    Ok(())
}

/// It asks by itself, because it has to end when there is no answer for a long time. A page
/// that your user can close calls [`Bellhop::wait_setup`].
pub fn join(folder: &Path, code: &str, show: impl FnOnce(&str)) -> Result<()> {
    let bellhop = new(folder)?;
    bellhop.join_account(code)?;
    // It stays on the screen, so once is enough.
    let mut show = Some(show);
    wait(PATIENCE, || {
        Ok(match bellhop.poll_setup(&CancelToken::new())? {
            SetupProgress::Waiting => None,
            SetupProgress::Compare(digits) => {
                if let Some(show) = show.take() {
                    show(&digits);
                }
                None
            }
            SetupProgress::Retrying => None,
            SetupProgress::Done => Some(()),
        })
    })
}

/// How long the server may give no answer until a call ends.
const PATIENCE: Duration = Duration::from_secs(120);

/// Asks every half second, or when a busy server says, until there is something. Only a
/// request without an answer is worth another one.
pub fn wait<T>(
    patience: Duration,
    mut ask: impl FnMut() -> Result<Option<T>, bellhop_sync::Error>,
) -> Result<T> {
    let mut offline = None;
    loop {
        let mut pause = Duration::from_millis(500);
        match ask() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => offline = None,
            Err(error) => {
                let is_new = offline.is_none();
                let since = offline.get_or_insert_with(Instant::now);
                pause = error.retry_after().unwrap_or(pause);
                let can_retry = matches!(error.action(), ErrorAction::RetryLater(_));
                if !can_retry || since.elapsed() + pause >= patience {
                    return Err(error.into());
                }
                if is_new {
                    eprintln!("Trying again: {error}");
                }
            }
        }
        std::thread::sleep(pause);
    }
}

pub fn sync(folder: &Path) -> Result<SyncReport> {
    let bellhop = open(folder)?;
    let files = bellhop.synced_folder("files", Texts(folder.to_owned()))?;
    // Bellhop has to see that a file is missing for this long, or that nobody writes to an image
    // any more. An app that goes on running only syncs again, but each command here is a process of
    // its own.
    let there = Texts(folder.to_owned()).scan()?;
    let waits = |(name, state): &(String, RecordState)| match state {
        RecordState::Blocked(_) => true,
        RecordState::Deleted => false,
        _ => (there.iter().find(|it| it.name == *name)).is_none_or(|it| it.large),
    };
    if files.list()?.iter().any(waits) {
        std::thread::sleep(MISSING_TIME);
    }
    let report = bellhop.sync_if_on(&[&files], &CancelToken::new())?;
    Ok(report.ok_or("sync was turned off")?)
}

/// Asks the user at the terminal.
fn ask(question: &str) -> Result<String> {
    println!("{question}");
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer)? == 0 {
        return Err("nobody answers".into());
    }
    Ok(answer.trim().to_owned())
}

fn ask_word(at: usize) -> Result<String> {
    ask(&format!("Type word {at}:"))
}

fn create_and_ask(folder: &Path, server: &str, invite: &str) -> Result<()> {
    let another = || {
        println!("The invite is not valid or was used. Keep the words, and type another.");
        match ask("An empty line gives up:")?.as_str() {
            "" => Err("no account was made, so throw the words away".into()),
            invite => Ok(invite.to_owned()),
        }
    };
    let bellhop = new(folder)?;
    match bellhop.setup_stage()? {
        SetupStage::Creating { server: at } if at == server => {
            println!("The words that you wrote down before are the right ones.");
            create_again(folder, invite, another)
        }
        // Before the user writes down words that nobody needs.
        SetupStage::On { .. } | SetupStage::Leftover { .. } => {
            Err("the folder has an account".into())
        }
        _ => {
            // Before other words, so that nothing goes on with the first ones.
            bellhop.disconnect()?;
            let words = PendingRecoveryWords::random();
            println!("Write these words down:\n");
            show_words(words.words());
            let typed = typed_back(&words, ask_word)?;
            create(folder, server, invite, &words, &typed, another)
        }
    }
}

fn show_words(words: &RecoveryWords) {
    println!("{}\n", *words.to_text());
    println!("This is paper {}. Write that on it too.", words.short_id());
}

fn show_devices(devices: &[Device], words: RecoveryWordsStatus) {
    for device in devices {
        let days = |day: SystemTime| day.elapsed().map_or(0, |ago| ago.as_secs() / 86_400);
        let synced = match device.last_synced.map(days) {
            _ if device.is_this_one => "this one".to_owned(),
            None => "never synced, as far as this one knows".to_owned(),
            Some(0) => "last synced today".to_owned(),
            Some(days) => format!("last synced {days} days ago"),
        };
        let new = if device.is_new { ", new" } else { "" };
        println!("{}  {}  {synced}{new}", device.short_id(), device.name);
    }
    if let Some(code) = words.short_id() {
        println!("Paper {code} has the recovery words.");
    }
    // Two papers can have one code, so each sentence also says which ones are older.
    let mut papers = words.written_short_ids();
    match words.written {
        None => {}
        Some(WrittenWords::KeepAll) => println!("Keep each of these: {}.", papers.join(", ")),
        Some(WrittenWords::KeepNewest) => {
            let newest = papers.pop().unwrap_or_default();
            println!("Paper {newest}, the newest from here, counts.");
            if !papers.is_empty() {
                println!("Destroy those from before it: {}.", papers.join(", "));
            }
        }
        Some(WrittenWords::DiscardAll) => {
            let papers = papers.join(", ");
            println!("Newer words are in use. These papers from before are void: {papers}.");
        }
    }
    match words.state {
        WordsState::Current => {}
        WordsState::Exposed | WordsState::Missing => println!("Now run new-words."),
        WordsState::Replaced => {
            println!("Another device has new recovery words. If you do not, run new-words.");
        }
    }
}

fn new_words_and_ask(folder: &Path) -> Result<()> {
    let show = |words: &RecoveryWords| {
        println!("Write these new words down:\n");
        show_words(words);
    };
    let say = || println!("The new words work. Destroy the paper with the old ones.");
    new_words(folder, show, ask_word, say)
}

fn recover_and_ask(folder: &Path, server: &str) -> Result<()> {
    let words = RecoveryWords::parse(&ask("Type the 24 recovery words on one line:")?)?;
    let state = recover(folder, server, &words, |devices| {
        let mut keep = Vec::new();
        for device in devices {
            let (name, code) = (&device.name, device.short_id());
            let question = format!("Do you still have {name:?} ({code})? [y, n, or ? if unknown]");
            match ask(&question)?.as_str() {
                "y" => keep.push(device.id),
                "n" => {}
                // Replaced words can lead to an account that somebody else made.
                _ => return Err("stopped, and nothing has changed".into()),
            }
        }
        Ok(keep)
    })?;
    match state {
        WordsState::Current => Ok(()),
        _ => new_words_and_ask(folder),
    }
}

const USE: &str = "use: folder create <folder> <server> <invite> | pair <folder> \
    | join <folder> <code> | sync <folder> | devices <folder> \
    | remove <folder> <name or code> | new-words <folder> \
    | recover <folder> <server> | off <folder> | delete-account <folder>";

/// Lets one command at a time into a folder, until this is dropped. Else one that waits
/// for its user could bring an account back that another one has turned off. An app
/// has one [`Bellhop`] instead, which takes care of that.
pub fn alone(folder: &Path) -> Result<fs::File> {
    let own = fs::File::open(folder)
        .map_err(|error| format!("the folder {}: {error}", folder.display()))?;
    own.try_lock()
        .map_err(|_| "another command is at work in this folder")?;
    Ok(own)
}

#[allow(dead_code)] // The tests of the server use the rest of this file.
fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let Some(folder) = words.get(1).map(Path::new) else {
        return Err(USE.into());
    };
    if let ["create", _, _, _] | ["join", _, _] | ["recover", _, _] = words[..] {
        fs::create_dir_all(folder)?;
    }
    let _alone = alone(folder)?;
    match words[..] {
        ["create", _, server, invite] => create_and_ask(folder, server, invite),
        ["pair", _] => pair(
            folder,
            |code| {
                println!(
                    "Run this in a second terminal. If two is a device already, name another folder:\n\n\
                     cargo run -p bellhop-sync --example folder -- join two {code}\n"
                );
            },
            |joiner| {
                Ok(ask(&format!(
                    "{:?} shows {}? [y/N]",
                    joiner.name(),
                    joiner.digits()
                ))? == "y")
            },
        ),
        ["join", _, code] => join(folder, code, |digits| {
            println!("Answer y on the other side if it shows {digits}");
        }),
        ["sync", _] => {
            println!("{:#?}", sync(folder)?);
            Ok(())
        }
        ["devices", _] => devices(folder, show_devices),
        ["remove", _, device] => {
            remove(folder, device)?;
            println!("{device} is out. It could misuse the recovery words, so you need new ones.");
            new_words_and_ask(folder)
        }
        ["new-words", _] => new_words_and_ask(folder),
        ["recover", _, server] => recover_and_ask(folder, server),
        ["off", _] => {
            off(folder)?;
            println!(
                "Sync is off, and the files stay. The others show this device until you remove it."
            );
            Ok(())
        }
        ["delete-account", _] => {
            if ask("This ends sync on all devices. Each one keeps its files. Type delete:")?
                != "delete"
            {
                return Err("nothing was deleted".into());
            }
            println!(
                "{}",
                match delete_account(folder)? {
                    DeleteAccountOutcome::Deleted => "The account is deleted.",
                    DeleteAccountOutcome::GoneOrRemoved =>
                        "Sync is off here. The account was gone, or this device was out of it.",
                }
            );
            Ok(())
        }
        _ => Err(USE.into()),
    }
}
