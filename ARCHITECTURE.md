# Architecture

Bellhop is small enough to read in one sitting: three crates of Rust and SQL (see [current counts](README.md#this-is-the-entire-codebase)). This guide maps the crates, gives you a 60-minute reading order, and calls out the invariants that keep edits safe and the server untrusted.

For byte layouts and cryptography, see [`FORMAT.md`](FORMAT.md). For attacks and known gaps, see [`THREAT_MODEL.md`](THREAT_MODEL.md). For how each layer is tested, see [`docs/testing.md`](docs/testing.md).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-dark.svg">
  <img src="docs/architecture-light.svg" alt="System architecture across the trust boundary. On the trusted device, your app keeps its records in bellhop-sync or implements RecordStore for it, and implements SecretStore. bellhop-sync also moves large files. On the untrusted server, bellhop-server uses Postgres 18 and an on-disk removal_log, and presigns URLs for an optional S3 file store. Both sides depend on bellhop-protocol for cryptography, wire types, and pure write-acceptance rules.">
</picture>

## Crate dependency map

Every diagram in this repository assigns one shape per concept: rounded blue boxes are device crates, dark violet boxes are server crates, teal double-brackets are test harnesses, and white boxes are plain interfaces.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 36, "wrappingWidth": 320}}}%%
flowchart TB
  e2e[["bellhop-e2e<br/>(Docker tests)"]]:::check
  app("Your app<br/>(SecretStore, and RecordStore<br/>for its own database)"):::plain
  sync(["bellhop-sync<br/>(blocking client)"]):::device
  srv["bellhop-server<br/>(tokio + axum + Postgres)"]:::server
  proto("bellhop-protocol<br/>(crypto, wire, accept rules)"):::plain

  app --> sync
  sync --> proto
  srv --> proto
  e2e -.->|"spawns"| srv
  e2e -.->|"runs folder example"| sync

  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef check fill:#ccfbf1,stroke:#0f766e,color:#134e4a
```

`bellhop-protocol` sits at the bottom and defines the contract both sides must agree on. `bellhop-sync` does not depend on `bellhop-server`, and has no async runtime.

## Read Bellhop in 60 minutes

Work from the bottom up: shared rules first, then the client engine, then the server.

### 1. `crates/bellhop-protocol` (~15 min)

Pure cryptography, wire types, and write rules shared by client and server. No I/O happens here.

| File | Responsibility |
| --- | --- |
| [`ids.rs`](crates/bellhop-protocol/src/ids.rs) | Fixed-size identifiers and byte strings encoded as URL-safe base64 in JSON. |
| [`keys.rs`](crates/bellhop-protocol/src/keys.rs) | Account keys and purpose-specific keys derived from them. |
| [`envelope.rs`](crates/bellhop-protocol/src/envelope.rs) | How one record is encrypted and decrypted (`XChaCha20-Poly1305`). |
| [`history.rs`](crates/bellhop-protocol/src/history.rs) | Causal history per record version so devices detect stale rows after a restore. |
| [`accept.rs`](crates/bellhop-protocol/src/accept.rs) | Pure write-acceptance functions that prevent lost edits. Every server uses them. |
| [`bundle.rs`](crates/bellhop-protocol/src/bundle.rs) | Account keys and the device list, sealed for one recipient device. |
| [`pairing.rs`](crates/bellhop-protocol/src/pairing.rs) | Three-message pairing protocol and six-digit verification code. |
| [`recovery.rs`](crates/bellhop-protocol/src/recovery.rs) | The 24 recovery words acting as their own device identity. |
| [`devices.rs`](crates/bellhop-protocol/src/devices.rs) | Request types for pairing and removing devices. |
| [`file.rs`](crates/bellhop-protocol/src/file.rs) | Immutable encrypted file parts and the record that carries each file's key. |
| [`wire.rs`](crates/bellhop-protocol/src/wire.rs) | HTTP request and response JSON bodies. |
| [`vectors.rs`](crates/bellhop-protocol/src/vectors.rs) | Test-vector verifier (excluded from shipping line counts). |

### 2. `crates/bellhop-sync` (~30 min)

The blocking client library embedded in your app. Read `store.rs`, `state.rs`, and `engine.rs` closely: that is where most subtle edge cases live.

| File | Responsibility |
| --- | --- |
| [`store.rs`](crates/bellhop-sync/src/store.rs) | The `RecordStore` trait that an app with a database of its own implements, and what one `Conflict` can become. |
| [`door.rs`](crates/bellhop-sync/src/door.rs) | Single boundary to the server transport and the OS keychain (`SecretStore`). |
| [`transport.rs`](crates/bellhop-sync/src/transport.rs) | How requests leave the device: an address, a token and a limit around the app's `Transport`. Parts of files go this way too. |
| [`client.rs`](crates/bellhop-sync/src/client.rs) | The HTTP client that comes with the library. |
| [`access.rs`](crates/bellhop-sync/src/access.rs) | This device's place in the account: secrets, other devices, and key rotation. |
| [`bellhop.rs`](crates/bellhop-sync/src/bellhop.rs) | The one object of the API, from app startup to shutdown. |
| [`config.rs`](crates/bellhop-sync/src/config.rs) | Every setting, and the standard set `Config::new`. |
| [`folder.rs`](crates/bellhop-sync/src/folder.rs) | A `RecordStore` over files that other programs change too. |
| [`folder/large.rs`](crates/bellhop-sync/src/folder/large.rs) | How a large file gets to its place: check, back up, replace. |
| [`folder/left.rs`](crates/bellhop-sync/src/folder/left.rs) | Large files that stay on the server: list, play, download, free the room. |
| [`kv.rs`](crates/bellhop-sync/src/kv.rs) | A `RecordStore` that Bellhop keeps itself, in `data.db`. |
| [`keep.rs`](crates/bellhop-sync/src/keep.rs) | The one thread of the library: when an app syncs. |
| [`status.rs`](crates/bellhop-sync/src/status.rs) | One value for the window: what sync does, and each problem. |
| [`account.rs`](crates/bellhop-sync/src/account.rs) | The account that is on now, inside of `Bellhop`, and its entry point into sync. |
| [`state.rs`](crates/bellhop-sync/src/state.rs) | Local SQLite state file recording what this device last agreed on with the server. |
| [`engine.rs`](crates/bellhop-sync/src/engine.rs) | The crash-safe sync loop: settle, download, apply/merge, upload. |
| [`engine/files.rs`](crates/bellhop-sync/src/engine/files.rs) | Moves the large files of a sync, after its records. |
| [`files/transfer.rs`](crates/bellhop-sync/src/files/transfer.rs) | Splits, pads, encrypts, uploads, downloads and checks the parts of a file, and resumes after a stop. |
| [`files/entry.rs`](crates/bellhop-sync/src/files/entry.rs) | File records in the state file, encrypted because each one has a key. |
| [`pairing.rs`](crates/bellhop-sync/src/pairing.rs) | Pairing state machines for both the existing device and the joining device. |
| [`recovery.rs`](crates/bellhop-sync/src/recovery.rs) | Opening an account on a new device using 24 recovery words. |
| [`devices.rs`](crates/bellhop-sync/src/devices.rs) | Device listing, removal, and replacing recovery words. |
| [`words.rs`](crates/bellhop-sync/src/words.rs) | The recovery words as an app sees them, without what they open. |
| [`error.rs`](crates/bellhop-sync/src/error.rs) | Every cause of an error, and the one action that an app gets for it. |
| [`sentences.rs`](crates/bellhop-sync/src/sentences.rs) | What an app can say to its user. |
| [`testing.rs`](crates/bellhop-sync/src/testing.rs) | In-memory server obeying the exact same rules as Postgres (test helper). |

### 3. `crates/bellhop-server` (~15 min)

One `tokio` + `axum` binary backed by Postgres 18. It stores ciphertext and enforces write ordering and limits without holding any key.

| File | Responsibility |
| --- | --- |
| [`main.rs`](crates/bellhop-server/src/main.rs) | CLI commands (`serve`, `migrate`, `invite`, `restored`, and more). |
| [`config.rs`](crates/bellhop-server/src/config.rs) | Strict TOML config parser with zero default values. |
| [`http.rs`](crates/bellhop-server/src/http.rs) | `axum` routes delegating to `store.rs`. |
| [`counter.rs`](crates/bellhop-server/src/counter.rs) | In-memory rate-limit counters. |
| [`store.rs`](crates/bellhop-server/src/store.rs) | Postgres queries wrapping `bellhop-protocol/src/accept.rs`. |
| [`devices.rs`](crates/bellhop-server/src/devices.rs) | Queries for adding/removing devices, key changes, and pairings. |
| [`removals.rs`](crates/bellhop-server/src/removals.rs) | Append-only on-disk log of deleted accounts and removed devices. |
| [`files.rs`](crates/bellhop-server/src/files.rs) | File metadata rows, presigned URLs, and the look into the file store that finds lost files. |
| [`purge.rs`](crates/bellhop-server/src/purge.rs) | The `purge` command, which a timer runs each day: marks unreferenced files, deletes parts, then deletes rows. |

## How one sync runs

A sync in [`engine.rs`](crates/bellhop-sync/src/engine.rs) executes four phases, and then moves large files. It begins new parts for `Config::file_time`, and at least one part goes each way. When a file has come or gone, it goes through the records once more. Every step persists to [`state.rs`](crates/bellhop-sync/src/state.rs) before taking effect, or is safe to repeat verbatim if the app crashes or loses the network halfway through.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/sync-cycle-dark.svg">
  <img src="docs/sync-cycle-light.svg" alt="The four phases of one sync cycle: 1. Settle unfinished work recorded in state.rs after a prior crash. 2. Download encrypted pages since the saved cursor and refresh device keys. 3. Decrypt, verify history, and call apply or merge with optimistic hash checking. 4. Diff local list against state.rs, encrypt new or missing records, and upload in batches.">
</picture>

Without its SQLite state file, a device syncs again only after your user has said yes to the account, and then compares every collection once. That loses an edit only in [rare cases](FORMAT.md#a-conflict), most of them together with a restore of the server. If the server was restored from an older backup and forgot a record, step 4 notices the missing record against local state and uploads it again.

## Key architectural invariants

- **One set of write rules.** [`accept.rs`](crates/bellhop-protocol/src/accept.rs) encodes write acceptance as pure functions. Both the in-memory test server ([`testing.rs`](crates/bellhop-sync/src/testing.rs)) and Postgres ([`store.rs`](crates/bellhop-server/src/store.rs)) call them, and [`conformance.rs`](crates/bellhop-server/tests/conformance.rs) runs the same checks against both.
- **Blocking client, async server.** `bellhop-sync` has no async runtime so apps can call it from any thread or UI architecture without dragging in `tokio`. Only `bellhop-server` uses `tokio`.
- **Single SQLite minor version.** `rusqlite` stays aligned with host apps because a binary can link SQLite only once.
- **Missing records are never deletions.** Deletions travel as explicit encrypted records. History vectors in [`history.rs`](crates/bellhop-protocol/src/history.rs) separate old versions from new ones even if server sequence numbers rewind after a restore.
- **No default configuration values.** [`config.rs`](crates/bellhop-server/src/config.rs) fails fast with the missing key name so operators never run on a guessed limit.
- **`unsafe` is forbidden** across the entire workspace.
- **Revocations survive database restores.** The server keeps `removal_log` on its own disk outside Postgres. After restoring a backup, running `bellhop-server restored` replays those removals before traffic resumes. When nobody runs it, the server notices [most restores](THREAT_MODEL.md#g9-a-restore-can-go-unnoticed) and does the same:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/deploy-restore-dark.svg">
  <img src="docs/deploy-restore-light.svg" alt="Yesterday's backup still lists a phone removed today. The restored command reads the separate removal log to keep it removed before the server starts.">
</picture>

## How the tests map to the code

| Test suite | What it proves |
| --- | --- |
| [`crates/bellhop-sync/tests/cases.rs`](crates/bellhop-sync/tests/cases.rs) | Individual regression cases written before each rule fix. |
| [`crates/bellhop-sync/tests/devices.rs`](crates/bellhop-sync/tests/devices.rs) | Device pairing, recovery, removal, and a server that lies. |
| [`crates/bellhop-sync/tests/folder.rs`](crates/bellhop-sync/tests/folder.rs), [`large.rs`](crates/bellhop-sync/tests/large.rs) | Notes and large files in a real folder that other programs change too, with a stop at any step. |
| [`crates/bellhop-sync/tests/interleavings.rs`](crates/bellhop-sync/tests/interleavings.rs) | Randomized multi-device sync, crashes, and restores from a reproducible seed (`BELLHOP_SEED`). |
| [`crates/bellhop-sync/tests/sequences.rs`](crates/bellhop-sync/tests/sequences.rs) | Exhaustive short chains of edge-case events compared against [`known_losses.txt`](crates/bellhop-sync/tests/known_losses.txt). |
| [`crates/bellhop-server/tests/conformance.rs`](crates/bellhop-server/tests/conformance.rs) | Rules that both the in-memory test server and Postgres must obey identically. |
| [`crates/bellhop-server/tests/postgres.rs`](crates/bellhop-server/tests/postgres.rs), [`files.rs`](crates/bellhop-server/tests/files.rs) | The server with a real Postgres and a real file store. |
| [`crates/bellhop-server/tests/random_files.rs`](crates/bellhop-server/tests/random_files.rs) | Randomized file transfers, interruptions, and purges against a real server and Garage. |
| [`crates/bellhop-e2e`](crates/bellhop-e2e) | Full Docker walkthroughs, including [`docs/quickstart.md`](docs/quickstart.md) command output checks. |
| [`scripts/safety_rules.py`](scripts/safety_rules.py) | Removes one safety rule at a time and asserts a test fails. |

See [`docs/testing.md`](docs/testing.md) for how to run each suite and decide where a new test belongs.
