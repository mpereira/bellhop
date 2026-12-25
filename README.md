<h1 align="center">
  <img src="docs/cover.webp" width="800" alt="Bellhop: end-to-end encrypted sync. The mascot, a red panda in a bellhop's uniform, carries a locked suitcase from a laptop to a phone. Both show the same shopping list.">
</h1>

Bellhop keeps your users' devices in sync through a server that can't read their data. You add a Rust library to your app. It encrypts each record, such as a note, before the record leaves the device. You run one server for all your users, or let somebody else run it.

I built it for [Knowie](https://www.knowie.ai), my own app, and it's for any app with private data on more than one device.

Each user's notes sync between that user's own devices. Users can't share notes with each other. I chose that, and it keeps Bellhop small: 7,455 lines, few enough to read before you use it.

**[bellhop.knowie.ai](https://bellhop.knowie.ai) shows it on one page. To try it, go to [Run a server](#run-a-server).**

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
- **Old versions** of a note, although [copies stay for a while](THREAT_MODEL.md#somebody-with-a-copy-of-the-database-or-a-backup) in Postgres's files and in backups.

## How it works

The pictures in this section and the next two show a user's side, so "you" is the user there. The text speaks to you, the developer.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/sync-dark.svg">
  <img src="docs/sync-light.svg" alt="A laptop shows the note Shopping, milk, bread. It uploads the note to the server, which has no key and stores unreadable bytes. A phone with the key downloads it and shows the same note.">
</picture>

Your app starts each sync, and can stop it at any point. A note that a user deletes also goes from their other devices, unless one of them has edited it. When the server loses a note, the devices keep it.

## The hard part is the key

Encrypting the notes is the easy part. But a new device needs the key, a user who loses every device needs it back, and a lost phone must not get the new key.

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
  <img src="docs/lose-devices-light.svg" alt="1. When you start, you write down 24 words. 2. Later, all your devices are gone. The server still has your notes, encrypted. 3. You type the words into a new phone. That shuts the old devices out. 4. It downloads your notes and decrypts them. Then you write down new words.">
</picture>

Without the words or a device, nobody can open the notes, not even whoever runs the server. A user who still has one of the devices can keep it: your app shows them all before anything changes. [All steps](FORMAT.md#a-recovery).

### Remove a lost device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/remove-device-dark.svg">
  <img src="docs/remove-device-light.svg" alt="1. You remove your lost phone on your laptop. 2. The laptop makes a new key and sends it to your tablet, and not to the lost phone. 3. Its next sync encrypts your notes again. 4. The lost phone has only the old key and cannot read the new copies. It keeps the notes from before.">
</picture>

Your app also shows 24 new words, because the lost phone could misuse the old ones. The user keeps the old paper until your app says that the new words work. [All steps](FORMAT.md#new-words). Step 3 needs a device that may change the notes. [Until it has synced](THREAT_MODEL.md#g16-a-record-can-stay-under-the-old-key), the server keeps the old copies, which the lost phone could read if it got them. The same goes for copies in a backup.

**One gap is open:** somebody who has the phone and also controls the server [can still change notes, and read some new ones](THREAT_MODEL.md#a-device-that-was-removed).

## Files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/send-file-dark.svg">
  <img src="docs/send-file-light.svg" alt="1. You record in a note on your laptop. 2. Your laptop cuts the recording up and encrypts all parts with one new key. 3. The parts go to the storage, which never gets the key. After a broken connection only missing parts go again. 4. The server sends the key to your phone, locked, with your notes. Only your devices can unlock it.">
</picture>

Files are optional, and need a store that speaks S3. So far only [Garage](https://garagehq.deuxfleurs.fr) is tested. [More about files](docs/files.md).

### Remove a device that had files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/remove-device-files-dark.svg">
  <img src="docs/remove-device-files-light.svg" alt="1. You remove your lost phone on your laptop. 2. The server refuses the lost phone. It gets no new links, and an old download link ends after one hour. 3. New files get new keys. Once a device knows of the removal, the lost phone gets no key of its new files. 4. The lost phone still has the keys of older files. If somebody gives it a copy of the storage, it can open them.">
</picture>

Notes are encrypted again after a removal, and older files are not. The hour is from the [example config](crates/bellhop-server/bellhop.example.toml).

## Connect your app: implement two Rust traits

```bash
cargo add bellhop-sync
```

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
    fn list(&self) { … }                              // each record, with a hash of its content
    fn deleted(&self) { … }                           // what the user deleted: your app remembers it
    fn read(&self, name) { … }                        // one record
    fn apply(&self, name, content, expected) { … }    // write or delete one, if its hash is `expected`
    fn merge(&self, name, base, local, remote) { … }  // merge two versions, or keep both
    fn file(&self, content) { … }                     // only for files: the one that a record holds
    fn has_files(&self) { … }                         // only for files: whether records can hold them
}

impl SecretStore for YourKeychain {
    fn load(&self) { … }
    fn save(&self, secret) { … }
}
```

[The folder example](crates/bellhop-sync/examples/folder.rs) has both in full, for a folder of files. It keeps the keys in a plain file, which a real app must not do.

**You also need screens** to add a device, to recover with the 24 words and to start a sync. They are ordinary code that calls the library.

**For files**, you implement `Collection` once more and wrap it in `FileRecords` from `bellhop-files`, which adds the last two methods. Without the wrapper, the server deletes each file after some days. [What it calls](docs/files.md#use-them-in-an-app).

## Size of the code

<!-- lines:start -->
| Part | What it is | Lines of code |
| --- | --- | ---: |
| [`bellhop-sync`](crates/bellhop-sync) | **Library for your app.** It syncs, sorts out conflicts, adds devices and gets a lost account back | 2,847 |
| [`bellhop-server`](crates/bellhop-server) | **Server.** It stores the encrypted data and passes it on to the devices | 2,175 |
| [`bellhop-protocol`](crates/bellhop-protocol) | **Shared core.** The library and the server are both built on it. It has the encryption, the messages between them and the rules for saving a change | 1,970 |
| [`bellhop-files`](crates/bellhop-files) | **Optional library for files.** You add it when notes can hold images or recordings | 463 |
| **Everything** | | **7,455** |

93 of these lines are SQL, and the rest is Rust.
<!-- lines:end -->

Comments count. Blank lines, tests and other people's libraries, such as the ciphers, don't. Each pull request [checks the numbers](scripts/lines.sh).

## How it compares

If your users share notes, another project fits better. [This page](docs/comparison.md) says which. The other projects were checked in December 2026, and Bellhop's column shows only what has a test.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-dark.svg">
  <img src="docs/comparison-light.svg" alt="What Bellhop, Etebase, Jazz, Syncular, PowerSync and Firefox Sync include. Bellhop has encryption, recovery and key replacement, and most of the conflict handling. It has images and files. It does not have old versions, sharing between users or changes that the server pushes to devices, and it is new: only Knowie is built on it.">
</picture>

Bellhop is only "partly" at conflicting edits because of [three known gaps](THREAT_MODEL.md#known-gaps).

### How others handle files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-files-dark.svg">
  <img src="docs/comparison-files-light.svg" alt="How Bellhop, Etebase, Jazz, Ente, Proton Drive and Cryptomator handle files. In all six the storage cannot read files or names. Only Bellhop and Etebase hide the exact size. Bellhop also plays before all is there, continues uploads and makes a new key after a removal. None of them encrypts old files again. Bellhop has no sharing.">
</picture>

[Where each mark comes from](docs/comparison.md#files), with five more.

## Run a server

You need Docker, Rust and a copy of this repository, and run everything in its folder. Two new folders play a user's laptop and phone. The codes and words below are examples, so use the ones that you get. `…` marks lines that are left out.

### 1. Start the server

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/run-server-dark.svg">
  <img src="docs/run-server-light.svg" alt="Docker starts bellhop-server with Postgres and a store for files on your computer. The server prints an invite, which is good for one account.">
</picture>

```bash
docker compose up -d
docker compose run --rm server invite
```

The second command prints an invite. Each user needs one to create an account:

```text
EXAMPLE-INVITE
```

### 2. Create an account

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/run-account-dark.svg">
  <img src="docs/run-account-light.svg" alt="Folder one shows the invite to the server, and the server makes an account. The folder makes the key and prints 24 words to write down.">
</picture>

```bash
mkdir one two
cargo run -p bellhop-sync --example folder -- create one http://localhost:2355 EXAMPLE-INVITE
```

It prints the 24 words:

```text
Write these words down:

river candle window … orbit
```

### 3. Add the second device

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

Do that with your own command. The **second** terminal shows six digits:

```text
Answer y on the other side if it shows 482913
```

The **first** terminal asks about them. When they are the same, answer `y` there:

```text
"two" shows 482913? [y/N]
```

### 4. Sync a note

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

To try a file, put an image into the folder `one`, and sync both again. To start again, also after a mistake, delete both folders and make a new invite. `docker compose down --volumes` deletes the server with its data.

Real use also needs HTTPS and backups. [Deploy the server](docs/deploy.md) goes through it step by step, and [Running a server](docs/server.md) explains the limits, the store and what a restore means.

## Threat model

| Attacker | Cannot | Can |
| --- | --- | --- |
| **Somebody on the network** | Read or change anything | See who syncs, when and how much |
| **The server, and whoever runs it** | On its own, read names, contents or keys, change or make up a record, or add a device that can read | Count records and devices, and see times, addresses and sizes, which your app can round up. Hide changes, show a new device old data, [fill a device's disk](THREAT_MODEL.md#g7-a-device-stores-rows-before-it-knows-them), or stop working |
| **A thief of the database** | Read a record, or sign in | Keep the encrypted records, and read them if a user's key leaks later |
| **Somebody who records now, with a quantum computer later** | Read keys or records, unless they break both X25519 and ML-KEM-768 | See who synced and when, and [open the HTTPS](THREAT_MODEL.md#somebody-who-records-now-and-has-a-quantum-computer-later) around the records if your web server uses an older method |
| **Another user of the server** | Reach another account | Slow the server down, or [fill its disk](THREAT_MODEL.md#g6-one-account-can-fill-the-disk) |
| **A device that was removed** | On its own, sign in, or read what is encrypted with the new key | Keep what it had, also the keys of older files. Come back when you restore a backup and forget [the command that must follow](docs/server.md#after-a-restore). [Not solved yet](THREAT_MODEL.md#a-device-that-was-removed): with help from whoever runs the server, change records, read what the other devices write until they hear of the removal, and, if the user ever recovers with words from before the removal, read and change all that follows |
| **Somebody who photographs the code for a new device** | Get the key, as long as the user compares the digits before saying yes | Make the user start again. If they also run the server, their digits match once in a million tries |
| **Somebody with a user's 24 words or unlocked device** | Be stopped | Do everything |

Bellhop can't help when somebody else controls one of the user's devices, or when the app itself is hostile. [`THREAT_MODEL.md`](THREAT_MODEL.md) goes through each attack, with the test that shows what stops it, or says that there is none. To report a hole, see [`SECURITY.md`](SECURITY.md).

The tests simulate crashes and lost connections in random order. [What they cover](docs/testing.md), and [what still goes wrong](crates/bellhop-sync/tests/known_losses.txt).

## Licence

The library is under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), for any app. The server is under the [GNU AGPL 3.0](crates/bellhop-server/LICENSE): if you run a changed version for others, you share the changes with them.
