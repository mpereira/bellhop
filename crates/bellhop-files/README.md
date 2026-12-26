# bellhop-files

> **Bellhop is early-stage software; use it at your own risk.** Only one app uses it in production so far, and it has not had an independent security audit. Read the [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) to see what it protects and where it falls short.

Encrypted files (images, recordings, and other large files) for apps using [`bellhop-sync`](https://crates.io/crates/bellhop-sync). Your app keeps a small file record for each file; `bellhop-files` splits, pads, and encrypts the file with a per-file key, uploads parts directly to an S3-compatible file store, and verifies each part on download. Neither the server nor the file store sees file contents, names, or keys.

So far only [Garage](https://garagehq.deuxfleurs.fr) is tested. See [Using files in an app](https://github.com/mpereira/bellhop/blob/main/docs/files.md#use-them-in-an-app) and [`ARCHITECTURE.md`](https://github.com/mpereira/bellhop/blob/main/ARCHITECTURE.md).

The `http` feature (enabled by default) transfers parts directly to a file store. Disable it to supply your own HTTP transport.

## License

Dual-licensed under [MIT](https://github.com/mpereira/bellhop/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/mpereira/bellhop/blob/main/LICENSE-APACHE).
