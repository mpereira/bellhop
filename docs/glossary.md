# Glossary

Bellhop has a few concepts, and each has one word. The readme, the guides, the code and the messages all use it.

- [The words for everybody](#the-words-for-everybody): 11, and enough to build an app
- [Special cases](#special-cases), [files](#files) and [running a server](#running-a-server): for whoever meets them
- What only the encryption needs is explained in [`FORMAT.md`](../FORMAT.md)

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
  r -->|"edited on two devices"| x("Conflict:<br/>your app merges"):::plain
  class a area
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Word | What it means | In the code |
| --- | --- | --- |
| **account** | Everything of one user: their devices, their keys and their encrypted data. On a device that has one, sync is **on**, and else it is **off** | `Account`, `Bellhop::stage` |
| **device** | One installation of your app that is in an account. Its id is certain, and two devices can have the same name | `Device` |
| **account key** | The secret that all devices of an account share, and that opens its records. Removing a device makes a new one | Kept through `SecretStore` |
| **server** | The program that keeps the encrypted data of many accounts, and passes it between the devices of each one | `Account::server` has its address |
| **invite** | A code that creates one account on a server | `Bellhop::create` takes it |
| **pairing** | Adding a device: it scans a code from a device of the account, both show the same six digits, and your user says yes | `Pairing`, `Bellhop::join` |
| **recovery words** | 24 words that your user writes down, and that open the account when every device is lost | `RecoveryWords` |
| **collection** | All records of one kind, such as all notes, which Bellhop reads and writes through your code | `Collection` |
| **record** | One item of a collection, such as one note. It has a name and a content, and only your app understands both | `RecordName`, `RecordState` |
| **sync** | One run in which a device gets what is new, merges it and sends what has changed. It returns a report | `Account::sync` |
| **conflict** | Two edits of one record on two devices, neither of which knew the other. Your app merges them, or keeps the other one as a **conflict copy**, which is a new record | `Collection::merge` |

After the first time, a text may say "the key" for the account key and "the words" for the recovery words.

## Special cases

| Word | What it means | In the code |
| --- | --- | --- |
| **device code** | Three characters, such as `K7M`, that tell two devices with one name apart | `Device::code` |
| **version** | One state of a record, after one edit or a deletion. The server gets it encrypted | |
| **direction** | Whether a device sends a collection, receives it, or both. With one sender, the others only receive | `Direction` |
| **paused deletion** | Many deletions in one sync, which wait for your user's yes | `PausedDeletes` |
| **refused version** | A version from the server that a device does not take, because somebody changed it, made it up or took it from the past | `SyncReport::refused_versions` |
| **new recovery words** | The words that replace the old ones, for example after a device was removed. Your user types three of them back, to show that they are written down | `NewWords` |
| **padding** | Zeros that hide the exact size of a record from the server | `Config::padding_bytes` |
| **state file** | A file on the device in which Bellhop notes what it has sent and got. It has the records too, as the server sent them: encrypted. It holds no key | `Config::state_file` |
| **keychain item** | All secrets of one device, in one item of the system's keychain | What `SecretStore` saves |

## Files

| Word | What it means | In the code |
| --- | --- | --- |
| **file** | An image, a recording or other large data, which goes up and down beside the records | `Files` |
| **file record** | The content of a record that names a file. It has the file's key, its size and a hash of each part | `FileRecord` |
| **part** | A piece of a file, 4 MiB or less, which a device sends or gets by itself through a link of limited time | `PART` |
| **file store** | The S3 storage in which the encrypted parts lie, beside the server's database | `[files]` in the server's config |

## Running a server

| Word | What it means | In the config, or the command |
| --- | --- | --- |
| **operator** | Whoever runs a server | |
| **limit** | The most that one record, one request, one account or one address may take | `account_bytes` and others |
| **restore** | Going back to a backup of the database. The command finishes it, and the devices send again what is missing | `bellhop-server restored` |
| **removal log** | A file on the server's own disk, apart from the database and its backups, that remembers which devices and accounts were removed, so that a restore does not bring them back | `removal_log` |
| **purge** | Deleting expired invites and pairings, and files that no record names any more | `bellhop-server purge` |
| **format** | The exact bytes that only the devices of an account can read. It has a name, such as `v1alpha1` | [`FORMAT.md`](../FORMAT.md) |
| **protocol** | The requests between a device and the server, and the answers. It has a name of its own | [`FORMAT.md`](../FORMAT.md) |
