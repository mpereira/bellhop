# Running a server

For step-by-step setup, follow [Deploy the server](deploy.md). For a quick local trial with Docker, see [the local quickstart](quickstart.md#run-a-server). This guide covers architecture, CLI commands, limits, the file store, logging, and recovery.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  d([Devices]):::device -->|"HTTPS"| w["Web server"]:::server -->|"HTTP"| b["bellhop-server"]:::server
  b --> l[("Removal log")]:::server
  b --> p[("Postgres 18")]:::server -->|"every day"| k[("Backup")]:::server
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
```

| Component | Requirements |
| --- | --- |
| Reverse proxy | Must terminate HTTPS. Devices reject plain HTTP except on `localhost`. Also enforce connection limits here, since `bellhop-server` does not. |
| Config file | Every option must be specified explicitly, as in [`bellhop.example.toml`](../crates/bellhop-server/bellhop.example.toml). Every CLI command requires `--config <file>`. The Docker image supplies this flag automatically. |
| Secrets file | Optional, so you can share or version-control `bellhop.toml` safely. Point `secrets_file` to a separate TOML file and replace secret strings with `"${secret:name}"`. Missing or unused secrets stop startup with an error. |
| Removal log | Keep on the server's local disk, separate from the database. Created on the first `serve`; afterward, `serve` refuses to start if it is missing. If appending a removal fails, all account requests fail until it succeeds. All server instances sharing one database must share the same log. It also holds each account's latest account keys encrypted for its recovery words, so protect it like the database. It grows on each device/key change and is compacted by `purge` (which atomically replaces the file, so it needs write permission on the parent directory). `serve` also needs write permission there to update `removals.mark`. |

The example config listens on port 2355 (which spells BELL on a phone keypad). [IANA lists 2355](https://www.iana.org/assignments/service-names-port-numbers/service-names-port-numbers.xhtml?search=2355) for `psdbserver`; if that port is already in use, change `listen`.

| Command | When to run |
| --- | --- |
| `migrate` | After each upgrade, before `serve`. Other database commands fail until pending migrations are applied. The database user must be able to read `_sqlx_migrations`. |
| `purge` | Daily. Removes expired unfinished pairings and invites, deletes [unreferenced files](#when-a-file-is-deleted), and compacts removal log entries no restore needs. |
| `delete-account <id>` | Permanently deletes an account, for example when [it fills the disk](#when-the-disk-fills-up). Cannot be undone. |
| `restored` | After every database restore, before `serve`. Apply `migrate` first if the backup predates an upgrade. |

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

**Always stop `serve` and `purge`, then run `restored` after restoring a backup.** If you forget, the server usually detects it automatically by comparing the database against the removal log and the adjacent `removals.mark` number on startup, shutdown, every hour and before each `purge`, logging `the database is older than the removal log`. However, it [cannot detect](../THREAT_MODEL.md#g9-a-restore-can-go-unnoticed) a backup taken within the last hour before a hard kill, or the simultaneous loss of the removal log.

| Impact | With removal log | Without removal log |
| --- | --- | --- |
| Devices | Most keep syncing normally. Devices paired after the backup must pair again. A device whose error has the action `PromptUser(OtherDeviceFirst)` waits until a device that knows the latest membership change syncs (or recover with recovery words while keeping surviving devices). | Only the recovery words can sign in. Your user recovers on one device and pairs the others again. |
| Removed devices | Stay removed, including removals whose HTTP response was lost (unless account membership changed again afterward). | Stay removed. |
| Replaced recovery words | New words keep working. If the replacement received no response, the old words may still apply. | Old words work; newer ones do not. |
| Deleted accounts | Stay deleted, unless [the log missed the entry](../THREAT_MODEL.md#g15-a-deleted-account-can-come-back) (in which case the client was never told deletion succeeded). | Reappear. |
| Large files | Devices that keep syncing name them again, and send those that the file store does not have. For one that must pair again, the next column holds. | Once a device has paired again, it sends the files that it has. A file from after the backup that is on no device is gone, because nobody has its key any more. |
| Redeemed invites | Become usable again until they expire. | Same. |
| Older backups | Remain usable (with files enabled, only backups [newer than `file_keep_days`](#when-a-file-is-deleted)). | Never restore a backup older than the new post-restore backup, even from the same day; the new log lacks prior revocations. |

## Limits

Several config limits interact and must be sized together:

| Limit | Must fit |
| --- | --- |
| `account_devices` | All devices plus one entry for the recovery words, so at least 2. Recovery can temporarily allow up to twice this limit if no existing device was dropped. |
| `record_bytes` | The largest record and the account keys encrypted for one device (plus the device list, at about 1,700 bytes per device and name, and about 100 persistent bytes per membership change). |
| `max(batch_bytes, record_bytes)` | The account keys encrypted for all devices, since membership changes upload all of them in a single request and pairings add one more. |
| `refused_request_bytes` | The largest oversized request an app may send. The server drains and discards up to this many bytes before answering "too large"; beyond it, the server closes the connection and the client sees a network error and retries. Behind nginx, nginx's own body limit applies first. |
| Client `max_record_bytes` | The largest record, as above. The standard set takes 8 MB, so [you can allow more than the example does](#larger-records) without a new version of the app. |
| Client `max_answer_bytes` | The larger of the two responses below, plus one third for base64 overhead. A page of changes always fits, because each device says how much it takes: |
| 1. Pairing response | `2 * record_bytes` of the server plus about 300 bytes. The library asks for 1,500 and refuses to start with less. All pairing messages return together; if they exceed this limit, the new device appears in the list but cannot read its keys. |
| 2. Device state | `record_bytes`, plus about 3,000 bytes, plus about 35 bytes per device, plus about 100 bytes per `batch_writes`. |

**Startup validation:** the server refuses to start if keys cannot fit, estimating `2 * account_devices` and 100 membership changes. It also refuses when `address_requests_per_minute` is not below `anonymous_requests_per_minute`, when `file_keep_days` is below 8, or when a link would work for more than 7 days. With the example config, 20 devices have room for roughly 1,500 changes. Beyond that, [recovery can require higher limits](../THREAT_MODEL.md#g8-keys-that-have-grown-can-stop-a-recovery).

**Reverse proxy body limits:** if you raise `batch_bytes` or `record_bytes`, also raise nginx's `client_max_body_size` to `(4/3) * max(batch_bytes, record_bytes) + 1 KB * batch_writes + 64 KB`. Otherwise nginx refuses a large upload with the status 413. The app gets the action `Fatal`, and that device cannot sync until you raise the limit. Caddy (used in the Docker guide) imposes no body limit by default.

### Larger records

The example config takes records of 2 MB, and the standard set of the library takes 8 MB. To allow 6 MB, change two values in this order:

| Step | Where | Value |
| --- | --- | --- |
| 1 | nginx: `client_max_body_size` | `9m`, because 6 MB are 8 MB in JSON |
| 2 | Server: `record_bytes` | `6_000_000` |

| What grows with it | How much |
| --- | --- |
| Pairings and keys | [Up to three messages](#what-one-account-can-take) of `record_bytes` for each pairing |
| A sync on a slow line | One record has to arrive within the app's `request_timeout` of 60 seconds, or it never does |
| The other devices | Nothing up to 8 MB. **For more, update the apps first**: a device with a smaller limit goes on, keeps the record as it was, and says so in `SyncReport::too_large` |

### What one account can take

Maximum disk usage a modified client can intentionally consume under the example config:

| Storage | Worst-case usage | Reclaimed |
| --- | --- | --- |
| Records | `account_bytes` (1 GB). Postgres also temporarily holds superseded versions until autovacuum cleans them up. | |
| Account keys (all devices) | One request: 5.5 MB. | |
| Removal log | 550 MB per day. All devices share `account_changes_per_day`, and recovery gets the same budget again; each line can be up to one request in size. | On the next `purge`, down to the latest line plus about 150 bytes per prior change. |
| Pairings | 600 MB per day. One unfinished pairing at a time. Each finished pairing is a change with three messages up to `record_bytes` and stays until the new device signs in or is removed (up to 120 MB for 20 devices). A modified client can repeatedly open and overwrite pairings, leaving dead Postgres tuples up to 1.2 GB/min until autovacuum runs. | Unfinished pairings after `pairing_seconds`, on the account's next pairing or `purge`. |

An honest account uses only a few kilobytes beyond its records. Rate-limit change counters reset to zero on server restart.

### Requests from strangers

New devices and accounts have no auth token yet, so unauthenticated requests are rate-limited both per client IP address and globally:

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

| `client_address` | When to use | Risk if misconfigured |
| --- | --- | --- |
| `"X-Forwarded-For"` (or another proxy header) | Behind a reverse proxy that sets this header. Only the last address in the header is trusted, preventing clients from spoofing earlier entries. | If the header is missing, all unauthenticated callers share one bucket. If the proxy forwards client-supplied values or `bellhop-server` is reachable directly, callers can spoof IPs (the global limit still applies). |
| `"connection"` | Directly exposed with no reverse proxy. | Behind a proxy, all unauthenticated callers appear as the proxy's IP and share one bucket. |

Over a limit, the server answers 429 with `Retry-After`, the seconds until the next request can work. The syncs that Bellhop starts by itself wait that long, from one second to one day. One that your user or the app asks for can come earlier.

A waiting pairing polls roughly 120 times per minute, and users behind NAT share one IPv4 address. IPv6 addresses are grouped by `/56` prefix since a household typically receives a full block; networks with larger allocations can still hit the global cap.

- **Size `anonymous_requests_per_minute` well above `address_requests_per_minute`.** The example config uses 6,000, which is 10x the per-address limit.
- **IPv6 in Docker:** the default Docker Compose network is IPv4-only, so Docker translates IPv6 clients through a single bridge address. See [Docker's IPv6 documentation](https://docs.docker.com/engine/daemon/ipv6/) if you need per-prefix IPv6 rate limiting.

## Files

Apps send [large files](app.md#large-files-in-a-folder) in parts to a store. Omit the `[files]` section in `bellhop.toml` to disable file sync entirely.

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

| Setting | Notes |
| --- | --- |
| Provider | Any S3-compatible file store: AWS S3, Cloudflare R2, Hetzner Object Storage, or self-hosted [Garage](https://garagehq.deuxfleurs.fr). |
| Endpoint | Devices upload and download directly, so `endpoint` must be reachable from client networks. Devices require HTTPS unless `bellhop-server` is also on `localhost`. |
| Bucket | Use a dedicated, private bucket. |
| Credentials | Grant list, read, write, and delete on this bucket only. Do not restrict the key to the server's IP address, because clients use presigned URLs signed with it. |
| Quotas | An account can store up to `account_stored_bytes` total (including deleted files waiting for `purge`) and `account_file_bytes` active. Both measure padded file size excluding the 16-byte AEAD tag per part. One file can have up to `file_bytes`, 4 GB in the example. If `purge` logs an account above `account_stored_bytes`, check whether you restored a backup, lowered the limit, or use a file store that skips upload verification (see below). |
| Backup | **Back up the file store together with the database: first the database, then the file store.** So the copy of the file store has each file that the copy of the database names. A backup of the database alone has no files. A file that the file store loses is lost for good when no device has it either. |
| Versioning | Disable bucket versioning. If the file store retains deleted objects as old versions, add a lifecycle rule to expire them after one day so `purge` actually frees space. |

**When the file store loses a file**, a device that misses it makes the server look. The server then names the file to all devices of the account, up to 100 at a time, and [a device that still has it sends it again](files.md#when-the-server-has-lost-a-file) by itself. A file store that does not answer changes nothing.

**Multi-tenant servers need a file store that enforces upload preconditions.** Presigned upload URLs specify the exact content length, SHA-256 digest, and `If-None-Match` (no overwrite). A file store that ignores these headers lets a user consume more storage than the server counts. Test yours with a few small temporary objects using:

```bash
BELLHOP_ACCESS_KEY=... BELLHOP_SECRET_KEY=... scripts/probe_store.py <endpoint> <region> <bucket>
```

| File store | Wrong length | Wrong digest | Overwrite existing object |
| --- | --- | --- | --- |
| Garage 2.6.0 | Rejected | Rejected | **Accepted.** Garage keeps no old versions so space is bounded, but a device with two presigned URLs for the same part can [overwrite a finished file](../THREAT_MODEL.md#a-device-that-was-removed) within the link lifetime (1 day). |
| AWS S3, Cloudflare R2, Hetzner | Untested | Untested | Untested |

### When a file is deleted

Devices cannot delete parts directly. They simply write a record that no longer names the file, and `purge` handles cleanup:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  u("Upload that nobody finished"):::plain -->|"upload_days, and a day<br/>after its last link"| x("purge deletes it"):::plain
  u -->|"all its parts<br/>are there"| f
  h("A record names it"):::plain -->|"the last record<br/>lets go"| f("No record names it"):::plain
  f -->|"a record names it again"| h
  f -->|"file_keep_days"| x
  a("Its account was deleted"):::plain -->|"at the next purge"| x
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Scenario | Behavior |
| --- | --- |
| After a restore | `purge` retains parts missing from the database for `file_keep_days` (except those belonging to accounts listed in the removal log), giving devices time to reference their files again. New uploads keep their normal `upload_days`. Requires running `restored` (or [automatic restore detection](#after-a-restore)) and a backup no older than `file_keep_days`. |
| Unindexed parts | Parts created after the backup expire once they reach `file_keep_days`. |
| Interrupted `purge` | The next run resumes after at least one hour. |

## The log

`serve` writes structured logs to stdout (`docker compose logs server` or `journalctl -u bellhop-server`). Here is account creation, one write, and one bad request with `log_clients = true`:

```text
2026-12-25T21:32:14.902113Z  INFO bellhop-server 0.3.0 protocol="v1alpha1" files=false client_address="X-Forwarded-For" log_clients=true
2026-12-25T21:32:14.902177Z  INFO listening on 127.0.0.1:2355
2026-12-25T21:32:16.016873Z  INFO an account was made account="0VTpt9UU"
2026-12-25T21:32:16.076566Z  INFO method="POST" call="accounts" status=200 microseconds=89032 bytes_in=323 bytes_out=66 address=203.0.113.7
2026-12-25T21:32:16.129961Z  INFO method="POST" call="records" status=200 microseconds=20993 bytes_in=348 bytes_out=86 records=1 account="0VTpt9UU" address=203.0.113.7
2026-12-25T21:32:16.211895Z  INFO call="devices" status=400 refusal="wrong_method" microseconds=429 bytes_in=13 bytes_out=23 account="0VTpt9UU" address=203.0.113.7
```

| Field | Meaning |
| --- | --- |
| `method`, `call` | HTTP method and first path segment after the protocol name (as in `/api/v1alpha1/records`, e.g., `records` for writes, `changes` for pulls). Unknown paths are omitted. |
| `status`, `refusal` | HTTP status code and error name (present for non-200 responses). For `400`, distinguishes `device_too_old` / `server_too_old` when [protocol names mismatch](releasing.md#when-the-names-do-not-match), `no_such_call`, `wrong_method`, and `bad_request`. An app with Bellhop 0.2 usually shows up as `no_such_call`, because its paths name no protocol. |
| `microseconds` | Server processing time after receiving the full request body (excludes slow clients; includes database time). |
| `bytes_in`, `bytes_out` | Request and response body sizes. `bytes_in` is omitted when a request exceeds the body limit. |
| `records` | Number of records uploaded (`records`) or returned (`changes`). |
| `account` | First 8 characters of the account ID (full ID appears in the [removal log](#when-the-disk-fills-up) once membership or keys change). Logged only when `log_clients = true` and the device is authenticated. |
| `address` | Client IP as [parsed by the server](#requests-from-strangers) (IPv6 truncated to `/56`). Logged only when `log_clients = true`. |

**Event lines omit `call`:** `an account was made`, `an account was deleted`, `a device was added`, `a device was removed`, `the recovery words were used`, `an account got new recovery words`. The associated request line follows immediately. `ERROR` lines explain internal failures when devices receive `unavailable`. Detected restores are [logged too](#after-a-restore). `/health` is never logged.

With `log_clients = false` (the example default), client identities are omitted. See [the threat model](../THREAT_MODEL.md#what-the-server-sees) for details.

## When the disk fills up

No single account can fill a disk alone, but many together can. **The server does not emit disk warnings**; monitor these metrics externally. Leave headroom for `purge`, which writes a compacted copy of the removal log before replacing it:

| Metric | Expected state | If growing rapidly |
| --- | --- | --- |
| Removal log size | One line for each change of the devices or keys, and a second short one when it removes a device. After `purge`, only each account's latest line is large. | Identify the account below. |
| `pairings` table row count | After `purge`, recent pairings plus one per new device that has not signed in yet. | Schedule `purge` more frequently. |
| Free disk space (DB & log) | Healthy headroom. | Act before the log disk fills up; once full, the next membership change blocks all account requests. |

List the top ten accounts by bytes in the removal log (largest last):

```bash
jq -r '[.account // .epoch.account // .asked.account, (tostring | length) + 1] | @tsv' removals |
  awk '{ bytes[$1] += $2; lines[$1]++ } END { for (id in bytes) printf "%.0f %d %s\n", bytes[id], lines[id], id }' |
  sort -n | tail
```

**The largest account is not necessarily the culprit:** an old, legitimate account can accumulate many lines. Re-run the command a few minutes later to see which account is actively growing, or inspect only the last 100 lines with `tail -n 100 removals | jq ...` (omitting the filename after `jq`).

Mitigations:

- Delete the offending account using the ID printed above (safe while `serve` is running):

  ```bash
  bellhop-server --config <file> delete-account <id>
  ```

  This deletes its server-side records, revokes all its devices, and persists across [restores with the removal log](#after-a-restore). Devices keep their local data; creating a new account requires a fresh invite. Run this before the log disk is completely full, because deletion appends a line to the log. The next `purge` removes the account's large entries.
- Lower `account_changes_per_day` and `account_requests_per_minute` (these limits apply per server instance).
- As a last resort, lower `batch_bytes` and `record_bytes`. Check [interdependent limits](#limits) first; devices with queued batches above the new limit cannot sync until you raise it again.
- Stop the server and move the removal log to a larger volume. Never delete or truncate it by hand: a single line may be what keeps a removed device out after a restore.

Run `bellhop-server --help` to list all subcommands. See [`THREAT_MODEL.md`](../THREAT_MODEL.md) for what the server and operator can observe.
