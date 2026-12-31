<h1 align="center">
  <img src="docs/cover.webp" width="800" alt="Bellhop: end-to-end encrypted sync. The mascot, a red panda in a bellhop's uniform, carries a locked suitcase from a laptop to a phone. Both show the same shopping list.">
</h1>

<p align="center">
  <strong>End-to-end encrypted sync for notes, photos and videos</strong>
  <br>
  Rust library and server &middot; 14,613 lines
</p>

<p align="center">
  <a href="https://bellhop.knowie.ai">Website</a>
  &middot;
  <a href="ARCHITECTURE.md">Architecture</a>
  &middot;
  <a href="docs/quickstart.md">Quickstart</a>
  &middot;
  <a href="docs/how-it-works.md">How it works</a>
  &middot;
  <a href="docs/app.md">App guide</a>
  &middot;
  <a href="docs/deploy.md">Deploy</a>
  &middot;
  <a href="THREAT_MODEL.md">Threat model</a>
</p>

A small Rust library for your app, and one Postgres server for all your users. Bellhop encrypts their data on the device before it sends it.

> [!WARNING]
> **Early stage: use at your own risk.** Only [Knowie](https://www.knowie.ai) uses Bellhop in production so far, and it has not had an independent security audit. Read the [threat model](#threat-model) to see what it protects and where it falls short.

## Sync a note in six small steps

These steps show the next release, 0.3. For 0.2.0, take [its readme](https://github.com/mpereira/bellhop/blob/v0.2.0/README.md).

### 1. Add the library

Bellhop is one Rust crate in your app.

```bash
cargo add bellhop-sync
```

### 2. Start a server

Docker runs it on your computer, and only for this computer. For a real phone, [deploy a server](docs/deploy.md). The last line prints an invite code for your first user.

```bash
mkdir -p bellhop-try && cd bellhop-try &&
curl -fLO https://github.com/mpereira/bellhop/raw/v0.2.0/deploy/try/docker-compose.yml &&
curl -fLO https://github.com/mpereira/bellhop/raw/v0.2.0/deploy/try/bellhop.toml &&
docker compose up -d &&
docker compose run --rm server invite
```

### 3. Open Bellhop

Your app does this each time it starts, on every device.

```rust
let bellhop = Bellhop::open(Config::new(folder), YourKeychain)?;
let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
let sync = bellhop.start_sync(vec![Arc::new(notes.clone())], show)?;
```

### 4. Create the account

Once, on the first device. Your user writes the 24 recovery words down, and gives three of them back. The next device [scans a code](#your-user-buys-a-new-phone) instead.

```rust
let words = bellhop.prepare_first_recovery_words()?;
let typed = ask_three_back(&words);
bellhop.create_account(server, invite, &typed, &cancel)?;
```

### 5. Write a note on the laptop

Bellhop sees the edit and syncs it. A few seconds later, the phone reads the same note.

```rust
// On the laptop
notes.put("shopping.md", b"milk\nbread")?;

// On the phone
let note = notes.get("shopping.md")?;
```

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/sync-dark.svg">
  <img src="docs/sync-light.svg" alt="A laptop shows the note Shopping, milk, bread. It uploads the encrypted note to the server, which has no key and stores opaque bytes. A phone with the key downloads and decrypts the same note.">
</picture>

### 6. Edit it on the phone

Your user adds butter. The edit goes back to the laptop the same way. When another device can edit the same note meanwhile, save with [`put_if_unchanged`](docs/app.md#where-the-records-are). It overwrites no newer edit.

```rust
// On the phone
notes.put("shopping.md", b"milk\nbread\nbutter")?;

// On the laptop
let note = notes.get("shopping.md")?;
```

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/sync-back-dark.svg">
  <img src="docs/sync-back-light.svg" alt="The phone shows the note Shopping, milk, bread, and a new line, plus butter. It uploads the encrypted edit to the server, which has no key and stores opaque bytes. The laptop with the key downloads and decrypts it, and shows the same new line.">
</picture>

[The full quickstart](docs/quickstart.md) &middot; [App guide](docs/app.md) &middot; [Deploy a server](docs/deploy.md)

## Large videos can stay on the server

Photos and videos are files in a folder, which your app opens with `bellhop.synced_folder()`. Your app decides which files each device downloads. The others stay on your server, and your user still sees them.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/large-file-dark.svg">
  <img src="docs/large-file-light.svg" alt="1. Put a video in the folder on the laptop; Bellhop encrypts it and sends it in parts, after the notes. 2. The phone lists it without a download; the app decides which files come by themselves. 3. Play it from the server; only the parts being watched come down, and each one is checked first. 4. Free the room and keep the file, after a download: the server confirms that it has every part, and then the phone lets go.">
</picture>

**List it.** The phone knows the video, and has not downloaded it.

```rust
let videos = photos.waiting_files()?;
```

**Play it.** Only the part that your user watches comes down.

```rust
if let Some(video) = videos.iter().find(|it| it.name == "beach.mov") {
    photos.read_range(video, 0..1_000_000, &cancel)?;
}
```

**Download it.** The next syncs bring it. Then it plays offline too.

```rust
photos.download("beach.mov")?;
```

**Free the room.** The server confirms that it has the whole video. Then the phone lets go of it. The call returns `false` while the video has to stay, such as with a change that the server does not have yet.

```rust
photos.remove_download("beach.mov", &cancel)?;
```

Large files need a file store that speaks S3. So far, only [Garage](https://garagehq.deuxfleurs.fr) is tested.

[Files guide](docs/files.md) &middot; [The calls for your app](docs/app.md#large-files-that-stay-on-the-server)

## One key, and only your user's devices have it

The devices of your user share that key. So what happens when a device is new, lost or stolen? Bellhop does the work, and your app shows the screens.

### Your user buys a new phone

The laptop gives it the key.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/add-device-dark.svg">
  <img src="docs/add-device-light.svg" alt="1. New phone scans a single-use pairing code on the laptop. 2. Phone sends its public key (an open padlock) through the server. 3. Both show a six-digit verification code; confirm on the laptop only if they match, because a swapped key matches by chance once in a million. 4. Laptop seals the account key to the phone's public key. The server relays the box without opening it.">
</picture>

The phone scans a code on the laptop. Both show six digits. When they are the same, your user says yes. When they are not, somebody else is trying to get in. The laptop sends the key in a locked box. Your server carries the box, and can't open it.

### Your user loses every device

24 recovery words on paper bring everything back.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/lose-devices-dark.svg">
  <img src="docs/lose-devices-light.svg" alt="1. When creating an account, write down 24 recovery words. 2. Later, all devices are gone while the server still holds encrypted notes. 3. Entering the words on a new phone removes the lost devices in the same step. 4. The phone downloads and decrypts your notes, then shows new recovery words.">
</picture>

When the account is new, your user writes down 24 recovery words. Later, all devices are gone. Your server still has the notes and photos, locked. The words open the account on a new phone. The lost devices are shut out, and the app shows new words.

Without a device and without the words, nobody can open the account. You can't either.

### Your user's phone is stolen

They take it off the list, and the key changes.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/remove-device-dark.svg">
  <img src="docs/remove-device-light.svg" alt="1. Remove the lost phone from a device you still control. 2. The laptop rotates the account key and sends it only to remaining devices. 3. Next sync re-encrypts your notes under the new key. 4. The lost phone only has the old key and cannot read new versions.">
</picture>

On the laptop, your user removes the stolen phone, and writes down new words. The laptop makes a new key. When it syncs, it locks its notes again with that key. The stolen phone can't read anything new. It keeps what was on it.

Photos and videos from before are not locked again, so the stolen phone could still open them with a copy of your file store. And [a thief who also controls your server](THREAT_MODEL.md#a-device-that-was-removed) can still change notes, and read those that a device writes before it hears of the removal.

[How it works, step by step](docs/how-it-works.md#the-hard-part-is-the-account-key) &middot; [Every byte of it](FORMAT.md)

## The rest is a few calls

Your app writes the screens. Bellhop syncs on a thread of its own, and tells your app what to show.

- **It syncs by itself.** Soon after an edit, and every few seconds while your user is there. Your app needs no timer.
- **[One status for your window](docs/app.md#what-to-show).** Off, setting up, idle, syncing or failed. Each problem comes with a sentence for your user.
- **[Each error says what to do](docs/app.md#after-an-error).** Try again, ask your user, or update the app. One `match` covers every call.
- **Deleted, or only away?** A file that an editor moves for a moment is no deletion. Before a file is replaced, your app keeps a backup.

### Where are your records?

Without a storage of your own, Bellhop keeps the records. A folder of files stays a folder of files. With your own database, you implement one trait.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/app-parts-dark.svg">
  <img src="docs/app-parts-light.svg" alt="Your app picks one place for each collection of records. With nothing yet, it calls bellhop.kv() and Bellhop keeps the records. For a folder of files, it calls bellhop.synced_folder() and implements FolderStore. For its own database, it implements RecordStore. It always implements SecretStore for the OS keychain. Its screens call start_sync() and status(). bellhop-sync talks HTTPS through a reverse proxy to bellhop-server, which stores encrypted rows in Postgres, and moves the encrypted parts of large files to an optional file store.">
</picture>

| Your app has | What it uses | What you write |
| --- | --- | --- |
| Nothing yet | [`bellhop.kv()`](docs/app.md#where-the-records-are) keeps the records in a SQLite file in your app's folder, with sync and without it | No storage |
| A folder of files | [`bellhop.synced_folder()`](docs/app.md#files-that-other-programs-change-too) tells a deleted file from one that is away for a moment, and moves [large files](docs/app.md#large-files-in-a-folder) | The trait `FolderStore` |
| A database of its own | The sync works on your records directly | The trait `RecordStore` |

`keep_both()` says what happens when two devices edit one note at the same time. There are also `keep_one()` and `merge_with(…)`. `Config::new` has the standard values, and an app can use [its own](docs/app.md#settings).

With a database of its own, your app implements `RecordStore`. It always implements `SecretStore`, for the OS keychain:

```rust
impl RecordStore for YourNotes {
    fn collection_name(&self) { … }                   // stable collection name across devices, e.g. "notes"
    fn direction(&self) { … }                         // optional: send-only or receive-only
    fn list(&self) { … }                              // existing records (with hashes) and deleted records
    fn read(&self, name) { … }                        // read one record's bytes
    fn apply_write(&self, name, content, expected) { … }  // write only if the current hash is `expected`
    fn apply_delete(&self, name, expected) { … }      // the same for a deletion
    fn merge(&self, conflict) { … }                   // merge two versions, or keep both
}

impl SecretStore for YourKeychain {
    fn load(&self) { … }
    fn save(&self, secret) { … }
    fn delete(&self) { … }
}
```

<details>
<summary>Pair two devices and sync, in about 40 lines (tested in <code>start.rs</code>)</summary>

```rust
/// The first device lets the next one in, when your user sees the same digits on both.
fn pair(
    bellhop: &Bellhop,
    cancel: &CancelToken,
    show: impl Fn(&str),
    is_same: impl Fn(&str) -> bool,
) -> Result<(), Error> {
    let pairing = bellhop.start_pairing(cancel)?;
    show(&pairing.code());
    let joiner = pairing.wait(cancel)?;
    if is_same(joiner.digits()) {
        joiner.confirm(cancel)?;
    }
    Ok(())
}

/// The next device reads the code from the first one's screen.
fn join(
    bellhop: &Bellhop,
    code: &str,
    cancel: &CancelToken,
    show: impl Fn(&str),
) -> Result<(), Error> {
    bellhop.join_account(code)?;
    loop {
        match bellhop.wait_setup(cancel)? {
            SetupProgress::Waiting | SetupProgress::Retrying => {} // Digits stay on the screen.
            SetupProgress::Compare(digits) => show(&digits),
            SetupProgress::Done => return Ok(()),
        }
    }
}

/// Once at the start of your app. The notes are there with sync and without it: `put`, `get`,
/// `delete` and `keys`. An edit starts a sync by itself. Keep the [`SyncGuard`], because sync
/// stops when it is dropped.
fn start(
    bellhop: &Bellhop,
    show: impl Fn(&Status) + Send + 'static,
) -> Result<(Kv, SyncGuard), Error> {
    let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
    let sync = bellhop.start_sync(vec![Arc::new(notes.clone())], show)?;
    Ok((notes, sync))
}
```

</details>

[App guide](docs/app.md) &middot; [Folder example](crates/bellhop-sync/examples/folder.rs)

## What Bellhop is for

Built for [Knowie](https://www.knowie.ai), Bellhop works for any Rust app that stores private user data across multiple devices. Embed the library in your app, then self-host the server or let someone else run it.

Every record is encrypted before it leaves the device. Neither the server operator nor someone with a database backup can read it.

- **Single-user accounts.** Sync stays scoped to one user's own devices, avoiding cross-user sharing complexity.
- **Zero-knowledge server.** Stores opaque ciphertext and enforces write ordering without holding any account key.
- **Small enough to audit.** 14,613 lines, with executable docs and mutation-tested safety rules.

## Why not just use Etebase?

It is good, and it encrypts on the device too. But with Etebase, you have to implement the sync. With Bellhop, the protocol handles that. It just happens, and you don't need to think about it.

### One edit, from the laptop to the phone

This is Etebase's Rust client.

<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="docs/one-edit-bellhop-dark.svg"><img src="docs/one-edit-bellhop-light.svg" width="49%" alt="One edit with Bellhop. You have to implement two of the eight steps: save the note on the laptop, and show it on the phone. Bellhop handles the six between them: wait for the network, encrypt and send it, keep both edits, notice the edit, fetch and decrypt it, and store it on the phone."></picture>
  <picture><source media="(prefers-color-scheme: dark)" srcset="docs/one-edit-etebase-dark.svg"><img src="docs/one-edit-etebase-light.svg" width="49%" alt="One edit with Etebase. You have to implement six of the eight steps: save the note, wait for the network, keep both edits, notice the edit, store it on the phone, and show it. Etebase handles two: encrypt and send it, and fetch and decrypt it."></picture>
</p>

### What you have to implement

The counts leave out what the rest of your app has already. The table below the code lists it.

<details open>
<summary><b>Sync the notes</b>: 2 lines with Bellhop, 20 with Etebase</summary>

Sync the notes, and keep both when two devices edit one.

<p align="center"><img src="site/images/case-sync.webp" width="420" alt="The red panda runs from the laptop to the phone and holds up two versions of a note."></p>

**With Bellhop: 2 lines**

```rust
let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
let sync = bellhop.start_sync(vec![Arc::new(notes.clone())], show)?;
```

**With Etebase: 20 lines**

```rs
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
```

</details>

<details>
<summary><b>Merge two edits</b>: 12 lines with Bellhop, 22 with Etebase</summary>

The laptop adds eggs to the shopping list, and the phone adds butter. This goes into the code of the first scenario. With both, you implement the function that makes one note of two.

<p align="center"><img src="site/images/case-merge.webp" width="420" alt="The red panda puts butter and eggs into one shopping basket, next to the milk and the bread."></p>

**With Bellhop: 12 lines**

```rust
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
```

**With Etebase: 22 lines**

```rs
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
```

</details>

<details>
<summary><b>Survive a restored server</b>: no lines with Bellhop, 17 with Etebase</summary>

You restore the server from an old backup. It lost the newest edits, but the devices still have them. With Bellhop, you also run a command on the server.

<p align="center"><img src="site/images/case-restore.webp" width="420" alt="The red panda puts the missing notes back into a server that was just repaired."></p>

**With Bellhop: no lines**

```rust
// Nothing to implement.
// Bellhop handles it.
```

**With Etebase: 17 lines**

```rs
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
```

</details>

<details>
<summary><b>Lock out a stolen phone</b>: 5 lines with Bellhop, 20 with Etebase</summary>

Sign the phone out, and give all notes a key that it does not know. Etebase signs out all other devices in one line. The rest is for the new key.

<p align="center"><img src="site/images/case-stolen.webp" width="420" alt="A thief with a stolen phone looks at an old key. The red panda locks the suitcase with a new one."></p>

**With Bellhop: 5 lines**

```rust
// The next syncs encrypt every note with a new key
let cancel = CancelToken::new();
bellhop.remove_device(phone, &cancel)?;

// The phone could misuse the old recovery words
let words = bellhop.prepare_recovery_words(&cancel)?;
let typed = ask_three_back(&words);
bellhop.replace_recovery_words(&typed, &cancel)?;
```

**With Etebase: 20 lines**

```rs
// Sign out all other devices. The account keeps its key.
account.change_password(password)?;
let from = account.collection_manager()?.item_manager(notes)?;

// Another account key needs another account
let fresh = Account::signup(client, user, password)?;
let collections = fresh.collection_manager()?;
let new = collections.create("notes", &notes.meta()?, b"")?;
collections.upload(&new, None)?;
let to = collections.item_manager(&new)?;

// Copy every note into it
let mut stoken = None;
loop {
    let since = FetchOptions::new().stoken(stoken.as_deref());
    let page = from.list(Some(&since))?;
    for item in page.data().iter().filter(|item| !item.is_deleted()) {
        let moved = to.create(&item.meta()?, &item.content()?)?;
        to.batch(vec![&moved].into_iter(), None)?;
    }
    stoken = page.stoken().map(str::to_owned);
    if page.done() {
        break;
    }
}

// Then your user signs in again on every other device
```

</details>

<details>
<summary><b>Play a long video</b>: 8 lines with Bellhop, 19 with Etebase</summary>

Get only the part that your user watches.

<p align="center"><img src="site/images/case-video.webp" width="420" alt="The red panda cuts a short piece from a very long film and brings it to the phone."></p>

**With Bellhop: 8 lines**

```rust
// In your FolderStore: a large file waits on the server
fn auto_download(&self, file: &WaitingFile) -> bool {
    file.size < 50_000_000
}
```

```rust
// When your user plays it
let cancel = CancelToken::new();
let waiting = photos.waiting_files()?;
if let Some(video) = waiting.iter().find(|it| it.name == "beach.mov") {
    play(photos.read_range(video, range, &cancel)?);
}
```

**With Etebase: 19 lines**

```rs
// When you save it: cut it into items of your own
const PART: usize = 1_000_000;
let mut parts = Vec::new();
for bytes in video.chunks(PART) {
    let part = items.create(&ItemMetadata::new(), bytes)?;
    items.batch(vec![&part].into_iter(), None)?;
    parts.push(part.uid().to_owned());
}
let list = parts.join(" ");
let about = ItemMetadata::new().set_name(Some("beach.mov")).to_owned();
let beach = items.create(&about, list.as_bytes())?;
items.batch(vec![&beach].into_iter(), None)?;

// When you play it: find the parts of a range
let list = String::from_utf8_lossy(&beach.content()?).into_owned();
let parts = list.split(' ').skip(range.start / PART);
let mut bytes = Vec::new();
for part in parts.take(range.end.div_ceil(PART) - range.start / PART) {
    bytes.extend(items.fetch(part, None)?.content()?);
}
bytes.drain(..bytes.len().min(range.start % PART));
bytes.truncate(range.len());
```

</details>

### What is not counted

| | Etebase | Bellhop |
| --- | --- | --- |
| **Opened when your app starts** | `client`, `account`, `collections`, `notes`, `items` | `bellhop`, `photos` |
| **Your own storage** | `local`. Etebase has a cache for the notes, and you keep track of what changed offline | Only for files, the `FolderStore` of `photos` |
| **Your windows** | None in this code | `show`, `ask_three_back`, `play` |
| **From your user** | `user`, `password`, `video`, `range` | `phone`, `range` |

### What speaks for Etebase

| | Etebase | Bellhop |
| --- | --- | --- |
| **Users share with each other** | Yes | No |
| **Older versions of a note** | Yes | No |
| **Several notes in one step** | Yes, all or none | No |
| **A hosted server** | In private beta | No |
| **Live updates** | Yes, in JavaScript | No. It looks every 5 to 60 seconds |
| **Your language** | Rust, JavaScript, Python, Java, Kotlin or C | Rust |
| **Who uses it** | EteSync and Tasks.org | Knowie |

Take Etebase if one of these decides it for you. [The comparison guide](docs/comparison.md) has the others.

## Small enough to read in one sitting

A shared protocol crate enforces the cryptography, wire types, and pure write-acceptance rules across both the blocking client and the Postgres server. Follow the guided tour in [`ARCHITECTURE.md`](ARCHITECTURE.md).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-dark.svg">
  <img src="docs/architecture-light.svg" alt="System architecture across the trust boundary. On the trusted device, your app keeps its records in bellhop-sync or implements RecordStore for it, and implements SecretStore. bellhop-sync also moves large files. On the untrusted server, bellhop-server uses Postgres 18 and an on-disk removal_log, and presigns URLs for an optional S3 file store. Both sides depend on bellhop-protocol for cryptography, wire types, and pure write-acceptance rules.">
</picture>

### This is the entire codebase

<!-- lines:start -->
| Part | What it is | Lines of code |
| --- | --- | ---: |
| [`bellhop-sync`](crates/bellhop-sync) | **Client library.** Handles sync, conflict resolution, device pairing, and large files, and recovers an account | 9,696 |
| [`bellhop-server`](crates/bellhop-server) | **Sync server.** Stores encrypted records and coordinates devices | 2,823 |
| [`bellhop-protocol`](crates/bellhop-protocol) | **Shared core.** Used by both client and server. Defines the cryptography, wire protocol, and write rules | 2,094 |
| **All of it** | | **14,613** |

111 lines are SQL; the rest is Rust.
<!-- lines:end -->

Comments count. Blank lines, tests, and third-party dependencies do not. Counted at each release with [`scripts/lines.sh`](scripts/lines.sh).

## Small by design

Bellhop deliberately leaves out features that add cryptographic complexity. Check the second list first.

### What Bellhop does

- Syncs records, files in a folder, and [large files](docs/files.md) such as photos and videos
- Syncs by itself, and tells your app what to show
- Encrypts names and contents (the server [still sees sizes and timestamps](THREAT_MODEL.md#what-the-server-sees))
- Keeps both of two conflicting edits, or calls your merge function ([known gaps](THREAT_MODEL.md#known-gaps))
- Uses hybrid post-quantum key exchange (X25519 + ML-KEM-768)
- Serves many users with one binary and Postgres 18

### What it leaves out

- Sharing between users
- Real-time collaboration and server push
- Server-side search
- Version history

## How it compares

If your users need to share data or collaborate live, pick another project. [The comparison guide](docs/comparison.md) helps you choose. Other projects were reviewed in December 2026.

### How others handle files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-files-dark.svg">
  <img src="docs/comparison-files-light.svg" alt="File handling comparison of Bellhop, Etebase, Jazz, Ente, Proton Drive, and Cryptomator. All six hide file contents and names. Only Bellhop and Etebase pad file sizes. Bellhop also supports streaming playback, files that stay only on the server, resumable uploads, and key rotation on removal. None re-encrypt old files after removal. Bellhop has no sharing.">
</picture>

See [full sources and five additional systems](docs/comparison.md#files).

## Get it

The latest release is `0.2.0` ([release notes](CHANGELOG.md)). This branch tracks `main` and may be ahead of the latest release; for released docs, see [the readme of 0.2.0](https://github.com/mpereira/bellhop/blob/v0.2.0/README.md).

| Component | Install | Platform |
| --- | --- | --- |
| **Client library** | `cargo add bellhop-sync` ([crates.io](https://crates.io/crates/bellhop-sync), [docs.rs](https://docs.rs/bellhop-sync)) | macOS, Linux (tested); iOS, Android (build-checked) |
| **Server (Docker)** | `ghcr.io/mpereira/bellhop-server:0.2.0` | Linux, macOS (`x86_64`, `aarch64`) |
| **Server (binary)** | [GitHub Releases](https://github.com/mpereira/bellhop/releases/tag/v0.2.0) | Debian 12+, Ubuntu 24.04+ (`x86_64`, `aarch64`) |

- **Client requirements:** Rust 1.100+. Windows is untested, and there are no Swift or Kotlin bindings yet. If your app uses `rusqlite`, [it needs the same minor version](docs/app.md#sqlite).
- **Server requirements:** Postgres 18. **Want to try it locally in 5 minutes?** Follow the [local quickstart](docs/quickstart.md) (`docker compose up` on port 2355, invite a user, and sync a note between two folders).

### Verify the Linux binary

To download the Linux binary and verify that this repository's release workflow built it (requires the [`gh`](https://cli.github.com) CLI, signed in to any GitHub account):

```bash
version=0.2.0
file=bellhop-server-$version-linux-$(uname -m)
curl -fLO https://github.com/mpereira/bellhop/releases/download/v$version/$file.tar.gz
gh attestation verify $file.tar.gz --repo mpereira/bellhop \
  --signer-workflow mpereira/bellhop/.github/workflows/release.yml --source-ref refs/tags/v$version
```

Verification fails if another workflow or version produced the archive. Replace `$(uname -m)` with `x86_64` or `aarch64` when downloading for another machine. Next, follow [the deploy guide](docs/deploy.md#1-install-the-program) and skip its download lines so you install the binary you verified.

### What each release means for your users

The **format** defines the bytes that only a user's devices can read. The **protocol** defines the HTTP calls between a device and the server. Both are currently in alpha so any `0.x` release may break them:

| Release | Format | Protocol | What your user does |
| --- | --- | --- | --- |
| 0.1 and 0.2 | `2` (legacy numbering) | `v1` (legacy numbering) | |
| Next release | `v1alpha1` | `v1alpha1` | Updates the app and sets up sync again. Server must run the same release. |

After an update, a protocol bump costs only an app upgrade; a format bump requires setting up sync again while keeping local data intact. See [what alpha, beta, and stable promise](docs/releasing.md#the-names-of-the-format-and-the-protocol).

## Threat model

| Attacker | Cannot | Can |
| --- | --- | --- |
| **Network observer** | Read or tamper with traffic | See who syncs, when, and how much |
| **Server operator** | On their own, read names/contents/keys, forge or alter records, or add a device that can decrypt | Count records and devices; see timestamps, IP addresses, and padded sizes; withhold updates, roll back a new device, or go offline |
| **Stolen database backup** | Read records or authenticate | Store ciphertext to decrypt later if a user's key leaks |
| **Harvest now, decrypt later (quantum attacker)** | Decrypt keys or records unless they break both X25519 and ML-KEM-768 | See sync metadata, and [break outer TLS](THREAT_MODEL.md#somebody-who-records-now-and-has-a-quantum-computer-later) if your reverse proxy negotiates a classical key exchange |
| **Another user on the server** | Access another account's data | Consume server bandwidth/CPU and [their own disk quota](docs/server.md#what-one-account-can-take) |
| **Removed device** | On its own, authenticate or decrypt data under the new key | Keep data and file keys synced before removal; briefly reappear for up to an hour if a backup is restored [while the server runs](docs/server.md#after-a-restore). [Known gaps](THREAT_MODEL.md#a-device-that-was-removed): colluding with the server, it can alter records, read writes from devices unaware of the removal, and compromise future data if old recovery words are reused |
| **Someone who photographs a pairing code** | Obtain the account key if the user compares the six digits | Force a retry. Even colluding with the server, their digits match by chance once in a million tries |
| **Someone with the recovery words or an unlocked device** | Be stopped | Read, modify, and manage everything in the account |

Bellhop cannot defend against a compromised operating system or a hostile app. [`THREAT_MODEL.md`](THREAT_MODEL.md) maps each attack to the test that proves it is stopped (or documents the gap). To report a security vulnerability, see [`SECURITY.md`](SECURITY.md).

Tests simulate crashes, restores, and dropped connections in random orders: see [how Bellhop is tested](docs/testing.md) and [known losses](crates/bellhop-sync/tests/known_losses.txt).

## Documentation

| Reader | Start here | More |
| --- | --- | --- |
| **Evaluator** | This readme | [Comparison](docs/comparison.md), [bellhop.knowie.ai](https://bellhop.knowie.ai) |
| **App developer** | [Local quickstart](docs/quickstart.md) | [How it works](docs/how-it-works.md), [App guide](docs/app.md), [Files guide](docs/files.md), [Special cases](docs/special-cases.md), [Glossary](docs/glossary.md) |
| **Server operator** | [Deploy guide](docs/deploy.md) | [Server operations](docs/server.md), [`bellhop.example.toml`](crates/bellhop-server/bellhop.example.toml) |
| **Code reader / auditor** | [`ARCHITECTURE.md`](ARCHITECTURE.md) | [Threat model](THREAT_MODEL.md), [Format and protocol](FORMAT.md), [Security policy](SECURITY.md), [Testing](docs/testing.md), [CI](docs/ci.md), [Releasing](docs/releasing.md) |

## License

The client libraries (`bellhop-sync`, `bellhop-protocol`) are dual-licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). The server (`bellhop-server`) is licensed under the [GNU AGPL 3.0](crates/bellhop-server/LICENSE): if you modify and run it for others, you must share your changes.
