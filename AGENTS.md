# Bellhop

End-to-end encrypted sync: a client library and a small server. `README.md` says what it is for.

## Rules

- **This repository is public.** Nothing private goes in: no code or name of an app that uses it, no address of a real server, no real data as a test value.
- **No edit is lost without a trace.** When two rules disagree, the one that keeps both copies wins.
- **The server is not trusted.** The client checks everything that it gets from it. A missing row is never a deletion.
- **`unsafe` is forbidden** in the whole workspace.
- **The format is fixed once real data exists.** A change to the envelope, a derivation label or a wire type needs a new format version.
- **No default values in the config** of the server or the library. A missing value is an error that names it.
- **Bellhop stays small.** `scripts/lines.sh` counts the server, the sync loop and the envelope. Above 3,500 lines the design is wrong, and the project stops to think.
- The library blocks and has no async runtime. The server uses `tokio`.

## Tests

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Writing

Plain words and full sentences, in comments, docs and commits. No em dashes. A comment says what must hold and why, not what the next line does. Commit subjects follow `type: summary`, such as `fix: keep an edit that arrives during a restore`.
