# Bellhop

<p align="center">
  <img src="docs/mascot.webp" width="440" alt="Bellhop's mascot: a red panda in a bellhop's uniform carries a locked suitcase from a laptop to a phone.">
</p>

**Keep your users' devices in sync through a server that cannot read their data.**

Bellhop is for apps with private data, such as notes. You add a Rust library to your app, and run one small server or let somebody else run it. The library encrypts each record, for example a note, on the device. Only the user's devices have the key. All of it is 5,725 lines, small enough to read before you use it.

> [!WARNING]
> **Bellhop is a new project. Use it at your own risk.** It is built for [Knowie](https://www.knowie.ai), and no other app uses it yet.

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/sync-dark.svg">
  <img src="docs/sync-light.svg" alt="A laptop shows the note Shopping, milk, bread. It uploads the note to the server, which has no key and stores unreadable bytes. A phone with the key downloads it and shows the same note.">
</picture>

The names of notes are encrypted too. Your app starts each sync. It downloads and checks changes, uploads yours, and can stop at any point. When you delete a note, your other devices delete it too, unless one of them has edited it. When the server loses a note, your devices keep it.

### Add a device (pairing)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/add-device-dark.svg">
  <img src="docs/add-device-light.svg" alt="1. Your laptop shows a code, and your new phone scans it. 2. Both show the same six digits. 3. You compare them and say yes on the laptop. 4. The laptop sends your key to the new phone, encrypted.">
</picture>

### Lose every device (recovery)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/lose-devices-dark.svg">
  <img src="docs/lose-devices-light.svg" alt="1. When you start, you write down 24 words. 2. Later, all your devices are gone. The server still has your notes, encrypted. 3. You type the words into a new phone. 4. It downloads your notes and decrypts them.">
</picture>

Without the words or a device, nobody can open the notes. The new phone is one more device, and [the server's limits](THREAT_MODEL.md#g8-the-recovery-words-need-a-free-place) must allow it.

### Remove a device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/remove-device-dark.svg">
  <img src="docs/remove-device-light.svg" alt="1. You remove your lost phone on your laptop. 2. The laptop makes a new key and sends it to your tablet, and not to the lost phone. 3. Its next sync encrypts your notes again. 4. The lost phone has only the old key and cannot read the new copies. It keeps the notes from before.">
</picture>

The old 24 words still work after that, but the lost phone could misuse them. So your app shows new ones, and the user types three of them back. The old ones stop working when the server has accepted the change, so keep the old paper until the app says so. Step 3 needs a sync of a device that may change the notes, and [until then](THREAT_MODEL.md#g16-a-record-can-stay-under-the-old-key) the server has the copies under the old key. If the lost phone gets help from whoever runs the server, [it can still do harm](THREAT_MODEL.md#a-device-that-was-removed). [`FORMAT.md`](FORMAT.md) has every step, byte, cipher and library.

## What you get

- **Two edits of one note do not overwrite each other.** The server refuses the second, and your code merges the two or keeps both.
- **Protection against a future quantum computer.** Keys travel under two methods at once, X25519 and [ML-KEM-768](https://csrc.nist.gov/pubs/fips/203/final). Whoever records them today has to break both.
- **A small server.** One program and Postgres serve many users, and keep only the latest encrypted copy of each record.
- **Tests in which things go wrong.** Simulated devices edit, crash, lose the connection, join and leave in random order. A lost edit fails the test.

Not included: images and files, sharing between users, live editing, search on the server, old versions.

## What you write

Your data stays in your files or tables. You implement two Rust traits: `Collection` reads, writes and merges your records, and `SecretStore` keeps the device's keys in the system's keychain. You also show the code, the digits and the words, as in [this example](crates/bellhop-sync/examples/folder.rs).

## Threat model

| Attacker | Cannot | Can |
| --- | --- | --- |
| **Somebody on the network** | Read or change anything | See who syncs, when and how much |
| **The server, and whoever runs it** | Read names, contents or keys, change or make up a record, or add a device that can read | Count records and devices, and see times, addresses and sizes, which your app can round up. Hide changes, show a new device old data, or stop working |
| **A thief of the database** | Read a record, or sign in | Keep the encrypted records, and read them if your key leaks later |
| **Somebody who records now, with a quantum computer later** | Read keys or records, unless they break both X25519 and ML-KEM-768 | See who synced and when, and [open the HTTPS](THREAT_MODEL.md#somebody-who-records-now-and-has-a-quantum-computer-later) around the records if your web server uses an older method |
| **Another user of the server** | Reach your account | Slow the server down, or fill its disk |
| **A device that you removed** | Sign in, or read what is encrypted with the new key | Keep what it had. [Not solved yet](THREAT_MODEL.md#a-device-that-was-removed): with help from whoever runs the server, change records, read what your devices write until they hear of the removal, and, if you ever recover with words from before the removal, read and change all that follows |
| **Somebody who photographs the code for a new device** | Get your key, as long as you compare the digits before you say yes | Make you start again. If they also run the server, their digits match once in a million tries |
| **Somebody with your 24 words or your unlocked device** | Be stopped | Do everything |

Out of scope are a device in your account that somebody else controls, and a hostile app. [`THREAT_MODEL.md`](THREAT_MODEL.md) goes through each attack with the test that shows what stops it, and lists the [known gaps](THREAT_MODEL.md#known-gaps). In three of them bad luck can cost an edit.

## How many lines it is

<!-- lines:start -->
| Part | What it does | Lines |
| --- | --- | ---: |
| [`bellhop-sync`](crates/bellhop-sync) | The library in your app: the sync loop, conflicts, pairing, recovery | 2,723 |
| [`bellhop-server`](crates/bellhop-server) | The server | 1,317 |
| [`bellhop-protocol`](crates/bellhop-protocol) | What both must agree on: the encryption, the messages, the rules for a write | 1,685 |
| **Everything** | | **5,725** |

78 of these lines are SQL, and the rest is Rust.
<!-- lines:end -->

Comments count. Blank lines, tests and other people's libraries, such as the ciphers, do not. Each pull request [checks the numbers](scripts/lines.sh).

## How it compares

Bellhop's column shows what is built and has a test. The others were checked in December 2026. [Which one fits your app](docs/comparison.md) says when to choose another one.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-dark.svg">
  <img src="docs/comparison-light.svg" alt="What Bellhop, Etebase, Jazz, Syncular, PowerSync and Firefox Sync include. Bellhop has encryption, recovery and key replacement, and most of the conflict handling. It does not have files, sharing between users or live updates, and it is new: only Knowie is built on it.">
</picture>

Bellhop is only "partly" at conflicting edits, because bad luck can still lose one in [three known gaps](THREAT_MODEL.md#known-gaps).

## Run a server

With Docker, Rust and a copy of this repository:

```bash
docker compose up -d
docker compose run --rm server invite
```

The second command prints an invite, for one account. Two folders play laptop and phone. `create` prints the 24 words:

```bash
mkdir one two
cargo run -p bellhop-sync --example folder -- create one http://localhost:8080 <invite>
```

Then pair the second:

```bash
cargo run -p bellhop-sync --example folder -- pair one
```

It prints another command, for a second terminal. If the digits match, answer `y` in the first. Then write a note, and sync both:

```bash
echo hello > one/note.txt
cargo run -p bellhop-sync --example folder -- sync one
cargo run -p bellhop-sync --example folder -- sync two
cat two/note.txt
```

[Running a server](docs/server.md) is about real use: HTTPS, backups, and restoring them.

## Licence

The library is under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), for any app. The server is under the [GNU AGPL 3.0](crates/bellhop-server/LICENSE): if you run a changed version for others, you share the changes with them.
