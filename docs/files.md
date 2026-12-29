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

**Are they files in a folder?** Then [mark them as large](app.md#large-files-in-a-folder) in `bellhop.synced_folder()`, and Bellhop does the rest of this page.

If your app does not sync files, you do not need any of this.

| Requirement | Purpose |
| --- | --- |
| The [`bellhop-files`](../crates/bellhop-files) crate, which passes on what is in `bellhop-sync` | Splitting into parts, padding, encryption, resumable transfers, and hash verification. |
| An [S3-compatible file store](server.md#files) | Stores encrypted parts. Configure its endpoint and scoped credentials on the server. |
| A small record per file in your local database | Holds the per-file key (sealed with `seal_file_record`) and your app's metadata, such as the filename. |

**Implement [`RecordStore`](../README.md#connect-your-app) for your file records, and return true from its `has_files`**, as shown in [the folder example](../crates/bellhop-sync/examples/folder.rs). That says that each content is a file record, so Bellhop tells the server which files are still referenced. Without it, `purge` treats files as unreferenced and deletes them after `file_keep_days`. **The hash of such a record is its `FileRecord::content`**, in `list` and for `expected`.

The rest is ordinary app code calling `Files::new(&bellhop, &cancel)`. The parts go over the same [HTTP client](app.md#your-own-http-client) as the records:

| Task | API call |
| --- | --- |
| Add a file | `Files::prepare`, then `Files::upload`. Only then should the file record sync. |
| Download a file | `Files::download` |
| Resume after an interruption | Call `upload` with the same file record and staged copy, or `download` to the same destination; only missing parts transfer. On `Error::StartAgain` (for example, if the upload expired after `upload_days` or the record came from another account), call `prepare` again. |
| Stream before download finishes | `Files::read` fetches whichever parts the player needs next. It does not cache parts on disk, so your app decides what to keep. |
| Re-upload a file the server lost | `Files::give_back` for each record in `SyncReport::failed` that says `is_lost_file()`. |

See [the folder example's image module](../crates/bellhop-sync/examples/folder/images.rs) for working code covering all of these except streaming playback, and [`FORMAT.md`](../FORMAT.md#a-file) for the exact wire format.

## When the server has lost a file

This happens after [a restore of a backup](server.md#after-a-restore). **For a file in a synced folder, the next sync of any device with the record brings it back when the file store still has all of it.** Otherwise a device that has the file sends it again. Until one of them has come, the others say `is_lost_file()`.

## When two devices have the same image

This happens when your user sets up sync again with a different account. Both devices already have the image locally, so each creates a distinct file for it. **That is no conflict, because the content is the same.** Your store gets the record that the server had first, through `apply_write`, and your user sees one image. The other file goes from the server after `file_keep_days`.

**`about` is not a part of the content.** A change of only `about` is not sent, and that of the other device can replace yours. So keep a caption in a record of its own.
