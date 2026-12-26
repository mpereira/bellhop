# bellhop-sync

> **Bellhop is new, so use it at your own risk.** Only one app uses it so far, and nobody outside the project has reviewed it yet. The [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) says what it protects and where it fails.

End-to-end encrypted sync for your users' devices, through a server that can't read their data. This is the library for your app. It encrypts each record, such as a note, before the record leaves the device.

- **You implement two traits.** `Collection` says how your app stores its data, and `SecretStore` where the keys go.
- **The library does the rest.** It syncs, sorts out conflicts, adds and removes devices, and recovers an account with its 24 recovery words.
- **You run the server**, [`bellhop-server`](https://github.com/mpereira/bellhop/blob/main/docs/deploy.md), or let somebody else run it.

[The folder example](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-sync/examples/folder.rs) is a whole app that syncs a folder. [This page](https://github.com/mpereira/bellhop/blob/main/docs/app.md) has good values for the settings, and says what to do after an error. [The readme](https://github.com/mpereira/bellhop#readme) shows how all of it works, in pictures.

| Feature | What it does |
| --- | --- |
| `http`, on by default | Talks to a real server. Without it, your app brings its own way |
| `testing` | A server in memory, for the tests of your app |

For images and other files, add [`bellhop-files`](https://crates.io/crates/bellhop-files). An app has to use the same minor version of `rusqlite` as this crate, because a program links SQLite once.

## Licence

[MIT](https://github.com/mpereira/bellhop/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/mpereira/bellhop/blob/main/LICENSE-APACHE).
