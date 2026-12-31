# Files

Images, recordings, and other large files synced alongside your records. See [How Bellhop works](how-it-works.md#files) for how files travel between devices and what happens when a device is removed.

## A device with little room

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="large-file-dark.svg">
  <img src="large-file-light.svg" alt="1. Put a video in the folder on the laptop; Bellhop encrypts it and sends it in parts, after the notes. 2. The phone lists it without a download; the app decides which files come by themselves. 3. Play it from the server; only the parts being watched come down, and each one is checked first. 4. Free the room and keep the file, after a download: the server confirms that it has every part, and then the phone lets go.">
</picture>

A file that stays on the server is not deleted, however long it stays there. [How your app does it](app.md#large-files-that-stay-on-the-server).

## Play a recording that is not here

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="open-file-dark.svg">
  <img src="open-file-light.svg" alt="1. Tap the recording; the phone has its name and key, and the audio is on the server. 2. Request a presigned URL from the server, which expires after one hour. 3. Get the part that plays first from the file store, and verify its hash; the app gets no byte of a wrong one. 4. Play it, and get the next part. The last few parts stay in memory, and nothing goes to the disk.">
</picture>

`read_range` gives your app the decrypted bytes of any range of the file. Your app provides the media player.

## Delete a recording

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="delete-file-dark.svg">
  <img src="delete-file-light.svg" alt="1. Delete the recording on the laptop; the app deletes the file in its folder and tells Bellhop, and the next sync tells the other devices. 2. The phone keeps a backup: before its file goes, it moves to the backups of the app. 3. The file store keeps the encrypted parts for 30 days, and until then a record can name the file again. 4. After 30 days without a record that names it, purge deletes the parts.">
</picture>

A note and its recording are two separate records, so your app deletes both, and calls [`mark_deleted`](app.md#files-that-other-programs-change-too) for each file. Without that call, a file counts as deleted once no sync has found it for `delete_after`, which is one hour unless your app sets it.

The one-hour link lifetime and 30-day retention period come from the [example config](../crates/bellhop-server/bellhop.example.toml). Cleanup runs only when you invoke [`purge`](server.md#when-a-file-is-deleted), so schedule it daily. After restoring a backup, run [`restored`](server.md#after-a-restore) before starting the server; otherwise, [a file can be lost](../THREAT_MODEL.md#it-can-lose-a-file) in rare cases.

## Use them in an app

**Large files are files in a folder.** [Mark them as large](app.md#large-files-in-a-folder) in `bellhop.synced_folder()`, and Bellhop does the rest: it splits, pads and encrypts them, goes on after a stop, and checks each part. The server needs [a store that speaks S3](server.md#files).

| Your app wants to | It does |
| --- | --- |
| Add, change, rename or delete a file | The same as with a note: it changes the file in the folder |
| Leave a file on the server, such as on a phone | It says no in [`auto_download`](app.md#large-files-that-stay-on-the-server) |
| Play a file that is not here | It calls `read_range`, which does not download the file |
| Free the room of a file that is here | It calls `remove_download`, which first asks the server whether it has the whole file |
| Know what the server has lost | It looks for `is_lost_file()` in `SyncReport::failed` |

[`FORMAT.md`](../FORMAT.md#a-file) has the exact bytes.

## When the server has lost a file

This happens after [a restore of a backup](server.md#after-a-restore). **The next sync of any device with the record brings the file back when the file store still has all of it.** Otherwise a device that has the file sends it again. Until one of them has come, the others say `is_lost_file()`.

**The same happens when the file store loses a part without a restore.** The first device that misses it asks the server to look. When the part is really gone, the server asks all devices for the file. When the file store only does not answer, nothing changes.

## When two devices have the same image

This happens when your user sets up sync again with a different account. Both devices have the image already. **That is no conflict, because the content is the same.** Your user sees one image, and nothing comes down.
