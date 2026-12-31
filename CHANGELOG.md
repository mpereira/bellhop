# Changes

Each release has a part here, and `release.yml` copies it to GitHub. What has changed since the last one is in [`changes/`](changes/README.md), and each change adds a file of its own there. [`docs/releasing.md`](docs/releasing.md) says how they get here.

<!-- towncrier release notes start -->

## 0.1.0

**End-to-end encrypted sync: a Rust library for your app, and one server for all your users.** The library encrypts each record on the device before it sends it, and the server never has a key.

**Bellhop is new, so use it at your own risk.** Only Knowie uses it in production so far, and it has not had an independent security audit. The [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) says what Bellhop protects, and which gaps are known. Your users cannot share with each other, and the server does not tell a device that something is new: each device asks every few seconds.

The format and the protocol are called `v1alpha1`. Any 0.x release may change them. [What the two names mean](https://github.com/mpereira/bellhop/blob/main/docs/releasing.md#the-names-of-the-format-and-the-protocol), and what alpha, beta and stable promise.

### For an app

- **`cargo add bellhop-sync` is all that your app needs.** It works on macOS and Linux, and CI also builds it for iOS and Android. Windows is untested, and there are no Swift or Kotlin bindings yet. When your app uses `rusqlite` too, [both need the same minor version](https://github.com/mpereira/bellhop/blob/main/docs/app.md#sqlite).
- **One object, `Bellhop`, does all of it.** Your app opens it once at each start, and keeps it also without an account. [From start to end](https://github.com/mpereira/bellhop/blob/main/docs/app.md#one-object-from-start-to-end).
- **`bellhop.kv()` keeps the records of your app**, with sync and without it. A policy says what becomes of two edits of one record: `keep_one`, `keep_both` or `merge_with`. A text that stood open in an editor goes in with `put_if_unchanged`, so it overwrites no edit from another device. An app with a storage of its own implements `RecordStore`. [Where the records are](https://github.com/mpereira/bellhop/blob/main/docs/app.md#where-the-records-are).
- **`bellhop.synced_folder()` syncs files that other programs change too.** A file that is away for a moment is not a deletion. Your app makes a backup before a change from another device replaces or deletes a file. [How to use it](https://github.com/mpereira/bellhop/blob/main/docs/app.md#files-that-other-programs-change-too).
- **A subfolder that is gone deletes nothing.** Each record that was in it is a problem of the kind `ProblemKind::FolderGone`, which says whether the server has the latest version, an older one or nothing. Your user brings the records back with `bring_back`, or deletes them on all devices with `mark_deleted`. The kind is `Failed` with the reason "its folder is not there" only when this device cannot know what would come back: it cannot read the newest version, or the server went back to a backup and the record has a large file that is newer than that. [How to ask your user](https://github.com/mpereira/bellhop/blob/main/docs/app.md#a-subfolder-that-is-gone).
- **Large files, such as photos and videos, go in parts and after the notes.** A device can leave them on the server: `waiting_files()` lists them, `read_range()` plays one without a download, `download()` gets one, and `remove_download()` frees its room once the server has all of it. [Large files in a folder](https://github.com/mpereira/bellhop/blob/main/docs/app.md#large-files-in-a-folder).
- **`bellhop.start_sync()` syncs by itself**: at once, two seconds after an edit, and every few seconds. Keep the `SyncGuard` that it returns, because sync stops when it is dropped. Many deletions at once wait for a yes from your user. [When to sync](https://github.com/mpereira/bellhop/blob/main/docs/app.md#when-to-sync).
- **`bellhop.status()` is one value for your window**: what sync does, when it last worked, and each problem with a sentence for your user. [What to show](https://github.com/mpereira/bellhop/blob/main/docs/app.md#what-to-show).
- **24 recovery words bring an account back when every device is lost.** `prepare_first_recovery_words()` returns them for the page, and `create_account` takes three that your user gives back. Your user can replace them later, and each paper has a short code, such as "Paper K7M". [A new account](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-a-new-account-is-made), [other words](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-recovery-words-are-replaced), and [a recovery](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-an-account-is-recovered).
- **Another device joins with a code and six digits** that your user compares. Each device has a name, a short code and the day of its last sync. A device that your user removes gets nothing new, and all others get a new key. [Adding a device](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-a-device-is-added), and [the list of devices](https://github.com/mpereira/bellhop/blob/main/docs/app.md#the-list-of-devices).
- **A setup survives a lost answer and a restart.** `setup_stage()` says where it is, and `wait_setup` goes on without another word from your user.
- **Each error says what your app does next.** One `match` on `error.action()` serves all calls, and `action.sentence()` has a sentence for your user. [The actions](https://github.com/mpereira/bellhop/blob/main/docs/app.md#after-an-error).
- **`Config::new(folder)` has a value for each setting**, and your app changes what it needs otherwise. [All settings](https://github.com/mpereira/bellhop/blob/main/docs/app.md#settings).
- **You can test your app without a server.** The feature `testing` has a `MemoryServer`. [How to](https://github.com/mpereira/bellhop/blob/main/docs/app.md#test-your-app-without-a-server).
- **[The folder example](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-sync/examples/folder.rs) has each function that a button can call.** [The quickstart](https://github.com/mpereira/bellhop/blob/main/docs/quickstart.md) syncs two folders with it in about five minutes.

### For an operator

- **One program and Postgres 18 serve all your users.** `bellhop-server` is a Docker image and a download for Linux, both for `x86_64` and `aarch64`. [The deploy guide](https://github.com/mpereira/bellhop/blob/main/docs/deploy.md) sets it up with Docker or without, and [the readme](https://github.com/mpereira/bellhop/blob/main/README.md#verify-the-linux-binary) shows how to check who built the download.
- **The config has no hidden defaults.** A missing value is an error that names it. The [example config](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-server/bellhop.example.toml) explains each one, and the passwords can be in a file of their own.
- **A user needs an invite**, which `bellhop-server invite` prints. There is no call over HTTP for it.
- **Limits protect the disk and the other users**: for each record, each account, each address, and all strangers together. [How they fit together](https://github.com/mpereira/bellhop/blob/main/docs/server.md#limits).
- **After a restore from a backup, run `restored` before `serve`.** The devices then put back what the backup lacks. The removal log keeps a removed device out, also when the backup still has it. [After a restore](https://github.com/mpereira/bellhop/blob/main/docs/server.md#after-a-restore).
- **Large files need a file store that speaks S3.** So far, only Garage is tested. `purge` runs once a day, and deletes what no record names any more. [Files](https://github.com/mpereira/bellhop/blob/main/docs/server.md#files).
- **The log says what happened**, and why a request was refused. It names no account and no address unless you set `log_clients = true`. [What it looks like](https://github.com/mpereira/bellhop/blob/main/docs/server.md#the-log).
- **Run `migrate` before the first `serve`, and after each update.**
