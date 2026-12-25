# bellhop-protocol

> **Bellhop is new, so use it at your own risk.** Only one app uses it so far, and nobody outside the project has reviewed it yet. The [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) says what it protects and where it fails.

What the library and the server of Bellhop share: the encryption, the messages between them, and the rules for saving a change. An app uses [`bellhop-sync`](https://crates.io/crates/bellhop-sync) and does not need this crate.

It is for somebody who writes another client or server. [`FORMAT.md`](https://github.com/mpereira/bellhop/blob/main/FORMAT.md) describes every byte, and `tests/vectors/` has examples of each message, with what a reader has to refuse.

## Licence

[MIT](https://github.com/mpereira/bellhop/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/mpereira/bellhop/blob/main/LICENSE-APACHE).
