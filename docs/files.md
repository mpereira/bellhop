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

**You implement [`Collection`](../README.md#connect-your-app-implement-two-rust-traits) for these records, wrap it in `FileRecords`, and give that to `Vault::sync`**, as [the folder example](../crates/bellhop-sync/examples/folder.rs) does. `FileRecords` implements the two methods for files, which tell the server which record names which file. Without it, the server deletes each file after some days.

The rest is ordinary code of your app that calls the library:

| Your app wants to | It calls |
| --- | --- |
| Add a file | `Files::prepare`, then `Files::upload`. Only then the record syncs |
| Get a file | `Files::download` |
| Go on after a broken connection | `upload` with the same file record and the same copy of the file, or `download` to the same place. Only the missing parts go. After `Error::StartAgain`, such as when the upload took too many days, `prepare` the file again |
| Play a file before all of it is there | `Files::read`, for the parts that the player needs next. It keeps nothing, so your app does |
| Bring back a file that the server lost | `Files::give_back`, for each name in `SyncReport::no_file` |

[The images of the folder example](../crates/bellhop-sync/examples/folder/images.rs) do all of this, except for playing. [`FORMAT.md`](../FORMAT.md#a-file) has each byte.
