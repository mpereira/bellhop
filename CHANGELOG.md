# Changes

Each release has a part here, and `release.yml` copies it to GitHub. A change that users notice adds a line under `## Next`. The pull request for the release replaces that word with the number. [`docs/releasing.md`](docs/releasing.md) says how to pick it.

Start a line with **Breaking** when an app or the config of a server has to change. Start it with **Format** when the bytes change.

## Next

- **Breaking** for a server: the config needs `address_requests_per_minute` and `client_address`, and a larger `anonymous_requests_per_minute`: 6,000 in the example, where it was 600. One address can no longer use up the requests of everybody who is not signed in. Behind nginx, take the new line of `nginx.conf` too. [The guide](https://github.com/mpereira/bellhop/blob/main/docs/server.md#requests-from-strangers) has the details.
- **Breaking** for a server: the config needs `account_changes_per_day`, for new and removed devices and new recovery words. Together with the next line, one account can no longer fill the disk. [This is what it can take](https://github.com/mpereira/bellhop/blob/main/docs/server.md#what-one-account-can-take).
- **Breaking** for a server: the config needs `log_clients`. Write `log_clients = false`, as in the example. With `true`, the log also says who asked.
- The server's log says more about each request: microseconds, bytes, how many records, and why something was refused. It also has a line for each new and removed device and account. The field `kind` is now `call`, and `milliseconds` is `microseconds`. [This is what it looks like](https://github.com/mpereira/bellhop/blob/main/docs/server.md#the-log).
- A removed device stays out after a restore, also when the server or the database stopped in the middle of the removal. An older server cannot read a removal log with such a line. To go back to one after a removal, first take the lines out that start with `{"asked"`.
- The server notices a restore that nobody finished with `restored`, and finishes it. It looks when it starts and stops, every hour, and before `purge`. Still run the command, because [some restores leave no trace](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md#g9-a-restore-can-go-unnoticed). Run `migrate` with this update.
- `purge` makes the removal log smaller, so it must be able to write into the folder of the log. An account has one unfinished pairing at a time, so a new code ends the one before.
- **Breaking** for a server with small limits: it does not start when `record_bytes` or `batch_bytes` has no room for the keys of `account_devices` devices. The error names the sizes that it needs. Those of the example config are large enough. If you raise them behind nginx, raise `client_max_body_size` too.
- The recovery words now open an account that has as many devices as the server allows, and the user can keep all of them.
- When the server refuses an invite, the folder example asks for another one and keeps the 24 words. An app should do the same.
- An edit whose answer was lost counts as done when a restore then ends its batch. So what the user does next is an edit on top of it, also when it goes back to the old text, and a file that the app loses comes back with the edit. When such an edit never arrived and another device edited the same record, an app that could merge the two before can now get both versions.
- After a removal, a device that only receives a collection also encrypts its old records again. An edit that is too large, or a deletion that waits for the user, no longer holds that up. A version that has no room any more does not hold up the smaller edit or the deletion that replaces it.
- A device that has synced since a removal refuses what the removed device writes together with the server, and puts its own version back. Before, the two could change each note. A new device, or one that has not synced since, still takes it. [The threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md#g1-a-new-device-can-hand-on-what-a-removed-one-wrote) has the details.
- A lying server can no longer fill the disk of a device. A device now decrypts each row before it stores it. `refused_rows` also counts rows of collections that the app does not sync.
- An upload to a server without a store for files now fails with an error that says so.

## 0.1.0

The first release. **Bellhop is new, so use it at your own risk.** Only Knowie uses it so far, and nobody outside the project has reviewed it yet.

- **`bellhop-sync`** is the library for your app. It keeps the records of each user, such as notes, in sync between that user's devices, and encrypts names and contents before they leave a device. It also adds a device, removes a lost one, and gets an account back with 24 words.
- **`bellhop-files`** is optional. It encrypts images and other files, and sends them in parts to a store that speaks S3. So far only Garage is tested.
- **`bellhop-server`** serves many users and cannot read what it stores. It is a download and a Docker image, for Intel, AMD and ARM, and needs Postgres 18. [This guide](https://github.com/mpereira/bellhop/blob/main/docs/deploy.md) sets it up.
- **`bellhop-protocol`** is what the library and the server share. It writes and reads [format 2](https://github.com/mpereira/bellhop/blob/main/FORMAT.md). Format 1 was never in a release.

Users cannot share with each other, and a device gets changes only when the app syncs. The [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) says what Bellhop protects, and which gaps are known.
