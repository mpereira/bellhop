# Bellhop

End-to-end encrypted sync: a client library and a small server. `README.md` says what it is for.

## Rules

- **This repository is public.** Nothing private goes in: no code or name of an app that uses it, no address of a real server, no real data as a test value.
- **No edit is lost without a trace.** When two rules disagree, the one that keeps both copies wins.
- **The server is not trusted.** The client checks everything that it gets from it. A missing row is never a deletion.
- **`unsafe` is forbidden** in the whole workspace.
- **The format is fixed once real data exists.** A change to the envelope, a derivation label or a wire type needs a new format version. `FORMAT.md` describes the format and the vectors in `crates/bellhop-protocol/tests/vectors/` pin it. Change all three together.
- **No default values in the config** of the server or the library. A missing value is an error that names it.
- **Bellhop stays small.** `scripts/lines.sh` counts it, and CI fails above a limit: 4,000 lines for the server, the sync loop and the envelope, and 5,500 for everything that ships. At a limit, stop and think about the design before you raise it. After a change to the code, run `scripts/lines.sh --write`, which puts the numbers into the readme.
- The library blocks and has no async runtime. The server uses `tokio`.
- `rusqlite` keeps the minor version of the apps that use the library, because a program can link SQLite only once.

## Tests

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

- The server's tests need Postgres 18, and are skipped with a message when `TEST_DATABASE_URL` is not set. In CI a missing value is a failure. Each test makes a schema of its own:

  ```bash
  docker run -d --name bellhop-test -e POSTGRES_PASSWORD=bellhop -p 127.0.0.1:55450:5432 postgres:18-alpine
  export TEST_DATABASE_URL=postgres://postgres:bellhop@127.0.0.1:55450/postgres
  ```

- `crates/bellhop-server/tests/conformance.rs` runs against the in-memory server and Postgres. A rule that both must follow is tested there, so that the client's tests stay true for a real server.
- A change to the tables goes in a new file in `migrations/` and in `schema.sql`. A test compares the two.
- `crates/bellhop-sync/tests/interleavings.rs` runs devices in random order from a seed. After a change to the engine, run `scripts/interleavings.sh 2000`. A failure prints its seed, and `BELLHOP_SEED=<seed>` replays it with its story.
- `THREAT_MODEL.md` names the test behind each claim. A change that opens or closes an attack changes the page too.
- `scripts/draw.py` draws the pictures in `docs/`. Change the script and not the pictures. In the comparison, Bellhop gets a full circle only for what a test proves.
- `scripts/safety_rules.py` takes out one safety rule at a time and expects a test to fail. Add a rule there when you add one to the code.
- `crates/bellhop-sync/tests/devices.rs` holds the cases for devices that come and go, and for a server that lies.
- Write the case that a rule is for as a test in `tests/cases.rs` before the code that handles it.

## Writing

Plain words and full sentences, in comments, docs and commits. No em dashes. A comment says what must hold and why, not what the next line does. Commit subjects follow `type: summary`, such as `fix: keep an edit that arrives during a restore`.
