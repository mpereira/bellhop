# Running a server

For a first look with Docker, see the [readme](../README.md#run-a-server). A server that stays needs more:

- It needs Postgres 18 and a config file like [`bellhop.example.toml`](../crates/bellhop-server/bellhop.example.toml). Every value must be there.
- Put a web server with HTTPS in front of it. Clients refuse plain HTTP, except on the same computer.
- Every command needs the config file: `bellhop-server --config <file> serve`. The Docker image adds that part itself.
- Run `migrate` after each update, before `serve`.
- Run `purge` every day. It deletes expired pairings and invites.
- Back up the database, and keep `removal_log` on the server's own disk. `serve` makes the log of a new server, and does not start when the log of a used one is gone.

## After a restore

1. Before `serve`, run `restored`. **Do not forget it.** Without it the devices cannot always tell that the server went back, and [an edit can be lost](../THREAT_MODEL.md#g3-two-states-of-one-account-can-lose-an-edit).
2. Start the server. Each device syncs, and one that was added after the backup joins again.

An invite that was used after the backup works once more, until it expires.

`restored` needs the removal log to keep removed devices out. When the log is lost too, run `restored --removal-log-lost`. Then only the recovery words can sign in, every device joins again, and accounts that were deleted after the backup are back. Make an empty file where the log was, or `serve` does not start. Then make a new backup at once. The new log does not know who was removed before, so never restore a backup that is older than this one, not even one from the same day.

## Limits

The config file limits what an account can store and ask for. `page_bytes` counts only ciphertexts, and one record can be larger than it. In the answer, base64 makes them about a third larger, and each of up to `page_rows` records adds some 300 bytes of ids and names. The app's `answer_bytes` must leave room for all of this. `record_bytes` is also the limit for the encrypted keys of one device. They hold the list of devices with their names, and each change of the devices adds a key and a proof that stay. A change sends the keys for all devices in one request, and a pairing sends one copy more for the new device. So the larger one of `batch_bytes` and `record_bytes` must have room for one more than `account_devices` of them. `account_devices` counts the recovery words. When all devices are lost, the words [need room under all of these](../THREAT_MODEL.md#g8-the-recovery-words-need-a-free-place).

`bellhop-server --help` lists all commands. The [threat model](../THREAT_MODEL.md) says what the server and its operator can see, and what the web server in front has to limit.
