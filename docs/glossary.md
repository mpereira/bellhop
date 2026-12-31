# Glossary

Bellhop uses one canonical term per concept across its readme, guides, code, and error messages.

- [Core terms](#the-words-for-everybody): eleven words cover everything you need to build an app.
- [Special cases](#special-cases), [files](#files), and [running a server](#running-a-server): additional terms you encounter in specific flows.
- Cryptographic and wire-level internals live in [`FORMAT.md`](../FORMAT.md).

## The words for everybody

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
  r -->|"edited on two devices"| x("Conflict: both stay,<br/>or your app merges"):::plain
  class a area
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Term | Meaning | In code |
| --- | --- | --- |
| **account** | One user's devices, keys, and encrypted data. On a device with an account, sync is **on**; otherwise it is **off**. | `Bellhop::setup_stage`, `CurrentAccount` |
| **device** | One installation of your app connected to an account. Identified by a unique ID (multiple devices may share the same name). | `Device` |
| **account key** | The symmetric secret shared by an account's devices to encrypt and decrypt records. Removing a device rotates it. | Stored via `SecretStore` |
| **server** | The process that stores encrypted data for many accounts and relays changes between each account's devices. | `Status::server` |
| **invite** | A single-use code that authorizes creating one account on a server. | `Bellhop::create_account` |
| **pairing** | Adding a new device: it scans a code from an existing device, both display the same six digits, and your user confirms on the existing device. | `Pairing`, `Bellhop::join_account` |
| **recovery words** | 24 BIP-39 words your user writes down to recover the account if every device is lost. | `RecoveryWords` |
| **collection** | A named group of records of one kind (for example, all notes). Bellhop keeps it, or your app does. | `Bellhop::kv`, `Bellhop::synced_folder`, `RecordStore` |
| **record** | One item inside a collection (for example, a single note), with a name and byte content understood only by your app. | `RecordId`, `RecordState` |
| **sync** | A single pass that downloads remote changes, resolves conflicts, uploads local changes, and returns a report. | `Bellhop::start_sync`, `Bellhop::sync_if_on` |
| **conflict** | Concurrent edits to the same record on two devices that had not seen each other. Your app merges them, or the remote edit becomes a **conflict copy** (a new record), or only one stays. | `ConflictPolicy`, `RecordStore::merge` |

After introducing them, docs may shorten "account key" to "the key" and "recovery words" to "the words."

## Special cases

| Term | Meaning | In code |
| --- | --- | --- |
| **device code** | Three characters (for example, `K7M`) shown to help users tell apart two devices with the same name. | `Device::short_id` |
| **paper code** | The same three characters for a paper with recovery words, so that your user finds the right one. | `RecoveryWords::short_id` |
| **version** | One state of a record after an edit or deletion, stored encrypted on the server. | |
| **direction** | Whether a device sends, receives, or both for a collection. With a single sender, other devices receive only. | `Direction` |
| **paused deletion** | Large batches of deletions in one sync held back until your user confirms them. | `PausedDeletes` |
| **refused version** | A version from the server rejected by a device because it was tampered with, forged, or replayed from the past. | `SyncReport::refused_versions` |
| **too large** | A version above the size that this device takes. The device keeps what it had, until an update of your app takes more. | `SyncReport::too_large` |
| **leftover account** | An account in the keychain without its state file, such as after your app was installed again. Nothing syncs until your user says what becomes of it. | `SetupStage::Leftover` |
| **action** | What your app does after an error: try again, ask your user, or nothing. Each error has one. | `Error::action` |
| **status** | What sync does on this device now, for a window or an icon: off, setting up, idle, syncing or failed. | `Bellhop::status` |
| **new recovery words** | Words that your user has not given back yet: the first ones of an account, or others after an event such as the removal of a device. They count once your user has given three of them back. | `PendingRecoveryWords`, `Bellhop::prepare_first_recovery_words`, `Bellhop::prepare_recovery_words` |
| **paper** | Recovery words as your user wrote them down. A paper **counts** when its words are in use, and is **void** when other words are in use, also when it worked before. Until this device knows, it is **unsure**. | `WrittenWords` |
| **padding** | Trailing zeros added before encryption to hide a record's exact size from the server. | `Config::padding_bytes` |
| **standard set** | The library's one set of settings, matching the example server config. Your app can change each value. | `Config::new` |
| **backup of a file** | A copy that `BackupDir` or your app makes before a change from another device replaces or deletes a file. Your user can get it back. Not a backup of the server's database. | `FolderStore::back_up`, `BackupDir` |
| **state file** | Local SQLite file tracking what Bellhop sent and received, plus cached encrypted server rows, the time of the last sync, the address of the server, and what the last look at a folder found. Contains no keys. Not `data.db` next to it, which has the records that Bellhop keeps for an app. | `state.db` in `Config::data_dir` |
| **keychain item** | All secrets for one device stored in a single OS keychain entry. | Saved by `SecretStore` |

## Files

| Term | Meaning | In code |
| --- | --- | --- |
| **file** | Images, recordings, or other large payloads transferred separately from records. | `Bellhop::synced_folder` |
| **file record** | A small record referencing a file, holding its key, its size, the SHA-256 of its content, and the one of each part. It is **missing for now** while the server does not have the file. | `FileRecord` |
| **large file** | A file in a synced folder that your app marks, so that Bellhop moves its bytes in parts. Its record waits until all of them are here. Until then it is **not downloaded**. | `FoundFile::large`, `FolderStore::path_of` |
| **waiting file** | A large file that your app leaves on the server. Its record is on this device, and its bytes are not. A file that is here becomes one when your user **removes the download**. | `FolderStore::auto_download`, `SyncedFolder::waiting_files`, `SyncedFolder::read_range`, `SyncedFolder::remove_download` |
| **part** | An encrypted chunk of a file (up to 4 MiB), uploaded and downloaded independently using time-limited presigned URLs. | `PART` |
| **file store** | The S3-compatible object store holding encrypted file parts alongside the server database. | `[files]` server config |

## Running a server

| Term | Meaning | In config / CLI |
| --- | --- | --- |
| **operator** | Whoever runs and maintains the server. | |
| **limit** | Maximum allowed size or rate for a record, request, account, or IP address. | `account_bytes`, etc. |
| **restore** | Rolling Postgres back to an earlier backup. `restored` reconciles the database, and devices re-upload missing edits. | `bellhop-server restored` |
| **removal log** | Append-only file on the server's local disk (separate from database backups) recording removed devices and deleted accounts so restores keep them revoked. | `removal_log` |
| **purge** | Maintenance job that deletes expired invites, expired pairings, and unreferenced files, and compacts the removal log. | `bellhop-server purge` |
| **format** | Exact byte layout readable only by an account's devices, versioned independently (for example, `v1alpha1`). | [`FORMAT.md`](../FORMAT.md) |
| **protocol** | HTTP requests and responses between devices and the server, versioned independently from the format. | [`FORMAT.md`](../FORMAT.md) |
