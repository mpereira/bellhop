# Deploy the server

For a server that stays, on a Linux computer that is always on. To try Bellhop on your own computer first, see the [readme](../README.md#run-a-server).

| | [With Docker](#with-docker) | [Without Docker](#without-docker) |
| --- | --- | --- |
| Choose it | When the computer is only for Bellhop | When it has nginx already, or the database is elsewhere |
| You need | Docker with Compose, and a user who may run `docker` | nginx, certbot (`certbot` and `python3-certbot-nginx` on Debian and Ubuntu), and a Postgres 18 database |
| When somebody floods the server | The web server there does not limit connections | nginx limits the connections of each network address |
| Both need | An address that leads to the computer, such as `sync.example.com`, and the ports 80 and 443 free and open to the internet | The same |

Use your own address in place of `sync.example.com` everywhere.

**Which download?** The commands pick it with `uname -m`, which prints the processor: `x86_64` is Intel or AMD, and `aarch64` is 64-bit ARM. Others have no download.

> [!NOTE]
> There is no release yet, so `curl` in step 1 finds nothing. Until then, make the download on the server itself. It needs Docker, some gigabytes and a few minutes:
>
> ```sh
> git clone https://github.com/mpereira/bellhop source
> source/scripts/package.sh
> cp source/out/*.tar.gz .
> ```
>
> Then do step 1 without `curl`. That makes version 0.1.0, as in step 1. If your server has no Docker, make it on another computer with the same processor, and copy the file.

## With Docker

### 1. Get the files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-get-dark.svg">
  <img src="deploy-get-light.svg" alt="You download one file from GitHub to your server. It gives the folder bellhop. The file .env has your address and the version, bellhop.toml has the settings, and secrets.toml is empty until you have a secret.">
</picture>

```bash
version=0.1.0
file=bellhop-server-$version-linux-$(uname -m)
curl -fLO https://github.com/mpereira/bellhop/releases/download/v$version/$file.tar.gz
tar -xzf $file.tar.gz
mv $file/docker bellhop
cd bellhop
```

The folder `bellhop` has all settings, and the file for your secrets, which is empty. Stay in it for the other steps. To check who made the download, use [these commands](releasing.md#install-the-server).

### 2. Set your address

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-name-dark.svg">
  <img src="deploy-name-light.svg" alt="A phone asks for sync.example.com. The DNS of your domain leads it to your server, and the file .env there has the same address.">
</picture>

In the file `.env`:

```ini
DOMAIN=sync.example.com
```

### 3. Start it

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-docker-dark.svg">
  <img src="deploy-docker-light.svg" alt="Docker runs five programs. Devices reach only the web server, over HTTPS. Behind it are bellhop-server and Postgres. Once a day, purge deletes what nothing needs, and backup writes a copy of Postgres into the folder backups.">
</picture>

```bash
docker compose up -d
curl -I https://sync.example.com/health
```

The first line says 200 when all of it works:

```text
HTTP/2 200
```

The first certificate can take a minute. If it does not come, `docker compose logs web` says why. From now on, Docker starts the server with the computer.

### 4. Invite a user

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-invite-dark.svg">
  <img src="deploy-invite-light.svg" alt="The server prints an invite. You send it to one person, who types it into the app together with the address of your server. That makes one account.">
</picture>

```bash
docker compose run --rm server invite
```

It prints an invite, which is good for one account. You send it to the user:

```text
EXAMPLE-INVITE
```

The user's app asks for it, and for the address `https://sync.example.com`.

### 5. Allow images and files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-files-dark.svg">
  <img src="deploy-files-light.svg" alt="The server has the key of the store and signs links with it. A device gets a link from the server and sends the encrypted image straight to the store.">
</picture>

Only when your app sends files. You need a [store](server.md#files), which can be at another company. At the end of `bellhop.toml`, take away the `# ` in front of `[files]`, and in front of each line below it that has a `=`. Then fill in these five:

```toml
# bellhop.toml
endpoint = "https://s3.eu-central-1.amazonaws.com"
region = "eu-central-1"
bucket = "my-bellhop-files"
access_key = "EXAMPLE-KEY"
secret_key = "${secret:store}"
```

The secret itself goes into the other file:

```toml
# secrets.toml
store = "EXAMPLE-SECRET"
```

Whoever has it can read, change and delete what is in the store. So only the server may read the file. In Docker, it runs as the user with the number 2355:

```bash
sudo chown 2355 secrets.toml
sudo chmod 400 secrets.toml
docker compose up -d --force-recreate server purge
```

### Update

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-update-dark.svg">
  <img src="deploy-update-light.svg" alt="Five steps. Make a backup of the database, stop the old version, install the new one, bring the database to the new version with migrate, and start the new version.">
</picture>

Read the [changes](../CHANGELOG.md) first: a line with **Breaking** can ask for a new value in `bellhop.toml`, or for the new `docker-compose.yml`, which is in the folder `docker` of the new download.

Keep a copy of the settings before you change them:

```bash
mkdir -p last-version
sudo cp --archive .env *.toml *.yml last-version/
```

Set the new version in `.env`:

```ini
VERSION=0.2.0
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

The last command also runs `migrate`, which brings the database to the new version, before the server starts.

If the new version does not work, bring the settings back with `sudo cp --archive last-version/{.env,*.toml,*.yml} .`, and [restore](#restore-a-backup) `last-version/bellhop.dump` in place of a file in `backups`.

### Restore a backup

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-restore-dark.svg">
  <img src="deploy-restore-light.svg" alt="The backup is from yesterday, so a phone that you removed today is in it again. The command restored reads the removal log, which is not in the backup, and keeps that phone out. Then the server starts.">
</picture>

A backup may be no older than `file_keep_days` in your config, which is 30 days in the example. [An older one can lose files](../THREAT_MODEL.md#it-can-also-lose-a-file). `sudo ls backups` shows what there is: put the name of yours in. When the old computer is gone, [read this first](#on-a-new-computer).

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

`restored` is a command of the server. It reads the removal log, and must run before the server starts. It prints:

```text
the database has a new generation
```

[After a restore](server.md#after-a-restore) says what devices notice. The database that you had is still there, as `before_restore`. Delete it when all is well, because the next restore stops while it is there:

```bash
docker compose exec -T database dropdb before_restore
```

### On a new computer

Do the steps 1 and 2, with copies of `.env`, `bellhop.toml`, `secrets.toml` and the backup. Then start only the server. `purge` must not run yet, because it deletes files that the empty database does not know:

```bash
docker compose up -d server
```

Then [restore the backup](#restore-a-backup), but write `restored --removal-log-lost` in place of `restored`, because the removal log was on the old computer. All devices have to [join again](server.md#after-a-restore) after that, and you can never use an older backup.

## Without Docker

### 1. Install the program

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-install-dark.svg">
  <img src="deploy-install-light.svg" alt="You download one file from GitHub to your server. The program in it goes to /usr/local/bin. The rest are settings for the next steps.">
</picture>

```bash
version=0.1.0
file=bellhop-server-$version-linux-$(uname -m)
curl -fLO https://github.com/mpereira/bellhop/releases/download/v$version/$file.tar.gz
tar -xzf $file.tar.gz
cd $file
sudo install bellhop-server /usr/local/bin/
```

Stay in this folder for the other steps. To check who made the download, use [these commands](releasing.md#install-the-server).

### 2. Write the config

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-config-dark.svg">
  <img src="deploy-config-light.svg" alt="The file /etc/bellhop.toml has the settings, and only the name of the secret, so you can show it to anybody. The file /etc/bellhop-secrets.toml has the secret, which is the address of the database with its password. Only root and the server can read it.">
</picture>

```bash
sudo useradd --system bellhop
sudo install -m 644 bellhop.example.toml /etc/bellhop.toml
sudo install -m 640 -g bellhop /dev/null /etc/bellhop-secrets.toml
```

The first file has the settings, and the second one the secrets, which only root and the server may read. Set these two lines in the first one:

```toml
# /etc/bellhop.toml
secrets_file = "/etc/bellhop-secrets.toml"
database_url = "${secret:database_url}"
```

Make an empty database called `bellhop`, and a user `bellhop` that owns it. A provider does that on its website, and may have to let your server's address in. The address of the database, with the password in it, is the secret:

```toml
# /etc/bellhop-secrets.toml
database_url = "postgres://bellhop:EXAMPLE-PASSWORD@database.example.com/bellhop?sslmode=verify-full"
```

| | |
| --- | --- |
| If the provider shows two addresses | One is for a pooler. Use the other one, because a pooler loses the lock that `purge` needs |
| `verify-full` | Checks that it really is your database. If the provider has a certificate of its own, add `&sslrootcert=/etc/that-file.pem` |
| `/`, `?`, `#` or `%` in the password | Write `%2F`, `%3F`, `%23` or `%25` |
| The server says `the variable PGHOST is set` | A variable of Postgres could lead it to another database, so it does not start with one. Some hosting platforms set them by themselves: remove them for this service |
| A `.pgpass` file | You do not need one. It would count only if the address had no password |

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml validate-config
```

```text
the config is valid
```

### 3. Start it

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-service-dark.svg">
  <img src="deploy-service-light.svg" alt="systemd keeps bellhop-server running, also after a restart of the computer, and runs purge once a day. Both use the database, which can be on another computer.">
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

If not, `journalctl -u bellhop-server` says why.

### 4. Put nginx in front

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-nginx-dark.svg">
  <img src="deploy-nginx-light.svg" alt="Devices reach nginx over HTTPS, with a certificate from certbot. nginx passes each request on to bellhop-server, which only this computer can reach.">
</picture>

Set your address in `linux/nginx.conf`:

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
  <img src="deploy-invite-light.svg" alt="The server prints an invite. You send it to one person, who types it into the app together with the address of your server. That makes one account.">
</picture>

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml invite
```

It prints an invite, which is good for one account. You send it to the user:

```text
EXAMPLE-INVITE
```

The user's app asks for it, and for the address `https://sync.example.com`.

### 6. Allow images and files

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-files-dark.svg">
  <img src="deploy-files-light.svg" alt="The server has the key of the store and signs links with it. A device gets a link from the server and sends the encrypted image straight to the store.">
</picture>

Only when your app sends files. You need a [store](server.md#files), which can be at another company. At the end of `/etc/bellhop.toml`, take away the `# ` in front of `[files]`, and in front of each line below it that has a `=`. Then fill in these five:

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

Whoever has that secret can read, change and delete what is in the store.

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml validate-config &&
  sudo systemctl restart bellhop-server
```

### Update

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-update-dark.svg">
  <img src="deploy-update-light.svg" alt="Five steps. Make a backup of the database, stop the old version, install the new one, bring the database to the new version with migrate, and start the new version.">
</picture>

Read the [changes](../CHANGELOG.md) first: a line with **Breaking** can ask for a new value in the config.

Keep a copy of the settings before you change them. Make a backup of the database with your provider, or with `pg_dump` of version 18 or newer. At its end is the name of the database, as in your secrets file:

```bash
sudo install -d /etc/bellhop-last-version
sudo cp --archive /etc/bellhop*.toml /etc/bellhop-last-version/
umask 077
pg_dump --host database.example.com --username bellhop --format custom bellhop > unfinished.dump &&
  mv unfinished.dump bellhop.dump
```

When you have the backup:

```bash
version=0.2.0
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

If the new version does not work, bring the settings back with `sudo cp --archive /etc/bellhop-last-version/*.toml /etc/`. Do the last block again with the old version, but end it after `daemon-reload`, without the `&&` there. Then [restore](#restore-a-backup-1) the backup.

### Restore a backup

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-restore-dark.svg">
  <img src="deploy-restore-light.svg" alt="The backup is from yesterday, so a phone that you removed today is in it again. The command restored reads the removal log, which is not in the backup, and keeps that phone out. Then the server starts.">
</picture>

A backup may be no older than `file_keep_days` in your config, which is 30 days in the example. [An older one can lose files](../THREAT_MODEL.md#it-can-also-lose-a-file). When the old computer is gone, [read this first](#on-a-new-computer-1).

**1.** Stop the server:

```bash
sudo systemctl stop bellhop-server bellhop-purge.timer bellhop-purge
```

**2.** Make a new, empty database that `bellhop` owns, as in step 2. Give it a name that you did not use before, here `fresh`. Put the backup into it, with your provider or with `pg_restore`:

```bash
pg_restore --exit-on-error --host database.example.com --username bellhop --dbname fresh bellhop.dump
```

**3.** Give the server the new database. The old one stays as it is, until you delete it:

```toml
# /etc/bellhop-secrets.toml
database_url = "postgres://bellhop:EXAMPLE-PASSWORD@database.example.com/fresh?sslmode=verify-full"
```

**4.** Tell the server about the restore. `restored` reads the removal log, which knows who was removed since the backup:

```bash
sudo -u bellhop bellhop-server --config /etc/bellhop.toml migrate &&
  sudo -u bellhop bellhop-server --config /etc/bellhop.toml restored
```

**5.** Start the server, but only after it has printed this:

```text
the database has a new generation
```

```bash
sudo systemctl start bellhop-server bellhop-purge.timer
```

[After a restore](server.md#after-a-restore) says what devices notice.

### On a new computer

Do the steps 1 and 2, with copies of `/etc/bellhop.toml` and `/etc/bellhop-secrets.toml`. Make an empty removal log, because the old one is gone:

```bash
sudo install -d -o bellhop -m 700 /var/lib/bellhop
sudo install -o bellhop -m 600 /dev/null /var/lib/bellhop/removals
```

If the database is gone too, do the parts 2 to 4 of [the restore](#restore-a-backup-1) now, and write `restored --removal-log-lost` in place of `restored`. All devices have to [join again](server.md#after-a-restore) after that.

Then do the steps 3 and 4. Do not start anything before: `purge` deletes files that an empty database does not know. Make a new backup at once, and never use an older one, because the new log does not know who was removed before.

## Every day

| | With Docker | Without Docker |
| --- | --- | --- |
| `purge`, which deletes what nothing needs | By itself | By itself. `systemctl list-timers` shows when |
| Renewing the certificate | By itself | By itself, with certbot |
| Backup of the database | In the folder `backups`, for four weeks | From your provider, or with `pg_dump` |
| A copy of the backup on another computer | Yours to do | Yours to do |

Nothing tells you when a backup fails or a disk fills up. Look now and then.

**These are not in that backup:**

| | If it is lost |
| --- | --- |
| The removal log, in `/var/lib/bellhop` or in the volume `removals`. It says which devices were removed | [All devices must join again](server.md#after-a-restore) after a restore. An older copy does not help: it would let devices back in that were removed since |
| The images and files in the store | They are gone from the server. Whoever still has one on a device can add it again |
| The config and the secrets | Write them again, or keep a copy in a safe place |

## Secrets

They are in a file of their own. The config has only their names, such as `"${secret:store}"`, so you can put it into a repository or a bug report. When one of the files is wrong, the server says where, and not what the secret is.

| Secret | With Docker | Without Docker |
| --- | --- | --- |
| Password of the database | There is none. The database has no network, and only the containers of this server reach it | In `/etc/bellhop-secrets.toml` |
| `secret_key` of the store | In `secrets.toml` | In `/etc/bellhop-secrets.toml` |
| Who may read the file | The user 2355, and root | The group `bellhop`, and root |

A copy of the database or of the removal log shows [who syncs and when](../THREAT_MODEL.md), but no note and no file. Protect both all the same.

[Running a server](server.md) has the rest: each command, the limits, the store, and what to do when a disk fills up.
