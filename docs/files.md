# Files

Images, recordings, and other large files synced alongside your records. See [How Bellhop works](how-it-works.md#files) for how files travel between devices and what happens when a device is removed.

## Open a recording

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="open-file-dark.svg">
  <img src="open-file-light.svg" alt="1. Tap the recording; the phone has the metadata and key, not the audio yet. 2. Request a one-hour presigned URL from the server. 3. Download and verify each part from the file store, discarding tampered data. 4. Decrypt and play parts as they arrive before the full download finishes.">
</picture>

Bellhop returns decrypted parts in whatever order your app requests them; your app provides the media player.

## Delete a note with a recording

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="delete-file-dark.svg">
  <img src="delete-file-light.svg" alt="1. Delete a note and its recording; other devices delete both on their next sync. 2. The file store keeps parts encrypted for 30 days. 3. If an offline device edited the note, the edit wins and both return within 30 days. 4. After 30 days unreferenced, purge deletes the parts.">
</picture>

A note and its recording are typically two separate records, so your app deletes and restores them together.

The one-hour link lifetime and 30-day retention period come from the [example config](../crates/bellhop-server/bellhop.example.toml). Cleanup runs only when you invoke [`purge`](server.md#when-a-file-is-deleted), so schedule it daily. After restoring a backup, run [`restored`](server.md#after-a-restore) before starting the server; otherwise, [a file can be lost](../THREAT_MODEL.md#it-can-lose-a-file) in rare cases.

## Use them in an app

**Large files are files in a folder.** [Mark them as large](app.md#large-files-in-a-folder) in `bellhop.synced_folder()`, and Bellhop does the rest: it splits, pads and encrypts them, goes on after a stop, and checks each part. The server needs [a store that speaks S3](server.md#files).

| Your app wants to | It does |
| --- | --- |
| Add, change, rename or delete a file | The same as with a note: it changes the file in the folder |
| Leave a file on the server, such as on a phone | It says no in [`auto_download`](app.md#large-files-that-stay-on-the-server) |
| Play a file that is not here | It calls `read_range`, which does not download the file |
| Know what the server has lost | It looks for `is_lost_file()` in `SyncReport::failed` |

[`FORMAT.md`](../FORMAT.md#a-file) has the exact bytes.

## When the server has lost a file

This happens after [a restore of a backup](server.md#after-a-restore). **The next sync of any device with the record brings the file back when the file store still has all of it.** Otherwise a device that has the file sends it again. Until one of them has come, the others say `is_lost_file()`.

**The same happens when the file store loses a part without a restore.** The first device that misses it asks the server to look. When the part is really gone, the server asks all devices for the file. When the file store only does not answer, nothing changes.

## When two devices have the same image

This happens when your user sets up sync again with a different account. Both devices have the image already. **That is no conflict, because the content is the same.** Your user sees one image, and nothing comes down.
