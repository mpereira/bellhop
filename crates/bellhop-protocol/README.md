# bellhop-protocol

> **Bellhop is early-stage software; use it at your own risk.** Only one app uses it in production so far, and it has not had an independent security audit. Read the [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) to see what it protects and where it falls short.

Shared core used by both the Bellhop client libraries and server: cryptography, wire types, and write validation rules. App developers should depend on [`bellhop-sync`](https://crates.io/crates/bellhop-sync) instead.

Use this crate if you are implementing another client or server. [`FORMAT.md`](https://github.com/mpereira/bellhop/blob/main/FORMAT.md) specifies every byte, [`ARCHITECTURE.md`](https://github.com/mpereira/bellhop/blob/main/ARCHITECTURE.md) maps how the crates use it, and `tests/vectors/` holds test vectors covering valid messages and inputs a reader must reject.

## License

Dual-licensed under [MIT](https://github.com/mpereira/bellhop/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/mpereira/bellhop/blob/main/LICENSE-APACHE).
