# Bellhop

<p align="center">
  <img src="docs/mascot.webp" width="440" alt="Bellhop's mascot: a red panda in a bellhop's uniform carries a locked suitcase from a laptop to a phone.">
</p>

**Keep your users' devices in sync through a server that cannot read their data.**

Bellhop is simple encrypted sync for apps. Each record is encrypted before it leaves the device. You add a Rust library to your app and run one small server, or let somebody else run it. All of it is 5,118 lines, small enough to read before you use it.

> [!WARNING]
> **Do not use this for real data yet.** Nobody outside the project has reviewed the encryption. This page will say so until someone has. The library and the server work together in tests, but there is no release, no app uses them, and the format can still change.

## Why Bellhop

- **The server cannot read the data.** Names, contents and keys reach it only in encrypted form.
- **The key exchange is hybrid post-quantum.** Devices get their keys through X25519 with ML-KEM-768 ([FIPS 203](https://csrc.nist.gov/pubs/fips/203/final)), so what somebody records today stays safe unless both are broken.
- **The parts around the encryption are included.** Pairing a device with a code, recovery words, and a new key when a device is removed.
- **Conflicts are yours to settle.** The server refuses an edit that was based on an old version. Your app merges the two, or keeps both.
- **Your app keeps its own storage.** You implement one trait over your files or tables.
- **The server is one program and Postgres.** It serves many users and keeps only the latest encrypted copy of each record.
- **Tested against bad luck.** Simulated devices edit, crash, lose replies, join and leave in random order.

It does not share data between users, edit live, query on the server or keep old versions.

## How it works

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  subgraph L["Laptop"]
    a1("Your app"):::plain <--> b1([Bellhop]):::device
    k1{{"Keys"}}:::key --- b1
  end
  subgraph P["Phone"]
    a2("Your app"):::plain <--> b2([Bellhop]):::device
    k2{{"Keys"}}:::key --- b2
  end
  b1 <--> c[/"Ciphertext"/]:::cipher
  b2 <--> c
  c <--> s["Server and Postgres"]:::server
  class L,P area
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#ede9fe,stroke:#7c3aed,color:#4c1d95
  classDef cipher fill:#d1fae5,stroke:#059669,color:#064e3b
  classDef key fill:#fef3c7,stroke:#d97706,color:#78350f
  classDef plain fill:#f3f4f6,stroke:#6b7280,color:#1f2937
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

**A sync** downloads what changed, checks it and gives it to your app, and then uploads your app's changes. It can stop at any point. A record that is missing at the server is never taken for a deletion.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart LR
  o([Old device]):::device -->|"pairing code"| n([New device]):::device --> d("Do both show the<br/>same six digits?"):::plain
  w{{"24 words"}}:::key -->|"all devices are lost"| r([New device]):::device
  x{{"New key"}}:::key -->|"after a removal"| y([Remaining<br/>devices]):::device
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef key fill:#fef3c7,stroke:#d97706,color:#78350f
  classDef plain fill:#f3f4f6,stroke:#6b7280,color:#1f2937
```

- **Add a device:** the keys go over, encrypted, once a person says that the digits are the same.
- **Lose all devices:** the words open the account again, if [the server's limits leave room](THREAT_MODEL.md#g8-the-recovery-words-need-a-free-place). Without them and without a device, nobody can.
- **Remove a device:** those that may write encrypt the records again with the new key.

[`FORMAT.md`](FORMAT.md) has every step and every byte, and says which ciphers and libraries Bellhop uses.

## Threat model

| Who | Cannot | Still can |
| --- | --- | --- |
| **Somebody on the network** | Read or change anything | See who syncs, when and how much |
| **The server and who runs it** | Read names, contents or keys, change or make up a record, or let a device in | See how many records and devices there are, their padded sizes, times and addresses. Hide changes, or refuse to work. By lying about its past, bring back old versions or [make an edit disappear](THREAT_MODEL.md#known-gaps) |
| **A thief of the database** | Read a record, or sign in | Keep the ciphertexts, and read them if a key leaks later |
| **Who records today and has a quantum computer later** | Read keys or records, unless X25519 and ML-KEM-768 are both broken | See the metadata, and [the web traffic](THREAT_MODEL.md#somebody-who-records-now-and-has-a-quantum-computer-later) around it if your web server chose an older key exchange |
| **Another user of the server** | Reach your account | Use up the server: its requests, connections and disk |
| **A removed device** | Sign in, or read what is encrypted with the new key | Keep what it had. [Together with the server](THREAT_MODEL.md#a-device-that-was-removed), change records, and read what a device writes that has not heard of the removal |
| **Who photographs the pairing code** | Get a key without your yes to the digits | Block that pairing. With the server's help, guess the digits, one chance in a million |
| **Who has the recovery words, or an unlocked device** | | Do everything |

Out of scope are a device that somebody else controls and an app that is itself hostile. [`THREAT_MODEL.md`](THREAT_MODEL.md) goes through each attack with the test that shows what stops it, and lists the known gaps.

## How many lines it is

<!-- lines:start -->
| Part | What it does | Lines |
| --- | --- | ---: |
| [`bellhop-sync`](crates/bellhop-sync) | The library in your app: the sync loop, conflicts, pairing, recovery | 2,491 |
| [`bellhop-server`](crates/bellhop-server) | The server | 1,105 |
| [`bellhop-protocol`](crates/bellhop-protocol) | What both must agree on: the encryption, the messages, the rules for a write | 1,522 |
| **Everything** | | **5,118** |

58 of these lines are SQL, and the rest is Rust.
<!-- lines:end -->

Comments count, and blank lines and tests do not. The ciphers themselves come from other Rust libraries, which are not in the number. [`scripts/lines.sh`](scripts/lines.sh) counts, and a pull request fails when this page has another number or when Bellhop grows past its limit.

## How it compares

Bellhop's column shows what is built and has a test. The others were checked in December 2026. [Which one fits your app](docs/comparison.md) says when to choose another one.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/comparison-dark.svg">
  <img src="docs/comparison-light.svg" alt="What Bellhop, Etebase, Jazz, Syncular, PowerSync and Firefox Sync include. Bellhop has encryption, conflict handling, recovery and key replacement. It does not have files, sharing between users or live updates, and no product uses it yet.">
</picture>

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

[Running a server](docs/server.md) says what a server that stays needs: HTTPS, backups, and what to do after a restore.

## Licence

The library is under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), as you prefer, so any app can use it. The server, in `crates/bellhop-server`, is under the [GNU AGPL 3.0](crates/bellhop-server/LICENSE): if you run a changed version for others, you share the changes with them.
