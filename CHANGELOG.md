# Changes

Each release has a part here, and `release.yml` copies it to GitHub. A change that users notice adds a line under `## Next`. The pull request for the release replaces that word with the number. [`docs/releasing.md`](docs/releasing.md) says how to pick it.

Start a line with **Breaking** when an app or the config of a server has to change. Start it with **Format** when the bytes change.

## Next

- After a restore, devices come to rest when they had settled a conflict in different ways. They put their versions back in turns before.
- The removal log names only devices and accounts that are really gone. Before, a client that gave up while its account was deleted could go on with it, and `restored` deleted it later. Run `migrate` for this version. A log from before can still have such a line, so start with an empty one, make a new backup, and never restore one from before.

## 0.1.0

The first release: the library for apps, the server, and format 2.
