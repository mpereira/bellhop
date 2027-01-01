//! What the laptop and the phone share: your own storage, your windows, the sync and the start of
//! the app. With Etebase.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use std::{fs, io, thread};

use etebase::error::{Error, Result};
use etebase::fs_cache::FileSystemCache;
use etebase::managers::{CollectionManager, ItemManager};
use etebase::utils::randombytes;
use etebase::{Account, Client, Collection, FetchOptions, Item, ItemMetadata};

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

/// The notes of this device, and what changed offline. Etebase's cache holds the notes. The other
/// three are yours: which ones changed, which versions this device knows, and the content that
/// each one had after the last sync.
pub struct Local {
    cache: FileSystemCache,
    items: ItemManager,
    notes: String,
    folder: PathBuf,
    here: HashMap<String, Item>,
    changed: HashSet<String>,
    known: HashSet<String>,
}

fn read_lines(path: &Path) -> HashSet<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn write_lines(path: &Path, lines: &HashSet<String>) -> Result<()> {
    let text: Vec<_> = lines.iter().map(String::as_str).collect();
    Ok(write_file(path, text.join("\n").as_bytes())?)
}

impl Local {
    fn open(
        cache: FileSystemCache,
        items: ItemManager,
        notes: &str,
        folder: &Path,
    ) -> Result<Self> {
        fs::create_dir_all(folder.join("old"))?;
        let mut here = HashMap::new();
        for saved in cache.item_list_raw(notes)? {
            let item = items.cache_load(&saved?)?;
            here.insert(item.uid().to_owned(), item);
        }
        let changed = read_lines(&folder.join("changed"));
        let known = read_lines(&folder.join("known"));
        let (notes, folder) = (notes.to_owned(), folder.to_owned());
        Ok(Self {
            cache,
            items,
            notes,
            folder,
            here,
            changed,
            known,
        })
    }

    fn keep(&mut self, item: &Item) -> Result<()> {
        self.cache
            .item_set_with_content(&self.items, &self.notes, item)?;
        self.here.insert(item.uid().to_owned(), item.clone());
        Ok(())
    }

    /// Your user has changed a note.
    pub fn edit(&mut self, item: &Item) -> Result<()> {
        self.changed.insert(item.uid().to_owned());
        write_lines(&self.folder.join("changed"), &self.changed)?;
        self.keep(item)
    }

    pub fn find(&self, name: &str) -> Option<Item> {
        let is_it = |it: &&Item| it.meta().is_ok_and(|meta| meta.name() == Some(name));
        self.here.values().find(is_it).cloned()
    }

    pub fn edited(&self) -> Vec<Item> {
        self.changed
            .iter()
            .filter_map(|id| self.here.get(id))
            .cloned()
            .collect()
    }

    fn all(&self) -> Vec<Item> {
        self.here.values().cloned().collect()
    }

    /// The server has this version.
    fn sent(&mut self, item: &Item) -> Result<()> {
        self.keep(item)?;
        self.known.insert(item.etag().to_owned());
        write_lines(&self.folder.join("known"), &self.known)?;
        write_file(&self.folder.join("old").join(item.uid()), &item.content()?)?;
        self.changed.remove(item.uid());
        write_lines(&self.folder.join("changed"), &self.changed)
    }

    /// Another device has sent this version. An edit that waits stays, and finds the conflict
    /// when it goes out.
    fn save(&mut self, item: &Item) -> Result<()> {
        if self.changed.contains(item.uid()) {
            Ok(())
        } else {
            self.sent(item)
        }
    }

    /// Two devices have changed a note. This edit becomes a new note, and the other version comes
    /// with the next fetch.
    fn keep_both(&mut self, item: &Item) -> Result<()> {
        let name = format!("{} (copy)", item.meta()?.name().unwrap_or("note"));
        let copy = self
            .items
            .create(ItemMetadata::new().set_name(Some(name)), &item.content()?)?;
        self.edit(&copy)?;
        self.changed.remove(item.uid());
        write_lines(&self.folder.join("changed"), &self.changed)
    }

    fn had(&self, etag: &str) -> bool {
        self.known.contains(etag)
    }

    fn last_synced(&self, uid: &str) -> Result<Vec<u8>> {
        Ok(fs::read(self.folder.join("old").join(uid)).unwrap_or_default())
    }

    /// Notes that a sync has begun. After a crash or an error, this stays.
    fn begin(&self) -> Result<()> {
        Ok(write_file(&self.folder.join("halfway"), b"")?)
    }

    fn end(&self) -> Result<()> {
        Ok(fs::remove_file(self.folder.join("halfway"))?)
    }

    fn is_halfway(&self) -> bool {
        self.folder.join("halfway").exists()
    }

    fn stoken(&self) -> Option<String> {
        let saved = self
            .cache
            .collection_load_stoken(&self.notes)
            .ok()
            .flatten();
        saved.filter(|it| !it.is_empty())
    }

    fn save_stoken(&self, stoken: Option<&str>) {
        let saved = self
            .cache
            .collection_save_stoken(&self.notes, stoken.unwrap_or_default());
        saved.expect("the disk works");
    }
}

// -------------------------------------------------- your windows, here a terminal

pub fn ask(question: &str) -> String {
    println!("{question}");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).expect("a terminal");
    answer.trim().to_owned()
}

fn show(local: &Local) {
    println!(
        "{} notes, {} not sent yet",
        local.all().len(),
        local.edited().len()
    );
}

pub fn play(bytes: &[u8]) {
    println!("{} bytes for the player", bytes.len());
}

// ------------------------------------------------------------------ 1. Sync the notes

fn exchange(items: &ItemManager, local: &mut Local) -> Result<()> {
    // Send what changed here
    for item in local.edited() {
        match items.transaction(vec![&item].into_iter(), None) {
            Ok(()) => local.sent(&item)?,
            Err(Error::Conflict(_)) => local.keep_both(&item)?,
            Err(error) => return Err(error),
        }
    }

    // Fetch what changed elsewhere
    let mut stoken = local.stoken();
    loop {
        let since = FetchOptions::new().stoken(stoken.as_deref());
        let page = items.list(Some(&since))?;
        for item in page.data() {
            local.save(item)?;
        }
        stoken = page.stoken().map(str::to_owned);
        local.save_stoken(stoken.as_deref());
        if page.done() {
            return Ok(());
        }
    }
}

// ------------------------------------------------------------------ 2. Merge two edits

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

fn send_merged(items: &ItemManager, local: &mut Local, item: Item) -> Result<()> {
    // Send an `item` of the first scenario
    let mut mine = item;
    let mut base = local.last_synced(mine.uid())?;
    while let Err(why) = items.transaction(vec![&mine].into_iter(), None) {
        let Error::Conflict(_) = why else {
            return Err(why);
        };
        // Another device was faster. Merge, and try again.
        let mut theirs = items.fetch(mine.uid(), None)?;
        let content = theirs.content()?;
        theirs.set_content(&merge(&base, &mine.content()?, &content))?;
        base = content;
        mine = theirs;
    }
    local.sent(&mine)?;
    Ok(())
}

// --------------------------------------------------------- 3. Survive a restored server

fn send_again(
    collections: &CollectionManager,
    notes: &Collection,
    items: &ItemManager,
    local: &mut Local,
) -> Result<()> {
    // What did the server lose?
    let before = collections.fetch(notes.uid(), None)?;
    let all = local.all();
    let mut lost = Vec::new();
    for some in all.chunks(200) {
        let theirs = items.fetch_multi(some.iter().map(Item::uid), None)?;
        for item in some {
            let same = |it: &&Item| it.uid() == item.uid();
            match theirs.data().iter().find(same).map(Item::etag) {
                Some(etag) if etag == item.etag() => {}
                Some(etag) if !local.had(etag) => local.keep_both(item)?,
                _ => lost.push(item),
            }
        }
    }

    // Send it again. After a conflict, start over
    let since = FetchOptions::new().stoken(before.stoken());
    items.batch(lost.into_iter(), Some(&since))?;

    // Fetch everything anew
    local.save_stoken(None);
    Ok(())
}

// --------------------------------------------------------------------- all of them

/// One sync.
pub fn sync(
    collections: &CollectionManager,
    notes: &Collection,
    items: &ItemManager,
    local: &mut Local,
) -> Result<()> {
    // The server says `bad_stoken` when it is older than this device
    let stoken = local.stoken();
    let since = FetchOptions::new().stoken(stoken.as_deref()).limit(1);
    let is_older = match items.list(Some(&since)) {
        Ok(_) => false,
        Err(Error::Http(why)) if why.contains("bad_stoken") => true,
        Err(error) => return Err(error),
    };
    // After a sync that stopped halfway, the stoken is older than the notes, and says too little
    let must_compare = is_older || local.is_halfway();
    local.begin()?;
    if must_compare {
        send_again(collections, notes, items, local)?;
    }

    // The list is merged, and of every other note both versions stay
    for item in local.edited() {
        if item.meta()?.name() == Some("shopping.md") {
            send_merged(items, local, item)?;
        }
    }
    exchange(items, local)?;
    local.end()
}

/// Waits for something that the sync brings.
pub fn wait_for<T>(mut look: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    println!("Waiting for the sync.");
    loop {
        if let Some(found) = look()? {
            return Ok(found);
        }
        thread::sleep(Duration::from_millis(500));
    }
}

// ------------------------------------------------------- when your app starts

/// All that one device has open.
pub struct App {
    pub client: Client,
    pub account: Account,
    pub notes: Collection,
    pub items: ItemManager,
    pub videos: ItemManager,
    pub local: Arc<Mutex<Local>>,
    pub sync: Sync,
}

impl App {
    pub fn list(&self) -> Result<Option<String>> {
        let list = self
            .local
            .lock()
            .expect("no panic in the app")
            .find("shopping.md");
        let content = list.map(|it| it.content()).transpose()?;
        Ok(content.map(|it| String::from_utf8_lossy(&it).into_owned()))
    }

    /// Adds a line to the list. A sync waits for the lock, so it changes nothing meanwhile.
    pub fn add(&self, line: &str) -> Result<()> {
        let mut local = self.local.lock().expect("no panic in the app");
        let no_list = || Error::Generic("no list".to_owned());
        let mut list = local.find("shopping.md").ok_or_else(no_list)?;
        let new = [&list.content()?[..], b"\n", line.as_bytes()].concat();
        list.set_content(&new)?;
        local.edit(&list)
    }
}

/// `enter` makes the account or signs in, the first time that the app starts here.
pub fn open(
    server: &str,
    folder: &str,
    enter: impl FnOnce(Client) -> Result<Account>,
) -> Result<App> {
    let client = Client::new("my-app", server)?;
    let folder = &Path::new(DATA).join(folder);
    fs::create_dir_all(folder)?;
    let cache = FileSystemCache::new(folder, "anna")?;

    // The key of the saved account belongs into the system's keychain in a real app
    let secret = folder.join("secret");
    let account = if let Ok(key) = fs::read(&secret) {
        cache.load_account(&client, Some(&key))?
    } else {
        let account = enter(client.clone())?;
        save_account(&cache, &secret, &account)?;
        account
    };

    let collections = account.collection_manager()?;
    let notes = collection(&collections, "notes")?;
    let videos = collections.item_manager(&collection(&collections, "videos")?)?;
    let items = collections.item_manager(&notes)?;

    cache.collection_set(&collections, &notes)?;
    let of_local = collections.item_manager(&notes)?;
    let local = Local::open(cache, of_local, notes.uid(), &folder.join("local"))?;
    let local = Arc::new(Mutex::new(local));
    let of_sync = collections.item_manager(&notes)?;
    let sync = Sync::start(collections, notes.clone(), of_sync, local.clone());
    Ok(App {
        client,
        account,
        notes,
        items,
        videos,
        local,
        sync,
    })
}

pub fn save_account(cache: &FileSystemCache, secret: &Path, account: &Account) -> Result<()> {
    let key = randombytes(32);
    cache.save_account(account, Some(&key))?;
    Ok(write_file(secret, &key)?)
}

/// The collection of this kind. The first device makes it.
fn collection(collections: &CollectionManager, kind: &str) -> Result<Collection> {
    if let Some(there) = collections.list(kind, None)?.data().first() {
        return Ok(there.clone());
    }
    let new = collections.create(kind, ItemMetadata::new().set_name(Some(kind)), b"")?;
    collections.upload(&new, None)?;
    Ok(new)
}

/// Syncs every five seconds from a thread of its own, until it is dropped.
pub struct Sync {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Sync {
    fn start(
        collections: CollectionManager,
        notes: Collection,
        items: ItemManager,
        local: Arc<Mutex<Local>>,
    ) -> Self {
        let (stop, stopped) = mpsc::channel();
        let thread = thread::spawn(move || {
            loop {
                let mut local = local.lock().expect("no panic in the app");
                if let Err(error) = sync(&collections, &notes, &items, &mut local) {
                    println!("Trying again: {error}");
                }
                show(&local);
                drop(local);
                let wait = stopped.recv_timeout(Duration::from_secs(5));
                if wait != Err(mpsc::RecvTimeoutError::Timeout) {
                    return;
                }
            }
        });
        Self {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for Sync {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
