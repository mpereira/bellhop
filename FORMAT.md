# The format of Bellhop

Every byte of Bellhop's cryptographic format, and the calls for records and files, written for security reviewers and alternate client authors. The other calls are in [`wire.rs`](crates/bellhop-protocol/src/wire.rs). See [`THREAT_MODEL.md`](THREAT_MODEL.md) for security guarantees and known gaps. The implementation lives in [`crates/bellhop-protocol`](crates/bellhop-protocol/src), and [`tests/vectors/`](crates/bellhop-protocol/tests/vectors) holds [test vectors](#test-vectors) covering valid messages and inputs readers must reject. Bellhop has not had an independent security audit.

Diagrams use one shape per concept. Dotted arrows pass directly from a screen to a camera rather than through the server.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  a([Device]):::device ~~~ d{{Key or secret}}:::key
  b[Server]:::server ~~~ e(Readable data):::plain
  c[/Ciphertext/]:::cipher
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

**This specifies format `v1alpha1`.** The format name appears in every label, every pairing code, and therefore every derived key, so bytes from two formats never mix. Labels below write `F` as shorthand (`bellhop/F/record-key` means `bellhop/v1alpha1/record-key`). See [format and protocol stages](docs/releasing.md#the-names-of-the-format-and-the-protocol) for what alpha promises.

| Separately versioned | Notes |
| --- | --- |
| First byte of a record | `0x04`. A single byte cannot carry a name, so it counts layouts monotonically. `0x01` and `0x02` predated named formats, and no release had `0x03`. All three are rejected. |
| First byte of a [file record](#a-file) | `0x01` (initial layout). |
| Labels `bellhop/v2/row`, `bellhop/v2/batch`, and `bellhop/v2/entry` | Independent of format name. The first two appear in server-stored hashes; the last protects [a local list that never leaves the device](#the-list-of-files-on-a-device). The key of that list has the label `bellhop/file records here`, without a version. |
| HTTP calls between devices and server | The protocol has its own name (also `v1alpha1`), embedded in every path such as `/api/v1alpha1/records`. On mismatch, the server returns HTTP 400 with `{"error":"device_too_old"}` or `{"error":"server_too_old"}`. These two payloads never change across versions. |

## What it is made of

| Component | Used for | Rationale |
| --- | --- | --- |
| [XChaCha20-Poly1305](https://datatracker.ietf.org/doc/html/draft-irtf-cfrg-xchacha) | Record and part AEAD encryption | Authenticated encryption with 24-byte random nonces. |
| [HKDF](https://www.rfc-editor.org/rfc/rfc5869) with SHA-256 | Key derivation | Derives an independent key per purpose. |
| [HMAC](https://www.rfc-editor.org/rfc/rfc2104) with SHA-256 | Record and collection IDs | Deterministic across devices while hiding names from anyone without `id_key`. |
| [HPKE](https://www.rfc-editor.org/rfc/rfc9180) with hybrid X25519 + ML-KEM-768 ([FIPS 203](https://csrc.nist.gov/pubs/fips/203/final)) via [X-Wing](https://datatracker.ietf.org/doc/draft-connolly-cfrg-xwing-kem/) | Key bundle wrapping | Open standard for public-key encryption; recorded ciphertexts stay safe unless both primitives break. [Details](#the-key-exchange). |
| [BIP-39](https://github.com/bitcoin/bips/blob/master/bip-0039.mediawiki) words | Account recovery | Human-transcribable 24 recovery words with checksum typo detection. |
| Pairing code + six digits | Device pairing | Commits to the first message before the digits are revealed, limiting active attackers to a 1-in-a-million guess. |
| [Postgres](https://www.postgresql.org/) | Server database | Transactional write ordering and mature backup tooling. |
| [`axum`](https://github.com/tokio-rs/axum) | Server HTTP | Minimal and idiomatic with `tokio`. |
| [`sqlx`](https://github.com/launchbadge/sqlx) | Server queries | Plain SQL and built-in migrations. |
| [SQLite](https://sqlite.org/) | Local state file | Atomic commits survive crashes cleanly. |

Bellhop defines two custom constructions on top of these primitives: the pairing voucher and bundle proofs of authorship. Reviewers should start there.

## Notation

| | |
| --- | --- |
| `‖` | Joins byte strings |
| `u32`, `u64` | Numbers of 4 and 8 bytes, big-endian |
| `"text\0"` | Ends with a zero byte |
| `part(x)` | The length of `x` as `u32`, and then `x` |
| JSON | Holds byte strings as URL-safe base64 without padding |
| `HKDF(key, salt, label)` | HKDF-SHA256 with 32 bytes of output |
| `MAC(key, …)` | HMAC-SHA256 |
| `AEAD` | XChaCha20-Poly1305 with a random nonce of 24 bytes |
| `HPKE` | RFC 9180 in one shot and in Base mode, with X-Wing (KEM `0x647a`), HKDF-SHA256 (KDF `0x0001`) and ChaCha20-Poly1305 (AEAD `0x0003`), without associated data. The result is the encapsulated key and then the ciphertext |
| Public key | 1,216 bytes: 1,184 for ML-KEM-768 and then 32 for X25519 |
| Encapsulated key | 1,120 bytes: 1,088 for ML-KEM-768 and then 32 for X25519 |
| Key pair | Both private keys come from one 32-byte seed, with the `DeriveKeyPair` of the [HPKE draft](https://datatracker.ietf.org/doc/draft-ietf-hpke-pq/) and SHAKE256 |

There is a single cipher suite with no negotiation. Changing it requires a new format name and new derivation labels.

Neither AEAD is key-committing: an attacker holding two keys can craft one ciphertext that decrypts under both. Here, readers always select the key matching the row's `epoch`, which only account devices (including removed ones) ever held. A device holding the key could already author arbitrary rows. A key bundle has only one recipient.

## The key exchange

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  p1{{"X25519 key<br/>of the device"}}:::key --> s1{{"Secret 1"}}:::key --> h{{"Shared secret<br/>of both"}}:::key
  p2{{"ML-KEM-768 key<br/>of the device"}}:::key --> s2{{"Secret 2"}}:::key --> h
  h -->|"HPKE"| k{{"Key for this<br/>message"}}:::key --> b[/"Bundle"/]:::cipher
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
```

X-Wing combines the two shared secrets using SHA-3, and HPKE derives the message key from the result. Unwrapping a bundle therefore requires both secrets. X-Wing's security proof guarantees safety as long as at least one KEM (and SHA-3) holds: neither a quantum computer breaking X25519 nor a flaw in the newer ML-KEM alone is enough.

| Specification (December 2026) | Status |
| --- | --- |
| ML-KEM-768, [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final) | Final NIST standard |
| [X-Wing](https://datatracker.ietf.org/doc/draft-connolly-cfrg-xwing-kem/) | IETF draft, revision 11 |
| [Hybrid key exchanges for HPKE](https://datatracker.ietf.org/doc/draft-ietf-hpke-pq/) (`MLKEM768-X25519`) | HPKE WG draft, revision 5. `the_key_exchange_is_the_one_of_the_hpke_draft` validates its [test vector](crates/bellhop-protocol/tests/vectors/hpke.json). |

One detail remains open in the draft: handling low-order X25519 points that produce an all-zero shared secret. Bellhop rejects them in both messages and public keys, following RFC 9180 and [RFC 7748, section 6.1](https://www.rfc-editor.org/rfc/rfc7748#section-6.1) (compute X25519 with any private key and reject an all-zero 32-byte result). [`refused_keys.json`](crates/bellhop-protocol/tests/vectors/refused_keys.json) lists these points. Honest devices never produce them.

**None of these crates have had a paid external audit:**

| Crate | Maintainer | Notes |
| --- | --- | --- |
| [`hpke`](https://github.com/rozbb/rust-hpke) 0.15 | Solo maintainer | Cloudflare reviewed 0.8 internally before X-Wing support was added. |
| [`x-wing`](https://github.com/RustCrypto/KEMs/tree/master/x-wing) 0.1 and [`ml-kem`](https://github.com/RustCrypto/KEMs/tree/master/ml-kem) 0.3 | RustCrypto | Both state they are unaudited. `ml-kem` introduced faster arithmetic in December 2026. |

RustSec listed no advisories for these three crates on December 23, 2026. Bellhop already depended on `hpke` and other RustCrypto ciphers. Alternatives were less suitable:

| Alternative | Why not |
| --- | --- |
| `libcrux-ml-kem` | Formally verified in large part, but its HPKE wrapper `hpke-rs` had three advisories in 2026 (including a nonce-reuse bug; all fixed). |
| `aws-lc-rs` | Includes ML-KEM but not X-Wing, so Bellhop would have to implement the hybrid combiner itself. |

## Keys

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  w{{"24 recovery words"}}:::key --> s2{{"Seed of the words"}}:::key
  s1{{"Seed of a device: random"}}:::key
  s2 --> x{{"X25519 key pair"}}:::key
  s2 --> m{{"ML-KEM-768 key pair"}}:::key
  s1 --> x
  s1 --> m
  x -->|"both together open"| b[/"Bundle"/]:::cipher
  m --> b
  b --> v{{"Account key of each epoch"}}:::key --> r{{"Record key of each epoch"}}:::key -->|"opens"| c[/"Records"/]:::cipher
  v --> o{{"Proof key of each epoch"}}:::key -->|"says who made"| nb[/"The next bundle"/]:::cipher
  b --> i{{"Id key"}}:::key -->|"makes"| n("Ids of records and collections"):::plain
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Key | Made | Changes |
| --- | --- | --- |
| Id key | 32 random bytes for each account | Never, because the ids must not |
| Account key | 32 random bytes. Epochs count from 1, and devices keep the keys of all | When a device is removed, and when the recovery words are replaced |
| Seed | 32 random bytes for each device | Never |

Each account has a random id of 16 bytes. Each device has one too, and a token of 32 random bytes, of which the server stores the SHA-256.

```text
collection_id   = MAC(id_key, "bellhop/F/collection-id\0" ‖ name)
record_id       = MAC(id_key, "bellhop/F/record-id\0" ‖ collection_id ‖ name)
confirmation_id = MAC(id_key, "bellhop/F/confirmation-id\0" ‖ collection_id)
copy_number     = MAC(id_key, "bellhop/F/copy-number\0" ‖ device_id ‖ record_id ‖ write_id ‖ attempt)
content_mark    = MAC(id_key, "bellhop/F/content-mark\0" ‖ record_id ‖ SHA-256(content))
record_key      = HKDF(account_key, account_id, "bellhop/F/record-key")
proof_key       = HKDF(account_key, account_id, "bellhop/F/bundle-proof-key")
```

An account key and the secret of a pairing only make other keys, one for each purpose.

**Each change of the devices starts an epoch.** Normally only a removal costs a new key:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  subgraph one["Epoch 1"]
    direction LR
    a{{"Key A"}}:::key --- l1([Laptop]):::device
  end
  subgraph two["Epoch 2: phone added"]
    direction LR
    b{{"Key A"}}:::key --- l2([Laptop]):::device
    b --- p2([Phone]):::device
  end
  subgraph three["Epoch 3: phone removed"]
    direction LR
    c{{"Key B"}}:::key --- l3([Laptop]):::device
  end
  one --> two --> three
  class one,two,three area
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

## A record

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  bound("Checked, but not in the ciphertext:<br/>account, collection, record id,<br/>epoch, write id, deleted or not, file id"):::plain
  subgraph out["What the server stores"]
    direction LR
    f("0x04<br/>1"):::plain ~~~ n("Nonce<br/>24"):::plain ~~~ c[/"Encrypted<br/>part"/]:::cipher ~~~ t[/"Tag<br/>16"/]:::cipher
  end
  subgraph inn["Inside the encrypted part"]
    direction LR
    k("Kind<br/>1"):::plain ~~~ r("Repair<br/>1"):::plain ~~~ h("History<br/>4 + 24 n"):::plain ~~~ d("Device<br/>4 + n"):::plain
  end
  subgraph then["and then"]
    direction LR
    m("Name<br/>4 + n"):::plain ~~~ b("Body<br/>4 + n"):::plain ~~~ z("Zeros<br/>n"):::plain
  end
  bound --> out --> inn --> then
  class out,inn,then area
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

The second line of a field is its length in bytes.

```text
ciphertext = 0x04 ‖ nonce ‖ AEAD(record_key, nonce, padded plaintext, data)
data       = 0x04 ‖ "bellhop/F/record" ‖ account_id ‖ collection_id ‖ record_id
             ‖ epoch as u32 ‖ write_id ‖ (0x01 when it is deleted, else 0x00)
             ‖ (0x01 ‖ file_id, or 17 zeros when there is none)
plaintext  = kind ‖ repair ‖ history ‖ part(device name) ‖ part(name) ‖ part(body)
history    = count as u32, and for each entry: author (16 bytes) ‖ revision as u64
```

| Field | Values |
| --- | --- |
| `kind` 0 | `body` is the content |
| `kind` 1 | `body` is the `content_mark` of the content that was deleted. Such a row is marked as deleted |
| `kind` 2 | `body` is the generation that a collection's only sender confirms, 16 bytes. The record id is the `confirmation_id` |
| `kind` 3 | `body` is a [file record](#a-file) |
| `repair` | 1 when a device stores the same version again, after a restore or under a new key, else 0 |
| `write_id` | 16 random bytes for each version |
| `file_id` | The id of the file that the record is about, for `kind` 3 alone. The server takes such a record only when it [has the whole file](#the-way-to-the-file-store). A row of `kind` 3 that names none is **missing for now**: the server does not have the file. A repair names it again when the server does |
| Zeros | Up to a multiple of a size that the app chooses |

A reader computes the record id from the name inside and refuses a row where it differs. It also refuses a row that names another file than its file record, or that names a file and has no file record, other lengths, other values of `kind` and `repair`, a history without an entry or with more than 256, and padding that is not zero.

## A write

A write names the version that it replaces, its `base`. The server takes it only when that is still the newest one, and when every question here gets a yes:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  w[/"Batch"/]:::cipher --> one
  subgraph one["Once for the batch"]
    direction LR
    f["Fits the<br/>limits?"]:::server --> b["New, and<br/>in order?"]:::server --> g["Generation<br/>current?"]:::server
  end
  subgraph each["For each write in it"]
    direction LR
    e["Epoch<br/>current?"]:::server --> v["Base the<br/>newest?"]:::server --> f2["Its file<br/>there?"]:::server --> q["Room<br/>for it?"]:::server
  end
  one --> each --> s[("Stored, with the<br/>next number")]:::server
  class one,each area
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

| No to | The server answers | The device |
| --- | --- | --- |
| Fits the limits, and no record is in it twice | `TooLarge` or `BadRequest` | Gives the app an error |
| New | The first results, when it is the last batch again. `BatchReused`, when only the id is the same | Goes on, or gives the app an error |
| In order: it names the batch before it | `BatchOutOfOrder` | Starts the sync again and asks for its last batch |
| Generation | `GenerationChanged` | Starts the sync again and [lists everything](#a-restore) |
| Epoch | `OldEpoch` | Gets the new keys and writes again |
| Base, and another version is stored | `Stale`, with that version's number and `write_id` | Asks for the changes and settles the conflict. It writes again if it still has another content |
| Base, and nothing is stored | `Stale`, with nothing | Sends its last version again, as a repair |
| File: the file store has all of it. A write that names none passes | `NoFile` | Writes the same record without the file, encrypted anew, and reports it to the app |
| Room. A write that takes no more room always fits | `Full` | Reports it to the app |

A no in the first four rows stores nothing new. After them, each write of the batch is stored or refused on its own.

A missing row is never a deletion. A deletion is a write of its own.

The server tells a repeated batch from another one with the same id by a hash, SHA-256 of all this. A flag is `0x01` for yes and `0x00` for no, and zeros stand in place of something that is not there.

```text
batch      = "bellhop/v2/batch" ‖ batch id ‖ flag: is there one before it? ‖ id of that one
             ‖ generation ‖ each write
each write = collection_id ‖ record_id ‖ flag: is there a base? ‖ flag: is it deleted?
             ‖ number of the base as u64 ‖ write_id of the base ‖ write_id ‖ epoch as u32
             ‖ flag: does it name a file? ‖ file_id
             ‖ length of the ciphertext as u64 ‖ ciphertext
```

## A page of changes

A device reads what is new with `GET /api/v1alpha1/changes?after=7&bytes=17999250`. It names the number of the last row that it has, and how much the rows of a page may take, so each page fits what the app allows.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  d(["Device: what is after 7?<br/>I take so many bytes"]):::device --> f[["Is the next row alone<br/>larger than these bytes?"]]:::check
  f -->|"no"| w[/"The row"/]:::cipher --> p
  f -->|"yes"| h[/"The row without its ciphertext,<br/>with the hash of it"/]:::cipher --> p
  p[["Is there room for one more?"]]:::check
  p -->|"yes"| f
  p -->|"no"| a["The server sends the page"]:::server
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
```

| Rule | Why |
| --- | --- |
| Each row counts with its ciphertext and 320 bytes | The rest of a row never takes more. JSON makes four bytes of three, so a page is at most a third larger than `bytes` |
| A page ends at `bytes`, and at the limits of the server, `page_bytes` and `page_rows` | Whichever comes first |
| The first row always comes | Or a large one would stop every device |
| A row above `bytes` by itself has an empty `ciphertext`, and `left_out` | The device goes on with the next rows, and counts it in `too_large`. In `bytes` it takes 320, and in `page_bytes` its full size, because the server reads it |
| A row has a ciphertext or `left_out`, never both | The device takes such a page for a wrong answer |

```text
left_out = SHA-256(epoch as u32 ‖ ciphertext)
```

After a removal, a device takes a waiting row under an old key only if it is the very one that waited then. That is what the hash is for.

**A device notes each row that is too large**, with its number, `write_id`, epoch and hash, so the [sum](#a-restore) is right without its content and no sync asks for it again. When a newer version of the app takes more, the device lists everything once.

**Too many requests** get HTTP 429 with `{"error":"rate_limited"}` and the header `Retry-After`, in seconds. A device takes it only from an answer with that body, and waits from one second to one day.

## A conflict

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant A as Laptop
  end
  box rgba(124,58,237,0.2)
  participant S as Server
  end
  box rgba(37,99,235,0.2)
  participant B as Phone
  end
  Note over A,B: Both have version 1
  A->>S: Version 2, base 1
  B->>S: Its own version 2, base 1
  S->>B: Stale: another one is stored
  B->>S: What has changed?
  S->>B: Laptop's version 2
  Note over S,B: The app merges the two,<br/>or keeps both under two names
  B->>S: Version 3, base 2
```

**Which version is newer** comes from the history, and never from the server's numbers. An **author** is 16 random bytes for each state file. Its **revision** goes up with each batch, so no two edits of a record share one, also when a write never arrived. An edit has seen each version that this device sent before it, with or without an answer. The entries stand in the order in which they were seen. When there would be more than 256, a writer leaves out the first ones. A device that never knew those takes such an old version for a conflict, see [G13](THREAT_MODEL.md#g13-a-full-history-lets-an-old-version-back). The history has one entry for each author, with the newest revision seen, and ends with the version itself:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  one("one<br/><b>Laptop 1</b>"):::plain
  one -->|"Laptop edits"| milk("one, milk<br/><b>Laptop 2</b>"):::plain
  one -->|"Phone edits"| tea("one, tea<br/>Laptop 1, <b>Phone 2</b>"):::plain
  tea -->|"Phone edits"| bread("one, tea, bread<br/>Laptop 1, <b>Phone 3</b>"):::plain
  milk --> both("Conflict: neither<br/>has seen the other"):::plain
  bread --> both
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

Two rows with the same `write_id` are one version, for example after a repair or under a new key. When one has other content, or only one is a deletion, they are a conflict. For two others:

| Version A has seen B | Version B has seen A | Then |
| --- | --- | --- |
| yes | no | A is newer |
| no | yes | B is newer |
| yes | yes | Conflict |
| no | no | Conflict |

A has seen B when A has an entry with the author of B's last entry and at least its revision. When two rules disagree, the one that keeps both versions wins. The rules are in [`accept.rs`](crates/bellhop-protocol/src/accept.rs), [`history.rs`](crates/bellhop-protocol/src/history.rs) and [`engine.rs`](crates/bellhop-sync/src/engine.rs).

**An edit wins over a deletion.** A deletion names the text that it deleted, as its `content_mark`, so a device can tell an edit from the text that was deleted.

**What does not count as a lost edit.** A device compares texts, and sees the app only during a sync:

| | What happens | What a device does |
| --- | --- | --- |
| Same text | A user goes back to an old text. Another user, who does not know, deletes or replaces that same text | The deletion or the new text wins, because its user saw that text. A device that lost its state file does not know of its own deletions either |
| Not saved | The app loses an edit before a sync has saved it in the state file. After a restore, a device saves an edit only after it has put its older version back | Nothing has the edit |
| Nowhere else | The app and the state file lose an edit that is nowhere else | Nothing has the edit |
| Written anew | The app loses a file, and the user writes the record anew before a sync brings it back | That is an edit of the version that the device has, and replaces it |

**Lost is not deleted.** Only the side of the app can tell the two apart, and it does so in one answer, `list`:

| The answer has the record as | It is | A device that sends and receives |
| --- | --- | --- |
| `Deleted` | deleted by the user | Sends the deletion. An edit that did not know of it still wins |
| It does not have it | lost | Writes it again from the version that it holds |
| `There`, with a hash | there | Sends it when the text is another one. It takes no notice of `Deleted` for the same name |
| `Blocked`, with a reason | there, and cannot be read now | Sends no edit and no deletion of it, and replaces nothing. The report has it in `failed`. When the server has lost it, the version of the last sync goes there again |

An app that finds a file missing has to decide which one it is, and can go on saying `There` until it is sure. `bellhop.synced_folder()` decides it for the app: a missing file is there until `delete_after()` has passed, or until the app calls `mark_deleted`. `bellhop.kv()` notes each deletion itself.

When a deleted record exists again, because Bellhop writes it or the user makes it anew, the app must forget the name in the same step, as `bellhop.kv()` does. Else the device takes a file that is lost later for that old deletion, and deletes the record everywhere. `bellhop.synced_folder()` forgets it once a sync has found the file again, which leaves [two rare cases](docs/special-cases.md#a-file-in-a-synced-folder-goes-away-or-comes-back).

Where an edit is lost against these rules, it is a [known gap](THREAT_MODEL.md#known-gaps).

### The conflict copy

An app that cannot merge keeps both versions: its own stays, and the other one becomes a new record. That version gives the copy its number, and the app, or `bellhop.kv()` for it, makes the name from it. So nothing about a copy has to be saved, and a device that stopped before or after the write does the same again. Nobody merges a file: when one side is one, Bellhop keeps both without asking the app, and makes the name itself.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  c[/"The other version, with its write_id"/]:::cipher --> n{{"Number, from the device, the version<br/>and the attempt 0, 1, 2 …"}}:::key
  n --> a(["The app makes a name<br/>and a content from it"]):::device --> q("What has each name?"):::plain
  q -->|"nothing, a deleted record,<br/>or this copy, lost"| w("Write the copy"):::plain
  q -->|"this copy"| d("Done"):::plain
  q -->|"another text"| n
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

**The number** is the first 16 bytes of `copy_number`, read as a big-endian integer. `attempt` is one byte, from 0 to 9. It is the same number after a crash and after a restore. Each device has its own, and one that pairs again is a new device. So two devices with the same conflict make two copies. If they shared one, a user who deletes it on a third device could take it from a device that has just replaced the note. No message has it, so a client that makes other numbers can sync all the same, and only finds no copy that Bellhop made.

A device looks at all ten names before it writes one, because the copy can have a later name than the first free one. When the server has the deletion of the copy, that goes first, and the conflict waits for the next sync. A copy goes to the server with the text that replaces its original, or after it. When somebody deletes that copy before they can see the edit, the device keeps the copy, and says so in `kept`. The same holds for the copy of a file, and for any other new name of one. **Until the server has that name, no record names the file there.** The server keeps it for `file_keep_days` from the moment when the last record let go of it. [What the report says until then](THREAT_MODEL.md#a-malicious-or-careless-app). When a text is too large to send, its copy goes alone: [a known gap](THREAT_MODEL.md#g17-a-deleted-copy-can-take-the-other-text-with-it). When a user has edited the copy, its name has another text, and the version gets a second copy. When all ten names are taken, the copy is in `failed`, and the next sync tries again.

**An app can also say that only one version may stay**, such as for a setting. Then the server's version takes the place of this device's, and `SyncReport::replaced` names the record.

### Which way a collection goes

A collection goes one of three ways on a device. The app says which:

| Direction | The device writes | What it does with a version from the server |
| --- | --- | --- |
| `Both` | yes | Takes a newer one. In a conflict it merges, keeps both, or takes the server's version when only one may stay |
| `SendOnly` | yes, and no other device does | Changes nothing in the app |
| `ReceiveOnly` | only the server's version again, under a new key or with a file that the server lost before | Takes a newer one, and the server's side of a conflict. It never goes back to a version that it already knows |

So an old password that the sender has replaced or deleted does not return on a device that only receives.

**After a removal, a device refuses what comes late.** Once it has taken in a collection under the newest key, it takes no version under an older key that it does not know, because an honest server stores none after that. It counts it in `refused_versions`, and puts its own version back if it may write. A record that it does not have stays on the server as it is, until the user writes one with that name. A number that came with a new device, and with no new key, makes nothing late. The device notes the SHA-256 of the epoch and the ciphertext of each row that it could not take in yet, and takes exactly that row later. [What stays open](THREAT_MODEL.md#g1-a-new-device-can-hand-on-what-a-removed-one-wrote).

## A restore

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant A as Laptop
  end
  box rgba(124,58,237,0.2)
  participant S as Server
  end
  box rgba(37,99,235,0.2)
  participant B as Phone
  end
  A->>S: Version 5
  Note over S: Backup with version 4 is back,<br/>and restored starts a new generation
  A->>S: Sync
  S->>A: New generation, version 4
  Note over A: Has seen 4, and has 5
  A->>S: Repair: version 5 again
  B->>S: Sync
  S->>B: Version 5
```

A **generation** names one life of the server's database. Every device lists everything again when it changes. A repair keeps the `write_id` and the history of the version. It goes before the edits that wait on top of it. To encrypt a record again under a new key is a repair too, and no edit: else a deleted record could come back. A device that only receives does that as well, because the sender can be gone. It waits for the sender after a restore, and never puts another version in the place of the server's.

A restore can also bring back a version that this device decided against in a conflict. A device of a collection that goes both ways then does this:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  row[/"The server has version S,<br/>this device holds version M"/]:::cipher --> seen("Has one seen the other?"):::plain
  seen -->|"S has seen M"| take("Take S"):::plain
  seen -->|"M has seen S"| repair(["Put M back"]):::device
  seen -->|"neither"| ended("Did this device settle<br/>the two before?"):::plain
  ended -->|"yes"| app("Does the app have<br/>M unchanged?"):::plain
  ended -->|"no"| both("A conflict: merge,<br/>or keep both"):::plain
  app -->|"no"| repair
  app -->|"yes"| both
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

When the app still has M unchanged, the old conflict is open again, because another device may have settled it the other way around. Without the file, or with an edit on top, M goes back first. When both are settled and equal, there is nothing to do. A conflict that opens again [finds its copy](#the-conflict-copy).

**When the server does not notice a restore**, and nobody runs `restored`, the generation stays, and the server gives out the same numbers again. The last page of changes therefore has a sum of all rows. A device compares it with the rows that it knows:

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant A as Laptop
  end
  box rgba(124,58,237,0.2)
  participant S as Server
  end
  box rgba(37,99,235,0.2)
  participant B as Phone
  end
  S->>B: Rows 1 and 2
  Note over S: Backup with row 1 is back
  A->>S: New rows 2 and 3
  B->>S: What has changed after 2?
  S->>B: Row 3, and the sum of all
  Note over B: Another sum:<br/>some rows are missing here
  B->>S: Everything, please
  S->>B: Rows 1, 2 and 3
```

```text
sum = XOR over all rows of the account: first 16 bytes of
      SHA-256("bellhop/v2/row" ‖ number as u64 ‖ write_id)
```

A device opens each row before it stores it, and stores none that it cannot read. It then puts another number into its sum. So each sync lists everything once more, until the row can be read, and a sender does not confirm. It finds mistakes and not attacks: a lying server can compute the sum that a device expects.

A device becomes a new author when the generation changes, when the server names another last batch than the device knows, or when a version has seen a revision of this author that it never wrote. Else its next edits could look like ones that others have seen.

One case stays open: a device's state file and the server both go back to the same moment, nobody runs `restored`, and the server does not notice. The device cannot see it, and an edit can then be taken for an older one.

## A file

A record is small, and one request carries it. A recording or an image goes in parts to the file store, and an ordinary record holds the key. `bellhop.synced_folder()` does this for an app.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  subgraph f["Recording of 9 MB, with zeros at the end"]
    direction LR
    a("4 MiB"):::plain ~~~ b("4 MiB"):::plain ~~~ c("The rest,<br/>and zeros"):::plain
  end
  k{{"Key of this file"}}:::key --> e
  subgraph e["Encrypted parts"]
    direction LR
    x[/"Part 0"/]:::cipher ~~~ y[/"Part 1"/]:::cipher ~~~ z[/"Part 2,<br/>the last"/]:::cipher
  end
  f --> e
  e -->|"SHA-256 of each part"| r("File record"):::plain
  k --> r
  class f,e area
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

```text
padded  = content ‖ zeros up to the padded size, cut into parts of 4,194,304 bytes
part i  = AEAD(file_key, prefix ‖ i as u32 ‖ (0x01 for the last part, else 0x00), padded part i, data)
data    = "bellhop/F/file\0" ‖ account_id ‖ file_id
```

This is the STREAM construction by Hoang, Reyhanitabar, Rogaway and Vizár, as `StreamBE32` in [`aead-stream`](https://github.com/RustCrypto/AEADs/tree/master/aead-stream) makes it. That crate is from RustCrypto like the cipher, and no audit of it is known. Parts count from 0. Each is 16 bytes longer than what it holds.

**The padded size** hides the real one. It is the size, or 4,096 when that is more, rounded up as in [Padmé](https://www.petsymposium.org/popets/2019/popets-2019-0056.php):

```text
E = the place of the highest bit of the size: 12 for 4,096
S = the place of the highest bit of E, and 1 more: 4 for 12
padded size = the next multiple of 2^(E - S)
```

**The file record** is the body of a record of `kind` 3, in a collection of the app. Everything about records counts for it too. **Its hash, such as in a `content_mark`, is the SHA-256 of the content and not of the record**, so two uploads of one image are no conflict. A device still sends a record whose content went up as another file, such as after the server lost a part. That is no edit, so a deletion or an edit on another device wins.

```text
file record = 0x01 ‖ file_id ‖ file_key ‖ prefix ‖ size as u64 ‖ SHA-256(content)
              ‖ number of parts as u32 ‖ SHA-256 of each encrypted part
```

| Field | Values |
| --- | --- |
| `file_id`, `file_key`, `prefix` | 16, 32 and 19 random bytes. New for each file. **A file never changes:** new bytes are a new file |
| `size` | Without the zeros. The number of parts must be the one of its padded size |
| After the last hash | Nothing. A reader refuses a file record with more bytes |

| Somebody tries to | What stops it |
| --- | --- |
| Reorder parts, or take one from another file | The number in the nonce, and the file's own key |
| Drop the last parts | The mark of the last part, and the number of parts in the record |
| Change a part | The cipher |
| Change a part and knows the key, as a removed device does | The hash of the part in the record |

**One rule keeps the nonces safe.** Nobody may get two contents of one part under one key. So a part leaves the device only when its hash is the one in the file record, which is made before the first part leaves.

A reader checks the length and the hash of a part, then decrypts it, and refuses it when the bytes after the content are not zero.

### The list of files on a device

A device keeps the file record of each large file in its state file, also of those whose upload is not done. A file record has a key, so the device encrypts each entry:

```text
key   = SHA-256("bellhop/file records here\0" ‖ seed of the device)
entry = nonce ‖ AEAD(key, nonce, file record, "bellhop/v2/entry\0")
```

It never leaves the device. Its label stays when the format gets another name, because an app could not open its own list any more.

### The way to the file store

The bytes never pass the server. It gives out links, and the file store keeps part `i` as `<account_id>/<file_id>/<i>`, with both ids in URL-safe base64:

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant D as Device
  end
  box rgba(124,58,237,0.2)
  participant B as Server
  participant S as File store
  end
  D->>B: reserve: file 7f3a, its padded size
  B->>S: Which parts are there?
  B->>D: Parts 1 and 2 are missing
  D->>B: upload: parts 1 and 2, with their hashes
  B->>D: Two links
  D->>S: Part 1, part 2
  D->>B: finish: file 7f3a
  B->>S: All there, with the right sizes?
  D->>B: A write whose record names file 7f3a
```

After a crash the device starts at the top, and sends only what is missing. These are the bodies of `POST /api/v1alpha1/files`:

| Body | Answer | Refused |
| --- | --- | --- |
| `{"reserve": {"file", "size"}}`, with the padded size | The numbers of the missing parts. None for a finished file, unless the file store has lost some of them. Then the file is not finished any more. A file store that does not answer changes nothing | `BadRequest`, when the size is not a padded one, or not the one from before. `TooLarge` for the file, and `AccountFull` for all files of the account, but never when the file store has all parts. The size of a file that the server has taken before does not matter either. A reservation takes room until the file store has no part of it a day after its last link. `NoFile`, when too many days have passed, or for a file that is being deleted |
| `{"is_whole": {"file", "size"}}`, with the padded size | Whether the file store has all of the file now, also for a finished one. It reserves nothing. A device can ask it before it lets go of a file of its own | `BadRequest` for a size that is not a padded one. `NoFile` for a file that is being deleted |
| `{"upload": {"file", "parts": [[number, hash], ...]}}` | One link for each part, in the same order. None for a finished file | `NoFile`, also when too many days have passed since the reservation. Reserving again starts the days anew, but only while the file store has no part, or when a finished file has just lost one. `AccountFull` as above, because the room can have gone to other files since. `BadRequest` for a part that the file does not have, or for numbers that do not go up |
| `{"finish": {"file"}}` | Nothing. For a finished file that no record has named yet, its `file_keep_days` start anew | `Unfinished`, when the file store does not have all parts with the right sizes. `NoFile` |
| `{"download": {"file", "parts": [number, ...]}}` | One link for each part, in the same order | `NoFile`, also for a file that is not finished. `BadRequest` as above |

**A file store can lose a part after the file was finished.** A device that gets "not found" for a part, or one of another size, sends `reserve`, so that the server looks for itself. While a record names such a file, the server has its id in `lost_files`, in its first answer of each sync, at most a hundred of them in any order. A device that has the file sends it again, and no record changes. A file store can refuse a part because one with another size is in its place. Then the device sends the content as a new file, and its record names that one. The same happens when too many days have passed.

A server without files answers `BadRequest` to all five, as to any call that it does not know.

An upload is a `PUT` with three headers, and the signature in the link covers all of them. So the link works for one content and one length:

| Header | Value |
| --- | --- |
| `content-length` | The size of the encrypted part. The server computes it from the size of the file, and never asks the device |
| `x-amz-checksum-sha256` | The hash of the part, in ordinary base64 |
| `if-none-match` | `*`: only when nothing is there. Not every store looks at it |

**A file is held while a record names it.** The server notes this in the same step in which it stores the record. An edit that does not name the file again lets go of it, also when nothing else has changed.

## A bundle

A bundle gives one device all keys and the list of devices.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  o{{"Proof keys of the older epochs"}}:::key -->|"make the proofs"| m
  u{{"Public key of the device"}}:::key -->|"encrypts"| m
  subgraph m["Bundle for one device"]
    direction LR
    n("Number of<br/>proofs"):::plain ~~~ p("Proof for each<br/>older epoch"):::plain ~~~ e("Encapsulated<br/>key"):::plain ~~~ c[/"All keys, and<br/>the devices"/]:::cipher
  end
  class m area
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

```text
{ "keys": { "account", "id_key", "account_keys": { "<epoch>": key, … } },
  "members": [ { "id", "name", "public_key", "recovery" }, … ],
  "exposed": whether a device that is gone knew the proof secret of the words }
```

There is [one way to write it](#json-in-a-secret-message). `recovery` is `null`, except for the recovery words, where it is their proof secret. The bundle's epoch is the highest one in `account_keys`. Each member takes about 1,700 bytes, nearly all for its public key.

```text
info    = "bellhop/F/bundle\0" ‖ epoch as u32 ‖ id of the receiving device
sealed  = HPKE.SealBase(public key of the device, info, plaintext)
proof_e = MAC(proof_key_e, "bellhop/F/bundle-proof\0" ‖ e as u32 ‖ info ‖ sealed)
message = number of proofs as u32 ‖ (e as u32 ‖ proof_e) … ‖ sealed
```

There is a proof for each older epoch `e`, with the proof key from its account key. A bundle for the recovery words also has one for `e = 0`, with their proof secret as the key. Whoever has a public key could encrypt a bundle for it, so a device takes one only when:

1. its epoch is higher than the newest one that the device has,
2. the proof for the device's own newest epoch is there and correct, and
3. the account and the id key are the ones that it has.

The first bundle comes with the pairing.

### JSON in a secret message

A bundle and the first message of a pairing are JSON inside the encryption. Each has exactly one way to write it, and a reader refuses every other one, so two programs cannot read the same message differently.

| | Rule |
| --- | --- |
| Fields | All of them, in the order shown here, each once, and no others |
| Space | None outside of text |
| Epochs in `account_keys` | From low to high, in decimal, without zeros in front |
| Bytes | URL-safe base64 without padding, and the bits that are left over are zero |
| Text | UTF-8 as it is. Only these are escaped: `\"`, `\\`, `\b`, `\t`, `\n`, `\f`, `\r`, and the other characters below U+0020 as `\u` with four digits in lower case |

A simple way to check it: read the message, write it again, and compare the bytes.

## Changing the devices

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant L as Laptop
  end
  box rgba(124,58,237,0.2)
  participant S as Server
  end
  box rgba(37,99,235,0.2)
  participant T as Tablet
  end
  L->>S: Which devices are there?
  S->>L: Laptop, tablet, phone, words
  Note over L: Remove the phone: new key B,<br/>a bundle for each one that stays
  L->>S: Epoch 3 to 4, no phone, bundles
  Note over S: Does all of it or nothing.<br/>Refuses writes of epoch 3 from now on
  T->>S: Sync
  S->>T: Its bundle for epoch 4
  Note over S,T: The tablet checks the proof with the proof key of A
```

| Case | What happens |
| --- | --- |
| The user renames a device | The same devices and the same account key, under a new epoch. No record is encrypted again. The name is in the bundle, so the server does not see it |
| Two devices rename one | Both changes are made one after the other, and the last name stays. One that was removed in between does not come back |
| The server names a device that the asking one does not know | It gets no bundle, and the request removes it |
| The server leaves out the device that asks | Nothing changes |
| The server leaves out the recovery words | They are gone from the list, and the app is told to replace them |
| The epoch or the devices changed in between | The server does nothing, and the device starts again |
| After a restore a device's epoch is higher than the server's, or than its own bundle there | It sends all bundles again under a new epoch |
| A device's epoch is lower, and it gets no bundle | It stops and waits for another device |

A device cuts a name to 64 characters, and takes out control characters and spaces around it. It does not check the names in a bundle that it reads, because a name must not lock anybody out. So an app cuts a long one on its screen.

### The code of a device

Two devices can have one name, so a list also shows three characters of each one's id. They stand for the first three hex digits: an id that starts with the bytes `84 A1` has the code `K7M`.

| Hex digit | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | A | B | C | D | E | F |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Character | 2 | 3 | 4 | 6 | 7 | 9 | F | H | K | L | M | P | R | W | X | Y |

A paper with recovery words has a code too, from the id of the words in the list of devices.

**A code proves nothing.** Whoever adds a device picks its id, and finds one with a wanted code after some 4,000 tries.

## Pairing

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant O as Old device
  end
  box rgba(124,58,237,0.2)
  participant S as Server
  end
  box rgba(37,99,235,0.2)
  participant N as New device
  end
  O-->>N: Code on the screen: id, secret, hash
  N->>S: 1. Name and public key
  S->>O: Passes it on
  O->>S: 2. Number, hash of the voucher
  S->>N: Passes it on
  Note over N: They must match the hash
  Note over O,N: Both show 482 913. The user compares and says yes
  O->>S: 3. Voucher and all keys
  S->>N: Passes them on
```

The old device makes two secrets of 32 random bytes, `number` and `voucher`. It opens a pairing at the server, with an id of 16 random bytes. Before the yes, the pairing ends after some minutes, or when a device of the account opens another one. [After it](#how-long-the-server-keeps-a-pairing), it waits for the new device. `secret` is 32 random bytes that never go to the server. The code holds no public key, so its picture stays small.

```text
opening    = number ‖ SHA-256("bellhop/F/pairing-voucher\0" ‖ voucher)
commitment = SHA-256("bellhop/F/pairing-commitment\0" ‖ opening)
code       = "bellhop-F:" ‖ base64(pairing id ‖ secret ‖ commitment ‖ address of the server)
```

Message 1 is encrypted with the secret, and message 3 for the new device. The server takes each once and in this order.

1. **The new device names itself.** The plaintext is JSON, [written in one way](#json-in-a-secret-message): `{ "member": { "id", "name", "public_key", "recovery": null }, "token": SHA-256 of its token }`.

   ```text
   join = nonce ‖ AEAD(HKDF(secret, pairing id, "bellhop/F/pairing-join"), nonce, plaintext, pairing id)
   ```

2. **The old device sends `opening`.** The new one compares it with the commitment. Both show six digits: the first 8 bytes of this MAC as `u64`, modulo 1,000,000.

   ```text
   digits_key = HKDF(secret, pairing id, "bellhop/F/pairing-digits-key")
   MAC(digits_key, "bellhop/F/pairing-digits\0" ‖ opening ‖ SHA-256(join))
   ```

3. **After the yes, the old device sends the keys**, and adds the new device in the same request.

   ```text
   info   = "bellhop/F/pairing-finish\0" ‖ pairing id ‖ SHA-256(join) ‖ opening
   finish = HPKE.SealBase(public key of the new device, info, voucher ‖ bundle)
   ```

   The new device refuses it when the hash of `voucher` is not the one in `opening`.

| Somebody with the code and the server | Why it fails |
| --- | --- |
| Replaces the first message | They choose it before they see `number`, so the digits are the same only by chance |
| Sends `number` early, or another one | The code holds its hash |
| Sends the new device false keys | The last message needs `voucher`. Only the device that the user said yes to gets it |

[The threat model](THREAT_MODEL.md#somebody-who-photographs-the-pairing-code) has a picture of the attack.

### How long the server keeps a pairing

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  o("Open, for some minutes"):::plain
  o -->|"the yes: the new device<br/>is in the account"| w("Finished, without<br/>a time limit"):::plain
  o -->|"the time is over, or<br/>another code"| g("Gone"):::plain
  w -->|"the new device signs<br/>in, or is removed"| g
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

A device signs in only after its keys are in its keychain. So the last message is there until it has arrived, also when its first answer was lost, or a week later.

**A yes in the last second counts for both devices or for none.** Before the server says that a pairing is over, it deletes it. While a yes is on its way, the database lets one of the two go first:

| First | What the two devices hear |
| --- | --- |
| The yes | The delete finds no time limit any more. The new device gets its keys |
| The delete | The yes is refused, and nobody is added |

So a new device that hears `pairing_closed` is not in the account, and never will be with this code.

### Why nobody else can finish it

**The voucher is Bellhop's own construction.** HPKE's mode that says who the sender is, Auth, does not exist for X-Wing, and the [next version of HPKE](https://datatracker.ietf.org/doc/draft-ietf-hpke-hpke/) has dropped it.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  v{{"Voucher"}}:::key -->|"hash"| o("Opening: number and<br/>hash of the voucher"):::plain
  o -->|"hash"| c("Code on the screen"):::plain
  o -->|"message 2"| n([New device]):::device
  c -->|"camera"| n
  v -->|"after the yes"| f[/"Last message, for the<br/>device with the yes"/]:::cipher --> n
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| | What makes it hold |
| --- | --- |
| The old device gives the voucher to the right device | The six digits, and nothing else. When they are the same by chance, one in a million, the attacker gets the voucher and all keys, and can also send the new device false ones |
| Then nobody else can make the last message | Before it, only the old device knows the voucher. HPKE shows it only to the new device, and the code fixes its hash. So a last message with the right voucher comes from the old device. `a_pairing_accepts_only_its_own_messages` tries another voucher and another first message |

## Recovery words

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart LR
  w{{"24 recovery words:<br/>32 random bytes"}}:::key
  w --> t{{"Token"}}:::key -->|"signs in at"| s[Server]:::server
  w --> k{{"Seed"}}:::key -->|"opens"| b[/"Bundle for the words"/]:::cipher
  w --> p{{"Proof secret"}}:::key -->|"checks who made"| b
  w --> i("Device id"):::plain
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

The words are 32 random bytes `w` in the English list of BIP-39, which adds a checksum. `w` is what BIP-39 calls the entropy. Its seed, made with PBKDF2 and a passphrase, is not used. They are still 24, because both private keys come from the one `seed`. They stand for a device that has nothing else:

```text
token = HKDF(w, "", "bellhop/F/recovery-token")
seed  = HKDF(w, "", "bellhop/F/recovery-key")
proof = HKDF(w, "", "bellhop/F/recovery-proof")
id    = the first 16 bytes of HKDF(w, "", "bellhop/F/recovery-id")
```

They are in the list of devices from the start, so every change of the keys makes a bundle for them and nobody has to type them for that. Whoever types them signs in, opens the bundle and sees the devices.

### A recovery

One request adds the new device and removes all others that the user does not keep. It is the same change of the keys as any other, with the same line in the server's removal log.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  w{{"24 recovery words"}}:::key --> l("The app shows all devices"):::plain -->|"the user names<br/>those to keep, or none"| s[Server]:::server
  s -->|"in one step"| d("The new device is in,<br/>the others are out"):::plain
  d -->|"somebody is out"| n("New account key. The words are<br/>exposed: new words, see below"):::plain
  d -->|"all are kept"| k("Same key, same words"):::plain
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

It can stop anywhere, and one paper always opens the account. `a_recovery_survives_every_stop` tries each place:

| It stops | The account | These words open it |
| --- | --- | --- |
| Before the server has the request | As before | The old ones |
| After that, and before the new device has saved its secret. No answer, or another error than a limit, can mean this | The others are out. The app calls the same step again, and the new device goes on. When the app has ended, the list has a device that nobody has, and the next try removes it | The old ones |
| After the recovery, before the new words have replaced the old ones | The new device works | The old ones |
| While the new words are sent | The new device works | The old ones, or the new ones when the server has them. The user keeps both papers until a try works, or until the device hears which words are in use |
| After that | The new device works | The new ones |

A removed device can pair again. It starts without a state file, so it does not know what it had sent. For a collection that all devices write, `a_removed_device_that_pairs_again_brings_its_unsent_edits` shows what becomes of its changes:

| Not sent before the removal | After it pairs again |
| --- | --- |
| A new record | Sent |
| An edit | Kept. The server's text stays too, as a conflict copy or merged, also when it is only the old text. The exception is [the same text](#a-conflict): a record that was deleted, and written again with the text from before, is deleted |
| A deletion | **Undone, and no report says so.** The record comes back |

### New words

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  r("A device is gone"):::plain --> e("The words are exposed.<br/>The old ones still work"):::plain
  e --> w{{"The app shows<br/>24 new words"}}:::key --> t("The user types<br/>three of them back"):::plain
  t --> s[Server]:::server -->|"in one step"| d("New words in, old ones out,<br/>new account key"):::plain
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

Every member of the list knows the proof secret, because every device makes bundles for the words. So only new words shut out somebody who is gone, see [G5](THREAT_MODEL.md#g5-old-recovery-words-can-open-a-false-account).

| Rule | Why |
| --- | --- |
| The new list has `exposed` set when a device is missing that the old one had and the words are the same, by their id or their proof secret | It says so to all devices |
| A device that takes a list compares it with its own in the same way | A stolen device could leave without setting it |
| Only new words clear it, and they come with a new account key | They have a new proof secret, and whoever found the old ones may know the old key |
| New words replace only those that were in use when the user got them | A late retry could bring back words that somebody else had to replace |
| A recovery goes on only when the list is the one that the user saw | Somebody could join while they look at it |
| The words can be replaced at any time | The paper can be lost or copied without a removal |
| The server's removal log keeps the newest bundle of the words | A backup can be older than the new words |

## Test vectors

The files are in [`tests/vectors/`](crates/bellhop-protocol/tests/vectors). Bytes are base64 for URLs, without padding.

| Files | From | What they show |
| --- | --- | --- |
| `hpke.json` | The draft of the HPKE working group | The key exchange and the cipher are the ones of the draft |
| `recovery.json` | The words for 32 zero bytes are one of the test vectors for BIP-39. The rest is from Bellhop | The words, and the keys that come from them |
| `ids`, `copies`, `envelope`, `bundle`, `pairing`, `batch`, `rows`, `row_hash`, `file`, `entry` | Bellhop | That another program writes and reads the same bytes. They do not show that the format is right |
| `refused_records`, `refused_bundles`, `refused_texts`, `refused_files` | Bellhop | What a reader must refuse, with the reason. Most of the `malformed` records are encrypted correctly, so a reader has to look inside |
| `refused_keys.json` | [The X25519 points that give zero](https://cr.yp.to/ecdh.html) | Each is refused as the X25519 part of a public key and of a message |

`batch.json` belongs to the protocol, and `rows.json`, `row_hash.json` and `entry.json` follow no name. All others from Bellhop belong to the format: when one of their cases changes, the format needs a new name, unless [no release has the name yet](docs/releasing.md#what-needs-no-new-name).
