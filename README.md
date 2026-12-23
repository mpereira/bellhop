# Bellhop

Bellhop is end-to-end encrypted sync for apps. It keeps each user's data the same on all their devices, through a server that cannot read any of it. One server holds as many users as you like.

> [!WARNING]
> **Do not use this for real data yet.** The client library and the server work together in tests, with pairing, recovery words and new keys after a device is removed. No app uses them, there is no release, and the format can still change. Nobody outside the project has reviewed the encryption. This page will say so until someone has.

It is a Rust library that you put in your app, and a small Rust server that you can run yourself.

## Why Bellhop

Bellhop does one job: it keeps each user's own devices in step.

- **One server, many users.** Each user has an account with keys of their own. Neither the server nor another user can read it.
- **The parts around the encryption are included.** Pairing a device by QR code, recovery words, and a new key when a device is removed.
- **The server is small.** One program and Postgres. It keeps only the latest encrypted copy of each record, so storage does not grow with every edit.
- **No silent overwrites.** The server refuses an edit that was based on an old version. Your app merges the two, or keeps both.
- **Your app keeps its own storage.** You implement one trait over your files or tables. Bellhop does not own your database.
- **Tested against bad luck.** Simulated devices edit, crash, lose replies, join and leave in random order. Each failure can be replayed from its seed.

## How it compares

The others are in use today. Bellhop is not, so its column shows what the first release is meant to have. Checked in December 2026.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-dark.svg">
  <img src="docs/comparison-light.svg" alt="What Bellhop, Etebase, Jazz, Syncular, PowerSync and Firefox Sync include. Bellhop plans encryption, conflict handling, recovery and key replacement. It does not plan files, sharing between users or live updates, and no product uses it yet.">
</picture>

## Which one fits your app

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/which-one-dark.svg">
  <img src="docs/which-one-light.svg" alt="If users share data, Jazz or Etebase. If the server may read the data, PowerSync. If the sync engine should own your tables, Syncular. If you need something proven today, Etebase. Otherwise Bellhop, once it is built and reviewed.">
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

## What the server sees

For each account: the number of records, their padded size, when each one changes, and the number of devices and their network addresses. It does not see names, contents or keys. [`FORMAT.md`](FORMAT.md) has the whole list, what an attacker can still do, and every byte of the format.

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
