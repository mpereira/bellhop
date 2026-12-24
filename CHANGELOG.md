# Changes

Each release has a part here, and `release.yml` copies it to GitHub. A change that users notice adds a line under `## Next`. The pull request for the release replaces that word with the number. [`docs/releasing.md`](docs/releasing.md) says how to pick it.

Start a line with **Breaking** when an app or the config of a server has to change. Start it with **Format** when the bytes change.

## Next

- The server can keep encrypted files in a store that speaks S3, with the new section `[files]` in its config. A server without that section works as before. Run `migrate` for this version.
- `purge` deletes files that no record has named for `file_keep_days`, uploads that nobody finished, and the files of deleted accounts. For that many days after `restored` it deletes nothing that the database does not know. A restore without `restored` can lose a file.
- Limits for the files of an account, `account_file_bytes` and `account_stored_bytes`. `purge` names accounts that are above the second.
- The new crate `bellhop-files` encrypts files, uploads and downloads them. An app that does not use it compiles one small crate more, `aead-stream`, because `bellhop-protocol` has the format of files.
- The folder example sends images as files, and `docker compose` starts a store for them.
- `Collection` has a new method `file`, which names the file of a content. It is `None` unless an app says something else.
- A record whose file the server lost is stored without it, and `SyncReport::no_file` names it at each sync until `Files::give_back` has brought the file back. `Collection::has_files` says whether a collection has files. `FileRecords` says yes.
- **Breaking:** `MemoryLimits` of the feature `testing` has the new field `file_bytes`. `None` is a server without files, as before.
- After a restore, devices come to rest when they had settled a conflict in different ways. They put their versions back in turns before.
- The removal log names only devices and accounts that are really gone. Before, a client that gave up while its account was deleted could go on with it, and `restored` deleted it later. Run `migrate` for this version. A log from before can still have such a line, so start with an empty one, make a new backup, and never restore one from before.
- **Format:** each record can name a file. The encryption and the hash of a batch cover it, so bytes from before cannot be read, and there is no conversion. Start with an empty database and new state files.
- **Format:** the proof on new keys and the six digits of a pairing each have a key of their own, and the encryption of a record covers the number of the format. Devices with and without this change cannot read each other.
- **Breaking:** the recovery words can be replaced, and an app has to ask for that after a removal. `Vault::words` says when, `new_words` and `replace_words` do it. `Vault::devices` marks those that another device added.
- **Breaking:** `Vault::recover` shows the devices before it changes anything, and removes all that the app does not return. Return an empty list when the user keeps none. An account with too many devices can be recovered now.
- **Format:** the keys of an account say whether the recovery words have to be replaced, and the removal log has the newest keys for them. Start with an empty log too.
- A record that the account has no room for is sent once in a sync, and not several times. The report names it once.
- `bellhop-sync` exports `Refusal`, `StateError`, `OpenError`, `Call` and `Token`. An app can tell the errors apart and write a transport of its own without `bellhop-protocol`.
- **Breaking:** the bytes of a `Token` in `bellhop-protocol` are private. Use `to_text` and `from_text`.
- **Breaking:** `SyncReport` has the new field `old_keys`. It counts what the server may still have under an older key, after a removal or new recovery words. `SyncReport`, `Device` and `Joiner` are `#[non_exhaustive]` now: an app reads them, and cannot build one or take one apart without `..`. For a test, change the fields of `SyncReport::default()`. Later fields are no breaking change.
- **Breaking:** when a deleted record exists again, its name must leave `Collection::deleted` in the same step, also when `Collection::apply` writes it. With an app that keeps the name, and a collection that all devices write, a file that is lost later is deleted on all of them. No type changes, so the compiler does not notice.
- When an update changed the tables and `migrate` has not run, the server does not start, and says which command is missing. Before, it could say that it was healthy and fail requests. The database user of the server must be able to read `_sqlx_migrations`.
- `bellhop-server delete-account <id>` deletes an account for the operator, in the same way as its own devices can.
- `tests/vectors/` of `bellhop-protocol` also has what a reader must refuse, for other implementations.
- The example config and `docker-compose.yml` use port 2355 in place of 8080. A server with a config file of its own keeps its port.
- A copy from a conflict can have the name of a deleted record. Before, an app that proposed one got the same error at every sync, and the conflict never ended.
- A copy from a conflict no longer takes the place of a record that got the same name after a crash, was sent, and whose file the app then lost.
- When the config is wrong, the server names the line and does not quote it, because it can hold a password. A password with `/`, `?` or `#` in `database_url` has to be written with `%2F`, `%3F` or `%23`.
- **Breaking** After the `?` of `database_url`, the server takes only the names that Postgres itself uses, such as `sslmode` and `application_name`. It stops at any other one, and says which names it knows.
- The secrets of the server can be in a file of their own. The config names it with `secrets_file`, and has `"${secret:name}"` in the place of each one. A config without it works as before.
- **Breaking** The server does not start while a variable that begins with `PG`, such as `PGHOST` or `PGPASSWORD`, is set. Those of Postgres changed the connection without a word in the config. Put the values into `database_url`.
- [`docs/deploy.md`](docs/deploy.md) sets up a server that stays, with Docker or without. The download has the files for it: a `docker-compose.yml` with HTTPS and backups, service files for systemd, and a config for nginx.
- The server's user in the Docker image has the fixed number 2355. A volume from before belongs to another number, so the server cannot write its removal log there. Start again with `docker compose down --volumes`, which deletes that server's data, or run `chown -R 2355` on the volume.
- A release has the server for ARM too, as a download and in the image.

## 0.1.0

The first release: the library for apps, the server, and format 2.
