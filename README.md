<h1 align="center">
  <img src="docs/cover.webp" width="800" alt="Bellhop: end-to-end encrypted sync. The mascot, a red panda in a bellhop's uniform, carries a locked suitcase from a laptop to a phone. Both show the same shopping list.">
</h1>

<p align="center">
  <strong>End-to-end encrypted sync for the notes, photos and videos in your Rust app.</strong>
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

Embed a small Rust library in your app to encrypt each record before it leaves the device, and run one server for all your users. Built for [Knowie](https://www.knowie.ai), Bellhop works for any Rust app that syncs private data across a single user's devices. Keeping accounts single-user leaves the entire codebase small enough to read before you ship it: 14,613 lines.

> [!WARNING]
> **Bellhop is early-stage software; use it at your own risk.** Only Knowie uses it in production so far, and it has not had an independent security audit. Read the [threat model](#threat-model) to see what it protects and where it falls short.

## Small by design

Bellhop deliberately leaves out features that add cryptographic complexity. Check the second list first to make sure it fits your app.

### What Bellhop does

- **Syncs records and files:** notes, structured records, a folder of files, and optional [large files](docs/how-it-works.md#files) such as images, recordings and videos.
- **Syncs by itself:** soon after an edit and at regular intervals. One [status](docs/app.md#what-to-show) says what to show your user, and [each error](docs/app.md#after-an-error) says what to do.
- **Encrypts names and contents:** the server stores opaque ciphertext, though it [still sees sizes and timestamps](THREAT_MODEL.md#what-the-server-sees).
- **Preserves conflicting edits:** keeps both versions or calls your merge function when both devices [can write](FORMAT.md#which-way-a-collection-goes), with [rare edge cases](THREAT_MODEL.md#known-gaps) and [reverts](FORMAT.md#a-conflict).
- **Manages the account key:** handles [pairing, recovery, and key rotation](docs/how-it-works.md#the-hard-part-is-the-account-key) when devices come and go.
- **Uses hybrid post-quantum key exchange:** wraps keys with X25519 and ML-KEM-768 so recorded traffic stays safe [against later quantum attacks](THREAT_MODEL.md#somebody-who-records-now-and-has-a-quantum-computer-later).
- **Serves many users:** one binary backed by Postgres 18.

### What Bellhop leaves out

- **Sharing between users.**
- **Real-time collaborative editing and server push.** The server never contacts a device. Each device asks it at regular intervals.
- **Server-side search.**
- **Version history,** though [older rows can persist briefly](THREAT_MODEL.md#somebody-with-a-copy-of-the-database-or-a-backup) in Postgres WAL/autovacuum storage and backups.

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/sync-dark.svg">
  <img src="docs/sync-light.svg" alt="A laptop shows the note Shopping, milk, bread. It uploads the encrypted note to the server, which has no key and stores opaque bytes. A phone with the key downloads and decrypts the same note.">
</picture>

Your app calls `start_sync()` once. Then Bellhop syncs by itself at regular intervals, and soon after an edit. An app with its own storage [says when it has one](docs/app.md#when-to-sync). Your app can interrupt a sync at any time. The server never starts one. Deletions propagate to other devices unless another device edited the same record offline. If the server loses a record (for example after a restore), devices detect it and upload their versions again: a missing record is never treated as a deletion.

| Flow | How Bellhop handles it |
| --- | --- |
| **[Add a device](docs/how-it-works.md#add-a-device)** | Single-use pairing code + six-digit verification code. Seals the account key with hybrid X25519 + ML-KEM-768 (`X-Wing` HPKE). |
| **[Lose every device](docs/how-it-works.md#lose-every-device)** | 24 recovery words open the account on a new device and remove lost devices in the same step. |
| **[Remove a lost device](docs/how-it-works.md#remove-a-lost-device)** | Rotates the account key and replaces recovery words; next sync re-encrypts records under the new key. ([Known gap](THREAT_MODEL.md#a-device-that-was-removed).) |
| **[Large files](docs/how-it-works.md#files)** | Optional S3-compatible file store (Garage tested). Splits, pads, and encrypts parts with a fresh per-file key for resumable transfers. A device can [leave a file on the server](docs/files.md#a-device-with-little-room), play it from there, and free the room of one it has. |

See [How Bellhop works](docs/how-it-works.md) for the full visual walkthrough and [11-concept vocabulary](docs/how-it-works.md#words), or [`ARCHITECTURE.md`](ARCHITECTURE.md) to read the codebase itself.

## Connect your app

Your app writes the screens, and Bellhop does the sync. Pick a place for each collection of records:

| Your app has | What it uses | What you write |
| --- | --- | --- |
| Nothing yet | [`bellhop.kv()`](docs/app.md#where-the-records-are) keeps the records in a SQLite file in your app's folder, with sync and without it | No storage |
| A folder of files | [`bellhop.synced_folder()`](docs/app.md#files-that-other-programs-change-too) tells a deleted file from one that is away for a moment, and moves [large files](docs/app.md#large-files-in-a-folder) | The trait `FolderStore` |
| A database of its own | The sync works on your records directly | The trait `RecordStore` |

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/app-parts-dark.svg">
  <img src="docs/app-parts-light.svg" alt="Your app picks one place for each collection of records. With nothing yet, it calls bellhop.kv() and Bellhop keeps the records. For a folder of files, it calls bellhop.synced_folder() and implements FolderStore. For its own database, it implements RecordStore. It always implements SecretStore for the OS keychain. Its screens call start_sync() and status(). bellhop-sync talks HTTPS through a reverse proxy to bellhop-server, which stores encrypted rows in Postgres, and moves the encrypted parts of large files to an optional file store.">
</picture>

The first one is the shortest. Add the library, and [start a server](docs/quickstart.md#1-start-the-server), which prints an invite code for your first user:

```bash
cargo add bellhop-sync
```

```rust
// Each time your app starts, on every device
let bellhop = Bellhop::open(Config::new(folder), YourKeychain)?;
let notes = bellhop.kv("notes", ConflictPolicy::keep_both())?;
let sync = bellhop.start_sync(vec![Arc::new(notes.clone())], show)?;

// Once, on the first device. Your user writes the 24 recovery words
// down, and gives three of them back
let words = PendingRecoveryWords::random();
let typed = ask_three_back(&words);
bellhop.create_account(server, invite, &words, &typed, &cancel)?;

// On the laptop
notes.put("shopping.md", b"milk\nbread")?;

// On the phone
let note = notes.get("shopping.md")?;
notes.put("shopping.md", b"milk\nbread\nbutter")?;
```

When your app changes a text that it has read before, such as in an editor, save with [`put_if_unchanged`](docs/app.md#where-the-records-are). It overwrites no edit that came from another device in between.

`keep_both()` says what happens when two devices edit one note at the same time. There are also `keep_one()` and `merge_with(…)`. `Config::new` has the standard values, and an app can use [its own](docs/app.md#settings).

Photos and videos are files in a folder. A device doesn't need room for all of them:

```rust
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
```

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

For large files, see [the files guide](docs/files.md#use-them-in-an-app).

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

Always show [`status.problems()`](docs/app.md#what-to-show): large batches of deletions wait for your user's yes, and a record can fail in your app. Start with [the app guide](docs/app.md) and the full [folder example](crates/bellhop-sync/examples/folder.rs).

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

## Codebase size

<!-- lines:start -->
| Part | What it is | Lines of code |
| --- | --- | ---: |
| [`bellhop-sync`](crates/bellhop-sync) | **Client library.** Handles sync, conflict resolution, device pairing, and large files, and recovers an account | 9,696 |
| [`bellhop-server`](crates/bellhop-server) | **Sync server.** Stores encrypted records and coordinates devices | 2,823 |
| [`bellhop-protocol`](crates/bellhop-protocol) | **Shared core.** Used by both client and server. Defines the cryptography, wire protocol, and write rules | 2,094 |
| **All of it** | | **14,613** |

111 lines are SQL; the rest is Rust.
<!-- lines:end -->

Comments count. Blank lines, tests, and third-party dependencies do not. CI enforces these counts with [`scripts/lines.sh`](scripts/lines.sh). Read the codebase in an hour with [`ARCHITECTURE.md`](ARCHITECTURE.md).

## How it compares

If your users need to share data or collaborate live, pick another project. [The comparison guide](docs/comparison.md) helps you choose. Other projects were reviewed in December 2026, and Bellhop's column only credits features backed by tests.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-dark.svg">
  <img src="docs/comparison-light.svg" alt="Feature comparison of Bellhop, Etebase, Jazz, Syncular, PowerSync, and Firefox Sync. Bellhop covers encryption, recovery, key rotation, files, re-upload after server restore, and most conflict handling. It omits version history, sharing, and real-time push, and is new.">
</picture>

Bellhop gets a half circle on conflict handling because of [three known gaps](THREAT_MODEL.md#known-gaps). See [restore behavior with citations](docs/comparison.md#a-server-that-is-restored-from-an-old-backup).

### How others handle files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-files-dark.svg">
  <img src="docs/comparison-files-light.svg" alt="File handling comparison of Bellhop, Etebase, Jazz, Ente, Proton Drive, and Cryptomator. All six hide file contents and names. Only Bellhop and Etebase pad file sizes. Bellhop also supports streaming playback, files that stay only on the server, resumable uploads, and key rotation on removal. None re-encrypt old files after removal. Bellhop has no sharing.">
</picture>

See [full sources and five additional systems](docs/comparison.md#files).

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
