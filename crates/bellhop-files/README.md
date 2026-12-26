# bellhop-files

> **Bellhop is new, so use it at your own risk.** Only one app uses it so far, and nobody outside the project has reviewed it yet. The [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) says what it protects and where it fails.

Encrypted files, such as images and recordings, for apps that sync with [`bellhop-sync`](https://crates.io/crates/bellhop-sync). Your app keeps a small record for each file. This crate encrypts the file, sends it in parts to a file store, which is any storage that speaks S3, and checks each part that comes back. The store and the server can't read a file or its name.

So far only the file store [Garage](https://garagehq.deuxfleurs.fr) is tested. [How to use it](https://github.com/mpereira/bellhop/blob/main/docs/files.md#use-them-in-an-app).

The feature `http`, on by default, sends the parts to a real file store. Without it, your app brings its own way.

## Licence

[MIT](https://github.com/mpereira/bellhop/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/mpereira/bellhop/blob/main/LICENSE-APACHE).
