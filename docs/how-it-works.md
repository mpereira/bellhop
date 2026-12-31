# How Bellhop works

A visual walkthrough of Bellhop's concepts, key lifecycle, and file sync. Back to the [readme](../README.md), or dive into the codebase with [`ARCHITECTURE.md`](../ARCHITECTURE.md) and byte layouts in [`FORMAT.md`](../FORMAT.md).

The diagrams below show the user's perspective ("you" refers to the end user), while the text speaks to you as the developer.

## Words

These eleven concepts cover everything you need to build an app. See [the glossary](glossary.md) for definitions and edge-case terms.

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

## Syncing records

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="sync-dark.svg">
  <img src="sync-light.svg" alt="A laptop shows the note Shopping, milk, bread. It uploads the encrypted note to the server, which has no key and stores opaque bytes. A phone with the key downloads and decrypts the same note.">
</picture>

Your app calls `start_sync()` once. Then Bellhop syncs by itself at regular intervals, and soon after an edit. An app with its own storage [says when it has one](app.md#when-to-sync). Your app can interrupt a sync at any time. The server never starts one. Deletions propagate to other devices unless another device edited the same record offline. If the server loses a record (for example after a restore), devices detect it and upload their versions again: a missing record is never treated as a deletion.

## The hard part is the account key

Encrypting records is straightforward. The real work is getting the account key to a new device without trusting the server, recovering an account after every device is lost, and rotating the key when a device is stolen.

Bellhop handles all three flows. See [`FORMAT.md`](../FORMAT.md) for the exact byte layouts.

### Add a device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="add-device-dark.svg">
  <img src="add-device-light.svg" alt="1. New phone scans a single-use pairing code on the laptop. 2. Phone sends its public key (an open padlock) through the server. 3. Both show a six-digit verification code; confirm on the laptop only if they match, because a swapped key matches by chance once in a million. 4. Laptop seals the account key to the phone's public key. The server relays the box without opening it.">
</picture>

Users must compare the six digits every time, in case someone photographed the pairing code. Under the hood, Bellhop seals the account key with both X25519 and ML-KEM-768 via HPKE (`X-Wing`), so both keys are required to open it. [Full pairing protocol](../FORMAT.md#pairing).

### Lose every device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="lose-devices-dark.svg">
  <img src="lose-devices-light.svg" alt="1. When creating an account, write down 24 recovery words. 2. Later, all devices are gone while the server still holds encrypted notes. 3. Entering the words on a new phone removes the lost devices in the same step. 4. The phone downloads and decrypts your notes, then shows new recovery words.">
</picture>

Without a device or the 24 recovery words, nobody can decrypt the account, not even the server operator. If your user still has one surviving device, your app shows the device list first so they can keep it before removing the rest. [Full recovery protocol](../FORMAT.md#a-recovery).

### Remove a lost device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="remove-device-dark.svg">
  <img src="remove-device-light.svg" alt="1. Remove the lost phone from a device you still control. 2. The laptop rotates the account key and sends it only to remaining devices. 3. Next sync re-encrypts your notes under the new key. 4. The lost phone only has the old key and cannot read new versions.">
</picture>

Bellhop also makes new recovery words, and your app shows them, because the removed device could otherwise attack a future recovery using the old ones. Keep the old paper until the app confirms the new recovery words work. [Details](../FORMAT.md#new-words).

Step 3 runs on the next sync of any remaining device. [Until then](../THREAT_MODEL.md#g16-a-collection-that-nobody-syncs-keeps-the-old-key), the server still holds ciphertexts encrypted under the old key (as do older backups).

> **Known gap:** a removed device working together with a malicious server [can still alter records through a newly paired or out-of-date device, and read records written before that device learns of the removal](../THREAT_MODEL.md#a-device-that-was-removed).

## Files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="send-file-dark.svg">
  <img src="send-file-light.svg" alt="1. Record audio in a note on the laptop. 2. Split and encrypt it into parts with a fresh per-file key. 3. Upload encrypted parts directly to the file store; interrupted uploads resume missing parts only. 4. Sync the encrypted file key with your notes so other devices can download and decrypt the file.">
</picture>

File sync is optional and uses an S3-compatible file store. So far only [Garage](https://garagehq.deuxfleurs.fr) is tested. See [the files guide](files.md) for playback, retention, and deduplication.

A phone does not need room for every video. Your app can leave a file on the server, and free the room of one that is on the device:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="large-file-dark.svg">
  <img src="large-file-light.svg" alt="1. Put a video in the folder on the laptop; Bellhop encrypts it and sends it in parts, after the notes. 2. The phone lists it without a download; the app decides which files come by themselves. 3. Play it from the server; only the parts being watched come down, and each one is checked first. 4. Free the room and keep the file, after a download: the server confirms that it has every part, and then the phone lets go.">
</picture>

### Remove a device that had files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="remove-device-files-dark.svg">
  <img src="remove-device-files-light.svg" alt="1. Remove the lost phone from a device you still control. 2. The server refuses new requests from it; existing download links expire after one hour. 3. New files get fresh keys inaccessible to the lost phone once a device learns of the removal. 4. Older files are not re-encrypted, so with a copy of the file store it could still decrypt them.">
</picture>

Unlike records, older files are not re-encrypted after device removal. The one-hour expiration comes from the [example config](../crates/bellhop-server/bellhop.example.toml).
