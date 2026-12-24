# Which one fits your app

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="which-one-dark.svg">
  <img src="which-one-light.svg" alt="If users share data, Jazz or Etebase. If the server may read the data, PowerSync. If the sync engine should own your tables, Syncular. If you need something proven today, Etebase. Otherwise Bellhop, if a new project is fine for you.">
</picture>

In more detail, as of December 2026:

| | Good at | Choose it over Bellhop when | What it leaves to you |
| --- | --- | --- | --- |
| [Etebase](https://www.etebase.com/) | End-to-end encrypted accounts, sharing and history. EteSync is built on it | You need sharing between people, or old versions of each item | Replacing the keys after a device is lost, deleting old versions |
| [Jazz](https://jazz.tools/) | Live collaboration, with permissions, [encryption](https://jazz.tools/docs/e2ee/limits) and recovery built in | Several people edit the same thing, and your backend is in TypeScript | A TypeScript backend. Its Rust client is marked experimental |
| [PowerSync](https://www.powersync.com/) | Sync from a backend database to SQLite in the app | The server may read the data, or needs to query it | [Encryption](https://docs.powersync.com/client-sdks/advanced/data-encryption.md), keys and conflict rules |
| [Syncular](https://github.com/syncular/syncular) | Offline-first SQL sync with a queue, conflicts, changes that the server pushes, and files | You want a full sync engine that owns the local tables | [Making and sharing keys](https://syncular.dev/concepts-encryption/), pairing, recovery |
| [Firefox Sync's server](https://github.com/mozilla-services/syncstorage-rs) | Encrypted browser data | You want to host sync for Firefox itself | The whole client, and all keys |
| [Automerge](https://automerge.org/) | Merging edits from many writers | Two people type in one document at the same time | The encryption and the keys |

Something wrong or out of date in this table? Please open an issue.
