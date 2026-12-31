# bellhop-sync

> **Bellhop is early-stage software; use it at your own risk.** Only one app uses it in production so far, and it has not had an independent security audit. Read the [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) to see what it protects and where it falls short.

End-to-end encrypted sync for a user's own devices through a server that cannot read their data. `bellhop-sync` is the client library you embed in your Rust app; it encrypts each record (such as a note) before it leaves the device.

- **Connect your app:** `SecretStore` abstracts your OS keychain item. `bellhop.kv()` keeps your records, `bellhop.synced_folder()` syncs a folder of files, or you implement `RecordStore` over your own storage.
- **Let the library handle the rest:** sync, conflict preservation, device pairing, key rotation, and recovering an account with 24 recovery words.
- **Run the companion server:** deploy [`bellhop-server`](https://github.com/mpereira/bellhop/blob/main/docs/deploy.md) yourself, or let someone else run it.

See [the local quickstart](https://github.com/mpereira/bellhop/blob/main/docs/quickstart.md) to try Bellhop in five minutes, [the folder example](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-sync/examples/folder.rs) for a complete app that syncs local directories, [the app integration guide](https://github.com/mpereira/bellhop/blob/main/docs/app.md) for settings and error handling, and [`ARCHITECTURE.md`](https://github.com/mpereira/bellhop/blob/main/ARCHITECTURE.md) for a guided tour of the codebase.

| Feature | Description |
| --- | --- |
| `http` (default) | Talks to a real `bellhop-server` over HTTPS. Disable it to supply your own transport. |
| `testing` | Provides an in-memory server for your app's test suite. |

Large files like images and recordings go [in a synced folder](https://github.com/mpereira/bellhop/blob/main/docs/app.md#large-files-in-a-folder). Keep the minor version of `rusqlite` aligned with this crate, because a binary can link SQLite only once.

## License

Dual-licensed under [MIT](https://github.com/mpereira/bellhop/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/mpereira/bellhop/blob/main/LICENSE-APACHE).
