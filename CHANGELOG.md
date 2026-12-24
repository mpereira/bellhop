# Changes

Each release has a part here, and `release.yml` copies it to GitHub. A change that users notice adds a line under `## Next`. The pull request for the release replaces that word with the number. [`docs/releasing.md`](docs/releasing.md) says how to pick it.

Start a line with **Breaking** when an app or the config of a server has to change. Start it with **Format** when the bytes change.

## Next

- After a restore, devices come to rest when they had settled a conflict in different ways. They put their versions back in turns before.

## 0.1.0

The first release: the library for apps, the server, and format 2.
