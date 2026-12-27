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

If your app does not sync files, you do not need any of this and `bellhop-files` is never compiled.

| Requirement | Purpose |
| --- | --- |
| The [`bellhop-files`](../crates/bellhop-files) crate | Splitting into parts, padding, encryption, resumable transfers, and hash verification. |
| An [S3-compatible file store](server.md#files) | Stores encrypted parts. Configure its endpoint and scoped credentials on the server. |
| A small record per file in your local database | Holds the per-file key (sealed with `seal_file_record`) and your app's metadata, such as the filename. |

**Implement [`Collection`](../README.md#connect-your-app-implement-two-rust-traits) for your file records, wrap it in `FileRecords`, and pass it to `Account::sync`**, as shown in [the folder example](../crates/bellhop-sync/examples/folder.rs). `FileRecords` says that each content is a file record, so Bellhop tells the server which files are still referenced. Without the wrapper, `purge` treats files as unreferenced and deletes them after `file_keep_days`.

The rest is ordinary app code calling `bellhop-files`:

| Task | API call |
| --- | --- |
| Add a file | `Files::prepare`, then `Files::upload`. Only then should the file record sync. |
| Download a file | `Files::download` |
| Resume after an interruption | Call `upload` with the same file record and staged copy, or `download` to the same destination; only missing parts transfer. On `Error::StartAgain` (for example, if the upload expired after `upload_days` or the record came from another account), call `prepare` again. |
| Stream before download finishes | `Files::read` fetches whichever parts the player needs next. It does not cache parts on disk, so your app decides what to keep. |
| Re-upload a file the server lost | `Files::give_back` for each record name reported in `SyncReport::no_file`. |
| Adjust time budget for [duplicate-image checks](#when-two-devices-have-the-same-image) | Defaults to up to 10 seconds per sync. Override with `FileRecords::check_for` or invoke `Account::check` manually. |

See [the folder example's image module](../crates/bellhop-sync/examples/folder/images.rs) for working code covering all of these except streaming playback, and [`FORMAT.md`](../FORMAT.md#a-file) for the exact wire format.

## When two devices have the same image

This happens when your user sets up sync again with a different account. Both devices already have the image locally, so each creates a distinct file record for it. A record can name only one file, and **Bellhop never replaces a complete file with a broken one**:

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

| Aspect | Behavior |
| --- | --- |
| **User experience** | Your user sees a single image throughout, even while verification is pending. |
| **App code** | None required. `SyncReport::undecided` lists pending records, which you do not need to show your user. |
| **Cost** | One verification download (nothing written to disk). Sync runs up to 10 seconds plus the current in-flight part (up to 4 MiB); every sync pulls at least one part so slow servers still make progress. All other records finish syncing first, and another thread may sync concurrently. |
| **Large videos** | Spread across multiple syncs, resuming at the last completed part even across app restarts. |
| **Metered connections** | Pass `FileRecords::new(images, &carrier).check_for(Duration::ZERO)` to defer downloads while off Wi-Fi. |
| **Manual check** | Call `account.check(&images, time, &cancel)` (for example, with a longer budget in a background task). Returns how many records remain undecided. |
| **Retention** | Each check extends the server's retention of this device's file by `file_keep_days`. If unchecked for longer, `purge` removes the unreferenced remote file while the local image stays intact. |
| **Different metadata** | If app-level fields differ (such as the filename), your `merge` callback decides. |
| **Server without files** | Cannot verify completeness, so your `merge` callback decides. |
