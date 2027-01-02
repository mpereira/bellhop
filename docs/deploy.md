# Deploy the server

Deploy Bellhop on a production Linux server. To try it locally first, follow [the local quickstart](quickstart.md#run-a-server).

| | [With Docker](#with-docker) | [Without Docker](#without-docker) |
| --- | --- | --- |
| Best when | The host is dedicated to Bellhop | You already run nginx or use a managed Postgres database |
| Requirements | Docker with Compose and a user in the `docker` group | nginx, certbot (`certbot` and `python3-certbot-nginx` on Debian/Ubuntu), and Postgres 18 |
| Flood protection | Per-IP request limits in Bellhop ([shared for IPv6](server.md#requests-from-strangers)), no proxy connection cap | nginx enforces per-IP connection limits |
| Shared requirements | A domain pointing to the server (e.g., `sync.example.com`) with ports 80 and 443 open | Same |

Replace `sync.example.com` with your own domain throughout.

**Architecture selection:** the commands use `uname -m` to pick the matching archive: `x86_64` (Intel/AMD) or `aarch64` (64-bit ARM). Other architectures are not prebuilt.

## With Docker

### 1. Get the files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-get-dark.svg">
  <img src="deploy-get-light.svg" alt="Download the release archive from GitHub. It unpacks to the bellhop folder: .env holds your domain and version, bellhop.toml holds settings, and secrets.toml starts empty.">
</picture>

```bash
version=0.3.1
file=bellhop-server-$version-linux-$(uname -m)
curl -fLO https://github.com/mpereira/bellhop/releases/download/v$version/$file.tar.gz
tar -xzf $file.tar.gz
mv $file/docker bellhop
cd bellhop
```

The `bellhop` directory contains your configuration and an empty `secrets.toml`. Stay in it for the remaining steps. To verify the archive's build attestation before extracting, use [the commands in the releasing guide](releasing.md#install-the-server).

### 2. Set your address

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-name-dark.svg">
  <img src="deploy-name-light.svg" alt="A phone connects to sync.example.com. DNS routes it to your server, and .env declares the same domain.">
</picture>

In `.env`:

```ini
DOMAIN=sync.example.com
```

### 3. Start it

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-docker-dark.svg">
  <img src="deploy-docker-light.svg" alt="Docker Compose runs five services. Devices connect over HTTPS to the Caddy proxy, backed by bellhop-server and Postgres. Daily jobs run purge and database backups.">
</picture>

```bash
docker compose up -d
curl -I https://sync.example.com/health
```

A healthy server responds with HTTP 200:

```text
HTTP/2 200
```

Issuing the first TLS certificate can take up to a minute. If it does not appear, inspect `docker compose logs web`. Docker restarts the stack automatically on reboot.

### 4. Invite a user

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-invite-dark.svg">
  <img src="deploy-invite-light.svg" alt="The server prints a single-use invite code. Send it to a user, who enters it with your server URL to create an account.">
</picture>

```bash
docker compose run --rm server invite
```

It prints a single-use invite code to send to the user:

```text
EXAMPLE-INVITE
```

The user enters that code along with `https://sync.example.com` in your app.

### 5. Allow images and files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-files-dark.svg">
  <img src="deploy-files-light.svg" alt="The server holds the file store credentials and signs presigned URLs. Devices upload encrypted file parts directly to the file store.">
</picture>

Skip this step unless your app syncs files. You need an [S3-compatible file store](server.md#files) (local or third-party). At the bottom of `bellhop.toml`, uncomment `[files]` and the key lines below it, then fill in these five fields:

```toml
# bellhop.toml
endpoint = "https://s3.eu-central-1.amazonaws.com"
region = "eu-central-1"
bucket = "my-bellhop-files"
access_key = "EXAMPLE-KEY"
secret_key = "${secret:store}"
```

Place the secret key in `secrets.toml`:

```toml
# secrets.toml
store = "EXAMPLE-SECRET"
```

Anyone with this key can read, overwrite, or delete bucket contents, so restrict file permissions to the container user (`2355`):

```bash
sudo chown 2355 secrets.toml
sudo chmod 400 secrets.toml
docker compose up -d --force-recreate server purge
```

### Update

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-update-dark.svg">
  <img src="deploy-update-light.svg" alt="Five steps: back up Postgres, stop the old server, install the new binary, run migrate, and start the new server.">
</picture>

Check [`CHANGELOG.md`](../CHANGELOG.md) first: entries marked **Breaking** may require new keys in `bellhop.toml` or an updated `docker-compose.yml` (shipped in the release archive's `docker/` folder).

**From 0.2 to 0.3, every user sets up sync again.** Let each device download the files that it lacks before the update, because no app can reach the old accounts and their files afterwards. Update the server and the apps together, and give each user a new invite.

Back up your configuration before upgrading:

```bash
mkdir -p last-version
sudo cp --archive .env *.toml *.yml last-version/
```

**After the backup, add the new keys to the config**, so that a rollback finds the old one. From 0.2 to 0.3, that is `refused_request_bytes = 20_000_000`, above `[files]`.

Update `VERSION` in `.env` (for example, `0.3.1`):

```ini
VERSION=0.3.1
```

```bash
umask 077
docker compose exec -T database pg_dump --format custom bellhop > unfinished.dump &&
  mv unfinished.dump last-version/bellhop.dump &&
  docker compose pull &&
  docker compose run --rm --no-deps server validate-config &&
  docker compose down &&
  docker compose up -d
```

The final command runs `migrate` automatically before starting `bellhop-server`.

To roll back, restore `sudo cp --archive last-version/{.env,*.toml,*.yml} .` and [restore](#restore-a-backup) `last-version/bellhop.dump` in place of a file from `backups/`.

### Restore a backup

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-restore-dark.svg">
  <img src="deploy-restore-light.svg" alt="Yesterday's backup still lists a phone removed today. The restored command reads the separate removal log to keep it removed before the server starts.">
</picture>

The backup must be no older than `file_keep_days` (30 days in the example config); [restoring an older backup can lose files](../THREAT_MODEL.md#it-can-lose-a-file). Run `sudo ls backups` to list available dumps and substitute your filename below. If the original host is lost, [read the next section first](#on-a-new-computer).

```bash
docker compose stop server purge backup &&
  docker compose exec -T database dropdb --if-exists fresh &&
  docker compose exec -T database createdb fresh &&
  sudo cat backups/2026-12-24-0300.dump |
  docker compose exec -T database pg_restore --exit-on-error --dbname fresh &&
  docker compose exec -T database psql postgres --single-transaction \
    --command 'ALTER DATABASE bellhop RENAME TO before_restore' \
    --command 'ALTER DATABASE fresh RENAME TO bellhop' &&
  docker compose run --rm server restored &&
  docker compose up -d
```

`restored` reconciles the database with the removal log and must run before `serve` starts. Confirm it prints:

```text
the database has a new generation
```

See [After a restore](server.md#after-a-restore) for what devices observe. The previous database remains as `before_restore`; drop it once you verify everything works (the next restore will fail if it still exists):

```bash
docker compose exec -T database dropdb before_restore
```

### On a new computer

Follow steps 1 and 2 using copies of `.env`, `bellhop.toml`, `secrets.toml`, and your backup. Start only `server` (do not start `purge` yet, or it will delete files missing from the empty database):

```bash
docker compose up -d server
```

Then run [Restore a backup](#restore-a-backup), replacing `server restored` with `server restored --removal-log-lost` because the original removal log is gone. Afterward, each user [recovers with recovery words on one device and pairs the others again](server.md#after-a-restore), and you must never restore a backup older than this point.

## Without Docker

### 1. Install the program

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-install-dark.svg">
  <img src="deploy-install-light.svg" alt="Download the release archive from GitHub. Install bellhop-server to /usr/local/bin; the remaining files configure systemd and nginx.">
</picture>

```bash
version=0.3.1
file=bellhop-server-$version-linux-$(uname -m)
curl -fLO https://github.com/mpereira/bellhop/releases/download/v$version/$file.tar.gz
tar -xzf $file.tar.gz
cd $file
sudo install bellhop-server /usr/local/bin/
```

Stay in this directory for the remaining steps. To verify the archive's build attestation before extracting, use [the commands in the releasing guide](releasing.md#install-the-server).

### 2. Write the config

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-config-dark.svg">
  <img src="deploy-config-light.svg" alt="/etc/bellhop.toml holds settings and secret placeholders, safe to share. /etc/bellhop-secrets.toml holds credentials, readable only by root and bellhop.">
</picture>

```bash
sudo useradd --system bellhop
sudo install -m 644 bellhop.example.toml /etc/bellhop.toml
sudo install -m 640 -g bellhop /dev/null /etc/bellhop-secrets.toml
```

Update these two lines in `/etc/bellhop.toml`:

```toml
# /etc/bellhop.toml
secrets_file = "/etc/bellhop-secrets.toml"
database_url = "${secret:database_url}"
```

Create an empty Postgres 18 database named `bellhop` owned by a `bellhop` role (and allow your host IP if using a managed provider). Put the full connection string in `/etc/bellhop-secrets.toml`:

```toml
# /etc/bellhop-secrets.toml
database_url = "postgres://bellhop:EXAMPLE-PASSWORD@database.example.com/bellhop?sslmode=verify-full"
```

| Issue / detail | What to do |
| --- | --- |
| Provider offers two URLs | Use the direct connection, not the pooler. Poolers break the advisory lock `purge` relies on. |
| `verify-full` | Verifies the database TLS certificate. Append `&sslrootcert=/etc/that-file.pem` if your provider uses a custom CA. |
| `/`, `?`, `#`, or `%` in password | Percent-encode them as `%2F`, `%3F`, `%23`, or `%25`. |
| `the variable PGHOST is set` | Bellhop refuses to start when Postgres env vars could redirect it. Unset them in the service environment. |
| `.pgpass` files | Not needed; ignored unless the URL omits a password. |

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml validate-config
```

```text
the config is valid
```

### 3. Start it

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-service-dark.svg">
  <img src="deploy-service-light.svg" alt="systemd keeps bellhop-server running across reboots and schedules purge daily. Both connect to Postgres.">
</picture>

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml migrate
sudo cp linux/*.service linux/*.timer /etc/systemd/system/
sudo systemctl enable --now bellhop-server bellhop-purge.timer
curl -I --retry 5 --retry-connrefused http://127.0.0.1:2355/health
```

```text
HTTP/1.1 200 OK
```

If it fails to start, inspect `journalctl -u bellhop-server`.

### 4. Put nginx in front

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-nginx-dark.svg">
  <img src="deploy-nginx-light.svg" alt="Devices connect to nginx over HTTPS using a certbot certificate. nginx proxies requests to bellhop-server on localhost.">
</picture>

Set your domain in `linux/nginx.conf`:

```nginx
server_name sync.example.com;
```

```bash
sudo cp linux/nginx.conf /etc/nginx/conf.d/bellhop.conf
sudo nginx -t
sudo systemctl reload nginx
sudo certbot --nginx -d sync.example.com
curl -I https://sync.example.com/health
```

```text
HTTP/1.1 200 OK
```

### 5. Invite a user

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-invite-dark.svg">
  <img src="deploy-invite-light.svg" alt="The server prints a single-use invite code. Send it to a user, who enters it with your server URL to create an account.">
</picture>

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml invite
```

It prints a single-use invite code to send to the user:

```text
EXAMPLE-INVITE
```

The user enters that code along with `https://sync.example.com` in your app.

### 6. Allow images and files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-files-dark.svg">
  <img src="deploy-files-light.svg" alt="The server holds the file store credentials and signs presigned URLs. Devices upload encrypted file parts directly to the file store.">
</picture>

Skip this step unless your app syncs files. You need an [S3-compatible file store](server.md#files) (local or third-party). At the bottom of `/etc/bellhop.toml`, uncomment `[files]` and the key lines below it, then fill in these five fields:

```toml
# /etc/bellhop.toml
endpoint = "https://s3.eu-central-1.amazonaws.com"
region = "eu-central-1"
bucket = "my-bellhop-files"
access_key = "EXAMPLE-KEY"
secret_key = "${secret:store}"
```

```toml
# /etc/bellhop-secrets.toml
store = "EXAMPLE-SECRET"
```

Anyone with that secret can read, overwrite, or delete bucket contents.

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml validate-config &&
  sudo systemctl restart bellhop-server
```

### Update

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-update-dark.svg">
  <img src="deploy-update-light.svg" alt="Five steps: back up Postgres, stop the old server, install the new binary, run migrate, and start the new server.">
</picture>

Check [`CHANGELOG.md`](../CHANGELOG.md) first: entries marked **Breaking** may require new keys in `/etc/bellhop.toml`.

**From 0.2 to 0.3, every user sets up sync again.** Let each device download the files that it lacks before the update, because no app can reach the old accounts and their files afterwards. Update the server and the apps together, and give each user a new invite.

Back up your configuration and database (using your provider or `pg_dump` 18+):

```bash
sudo install -d /etc/bellhop-last-version
sudo cp --archive /etc/bellhop*.toml /etc/bellhop-last-version/
umask 077
pg_dump --host database.example.com --username bellhop --format custom bellhop > unfinished.dump &&
  mv unfinished.dump bellhop.dump
```

**After the backup, add the new keys to the config**, so that a rollback finds the old one. From 0.2 to 0.3, that is `refused_request_bytes = 20_000_000`, above `[files]`.

Install the new version (for example, `0.3.1`):

```bash
version=0.3.1
file=bellhop-server-$version-linux-$(uname -m)
curl -fLO https://github.com/mpereira/bellhop/releases/download/v$version/$file.tar.gz &&
  tar -xzf $file.tar.gz &&
  sudo install $file/bellhop-server /usr/local/bin/bellhop-server.new &&
  sudo -u bellhop bellhop-server.new --config /etc/bellhop.toml validate-config &&
  sudo systemctl stop bellhop-server bellhop-purge.timer bellhop-purge &&
  sudo mv /usr/local/bin/bellhop-server.new /usr/local/bin/bellhop-server &&
  sudo cp $file/linux/*.service $file/linux/*.timer /etc/systemd/system/ &&
  sudo systemctl daemon-reload &&
  sudo -u bellhop bellhop-server --config /etc/bellhop.toml migrate &&
  sudo systemctl start bellhop-server bellhop-purge.timer
```

To roll back, restore `sudo cp --archive /etc/bellhop-last-version/*.toml /etc/`, re-run the block above with the old version stopping right after `daemon-reload` (drop the trailing `&&`), then [restore](#restore-a-backup-1) `bellhop.dump`.

### Restore a backup

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-restore-dark.svg">
  <img src="deploy-restore-light.svg" alt="Yesterday's backup still lists a phone removed today. The restored command reads the separate removal log to keep it removed before the server starts.">
</picture>

The backup must be no older than `file_keep_days` (30 days in the example config); [restoring an older backup can lose files](../THREAT_MODEL.md#it-can-lose-a-file). If the original host is lost, [read the next section first](#on-a-new-computer-1).

**1.** Stop the server and timer:

```bash
sudo systemctl stop bellhop-server bellhop-purge.timer bellhop-purge
```

**2.** Create a new empty database owned by `bellhop` (here named `fresh`) and restore the dump into it:

```bash
pg_restore --exit-on-error --host database.example.com --username bellhop --dbname fresh bellhop.dump
```

**3.** Point `/etc/bellhop-secrets.toml` to the new database (the old one stays intact until you drop it):

```toml
# /etc/bellhop-secrets.toml
database_url = "postgres://bellhop:EXAMPLE-PASSWORD@database.example.com/fresh?sslmode=verify-full"
```

**4.** Reconcile the database with the removal log using `restored`:

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml migrate &&
  sudo -u bellhop bellhop-server --config /etc/bellhop.toml restored
```

**5.** Start the server only after confirming this output:

```text
the database has a new generation
```

```bash
sudo systemctl start bellhop-server bellhop-purge.timer
```

See [After a restore](server.md#after-a-restore) for what devices observe.

### On a new computer

Follow steps 1 and 2 using copies of `/etc/bellhop.toml` and `/etc/bellhop-secrets.toml`, then create an empty removal log:

```bash
sudo install -d -o bellhop -m 700 /var/lib/bellhop
sudo install -o bellhop -m 600 /dev/null /var/lib/bellhop/removals
```

If the database was also lost, follow parts 2 through 4 of [Restore a backup](#restore-a-backup-1) using `restored --removal-log-lost` instead of `restored`. Afterward, each user [recovers with recovery words on one device and pairs the others again](server.md#after-a-restore).

Then continue with steps 3 and 4. Do not start `bellhop-server` or `purge` before restoring, or `purge` will delete files missing from the empty database. Take a fresh backup immediately and never restore an older one, since the new log lacks prior revocations.

## Daily operations

| Task | With Docker | Without Docker |
| --- | --- | --- |
| `purge` (cleanup & compaction) | Automatic | Automatic (`systemctl list-timers`) |
| TLS certificate renewal | Automatic | Automatic via certbot |
| Database backups | Stored in `backups/` (4 weeks) | Managed provider or `pg_dump` |
| Off-host backup copies | Your responsibility | Your responsibility |

Nothing alerts you if a backup fails or a disk fills up; configure your own monitoring.

**Not included in database backups:**

| Asset | If lost |
| --- | --- |
| Removal log (`/var/lib/bellhop` or the `removals` volume) | After a restore, each user must [recover with recovery words on one device and pair the others again](server.md#after-a-restore). Do not restore an older log copy: it would re-admit devices removed since. |
| Files in the file store | Lost from the server. When a device misses one, a device that still has it sends it again by itself. A file that no device has is lost. |
| Config and secrets files | Keep separate encrypted backups or regenerate them. |

## Secrets

Keeping secrets in a separate file lets you commit or share `bellhop.toml` (which holds only placeholders like `"${secret:store}"`). If a config or secrets file has an error, the server reports the location without printing secret values.

| Secret | With Docker | Without Docker |
| --- | --- | --- |
| Database password | None (Postgres has no network, and the other services reach it over a socket) | `/etc/bellhop-secrets.toml` |
| File store `secret_key` | `secrets.toml` | `/etc/bellhop-secrets.toml` |
| File owner / permissions | UID `2355`, root (`0400`) | Group `bellhop`, root (`0640`) |

A copy of the database or removal log reveals [sync metadata](../THREAT_MODEL.md#what-the-server-sees) but no contents or keys. Protect both accordingly.

See [Running a server](server.md) for CLI commands, sizing limits, the file store, and disk-pressure procedures.
