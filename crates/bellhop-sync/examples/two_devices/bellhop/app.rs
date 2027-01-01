//! What the laptop and the phone share: your own storage, your windows and the start of the app.
//! With Bellhop.
#![allow(dead_code)]

use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use bellhop_sync::{
    ApplyOutcome, BackupDir, Bellhop, BoxError, CancelToken, Config, Conflict, ConflictPolicy,
    ContentHash, FolderStore, FoundFile, Kv, MergeOutcome, OldFile, PendingRecoveryWords,
    SecretStore, SetupProgress, SetupStage, Status, SyncGuard, SyncedFolder, WaitingFile,
};

// ---------------------------------------------------------------- your own storage

/// Everything that this example makes lies here, and git ignores it.
pub const DATA: &str = "target/two-devices";

/// Replaces a file in one step, so that a crash leaves the old or the new one.
pub fn write_file(path: &Path, content: &[u8]) -> io::Result<()> {
    let new = path.with_extension("new");
    let mut file = fs::File::create(&new)?;
    file.write_all(content)?;
    file.sync_all()?;
    fs::rename(&new, path)?;
    fs::File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
}

/// The secret of this device. A real app puts it into the system's keychain.
pub struct Secret(PathBuf);

impl SecretStore for Secret {
    fn load(&self) -> Result<Option<Vec<u8>>, BoxError> {
        match fs::read(&self.0) {
            Ok(secret) => Ok(Some(secret)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, secret: &[u8]) -> Result<(), BoxError> {
        Ok(write_file(&self.0, secret)?)
    }

    fn delete(&self) -> Result<(), BoxError> {
        match fs::remove_file(&self.0) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

/// A folder with videos. Bellhop moves large files itself, so it never reads, writes or merges
/// one through these methods.
pub struct Photos {
    folder: PathBuf,
    backups: BackupDir,
}

impl FolderStore for Photos {
    fn scan(&self) -> Result<Vec<FoundFile>, BoxError> {
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "not a name in Unicode")?;
            if entry.file_type()?.is_file() && !name.starts_with('.') {
                let mut file = FoundFile::new(name, entry.path());
                file.large = true;
                found.push(file);
            }
        }
        Ok(found)
    }

    /// The name comes from another device, and must not lead out of the folder.
    fn path_of(&self, name: &str) -> Result<PathBuf, BoxError> {
        if name.starts_with('.') || Path::new(name).file_name() != Some(name.as_ref()) {
            return Err("this is not a name for a file here".into());
        }
        Ok(self.folder.join(name))
    }

    // In your FolderStore: a large file waits on the server
    fn auto_download(&self, file: &WaitingFile) -> bool {
        file.size < 50_000_000
    }

    fn back_up(&self, old: &OldFile<'_>) -> Result<(), BoxError> {
        self.backups.save(old)
    }

    fn read(&self, _: &str) -> Result<Option<Vec<u8>>, BoxError> {
        Err("this folder has only large files".into())
    }

    fn apply_write(
        &self,
        _: &str,
        _: &[u8],
        _: Option<ContentHash>,
    ) -> Result<ApplyOutcome, BoxError> {
        Err("this folder has only large files".into())
    }

    fn apply_delete(&self, _: &str, _: ContentHash) -> Result<ApplyOutcome, BoxError> {
        Err("this folder has only large files".into())
    }

    fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
        Ok(conflict.keep_both_suffixed())
    }
}

// -------------------------------------------------- your windows, here a terminal

pub fn ask(question: &str) -> String {
    println!("{question}");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).expect("a terminal");
    answer.trim().to_owned()
}

pub fn show(status: &Status) {
    println!("Sync: {:?}", status.state);
}

pub fn play(bytes: Option<Vec<u8>>) {
    println!("{} bytes for the player", bytes.map_or(0, |it| it.len()));
}

/// Shows the 24 recovery words, and asks for three of them.
pub fn ask_three_back(words: &PendingRecoveryWords) -> [String; 3] {
    println!("Write these words down:\n{}", *words.words().to_text());
    loop {
        let typed = words
            .asked()
            .map(|number| ask(&format!("Type word {number}:")));
        if words.confirmed_by(&typed) {
            return typed;
        }
    }
}

/// Waits for something that the sync brings.
pub fn wait_for<T>(mut look: impl FnMut() -> Result<Option<T>, BoxError>) -> Result<T, BoxError> {
    println!("Waiting for the sync.");
    loop {
        if let Some(found) = look()? {
            return Ok(found);
        }
        thread::sleep(Duration::from_millis(500));
    }
}

// ------------------------------------------------------- when your app starts

fn merge(old: &[u8], mine: &[u8], theirs: &[u8]) -> Vec<u8> {
    let cut = |text| <[u8]>::split(text, |it| *it == b'\n').collect();
    let [old, mine, theirs]: [Vec<_>; 3] = [old, mine, theirs].map(cut);
    // For unique lines. What one added stays, what one deleted goes
    let kept = theirs
        .iter()
        .filter(|it| mine.contains(it) || !old.contains(it));
    let added = mine
        .iter()
        .filter(|it| !theirs.contains(it) && !old.contains(it));
    kept.chain(added).copied().collect::<Vec<_>>().join(&b'\n')
}

/// All that one device has open.
pub struct App {
    pub bellhop: Bellhop,
    pub notes: Kv,
    pub lists: Kv,
    pub photos: SyncedFolder<Photos>,
    pub sync: SyncGuard,
}

/// Waits until this device has its account, also when the app was closed in between.
pub fn finish_setup(bellhop: &Bellhop, cancel: &CancelToken) -> Result<(), BoxError> {
    loop {
        match bellhop.setup_stage()? {
            SetupStage::On { .. } => return Ok(()),
            SetupStage::Creating { .. } | SetupStage::Joining { .. } => {
                if let SetupProgress::Compare(digits) = bellhop.wait_setup(cancel)? {
                    println!("The laptop has to show {digits}");
                }
            }
            _ => {
                return Err("this device has no account, or one from an older installation".into());
            }
        }
    }
}

impl App {
    pub fn list(&self) -> Result<Option<String>, BoxError> {
        let list = self.lists.get("shopping.md")?;
        Ok(list.map(|it| String::from_utf8_lossy(&it).into_owned()))
    }

    /// Adds a line to the list. When a sync changes the list meanwhile, it starts over.
    pub fn add(&self, line: &str) -> Result<(), BoxError> {
        loop {
            let old = self.lists.get("shopping.md")?.ok_or("no list")?;
            let new = [&old[..], b"\n", line.as_bytes()].concat();
            let expected = Some(ContentHash::of(&old));
            let done = self.lists.put_if_unchanged("shopping.md", &new, expected)?;
            if done != ApplyOutcome::ChangedLocally {
                return Ok(());
            }
        }
    }
}

pub fn open(folder: &str, device_name: &str) -> Result<App, BoxError> {
    let folder = Path::new(DATA).join(folder);
    fs::create_dir_all(folder.join("photos"))?;
    let mut config = Config::new(folder.join("bellhop"));
    config.device_name = device_name.to_owned();
    let bellhop = Bellhop::open(config, Secret(folder.join("secret")))?;

    // Merge two edits
    let lists = bellhop.kv(
        "lists",
        ConflictPolicy::merge_with(|it| Some(merge(it.base?, it.local, it.remote))),
    )?;

    // Play a long video
    let month = Duration::from_hours(30 * 24);
    let photos = bellhop.synced_folder(
        "photos",
        Photos {
            folder: folder.join("photos"),
            backups: BackupDir::new(folder.join("backups"), month, 10_000_000_000),
        },
    )?;

    // Sync the notes. It waits until this device has an account.
    let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
    let sync = bellhop.start_sync(
        vec![
            Arc::new(notes.clone()),
            Arc::new(lists.clone()),
            Arc::new(photos.clone()),
        ],
        show,
    )?;

    // Survive a restored server: nothing to implement
    Ok(App {
        bellhop,
        notes,
        lists,
        photos,
        sync,
    })
}
