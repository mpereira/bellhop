<h1 align="center">
  <img src="docs/cover.webp" width="800" alt="Bellhop: end-to-end encrypted sync. The mascot, a red panda in a bellhop's uniform, carries a locked suitcase from a laptop to a phone. Both show the same shopping list.">
</h1>

Bellhop keeps your users' devices in sync through a server that can't read their data. You add a Rust library to your app. It encrypts each record, such as a note, before the record leaves the device. You run one server for all your users, or let somebody else run it.

I built it for [Knowie](https://www.knowie.ai), my own app, and it's for any app with private data on more than one device.

Each user's notes sync between that user's own devices. Users can't share notes with each other. I chose that, and it keeps Bellhop small: 9,403 lines, few enough to read before you use it.

**Version 0.2.0 is out: [get it](#get-it), or [run a server](#run-a-server) to try it. [bellhop.knowie.ai](https://bellhop.knowie.ai) shows Bellhop on one page.**

> [!WARNING]
> **Bellhop is new, so use it at your own risk.** Only Knowie uses it so far, and nobody outside the project has reviewed it yet. The [threat model](#threat-model) says what it protects and where it fails.

## It does few things, on purpose

Your app may need something that I left out, so check the second list first.

### Bellhop does

- **Syncs** records, such as notes, and [files](#files), such as images.
- **Encrypts** names and contents, though the server [still sees sizes and times](THREAT_MODEL.md#what-the-server-sees).
- **Keeps both versions** when edits conflict, or lets your app merge them. Both devices [must be allowed to write](FORMAT.md#which-way-a-collection-goes). An edit can still get lost in [rare cases](THREAT_MODEL.md#known-gaps), or when a user [goes back to an old text](FORMAT.md#a-conflict).
- **Handles the key** when a user [adds, loses or removes a device](#the-hard-part-is-the-key).
- **Locks keys with two kinds of encryption**, X25519 and ML-KEM-768, [in case a quantum computer breaks the first](THREAT_MODEL.md#somebody-who-records-now-and-has-a-quantum-computer-later).
- **Serves many users** with one program and Postgres.

### Bellhop leaves out

- **Sharing** between users.
- **Live editing and push.** A device gets changes when your app syncs.
- **Search** on the server.
- **Old versions** of a note, although [they stay for a while](THREAT_MODEL.md#somebody-with-a-copy-of-the-database-or-a-backup) in Postgres's files and in backups.

## Get it

The latest release is version 0.2.0. [`CHANGELOG.md`](CHANGELOG.md) says what each release has. This page describes `main`, which can be ahead of it. For the release, read [the readme of 0.2.0](https://github.com/mpereira/bellhop/blob/v0.2.0/README.md).

| | How you get it | Where it works |
| --- | --- | --- |
| **Library for your app** | `cargo add bellhop-sync`, from [crates.io](https://crates.io/crates/bellhop-sync). [Its documentation](https://docs.rs/bellhop-sync) | Tested on macOS and Linux. For iOS and Android, CI only checks that it compiles, and for Windows it checks nothing. Your app calls it from Rust, version 1.100 or newer. There are no bindings for other languages, such as Swift or Kotlin. If your app uses `rusqlite`, [it needs the same minor version](docs/app.md#sqlite) |
| **For images and files** | `cargo add bellhop-files`, also from [crates.io](https://crates.io/crates/bellhop-files). [Its documentation](https://docs.rs/bellhop-files) | The same |
| **Server, with Docker** | The image `ghcr.io/mpereira/bellhop-server:0.2.0` | Docker on Linux or a Mac, with an Intel, AMD or ARM processor |
| **Server, without Docker** | [A download](https://github.com/mpereira/bellhop/releases/tag/v0.2.0) for each kind of processor | Linux: Debian 12, Ubuntu 24.04 or newer |

The server also needs Postgres 18. This gets the download on a Linux server, and checks that the release workflow of this repository built it. The check needs GitHub's program [`gh`](https://cli.github.com), signed in to any account:

```bash
version=0.2.0
file=bellhop-server-$version-linux-$(uname -m)
curl -fLO https://github.com/mpereira/bellhop/releases/download/v$version/$file.tar.gz
gh attestation verify $file.tar.gz --repo mpereira/bellhop \
  --signer-workflow mpereira/bellhop/.github/workflows/release.yml --source-ref refs/tags/v$version
```

The check fails when another workflow or another version made the file. To run it on another computer, write `x86_64` (Intel and AMD) or `aarch64` (ARM) in place of `$(uname -m)`. Then go on with [the deploy guide](docs/deploy.md#1-install-the-program). Skip the three lines there that download the file again, or you install one that you did not check.

### What each release means for your users

The **format** is what only a user's devices can read. The **protocol** is what a device and the server say to each other. Each has a name that says how stable it is, and both are in alpha, so any release may break them:

| Release | Format | Protocol | What your user does |
| --- | --- | --- | --- |
| 0.1 and 0.2 | 2, the old way to count | v1, the old way | |
| The next one | `v1alpha1` | `v1alpha1` | Updates the app and sets up sync again. The server needs the same release |

After an update, a new protocol costs your user only that update. A new format also means setting up sync again. Everything that is on a device stays there. [What alpha, beta and stable promise](docs/releasing.md#the-names-of-the-format-and-the-protocol).

## Words

These are all the words that you need for an app. [The glossary](docs/glossary.md) explains each one, and the few that special cases add.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 36, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  i{{"Invite"}}:::key -->|"creates"| a
  w{{"Recovery words"}}:::key -->|"open it when every<br/>device is lost"| a
  subgraph a["Account: one for each user"]
    direction LR
    l(["Device"]):::device -->|"pairing gives it<br/>the account key"| p(["New device"]):::device
  end
  a <-->|"sync, encrypted with<br/>the account key"| s["Server: many accounts,<br/>and no key"]:::server
  a -->|"has"| c("Collection,<br/>such as all notes"):::plain
  c -->|"has"| r("Record,<br/>such as one note"):::plain
  r -->|"edited on two devices"| x("Conflict:<br/>your app merges"):::plain
  class a area
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

## How it works

The pictures in this section and the next two show a user's side, so "you" is the user there. The text speaks to you, the developer.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/sync-dark.svg">
  <img src="docs/sync-light.svg" alt="A laptop shows the note Shopping, milk, bread. It uploads the note to the server, which has no key and stores unreadable bytes. A phone with the key downloads it and shows the same note.">
</picture>

Your app starts each sync, and can stop it at any point. A note that a user deletes also goes from their other devices, unless one of them has edited it. When the server loses a note, the devices keep it.

## The hard part is the key

Encrypting the notes is the easy part. But a new device needs the account key, a user who loses every device needs it back, and a lost phone must not get the new key.

Bellhop handles these three cases. [`FORMAT.md`](FORMAT.md) has every step and byte.

### Add a device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/add-device-dark.svg">
  <img src="docs/add-device-light.svg" alt="1. Your new phone scans a code on your laptop. The code is for this one time. 2. Your phone sends an open padlock through the server. Anybody can snap it shut, and only your phone can open it. 3. Both show six digits. You say yes on the laptop only when they are the same. If they differ, you say no, because the padlock may be a stranger's. One false padlock in a million shows the same digits. 4. Your laptop locks your key in a box with the padlock. The server carries the box and cannot open it. Your phone opens it.">
</picture>

The user compares the digits every time, because a stranger may have seen the code. The real box has two padlocks, one for each kind of encryption, and the key comes out only when both are open. [All steps](FORMAT.md#pairing).

### Lose every device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/lose-devices-dark.svg">
  <img src="docs/lose-devices-light.svg" alt="1. When you start, write down 24 recovery words. 2. Later, all your devices are gone. The server still has your notes, encrypted. 3. You type the words into a new phone. That removes the lost devices. 4. It downloads your notes and decrypts them. Then you write down new words.">
</picture>

Without the recovery words or a device, nobody can open the notes, not even whoever runs the server. A user who still has one of the devices can keep it: your app shows them all before anything changes. [All steps](FORMAT.md#a-recovery).

### Remove a lost device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/remove-device-dark.svg">
  <img src="docs/remove-device-light.svg" alt="1. You remove your lost phone on your laptop. 2. The laptop makes a new key and sends it to your tablet, and not to the lost phone. 3. Its next sync encrypts your notes again. 4. The lost phone has only the old key and cannot read the new versions. It keeps the notes from before.">
</picture>

Your app also shows 24 new recovery words, because the lost phone could misuse the old ones. The user keeps the old paper until your app says that the new words work. [All steps](FORMAT.md#new-words). Step 3 is the next sync of any device that is left. [Until then](THREAT_MODEL.md#g16-a-collection-that-nobody-syncs-keeps-the-old-key), the server keeps the old versions, which the lost phone could read if it got them. The same goes for a backup.

**One gap is open:** somebody who has the phone and also controls the server [can still change notes through a new device, or one that has not synced since, and read some new ones](THREAT_MODEL.md#a-device-that-was-removed).

## Files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/send-file-dark.svg">
  <img src="docs/send-file-light.svg" alt="1. You record in a note on your laptop. 2. Your laptop cuts the recording up and encrypts all parts with one new key. 3. The parts go to the file store, which never gets the key. After a broken connection only missing parts go again. 4. The server sends the key to your phone, locked, with your notes. Only your devices can unlock it.">
</picture>

Files are optional, and need a file store, which is any storage that speaks S3. So far only [Garage](https://garagehq.deuxfleurs.fr) is tested. [More about files](docs/files.md).

### Remove a device that had files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/remove-device-files-dark.svg">
  <img src="docs/remove-device-files-light.svg" alt="1. You remove your lost phone on your laptop. 2. The server refuses the lost phone. It gets no new links, and an old download link ends after one hour. 3. New files get new keys. Once a device knows of the removal, the lost phone gets no key of its new files. 4. The lost phone still has the keys of older files. If somebody gives it a copy of the file store, it can open them.">
</picture>

Notes are encrypted again after a removal, and older files are not. The hour is from the [example config](crates/bellhop-server/bellhop.example.toml).

## Connect your app: implement two Rust traits

A trait is an interface. One tells the library how your app stores its data, and the other where the keys go.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/app-parts-dark.svg">
  <img src="docs/app-parts-light.svg" alt="On each device, your app has its data and the system's keychain. You implement two traits: Collection reads, writes and merges your data, and SecretStore saves and loads the device's keys. The library bellhop-sync calls them. Your screens are ordinary app code that calls the library. It talks over HTTPS to a web server in front of bellhop-server, which stores in Postgres what it cannot read.">
</picture>

These are all their methods, with the types left out. You can skip the last two of `Collection`, because they have a default:

```rust
impl Collection for YourNotes {
    fn name(&self) { … }                              // the same on all devices, like "notes"
    fn direction(&self) { … }                         // whether this device sends, receives, or both
    fn list(&self) { … }                              // what is there, with a hash, and what the user deleted
    fn read(&self, name) { … }                        // one record
    fn apply(&self, name, content, expected) { … }    // write or delete one, if its hash is `expected`
    fn merge(&self, name, base, local, remote) { … }  // merge two versions, or keep both
    fn file(&self, content) { … }                     // only for files: the one that a record names
    fn has_files(&self) { … }                         // only for files: whether records can name them
}

impl SecretStore for YourKeychain {
    fn load(&self) { … }
    fn save(&self, secret) { … }
    fn delete(&self) { … }
}
```

[The folder example](crates/bellhop-sync/examples/folder.rs) has both traits in full, for a folder of files. It keeps the keys in a plain file, which a real app must not do.

**[Before you start](docs/app.md)**: good values for the settings, how often a sync calls `list`, how to name a conflict copy, and what to do after an error.

**Then you call it from your screens.** Your app opens one `Bellhop` when it starts, with [the settings](docs/app.md#settings) and your `SecretStore`. On the first device, your user writes down the words from `RecoveryWords::random()`, and then `bellhop.create(server, invite, &words)` makes the account. The rest is this:

```rust
/// The first device lets the next one in, when your user sees the same digits on both.
fn pair(
    account: &Account,
    show: impl Fn(&str),
    is_same: impl Fn(&str) -> bool,
) -> Result<(), Error> {
    let pairing = account.pair()?;
    show(&pairing.code());
    let joiner = until(|| pairing.poll())?;
    if is_same(&joiner.digits) {
        until(|| pairing.confirm().map(Some))?;
    }
    Ok(())
}

/// The next device reads the code from the first one's screen.
fn join(bellhop: &Bellhop, code: &str, show: impl Fn(&str)) -> Result<(), Error> {
    bellhop.join(&PairingCode::parse(code)?)?;
    until(|| match bellhop.step()? {
        Step::Waiting => Ok(None),
        Step::Compare(digits) => {
            show(&digits);
            Ok(None)
        }
        Step::On(_) => Ok(Some(())),
    })
}

/// A timer on each device, and after each edit. Without an account it does nothing.
fn sync(bellhop: &Bellhop, notes: &YourNotes) -> Result<Option<SyncReport>, Error> {
    if bellhop.looks_on()
        && let Some(account) = bellhop.account()?
    {
        return account.sync(&[notes], &CancelToken::default()).map(Some);
    }
    Ok(None)
}

/// A lost request ends nothing, so it asks again. Let your user end it, too.
fn until<T>(mut ask: impl FnMut() -> Result<Option<T>, Error>) -> Result<T, Error> {
    loop {
        match ask() {
            Ok(Some(value)) => return Ok(value),
            Err(error) if !error.can_retry() => return Err(error),
            _ => thread::sleep(Duration::from_millis(500)),
        }
    }
}
```

**Look at the report of each sync.** Many deletions at once are in `paused` and wait until your user says yes, and `failed` has what your app could not write.

[A test](crates/bellhop-sync/tests/start.rs) runs exactly these lines on two devices. Two more screens come later: `recover` opens an account with the recovery words, and `forget` turns sync off. [All of it](docs/app.md#all-of-it-in-one-example).

**For files**, you implement `Collection` once more and wrap it in `FileRecords` from `bellhop-files`, which adds the last two methods. Without the wrapper, the server deletes each file after some days. [What it calls](docs/files.md#use-them-in-an-app).

## Size of the code

<!-- lines:start -->
| Part | What it is | Lines of code |
| --- | --- | ---: |
| [`bellhop-sync`](crates/bellhop-sync) | **Library for your app.** It syncs, sorts out conflicts, adds devices and recovers an account | 4,024 |
| [`bellhop-server`](crates/bellhop-server) | **Server.** It stores the encrypted data and passes it on to the devices | 2,708 |
| [`bellhop-protocol`](crates/bellhop-protocol) | **Shared core.** The library and the server are both built on it. It has the encryption, the messages between them and the rules for saving a change | 2,076 |
| [`bellhop-files`](crates/bellhop-files) | **Optional library for files.** You add it when notes can hold images or recordings | 595 |
| **Everything** | | **9,403** |

111 of these lines are SQL, and the rest is Rust.
<!-- lines:end -->

Comments count. Blank lines, tests and other people's libraries, such as the ciphers, don't. Each pull request [checks the numbers](scripts/lines.sh).

## How it compares

If your users share notes, another project fits better. [This page](docs/comparison.md) says which. The other projects were checked in December 2026, and Bellhop's column shows only what has a test.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-dark.svg">
  <img src="docs/comparison-light.svg" alt="What Bellhop, Etebase, Jazz, Syncular, PowerSync and Firefox Sync include. Bellhop has encryption, recovery and key replacement, and most of the conflict handling. It has images and files, and its devices send again what a restored server lost. It does not have old versions, sharing between users or changes that the server pushes to devices, and it is new: only Knowie is built on it.">
</picture>

Bellhop is only "partly" at conflicting edits because of [four known gaps](THREAT_MODEL.md#known-gaps). What each project does after a restore is [here](docs/comparison.md#a-server-that-is-restored-from-an-old-backup), with sources.

### How others handle files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-files-dark.svg">
  <img src="docs/comparison-files-light.svg" alt="How Bellhop, Etebase, Jazz, Ente, Proton Drive and Cryptomator handle files. In all six the storage cannot read files or names. Only Bellhop and Etebase hide the exact size. Bellhop also plays before all is there, continues uploads and makes a new key after a removal. None of them encrypts old files again. Bellhop has no sharing.">
</picture>

[Where each mark comes from](docs/comparison.md#files), with five more.

## Run a server

You need Docker for the server. It runs on your computer, from the released image, and nothing is built. Then an example app plays a user's laptop and phone in two folders. The example is only in this repository, so from step 3 on you also need Rust 1.100 or newer and a copy of the repository.

The codes and words below are examples, so use the ones that you get. `…` marks lines that are left out.

### 1. Start the server

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/run-server-dark.svg">
  <img src="docs/run-server-light.svg" alt="Docker starts bellhop-server and Postgres on your computer, with the settings from the file bellhop.toml. The server listens on port 2355.">
</picture>

```bash
mkdir bellhop-try
cd bellhop-try
curl -fLO https://github.com/mpereira/bellhop/raw/v0.2.0/deploy/try/docker-compose.yml
curl -fLO https://github.com/mpereira/bellhop/raw/v0.2.0/deploy/try/bellhop.toml
docker compose up -d
docker compose logs server
```

The last command shows what the server prints when it is ready. If you see nothing yet, run it again:

```text
server-1  | 2026-12-25T12:14:48.907391Z  INFO bellhop-server 0.2.0 files=false client_address="connection" log_clients=false
server-1  | 2026-12-25T12:14:48.907468Z  INFO listening on 0.0.0.0:2355
```

If nothing comes, `docker compose logs migrate` says why. When it says `Permission denied`, run `chmod 644 bellhop.toml` and `docker compose up -d`.

**`docker-compose.yml`** names [the image and Postgres](deploy/try/docker-compose.yml). **`bellhop.toml`** is the config file of the server, and this is all of it:

```toml
listen = "0.0.0.0:2355"
database_url = "postgres://bellhop:bellhop@database/bellhop"
database_connections = 10
removal_log = "/var/lib/bellhop/removals"
batch_writes = 100
batch_bytes = 4_000_000
record_bytes = 2_000_000
page_rows = 500
page_bytes = 8_000_000
account_records = 100_000
account_bytes = 1_000_000_000
account_devices = 20
account_requests_per_minute = 600
account_changes_per_day = 50
anonymous_requests_per_minute = 6_000
address_requests_per_minute = 600
client_address = "connection"
log_clients = false
pairing_seconds = 300
invite_days = 7
```

No value has a hidden default. When one is missing, the server says which, and does not start. To try Bellhop, you change nothing.

For real use, [the deploy guide](docs/deploy.md) gives you a config to start from:

- **You set** the address of your database, and a part `[files]` if your app has files. Passwords go into [a file of their own](docs/deploy.md#secrets).
- **You may change** what one account can hold, which is `account_records`, `account_bytes` and `account_devices`. [Some limits](docs/server.md#limits) depend on each other.
- **The rest can stay.** [The example config](crates/bellhop-server/bellhop.example.toml) explains it.

### 2. Invite a user

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/deploy-invite-dark.svg">
  <img src="docs/deploy-invite-light.svg" alt="The server prints an invite. You send it to a user, who types it into the app together with the address of your server. That makes one account.">
</picture>

```bash
docker compose run --rm server invite
```

It prints an invite, which makes one account:

```text
EXAMPLE-INVITE
```

| | |
| --- | --- |
| **Whoever runs the server** | Runs this command once for each new user, and sends them the invite and the address of the server. It works for `invite_days` |
| **The user** | Types both into your app. If your app has only one server, it can fill in the address itself. Their other devices need no invite, because [a device adds them](#add-a-device) |
| **Your app** | Makes 24 recovery words, and shows them to the user to write down. Then it calls `Bellhop::create` with the address, the invite and the words |

If people sign up by themselves, your backend has to run this command where the server runs, and pass on what it prints. The server has no HTTP request for it.

### 3. Create an account

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/run-account-dark.svg">
  <img src="docs/run-account-light.svg" alt="Folder one shows the invite to the server, and the server makes an account. The folder makes the key and prints 24 recovery words to write down.">
</picture>

Now you play the user. From here on, every command runs in the folder `bellhop`, a copy of the repository next to `bellhop-try`. The first `cargo run` takes a minute or two, because it builds the example:

```bash
cd ..
git clone --branch v0.2.0 https://github.com/mpereira/bellhop
cd bellhop
mkdir one two
cargo run -p bellhop-sync --example folder -- create one http://localhost:2355 EXAMPLE-INVITE
```

It prints the recovery words:

```text
Write these words down:

river candle window … orbit
```

### 4. Add the second device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/run-pair-dark.svg">
  <img src="docs/run-pair-light.svg" alt="Folder one and folder two show the same digits, 482913. You compare them and answer y. Then folder one sends the key to folder two through the server, locked.">
</picture>

```bash
cargo run -p bellhop-sync --example folder -- pair one
```

It prints a command and waits:

```text
Run this in a second terminal. If two is a device already, name another folder:

cargo run -p bellhop-sync --example folder -- join two EXAMPLE-CODE
```

Do that with your own command, also in the folder `bellhop`. The **second** terminal shows six digits:

```text
Answer y on the other side if it shows 482913
```

The **first** terminal asks about them. When they are the same, answer `y` there:

```text
"two" shows 482913? [y/N]
```

### 5. Sync a note

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/run-sync-dark.svg">
  <img src="docs/run-sync-light.svg" alt="Folder one has note.txt with the text hello. It uploads the note, and the server stores unreadable bytes. Folder two downloads it and has the same note.">
</picture>

```bash
echo hello > one/note.txt
cargo run -p bellhop-sync --example folder -- sync one
cargo run -p bellhop-sync --example folder -- sync two
cat two/note.txt
```

Each sync prints a report, and `cat` prints the note that arrived:

```text
SyncReport {
    uploaded: 1,
    …
}
SyncReport {
    uploaded: 0,
    applied: 1,
    …
}
hello
```

**Your app also needs the days when a device is lost.** The example on `main` has [a command for each step](crates/bellhop-sync/examples/folder.rs): see the devices, remove one, replace the recovery words, recover, and turn sync off.

**To start again**, also after a mistake, delete `one` and `two`, make them again, and get a new invite in the folder `bellhop-try`. There, `docker compose down --volumes` deletes the server with its data.

**An image does not sync here**, because this server has no file store. To try one, delete the server as above, and run `docker compose up -d` in the folder `bellhop`. That builds the server from its source and adds a file store. Then start again with new folders and an invite from there, and put an image into `one`.

Real use also needs HTTPS and backups. [Deploy the server](docs/deploy.md) goes through it step by step, and [Running a server](docs/server.md) explains the limits, the file store and what a restore means.

## Threat model

| Attacker | Cannot | Can |
| --- | --- | --- |
| **Somebody on the network** | Read or change anything | See who syncs, when and how much |
| **The server, and whoever runs it** | On its own, read names, contents or keys, change or make up a record, or add a device that can read | Count records and devices, and see times, addresses and sizes, which your app can round up. Hide changes, show a new device old data, or stop working |
| **A thief of the database** | Read a record, or sign in | Keep the encrypted records, and read them if a user's key leaks later |
| **Somebody who records now, with a quantum computer later** | Read keys or records, unless they break both X25519 and ML-KEM-768 | See who synced and when, and [open the HTTPS](THREAT_MODEL.md#somebody-who-records-now-and-has-a-quantum-computer-later) around the records if your web server uses an older method |
| **Another user of the server** | Reach another account | Slow the server down, and use [so much of its disk](docs/server.md#what-one-account-can-take) |
| **A device that was removed** | On its own, sign in, or read what is encrypted with the new key | Keep what it had, also the keys of older files. Come back for up to an hour when you put a backup in place of the database [while the server runs](docs/server.md#after-a-restore). [Not solved yet](THREAT_MODEL.md#a-device-that-was-removed): with help from whoever runs the server, change records, read what the other devices write until they hear of the removal, and, if the user ever recovers with words from before the removal, read and change all that follows |
| **Somebody who photographs the code for a new device** | Get the key, as long as the user compares the digits before saying yes | Make the user start again. If they also run the server, their digits match once in a million tries |
| **Somebody with a user's recovery words or unlocked device** | Be stopped | Do everything |

Bellhop can't help when somebody else controls one of the user's devices, or when the app itself is hostile. [`THREAT_MODEL.md`](THREAT_MODEL.md) goes through each attack, with the test that shows what stops it, or says that there is none. To report a hole, see [`SECURITY.md`](SECURITY.md).

The tests simulate crashes and lost connections in random order. [What they cover](docs/testing.md), and [what still goes wrong](crates/bellhop-sync/tests/known_losses.txt).

## Licence

The library is under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), for any app. The server is under the [GNU AGPL 3.0](crates/bellhop-server/LICENSE): if you run a changed version for others, you share the changes with them.
