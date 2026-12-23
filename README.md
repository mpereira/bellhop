# Bellhop

**Simple encrypted sync for apps. The server holds your users' data only as ciphertext, and only they have the keys.**

Bellhop keeps each user's data the same on all their devices. Each record is encrypted before it leaves the device, so nobody has to trust the server with what is in it. You add a Rust library to your app and run one small server, or let somebody else run it. All of it is 5,103 lines, nearly all Rust, and small enough to read before you use it.

> [!WARNING]
> **Do not use this for real data yet.** Nobody outside the project has reviewed the encryption. This page will say so until someone has. The library and the server work together in tests, but there is no release, no app uses them, and the format can still change.

## Why Bellhop

Bellhop does one job: it keeps each user's own devices in step.

- **The server cannot read the data.** It gets the names, the contents and the keys only in encrypted form. [What it can still see](#what-the-server-sees) is a short list.
- **The parts around the encryption are included.** Pairing a device with a code, recovery words, and a new key when a device is removed.
- **One server, many users.** Each user has an account with keys of their own, and cannot reach another account.
- **No silent overwrites.** The server refuses an edit that was based on an old version. Your app merges the two, or keeps both.
- **Your app keeps its own storage.** You implement one trait over your files or tables. Bellhop does not own your database.
- **The server is one program and Postgres.** It keeps only the latest encrypted copy of each record, so storage does not grow with every edit.
- **Tested against bad luck.** Simulated devices edit, crash, lose replies, join and leave in random order. Each failure can be replayed from its seed.

## How many lines it is

<!-- lines:start -->
| Part | What it does | Lines |
| --- | --- | ---: |
| [`bellhop-sync`](crates/bellhop-sync) | The library in your app: the sync loop, conflicts, pairing, recovery | 2,491 |
| [`bellhop-server`](crates/bellhop-server) | The server | 1,105 |
| [`bellhop-protocol`](crates/bellhop-protocol) | What both must agree on: the encryption, the messages, the rules for a write | 1,507 |
| **Everything** | | **5,103** |

58 of these lines are SQL, and the rest is Rust.
<!-- lines:end -->

Comments count, and blank lines and tests do not. The ciphers themselves come from other Rust libraries, which are not in the number. [`scripts/lines.sh`](scripts/lines.sh) counts, and a pull request fails when this page has another number or when Bellhop grows past its limit.

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-dark.svg">
  <img src="docs/architecture-light.svg" alt="A laptop, a server and a phone. On each device, your app keeps its data in its own storage. The Bellhop library encrypts and decrypts it, with keys from the keychain and a state file about the last sync. Only ciphertext goes to the server, which keeps the latest one of each record in Postgres.">
</picture>

**A device** compares your app's records with what it remembers from the last sync. It downloads what others changed, decrypts it, checks it, and gives it to your app. Then it encrypts your app's changes and uploads them. It can stop at any point, and the next sync goes on from there.

**The server** stores one ciphertext for each record, under an id that says nothing about the name. It gives every write a number, so a device can ask for all that came after the last one it saw. It checks who writes, and that the writer knew the latest version.

**When two devices edit the same record**, the server refuses the second one. That device downloads the first edit and asks your app what to do. Your app returns one merged content, or a name for a copy, and then both edits stay. A record that is only missing somewhere is never taken for a deletion.

**To add a device**, the old one shows a code, for example as a QR code. Both devices then show six digits. The old one sends the keys after a person has said that the digits are the same. A server that puts itself between them changes the digits, except by a chance of one in a million.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/pairing-dark.svg">
  <img src="docs/pairing-light.svg" alt="Pairing in five steps. 1: the old device shows a code with a secret and the hash of a random number, and the server never sees it. 2: the new device sends its name and public key, encrypted with the secret. 3: the old device sends the number, which must match the hash. 4: both show six digits, and a person compares them and says yes on the old device. 5: the old device sends all keys, encrypted for the new device.">
</picture>

**When all devices are lost**, 24 recovery words open the account on a new one. The words count as a device: every change of the keys also encrypts the new keys for them. Without a device and without the words, nobody can get the data back.

**When a device is removed**, another one makes a new key and encrypts it for each device that stays. The server stops accepting the removed one, and the next syncs encrypt every record again. What the removed device already has stays on it.

### What it is made of

| | Used for | Why this one |
| --- | --- | --- |
| [XChaCha20-Poly1305](https://datatracker.ietf.org/doc/html/draft-irtf-cfrg-xchacha) | Encrypting each record | It also detects every change, and its nonces are long enough to pick at random |
| [HKDF](https://www.rfc-editor.org/rfc/rfc5869) with SHA-256 | Making keys from keys | Each purpose gets a key of its own |
| [HMAC](https://www.rfc-editor.org/rfc/rfc2104) with SHA-256 | The ids of records and collections | The same name gives the same id on all devices, and without the key nobody can test a guess |
| [HPKE](https://www.rfc-editor.org/rfc/rfc9180) with X25519 | Giving the keys to a device | An open standard for encrypting to a public key |
| [BIP-39](https://github.com/bitcoin/bips/blob/master/bip-0039.mediawiki) words | Recovery | People can write them down, and a checksum finds most typing mistakes |
| A code and six digits | Pairing | The first message is fixed before the digits can be known, so an attacker has one guess in a million |
| [Postgres](https://www.postgresql.org/) | The server's storage | Its transactions keep the numbers of the writes in order, and backups are well known |
| [`axum`](https://github.com/tokio-rs/axum) | The server's HTTP | Small, and the usual choice with `tokio` |
| [`sqlx`](https://github.com/launchbadge/sqlx) | The server's queries | Plain SQL, and it runs the migrations |
| [SQLite](https://sqlite.org/) | The state file on each device | A crash leaves the old state or the new one |

Bellhop puts two things together from these itself: the pairing, and the proof that new keys come from a device of the account. A review should start there. [`FORMAT.md`](FORMAT.md) describes both, and every byte of the rest.

## What the server sees

For each account, the server and whoever runs it can see:

- how many records there are, and their size, rounded up,
- when each record changes, which device sent the change, and whether it was a deletion,
- how many devices there are, when one comes or goes, and their network addresses.

It does not see names, contents or keys. It can also hide changes, give a new device an old state, or refuse to work: encryption does not prevent that. The [threat model](FORMAT.md#what-it-protects) says what each kind of attacker can and cannot do, and [what Bellhop does not promise](FORMAT.md#what-it-does-not-promise).

## How it compares

Bellhop's column shows what is built and has a test. It is not released, and nobody uses it yet. The other columns were checked in December 2026.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-dark.svg">
  <img src="docs/comparison-light.svg" alt="What Bellhop, Etebase, Jazz, Syncular, PowerSync and Firefox Sync include. Bellhop has encryption, conflict handling, recovery and key replacement. It does not have files, sharing between users or live updates, and no product uses it yet.">
</picture>

## Which one fits your app

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/which-one-dark.svg">
  <img src="docs/which-one-light.svg" alt="If users share data, Jazz or Etebase. If the server may read the data, PowerSync. If the sync engine should own your tables, Syncular. If you need something proven today, Etebase. Otherwise Bellhop, once it is released and reviewed.">
</picture>

In more detail:

| | Good at | Choose it over Bellhop when | What it leaves to you |
| --- | --- | --- | --- |
| [Etebase](https://www.etebase.com/) | End-to-end encrypted accounts, sharing and history. EteSync is built on it | You need sharing between people, or old versions of each item | Replacing the keys after a device is lost, deleting old versions |
| [Jazz](https://jazz.tools/) | Live collaboration, with permissions, [encryption](https://jazz.tools/docs/e2ee/limits) and recovery built in | Several people edit the same thing, and your backend is in TypeScript | A TypeScript backend. Its Rust client is marked experimental |
| [PowerSync](https://www.powersync.com/) | Sync from a backend database to SQLite in the app | The server may read the data, or needs to query it | [Encryption](https://docs.powersync.com/client-sdks/advanced/data-encryption.md), keys and conflict rules |
| [Syncular](https://github.com/syncular/syncular) | Offline-first SQL sync with a queue, conflicts, live updates and files | You want a full sync engine that owns the local tables | [Making and sharing keys](https://syncular.dev/concepts-encryption/), pairing, recovery |
| [Firefox Sync's server](https://github.com/mozilla-services/syncstorage-rs) | Encrypted browser data | You want to host sync for Firefox itself | The whole client, and all keys |
| [Automerge](https://automerge.org/) | Merging edits from many writers | Two people type in one document at the same time | The encryption and the keys |

Something wrong or out of date in this table? Please open an issue.

## What Bellhop does not do

Sharing data between users, live editing, queries on the server, or old versions of a record.

## Run a server

For a first look, with Docker:

```bash
docker compose up -d
docker compose run --rm server invite
```

The second command prints a code that creates one account. Then keep two folders the same with the example in [`crates/bellhop-sync/examples/folder.rs`](crates/bellhop-sync/examples/folder.rs):

```bash
mkdir one two
cargo run -p bellhop-sync --example folder -- create one http://localhost:8080 <the code>
cargo run -p bellhop-sync --example folder -- pair one
```

`pair` shows a command for the second folder. Run that in another terminal, compare the six digits, and say yes. Then:

```bash
echo hello > one/note.txt
cargo run -p bellhop-sync --example folder -- sync one
cargo run -p bellhop-sync --example folder -- sync two
```

For a server that stays:

- It needs Postgres 18 and a config file like [`bellhop.example.toml`](crates/bellhop-server/bellhop.example.toml). Every value must be there.
- Put a web server with HTTPS in front of it. Clients refuse plain HTTP, except on the same computer.
- Run `bellhop-server migrate` after each update, before `serve`.
- Run `bellhop-server purge` every day. It deletes expired pairings and invites.
- Back up the database, and keep `removal_log` on the server's own disk. After a restore, run `bellhop-server restored` before `serve`. It needs the log to keep removed devices out. Then each device syncs, and one that was added after the backup joins again. `serve` makes the log of a new server, and does not start when the log of a used one is gone.

## Licence

The library is under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), as you prefer, so any app can use it. The server, in `crates/bellhop-server`, is under the [GNU AGPL 3.0](crates/bellhop-server/LICENSE): if you run a changed version for others, you share the changes with them.
