# Files

Images, recordings and other large files, such as those in a note. The [readme](../README.md#files) shows how one gets to your other devices, and what a lost phone can still open.

## Open a recording

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="open-file-dark.svg">
  <img src="open-file-light.svg" alt="1. You tap the recording. The phone has its name and key, but not the sound. 2. The phone asks the server for a link, which works for one hour. 3. It downloads the parts from the file store and checks each one. A changed part is thrown away. 4. It plays before all parts are there.">
</picture>

Bellhop gives your app the parts in the order in which it asks for them. The player is your app's.

## Delete a note with a recording

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="delete-file-dark.svg">
  <img src="delete-file-light.svg" alt="1. You delete a note with a recording, and your other devices delete both at their next sync. 2. The file store keeps the parts for 30 days. 3. If your offline phone had changed the note, that beats the delete, and within the 30 days both can come back. 4. If nothing needs the parts, the server deletes them after 30 days.">
</picture>

A note and its recording can be two records. Then your app deletes both, and brings both back.

The hour and the 30 days are from the [example config](../crates/bellhop-server/bellhop.example.toml). The server deletes files only when you run [`purge`](server.md#when-a-file-is-deleted), so run it every day. After a restore, [run `restored`](server.md#after-a-restore), or [a file can be lost](../THREAT_MODEL.md#it-can-lose-a-file) in rare cases.

## Use them in an app

An app without files needs none of this, and compiles none of it.

| You need | For |
| --- | --- |
| The crate [`bellhop-files`](../crates/bellhop-files) | Encrypting, uploading, downloading and checking |
| A [file store](server.md#files) | The encrypted parts. The server needs its address and a key |
| A place in your database for one small record for each file | The key of the file, sealed with `seal_file_record`, and what your app knows about it, such as its name |

**You implement [`Collection`](../README.md#connect-your-app-implement-two-rust-traits) for these records, wrap it in `FileRecords`, and give that to `Account::sync`**, as [the folder example](../crates/bellhop-sync/examples/folder.rs) does. `FileRecords` implements the two methods for files, which tell the server which record names which file. Without it, the server deletes each file after some days.

The rest is ordinary code of your app that calls the library:

| Your app wants to | It calls |
| --- | --- |
| Add a file | `Files::prepare`, then `Files::upload`. Only then the record syncs |
| Get a file | `Files::download` |
| Go on after a broken connection | `upload` with the same file record and the same copy of the file, or `download` to the same place. Only the missing parts go. After `Error::StartAgain`, such as when the upload took too many days or the record is from another account, `prepare` the file again |
| Play a file before all of it is there | `Files::read`, for the parts that the player needs next. It keeps nothing, so your app does |
| Bring back a file that the server lost | `Files::give_back`, for each name in `SyncReport::no_file` |
| Give the check of [the same image from two devices](#when-two-devices-have-the-same-image) more or less time | Nothing, as a rule: each sync checks for up to ten seconds. `FileRecords::check_for` changes that, and `Account::check` does it by hand |

[The images of the folder example](../crates/bellhop-sync/examples/folder/images.rs) do all of this, except for playing. [`FORMAT.md`](../FORMAT.md#a-file) has each byte.

## When two devices have the same image

This happens when your user sets up sync again, with another account. Both devices still have the image, and each one makes a file of its own for it. A record names only one of them, and **no file that is whole gives way to a broken one**:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  a["A sync brings the other device's record.<br/>It waits, and everything else syncs"]:::device --> c["The end of the sync:<br/><b>Bellhop checks the files</b>"]:::device
  c --> o{"Does the server have<br/>the other file?"}:::server
  o -->|"no"| k("The next sync keeps<br/>this device's record"):::plain
  o -->|"yes"| s{"And this<br/>device's file?"}:::server
  s -->|"no"| t("The next sync takes<br/>the other record"):::plain
  s -->|"yes"| d{"Download the other one.<br/>Is it whole?"}:::device
  d -->|"yes"| t
  d -->|"no"| k
  d -->|"cannot tell yet,<br/>such as offline"| w("Both wait, and the<br/>next sync checks again"):::plain
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
```

| | |
| --- | --- |
| **What your user sees** | One image, also while a record waits |
| **What your app does** | Nothing. `SyncReport::undecided` names the records that wait, which your user does not have to know |
| **What it costs** | One download of the file, of which nothing is stored. A sync takes up to ten seconds longer, and then until the part under way is there, which has up to 4 MiB. Each sync gets at least one part, so a slow server only makes it longer. All notes are synced by then, and another thread can sync meanwhile |
| **A large video** | Takes several syncs. Each one goes on at the part where the last one stopped, also after your app was closed |
| **Without Wi-Fi** | `FileRecords::new(images, &carrier).check_for(Duration::ZERO)` downloads nothing, and the record waits |
| **By hand** | `account.check(&images, time, &cancel)`, such as with a longer time in the background. It returns how many still wait |
| **Until when** | Each check asks the server to keep this device's own file for another `file_keep_days`. When no check comes to it for that long, the server deletes the file, because no record names it. The image stays on the device |
| **When your app's own data differs** | Such as the name of the picture. Then your `merge` decides |
| **With a server without files** | It cannot say which file is whole, so your `merge` decides |
