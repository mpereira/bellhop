# Running a server

To set one up, follow [Deploy the server](deploy.md). For a first look with Docker, see the [readme](../README.md#run-a-server). This page explains the parts, the commands and the limits.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  d([Devices]):::device -->|"HTTPS"| w["Web server"]:::server -->|"HTTP"| b["bellhop-server"]:::server
  b --> l[("Removal log")]:::server
  b --> p[("Postgres 18")]:::server -->|"every day"| k[("Backup")]:::server
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
```

| Part | What it needs |
| --- | --- |
| Web server | HTTPS. Devices refuse plain HTTP, except on the same computer. It also limits connections, which Bellhop does not |
| Config file | Every value, as in [`bellhop.example.toml`](../crates/bellhop-server/bellhop.example.toml). Every command needs it: `bellhop-server --config <file> serve`. The Docker image adds that part itself |
| Secrets file | Optional, so that the config file has no secret and you can show it to anybody. The config names it with `secrets_file` and has `"${secret:name}"` where a secret belongs. A line `name = "the secret"` in the secrets file gives the value. A name without a secret stops the server, and so does a secret that nothing uses |
| Removal log | The server's own disk, not next to the database. The first `serve` makes it. After that, `serve` does not start when it is gone. When a removal cannot get into the log, every request about an account fails until it can. All servers of one database need the same log. It also keeps the newest account keys of each account, encrypted for its recovery words, so protect it like the database. It grows with each change of the devices, and `purge` makes it smaller. For that it puts a new file in its place, so its user must be able to write into the folder. The user of `serve` must be able to do so too, for the small file `removals.mark` |

The example uses port 2355, which spells BELL on a phone's keypad. [IANA's list](https://www.iana.org/assignments/service-names-port-numbers/service-names-port-numbers.xhtml?search=2355) has that number for a service called `psdbserver`. If another program on your computer uses it, choose another one with `listen`.

| Command | When |
| --- | --- |
| `migrate` | After each update, before `serve`. When the update changed the tables, the other commands that use the database end with an error until then. Their database user must be able to read `_sqlx_migrations` |
| `purge` | Every day. It deletes unfinished pairings and invites that have expired, and [files that nothing needs](#when-a-file-is-deleted). It also takes out of the removal log what no restore needs |
| `delete-account <id>` | When [an account fills the disk](#when-the-disk-fills-up). There is no way back |
| `restored` | After each restore, before `serve`. A backup from before an update needs `migrate` first |

## After a restore

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  b[("Restore the backup")]:::server --> q("Is the removal log there?"):::plain
  q -->|"yes"| r["restored"]:::server --> s["serve"]:::server
  q -->|"no"| l["restored --removal-log-lost"]:::server --> e["Make an empty log"]:::server --> t["serve"]:::server --> n[("New backup at once")]:::server
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

**Run `restored` each time, and stop the server and `purge` first.** If you forget it, the server mostly notices: it compares the database with the removal log, and with a number in `removals.mark` next to it, when it starts, when it stops, and every hour. Then it does the same. It says so in its log: `the database is older than the removal log`. It [cannot notice](../THREAT_MODEL.md#g9-a-restore-can-go-unnoticed) a backup from the last hour before it was killed, or that the removal log is lost too.

| | With the log | Without the log |
| --- | --- | --- |
| Devices | Most sync as before. One that was added after the backup pairs again. One that stops with `Behind` has to wait until one that knows the last change of the devices has synced. When there is none, use the recovery words, and keep the other devices | Only the recovery words can sign in. Your user recovers with them on one device, and pairs the others again |
| Removed devices | Stay out. So does one whose removal got no answer, unless the devices of the account have changed again since | Stay out |
| Recovery words replaced after the backup | The new ones work. When the change got no answer, it can be the old ones | The old ones work, and the new ones do not |
| Accounts deleted after the backup | Stay deleted, unless [the log missed one](../THREAT_MODEL.md#g15-a-deleted-account-can-come-back). Nobody was told that this deletion worked | Come back |
| Invites used after the backup | Work once more, until they expire | The same |
| Older backups | Can still be used. With files, only one that is [not older than `file_keep_days`](#when-a-file-is-deleted) | Never use one that is older than the new backup, not even from the same day. The new log does not know who was removed before |

## Limits

The config file limits what an account can store and ask for. These need some thought:

| Limit | Must have room for |
| --- | --- |
| `account_devices` | All devices, and the recovery words as one of them. A recovery can go above it, up to twice as many, because the user may have lost no other device |
| `record_bytes` | The largest record, and the account keys, encrypted for one device. With them comes the list of devices, with some 1,700 bytes for each one and its name, and each change of the devices adds some 100 bytes that stay |
| The larger one of `batch_bytes` and `record_bytes` | The account keys, encrypted for each device, because a change sends all of them in one request, and a pairing adds one more |
| `refused_request_bytes` | The largest request of an app whose limits are above the server's. The server reads and drops that much of a request that is too large, and then says so. When more comes, it closes the connection, and the device sees a network error and tries again. Behind nginx, its own limit comes first |
| The app's `record_bytes` | The largest record, as above. A device refuses a larger one, whatever limit the server names, so all devices of an account need the same |
| The app's `answer_bytes` | The largest of these three, plus a third for base64: |
| 1. Changes | `page_bytes`, or one larger record, and some 300 bytes for each of up to `page_rows` records |
| 2. A pairing | Two times `record_bytes`, and some 300 bytes. The server returns all its messages together. When they do not fit, the new device is in the list and cannot read its keys |
| 3. The state of a device | `record_bytes`, some 500 bytes, and some 100 for each of `batch_writes` |

**The server does not start when the keys have no room.** It counts with two times `account_devices`, and 100 changes of the devices. With the example config, 20 devices have room for some 1,500 changes. After more than that, [a recovery can need larger limits](../THREAT_MODEL.md#g8-keys-that-have-grown-can-stop-a-recovery).

**nginx has a limit too.** When you raise `batch_bytes` or `record_bytes`, raise `client_max_body_size` as well: to 4/3 of the larger one, plus 1 KB for each of `batch_writes` and 64 KB. Else a device with much to send gets no answer that it understands. Caddy, as in the Docker guide, has no such limit.

### What one account can take

These are the most that an account can take on purpose, with a changed app and the example config:

| On your disks | At most | It gets smaller |
| --- | --- | --- |
| Records | `account_bytes`: 1 GB. Postgres needs room for replaced versions too, until its autovacuum has cleaned up | |
| The account keys, encrypted for each device | One request: 5.5 MB | |
| The removal log | 550 MB a day. Its devices together have `account_changes_per_day`, the recovery words have as many again, and the line for one change can be as large as a request | At the next `purge`, to the newest line, and some 150 bytes for each earlier change |
| Pairings | 600 MB a day. One is unfinished at a time. Each finished one is a change, has three messages of up to `record_bytes`, and stays until the new device signs in or is removed: up to 120 MB for 20 devices. A changed app can also start new ones all the time. Each deletes the one before, but Postgres needs room for them until its autovacuum has cleaned up: up to 1.2 GB for each minute | An unfinished one after `pairing_seconds`, with the account's next pairing or the next `purge` |

An honest account takes a few kilobytes for all but its records. A server that starts again counts the changes from zero.

### Requests from strangers

A new device or a new account has no token that the server knows. So the server counts the requests of each address, and those of all together:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  d(["New device"]):::device --> w["nginx or Caddy"]:::server
  w -->|"X-Forwarded-For:<br/>the device's address"| b["bellhop-server"]:::server
  b --> a[["Below address_requests_per_minute?"]]:::check
  a -->|"yes"| t[["All together below<br/>anonymous_requests_per_minute?"]]:::check
  t -->|"yes"| o("It gets an answer"):::plain
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
```

| `client_address` | When | If it is wrong |
| --- | --- | --- |
| `"X-Forwarded-For"`, or another header | A web server in front puts the address there. Only the last one in the header counts, because a client can send others before it | Without the header, all strangers count as one address. When the web server passes on what a client sent, or anybody reaches Bellhop without it, a client can make addresses up. The limit for all together still holds |
| `"connection"` | Nothing is in front | With a web server in front, all strangers count as one address |

A pairing asks some 120 times a minute while it waits, and people behind one router share an address. All addresses of IPv6 with the same first 56 bits count as one, because one home often has them all. Some connections have more than that, and then one user can reach the limit for all together.

- **`anonymous_requests_per_minute` must be well above the limit for one address.** The config of 0.1.0 had 600. The example now has 6,000, ten times as many as for one address.
- **With the Docker guide, all devices that come over IPv6 can count as one address.** The network in its `docker-compose.yml` has only IPv4, so Docker passes these connections on with an address of its own. [Docker says how to turn on IPv6](https://docs.docker.com/engine/daemon/ipv6/).

## Files

An app sends them with the crate [`bellhop-files`](../crates/bellhop-files). Without the section `[files]` in the config the server takes none, and nothing else changes.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  d([Device]):::device -->|"1. Which parts are missing?"| b["bellhop-server"]:::server
  b -->|"2. Links, each for one part"| d
  d -->|"3. Encrypted parts"| s[("File store")]:::server
  b -->|"lists what is there"| s
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
```

| The file store | |
| --- | --- |
| Kind | Any that speaks S3, such as AWS S3, Cloudflare R2, Hetzner, or [Garage](https://garagehq.deuxfleurs.fr) on your own computer |
| Address | Devices go there too, so `endpoint` must work from outside. Devices refuse plain HTTP, except when Bellhop's server is on the same computer too |
| Bucket | One that nothing else uses, and that is not public |
| Key | It may list, read, write and delete in this bucket, and nothing else. A rule that lets the key work only from the server's address breaks the links, because the file store checks who uses them |
| Disk or bill | An account can fill `account_stored_bytes` and not more, with the files that it deleted in the last days. `account_file_bytes` is what it can use. Both count the padded size of a file, without the 16 bytes that each part has on top. **When `purge` names an account above `account_stored_bytes`**, a restore can be the reason, or that you made the limit smaller. Else the store does not check its uploads: see below |
| Old versions | Off. Where the file store keeps a deleted object as an old version, add a rule that removes those after a day. Else `purge` frees no room |

**A server for strangers needs a file store that checks each upload.** The link says which length and which SHA-256 a part has, and that nothing may be there yet. A store that does not check this lets a user store more than the server counts. This asks a store, with a few small objects that it deletes again:

```bash
BELLHOP_ACCESS_KEY=... BELLHOP_SECRET_KEY=... scripts/probe_store.py <endpoint> <region> <bucket>
```

| Store | Another length | Another content | A second upload |
| --- | --- | --- | --- |
| Garage 2.6.0 | Refused | Refused | **Taken**, and Garage keeps no old versions, so it takes no more room. But a device that asked for two links for one part can [change a file that is finished](../THREAT_MODEL.md#a-device-that-was-removed), for a day |
| AWS S3, Cloudflare R2, Hetzner | Not tried yet | Not tried yet | Not tried yet |

### When a file is deleted

A device cannot delete a file. It only writes a record that names it no more, and `purge` does the rest:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  u("Upload that nobody finished"):::plain -->|"upload_days, and a day<br/>after its last link"| x("purge deletes it"):::plain
  h("A record names it"):::plain -->|"the last record<br/>lets go"| f("No record names it"):::plain
  f -->|"a record names it again"| h
  f -->|"file_keep_days"| x
  a("Its account was deleted"):::plain -->|"at the next purge"| x
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| | |
| --- | --- |
| After a restore | `purge` keeps parts that the database does not know for `file_keep_days`, except those of accounts in the removal log. So each device has that long to name its files again. A new upload has its usual `upload_days`. **This works only when you run `restored`, or [the server notices the restore](#after-a-restore)**, and with a backup that is not older than `file_keep_days` |
| Parts that the database does not know | They are from after the backup, and leave when they are that old |
| `purge` stops in the middle | The next run goes on, an hour later at the earliest |

## The log

`serve` writes to its standard output, so `docker compose logs server` or `journalctl -u bellhop-server` shows it. This is a new account with one note, and then a mistake, with `log_clients = true`:

```text
2026-12-25T21:32:14.902113Z  INFO bellhop-server 0.2.0 protocol="v1alpha1" files=false client_address="X-Forwarded-For" log_clients=true
2026-12-25T21:32:14.902177Z  INFO listening on 127.0.0.1:2355
2026-12-25T21:32:16.016873Z  INFO an account was made account="0VTpt9UU"
2026-12-25T21:32:16.076566Z  INFO method="POST" call="accounts" status=200 microseconds=89032 bytes_in=323 bytes_out=66 address=203.0.113.7
2026-12-25T21:32:16.129961Z  INFO method="POST" call="records" status=200 microseconds=20993 bytes_in=348 bytes_out=86 records=1 account="0VTpt9UU" address=203.0.113.7
2026-12-25T21:32:16.211895Z  INFO call="devices" status=400 refusal="wrong_method" microseconds=429 bytes_in=13 bytes_out=23 account="0VTpt9UU" address=203.0.113.7
```

| Part | Meaning |
| --- | --- |
| `method`, `call` | What was asked. `call` is the first part of the path after the protocol's name, as in `/api/v1alpha1/records`, such as `records` for a write and `changes` for a read. A word that the server does not know is not in the log |
| `status`, `refusal` | The result. A `refusal` is there for all but 200, with the name that the device gets too. For a 400 it says more: `device_too_old` or `server_too_old` when [the app speaks another protocol](releasing.md#when-the-names-do-not-match), `no_such_call`, `wrong_method`, or `bad_request` when the body or the rest of the path makes no sense |
| `microseconds` | From when the whole request is there until its answer is ready. So a slow device does not count, and a slow database does |
| `bytes_in`, `bytes_out` | The body of the request and of the answer. A request that is too large has no `bytes_in` |
| `records` | How many came with `records`, or went with `changes` |
| `account` | The first 8 characters of its id. The [removal log](#when-the-disk-fills-up) has the whole one, once the account's devices or keys have changed. Only with `log_clients = true`, and when the server knows the device |
| `address` | Of the client, as the server [counts it](#requests-from-strangers). For IPv6 it is only the first 56 bits. Only with `log_clients = true` |

**A line without a call is an event:** `an account was made`, `an account was deleted`, `a device was added`, `a device was removed`, `the recovery words were used`, `an account got new recovery words`. The line about the request that did it comes after it. A line with `ERROR` says what failed on the server when a device gets `unavailable`. A restore that the server notices has [a line too](#after-a-restore). `/health` has none.

With `log_clients = false`, as in the example config, the log does not say who asked. [The threat model](../THREAT_MODEL.md#what-the-server-sees) has the difference.

## When the disk fills up

One account cannot fill it alone, but many together can. **The server does not warn.** Watch these with your own tools. `purge` needs room for a copy of the shorter log, so do not wait until the disk is full:

| Watch | Normal | When it grows fast |
| --- | --- | --- |
| The size of the removal log | A line for each change of the devices or keys. After `purge`, only the newest one of each account is large | Look which account it is, as below |
| The number of rows in the table `pairings` | After `purge`, those of the last minutes, and one for each new device that has not signed in yet | Run `purge` more often |
| The free space on both disks | | Act before the log's disk is full. The next change of somebody's devices would then stop every request about an account |

This prints the bytes and the lines of the ten accounts with the most in the log, the largest last:

```bash
jq -r '[.account // .epoch.account, (tostring | length) + 1] | @tsv' removals |
  awk '{ bytes[$1] += $2; lines[$1]++ } END { for (id in bytes) printf "%.0f %d %s\n", bytes[id], lines[id], id }' |
  sort -n | tail
```

**The largest one is not always the right one.** An old account can have many lines from honest changes. Run the command again some minutes later: the account whose numbers have grown fills the disk. Or look at the last 100 lines only: start with `tail -n 100 removals |`, and leave out the name of the file after `jq`.

What you can do then:

- Delete the account that grows, with the id that the command above prints. The server can go on running:

  ```bash
  bellhop-server --config <file> delete-account <id>
  ```

  It does what the account's own devices can do: all its records are gone from the server, no device of it can sign in, and it stays deleted after a [restore with the log](#after-a-restore). The devices keep what they have. A new account needs a new invite. Do it before the log's disk is full, because this writes a line too. The next `purge` takes its large lines out of the log.
- Lower `account_changes_per_day` and `account_requests_per_minute`. They count for all accounts, and each running server counts on its own.
- Lower `batch_bytes` and `record_bytes` only when that is not enough. They [need room](#limits), and a device that has a larger batch waiting cannot sync until you raise them again.
- Stop the server and move the log to a larger disk. Do not delete or shorten it by hand: a line can be the only one that keeps a removed device out after a restore.

`bellhop-server --help` lists all commands. The [threat model](../THREAT_MODEL.md) says what the server and its operator can see.
