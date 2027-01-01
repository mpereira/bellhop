# Local quickstart

Try Bellhop end to end on your machine in about five minutes.

## Run a server

This walkthrough starts the released Docker image locally (no build required), then uses the example CLI to simulate a laptop and a phone syncing two folders. From step 3 onward you need Rust 1.100+ and a clone of this repository.

The invite codes, pairing codes, and recovery words below are examples; use the values printed in your terminal. `…` marks omitted lines.

### 1. Start the server

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="run-server-dark.svg">
  <img src="run-server-light.svg" alt="Docker starts bellhop-server and Postgres locally using bellhop.toml. The server listens on port 2355.">
</picture>

```bash
mkdir bellhop-try
cd bellhop-try
curl -fLO https://github.com/mpereira/bellhop/raw/v0.3.0/deploy/try/docker-compose.yml
curl -fLO https://github.com/mpereira/bellhop/raw/v0.3.0/deploy/try/bellhop.toml
docker compose up -d
docker compose logs server
```

Wait until the server logs show it is listening (re-run the last command if output is empty):

```text
server-1  | 2026-12-25T12:14:48.907391Z  INFO bellhop-server 0.3.0 protocol="v1alpha1" files=false client_address="connection" log_clients=false
server-1  | 2026-12-25T12:14:48.907468Z  INFO listening on 0.0.0.0:2355
```

If startup fails, check `docker compose logs migrate`. If it reports `Permission denied`, run `chmod 644 bellhop.toml` and `docker compose up -d`.

[`docker-compose.yml`](../deploy/try/docker-compose.yml) wires up the server image and Postgres. You do not need to edit `bellhop.toml` to try it locally.

<details>
<summary>Full <code>bellhop.toml</code> (no hidden defaults)</summary>

```toml
listen = "0.0.0.0:2355"
database_url = "postgres://bellhop:bellhop@database/bellhop"
database_connections = 10
removal_log = "/var/lib/bellhop/removals"
batch_writes = 100
batch_bytes = 4_000_000
record_bytes = 2_000_000
refused_request_bytes = 20_000_000
page_rows = 500
page_bytes = 8_000_000
account_records = 100_000
account_bytes = 1_000_000_000
account_devices = 20
account_requests_per_minute = 600
account_changes_per_day = 50
anonymous_requests_per_minute = 6_000
address_requests_per_minute = 600
client_address = "connection"
log_clients = false
pairing_seconds = 300
invite_days = 7
```

</details>

Bellhop has no hidden configuration defaults: if a key is missing, the server refuses to start and names it. For production, start from [the deploy guide](deploy.md) (with [separate secrets](deploy.md#secrets) and [limit tuning](server.md#limits)), and see [`bellhop.example.toml`](../crates/bellhop-server/bellhop.example.toml) for inline explanations.

### 2. Invite a user

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="deploy-invite-dark.svg">
  <img src="deploy-invite-light.svg" alt="The server prints a single-use invite code. Send it to a user, who enters it with your server URL to create an account.">
</picture>

```bash
docker compose run --rm server invite
```

It prints a single-use invite code:

```text
EXAMPLE-INVITE
```

| Role | What they do |
| --- | --- |
| **Operator** | Runs `invite` once per new user and sends them the code and server URL. Invites expire after `invite_days`. |
| **User** | Enters the code and server URL in your app (your app can hardcode the URL if it uses one server). Additional devices do not need an invite because they [pair with an existing device](how-it-works.md#add-a-device). |
| **Your app** | Shows the 24 recovery words of `Bellhop::prepare_first_recovery_words` for your user to write down, and asks for three of them back. Then it calls `Bellhop::create_account` with the URL, the invite, and those three. |

For self-serve sign-ups, your backend should run `bellhop-server invite` on the host and forward the generated code. There is intentionally no public HTTP endpoint for creating invites.

### 3. Create an account

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="run-account-dark.svg">
  <img src="run-account-light.svg" alt="Folder one submits the invite code to create an account, generates the account key, and prints 24 recovery words.">
</picture>

Now act as the user. Clone Bellhop next to `bellhop-try` and create an account inside folder `one`. The first `cargo run` takes a minute or two to compile:

```bash
cd ..
git clone --branch v0.3.0 https://github.com/mpereira/bellhop
cd bellhop
mkdir one two
cargo run -p bellhop-sync --example folder -- create one http://localhost:2355 EXAMPLE-INVITE
```

It prints the recovery words and a short code for the paper, and asks for three of the words back:

```text
Write these words down:

river candle window … orbit

This is paper K7M. Write that on it too.
Type word 3:
Type word 12:
Type word 20:
```

Type each one, and press Enter. Then the account is there.

### 4. Add the second device

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="run-pair-dark.svg">
  <img src="run-pair-light.svg" alt="Both folders show the digits 482913. Confirm with y, and folder one sends the encrypted account key to folder two via the server.">
</picture>

```bash
cargo run -p bellhop-sync --example folder -- pair one
```

It prints a command for the second device and waits:

```text
Run this in a second terminal. If two is a device already, name another folder:

cargo run -p bellhop-sync --example folder -- join two EXAMPLE-CODE
```

Run your printed command in a second terminal inside `bellhop`. The **second** terminal displays a six-digit verification code:

```text
Answer y on the other side if it shows 482913
```

The **first** terminal prompts you to confirm. Enter `y` only if the digits match:

```text
"two" shows 482913? [y/N]
```

### 5. Sync a note

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="run-sync-dark.svg">
  <img src="run-sync-light.svg" alt="Folder one uploads note.txt containing hello. The server stores opaque ciphertext. Folder two downloads and decrypts the note.">
</picture>

```bash
echo hello > one/note.txt
cargo run -p bellhop-sync --example folder -- sync one
cargo run -p bellhop-sync --example folder -- sync two
cat two/note.txt
```

Each sync prints a summary report, and `cat` displays the decrypted note:

```text
SyncReport {
    uploaded: 1,
    …
}
SyncReport {
    uploaded: 0,
    applied: 1,
    …
}
hello
```

### Next steps

- **Lost-device flows:** the example includes [a command for every lifecycle step](../crates/bellhop-sync/examples/folder.rs): listing devices, removing one, replacing recovery words, recovering an account, and turning sync off.
- **Reset the walkthrough:** delete `one` and `two`, recreate them, and generate a fresh invite in `bellhop-try`. Run `docker compose down --volumes` there to wipe the server and database.
- **Try file syncing:** the quickstart server has no file store configured. Remove it as above, then run `docker compose up -d` inside the `bellhop` repo to build from source with a local Garage file store. Recreate your folders and invite, then drop an image into `one`.

## Where to go next

- **Integrate with your app:** follow [the app guide](app.md) and [the files guide](files.md).
- **Deploy to production:** follow [Deploy the server](deploy.md) for HTTPS and backups, and [Running a server](server.md) for limits, file store details, and restores.
- **Understand the codebase:** read [`ARCHITECTURE.md`](../ARCHITECTURE.md) and [How Bellhop works](how-it-works.md).
