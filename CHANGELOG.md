# Changes

Each release has a part here, and `release.yml` copies it to GitHub. A change that users notice adds a line under `## Next`. The pull request for the release replaces that word with the number. [`docs/releasing.md`](docs/releasing.md) says how to pick it.

Start a line with **Breaking** when an app or the config of a server has to change. Start it with **Format** when the format gets a new name, and with **Protocol** when the protocol does.

## Next

- **Format: it is called `v1alpha1` now**, and what 0.2 stored cannot be read any more. Your users set up sync again. Your app gets `Error::OldFormat` for the old keychain item, says that sync has changed, and calls `Bellhop::disconnect` when the user says yes. It keeps its own key for the list of files, which still opens. Then it creates a new account with a new invite, shows new recovery words, and pairs the other devices again. Everything that is on a device stays there. A file that is only in the file store goes, so let each device download what it lacks before the update.
- **Protocol: it is called `v1alpha1` now**, and each path starts with `/api/v1alpha1/`. So the server and the apps need this release together. The old accounts stay in the server's database, where no app can reach them, and take up room. To get the room back, start with an empty database and an empty folder for the removal log.
- **Breaking: a record says itself that it is about a file.** `Collection::file` and `FileRecords` are gone. Implement `RecordStore` for your file records, and return true from its `has_files`. `FileRecord::app` is called `about` now. A device refuses a record that names another file than its own.
- **An operator can allow records of up to 8 MB without a new version of the app.** Each device says how much it takes, so no page is too large for it. A larger record stops nothing: the device keeps what it had, and `SyncReport::too_large` counts it. The standard set has `max_record_bytes` 8,000,000 and `max_answer_bytes` 24,000,000. [How to raise the limit](https://github.com/mpereira/bellhop/blob/main/docs/server.md#larger-records).
- **Breaking: a busy server says how long to wait.** `error.retry_after()` has the time. `Refused(Refusal::RateLimited)` is `CallError::RateLimited` now.
- **Breaking: one config, with a standard set.** Your app writes only what it needs otherwise, and `Bellhop::open` refuses values that cannot work together with `Error::Config`. [All settings](https://github.com/mpereira/bellhop/blob/main/docs/app.md#settings).

  | Before | Now |
  | --- | --- |
  | `Config { … }` with each value | `Config::new(server, folder)`, and `..` for the values that your app changes |
  | `HttpConfig::timeout` and `HttpConfig::answer_bytes` | `Config::request_timeout` and `Config::max_answer_bytes` |
  | `Bellhop::open(config, http.connect(), store)` | `Bellhop::open(config, store)?` |
  | `Bellhop::open` with your own transport | `Bellhop::open_with(config, connect, store)?` |
  | `create(server, invite, words)`, `recover(server, words)` | `create_account(invite, words)`, `start_recovery(words)`. With an address that your user types, `create_account_at` and `start_recovery_at` |
  | `join(&PairingCode::parse(code)?)` | `join_account(code)` |
  | `Config::state_file` | `Config::data_dir`. Move the old file there as `state.db` before the first `open`, with its `-wal` file when there is one. Without it, sync waits for a call of `Bellhop::account`, compares everything once, and a deletion that no sync has sent yet comes back |
- **Breaking: `Bellhop` has the calls that every app wrote for itself.** [When to use which](https://github.com/mpereira/bellhop/blob/main/docs/app.md#one-object-from-start-to-end).

  | Before | Now |
  | --- | --- |
  | `looks_on`, then `account`, then `sync` | `bellhop.sync_if_on(&collections, &cancel)`, and `bellhop.is_on()` for an icon |
  | A sync without collections, then `devices` | `bellhop.refresh_devices(&cancel)` |
  | `account.delete_account()`, then `forget` | `bellhop.delete_account(&account, &cancel)`, which says how it ended |
  | `forget` for a button that ends a setup | `bellhop.cancel_setup()`, which never ends an account |
  | Your app keeps the `Recovery` between its pages | `bellhop.pending_recovery()` has it. `finish_keeping` refuses another list after the first try |
  | `bellhop_sync::testing::MemoryStore` | `bellhop_sync::MemorySecretStore`, for tests and previews of your app |

  An account in the keychain without its folder, such as after your app was installed again, now waits until your app calls `account`. `SyncReport::needs_attention` says whether your user has to know of a report, and the compiler warns when nobody looks at one.
- **`bellhop.kv()` keeps the records of an app without a database of its own**, with sync and without it: `put`, `get`, `delete` and `keys`. A text that stood open in an editor goes in with `put_if_unchanged`, so it overwrites no edit of another device. A policy says what becomes of two edits: `keep_one`, `keep_both` or `merge_with`. [Where the records are](https://github.com/mpereira/bellhop/blob/main/docs/app.md#where-the-records-are).
- **`bellhop.synced_folder()` is for records that are files**, which other programs change too. A file that is away for a moment is not a deletion, and only a file that has changed is read. Before a change from another device replaces or deletes a file, your app makes a backup of it. [Files that other programs change too](https://github.com/mpereira/bellhop/blob/main/docs/app.md#files-that-other-programs-change-too).
- **Breaking: a record can say that it cannot be read now**, with `RecordState::Blocked`. Nobody replaces or deletes it, no edit of it goes out, and `SyncReport::failed` has the reason. A `match` on `RecordState` needs one more arm, and the type is no longer `Copy`, so take a reference or `clone()`.
- **The folder example writes nothing through a link.** A file from another device whose path led through a link in the folder went to a place outside. When your app has a copy of `file_in`, take the new one.
- **Breaking: a storage of your own has other calls**, and works from more than one thread: `RecordStore: Send + Sync`.

  | Before | Now |
  | --- | --- |
  | `apply(name, Some(&content), expected)` | `apply_write(name, content, expected)` |
  | `apply(name, None, Some(expected))` | `apply_delete(name, expected)` |
  | `merge(name, base, local, remote)`, which returns a `Merge` | `merge(&conflict)`, which returns a `Result`. After an error both versions wait, and `SyncReport::failed` has the reason |
  | `Merge::KeepBoth` with a name of your own | `conflict.keep_both_uuid()` or `conflict.keep_both_suffixed()`, or a name that you make from `conflict.copy_number` |
  | Nothing | `MergeOutcome::KeepRemote`, when only one version may stay, and `MergeOutcome::Later`, when your app cannot decide yet |
  | `direction` | Optional. It says `Direction::Both` |
  | Two collections with one name | `Error::CollectionOpen` |
- **Breaking: a report names each record with its collection**, as a `RecordId`. `SyncReport::failed` has a `FailedRecord` with the reason, also for a record whose file the server does not have, which `is_lost_file()` tells apart. `replaced` names what a `KeepRemote` took away, and `needs_update` what a newer version of your app wrote.
- **`bellhop.start_sync()` syncs by itself**: at once, after each edit and every few seconds, and never before the time that a busy server names. Your app needs no timer. [When to sync](https://github.com/mpereira/bellhop/blob/main/docs/app.md#when-to-sync).
- **`bellhop.status()` is one value for the window**: what sync does, when it last worked, and each problem with a sentence for your user. [What to show](https://github.com/mpereira/bellhop/blob/main/docs/app.md#what-to-show).
- **Breaking: a pairing waits by itself.** `Pairing::wait(&cancel)` and `Bellhop::wait_setup(&cancel)` ask twice a second and go on after a lost request, so your app needs no loop of its own. [This is how](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-a-device-is-added).

  | Before | Now |
  | --- | --- |
  | `pairing.confirm()` in a loop | `pairing.confirm(&cancel)`, which goes on until there is an answer or the code is too old |
  | A `match` on `Step` | It has one more, `SetupProgress::Retrying`, which only `wait_setup` returns |

  `Bellhop::disconnect` no longer waits for a request of a pairing, and `Bellhop::account` during a pairing says at once that there is no account.
- **Breaking: Bellhop says which paper with recovery words counts**, also after a lost answer or a restart. [This is how](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-recovery-words-are-replaced).

  | Before | Now |
  | --- | --- |
  | `vault.new_words()` returns a `NewWords` for your app to keep | `bellhop.prepare_recovery_words()?` returns the same `Arc<PendingRecoveryWords>` until the words work |
  | `vault.replace_words(&new, &typed)` | `bellhop.replace_recovery_words(&typed, &cancel)` |
  | `vault.words()` | `bellhop.recovery_words_status()?.state`. `written` next to it says what to do with the papers, and `bellhop.acknowledge_recovery_words(id)` ends that |
  | `NewWords::random(replaced)`, `NewWords::replaced()` | `PendingRecoveryWords::random()`. Bellhop knows which words they may replace |

  `PendingRecoveryWords::choices` has four buttons for each word that your app asks for, and `RecoveryWords::parse` reads a list with numbers.
- **Breaking: each error says what your app does now.** `error.action()` needs one `match` for all calls. [The actions](https://github.com/mpereira/bellhop/blob/main/docs/app.md#after-an-error).

  | Before | Now |
  | --- | --- |
  | `Error::Outdated` | `Error::Outdated(seen)`, which says whether the devices, the new words or the devices of a recovery have changed |
  | `Error::Keys(_)` for a wrong message in a pairing | `Error::Pairing(_)` |
  | `Error::BadAnswer` for a page that is not from the server | `CallError::Network`, so a wait goes on by itself |

- **The server refuses `account_devices = 1`**, because the recovery words count too and nobody could make an account.
- A device that added another one after a lost answer no longer calls its own new recovery words those of another device.
- [What the two names mean](https://github.com/mpereira/bellhop/blob/main/docs/releasing.md#the-names-of-the-format-and-the-protocol), and what alpha, beta and stable promise.
- A device and a server that do not speak the same protocol say which one is too old, `Refusal::DeviceTooOld` or `Refusal::ServerTooOld`, and `PairingCode::parse` says `KeyError::OtherFormat` for a code from another version of the app. A refusal that this version does not know is `CallError::OtherRefusal`, and trying again does not help.
- **Breaking: `RecordStore::list` also says what the user deleted**, and `Collection::deleted` is gone. Your app can now read both in one step, such as one transaction, so that no change of the user comes in between. For each record that is there, return `RecordState::There(hash)`, and for each one that the user deleted, `RecordState::Deleted`.
- **Breaking: there is one object for sync, `Bellhop`**, that your app opens once and keeps also while there is no account. It alone touches the keychain item and the state file. [What it does](https://github.com/mpereira/bellhop/blob/main/docs/app.md#one-object-from-start-to-end).

  | Before | Now |
  | --- | --- |
  | `Vault::open(config, transport, store)` | `Bellhop::open(config, store)?`, and then `bellhop.account()`. It is an `Arc<Account>`, and the same one each time |
  | `Vault::create(config, transport, store, invite, words)` | `bellhop.create_account_at(server, invite, words)` |
  | `Joining::new(config, transport, store, code)` | `bellhop.join_account(&code)`, and then `bellhop.poll_setup()` until it says `Done` |
  | `Vault::recover` | `bellhop.start_recovery_at(server, words)`, and then `finish_keeping(&keep)` |
  | `vault.pair(server)` | `account.start_pairing()` |
  | `HttpConfig::server`, and the address in a file of your app | The address is in the keychain item. `account.server()` has it |
  | Deleting the keychain item and the state file | `bellhop.disconnect()` |
- **Breaking: the server's config has a new value, `refused_request_bytes`.** The [example config](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-server/bellhop.example.toml) has 20 MB. A device gets `Refusal::TooLarge` for each request between the server's limit and this one. Until now the server could close the connection first, and the device saw a network error and tried again. nginx still refuses a request above its own limit by itself.
- **[The folder example](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-sync/examples/folder/devices.rs) shows what an app needs after the first sync**: the list of devices, removing one, new recovery words, a recovery, turning sync off and deleting the account. Each is a function that a button can call.
- **`Bellhop::disconnect` turns sync off, at any time.** It waits for a sync that is running. A pairing, a sync or an `Account` from before then says `Error::Left`, and can neither send anything nor bring the keychain item back.
- **A new account and a pairing survive a lost answer and a restart.** `Bellhop::setup_stage` says `Creating` or `Joining`, and `Bellhop::poll_setup` goes on without a word from your user. After a refused invite, `Bellhop::retry_with_invite` keeps the recovery words that your user has written down.
- Recovery words that have an account already get `Refusal::WordsInUse`, and not `Refusal::BadRequest`.
- **An older app never deletes the account of a newer one.** The keychain item has the name of its format. `Error::NewFormat` says that this app needs an update.
- A server's address with a space, a port that is no number, or anything after a `?` or `#` is refused at once, and not at the first request.
- **Breaking: a new device joins with one method, `Bellhop::poll_setup`**, in place of `digits` and `finish`. Call it about every half second after `Bellhop::join_account`. It returns `Waiting`, `Compare(digits)` or `Done(account)`. A lost request is an error and not `Waiting`, so your app can say that it is offline and leave the digits on the screen. When the keychain fails, the next call goes on from there. [This is how](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-a-device-is-added).
- **Breaking:** an answer above `Config::max_answer_bytes` is now `CallError::TooLarge`, and trying again does not help. Both `Error` and `CallError` can get new variants in any release from now on, so a `match` on them needs a branch for the others.
- **Breaking: a recovery has two steps, `Bellhop::start_recovery` and `Recovery::finish_keeping`**. The first one needs only the server and the words, so your app can show the devices also on a device that still has an account. The second one can be called again after an error, and adds one device however often that is. [This is how](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-an-account-is-recovered).
- Words that the server does not know are now `Error::UnknownWords`.
- **Breaking: `SecretStore::delete` is new.** It deletes the keychain item, and no item is no error.
- **Breaking: each conflict has a number**, `Conflict::copy_number`, and `MergeOutcome::KeepBoth` has the content of the copy. Make the name of the copy from the number, such as an id with `Uuid::from_u128`, and its content only from `conflict.remote`. Your app does not have to look for a free name any more, or remember which copy it made. A conflict that comes back after a crash or a restore finds its copy again.
- **Breaking: many names say what they mean**, with the words of [the glossary](https://github.com/mpereira/bellhop/blob/main/docs/glossary.md). Nothing else about them changes, and the compiler finds each place in your app:

  | Before | Now |
  | --- | --- |
  | `Vault` | `Account` |
  | `VaultConfig` | `Config` |
  | `vault` in `Files` of `bellhop-files` | `account` |
  | `accept::Account` of `bellhop-protocol` | `accept::Usage` |
  | `Plaintext` | `Content` |
  | `StoreError` and `CollectionError` | `BoxError` |
  | `Collection`, `Collection::name` | `RecordStore`, `RecordStore::collection_name` |
  | `Merge`, `Applied` | `MergeOutcome`, `ApplyOutcome` |
  | `Error::Store` of `bellhop-sync` | `Error::SecretStore` |
  | `Error::Store` of `bellhop-files` | `Error::FileStore` |
  | `Vault::know` | `Account::acknowledge_devices` |
  | `SyncReport::refused_rows` | `SyncReport::refused_versions` |
  | `SyncReport::old_keys` | `SyncReport::under_old_key` |
  | `SyncReport::copies` | `SyncReport::conflict_copies` |
  | `seal_entry` and `open_entry` | `seal_file_record` and `open_file_record` |

- The state file has no names of copies any more. One from 0.2 goes on with this version, and 0.2 cannot open it after that.
- **One lost request no longer ends a pairing in the folder example.** An app that copied its loop has to do the same: ask again after a request without an answer, on both devices. [This is how](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-a-device-is-added).
- **A new device gets in also when it hears the yes late**, such as after a day without a network. Its app calls `Bellhop::poll_setup` again, also after a restart. The server keeps the last message of a pairing until the device signs in or is removed, and no longer only for `pairing_seconds`. Run `migrate` before `serve`.
- The error messages and the server's help use the words of the guides, such as "keychain item", "file store" and "recovery words". An app that compares their text finds other ones.
- [A page for app developers](https://github.com/mpereira/bellhop/blob/main/docs/app.md) has values to start with for each setting, how often a sync calls `list`, and what to do after an error.
- **Two devices with the same image** each make a file for it. Your `merge` gets both records, and returns `MergeOutcome::KeepRemote` when `FileRecord::content` is the same, so your user sees one. [The folder example](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-sync/examples/folder/images.rs) does it.
- An upload with a file record of another account no longer takes room at the server.
- `purge` no longer says that it is still running when it notices a restore first, or when it starts right after `restored`.
- **`Device::last_synced`** has the day on which each device last synced, so that your user finds the one that nobody uses any more. The server has a new migration, so run `migrate` before `serve`.
- **`Account::rename_device`** gives any device another name, which all devices show after their next sync. `Config::device_name` is only the first name now, and later changes of it do nothing. Names are cut to 64 characters, and one without any is `Error::Name`.
- **`Device::short_id`** has three characters, such as `K7M`, that tell two devices with one name apart. [This is how to show them](https://github.com/mpereira/bellhop/blob/main/docs/app.md#the-list-of-devices).
- **`Error::can_retry`** says whether an app should try again by itself: after no answer, or from a busy server.
- **`RecoveryWords::list`** has all words that recovery words are made of, so that an app can complete what a user types.
- **A late yes to paused deletions counts only when the last report still asks the same.** Before, an answer to an older question, also to one of an older account, let a later sync delete as many records without asking.
- **`MemorySecretStore` prints no secret any more** with `{:?}`.
- **After a crash in the middle of a setup, or of turning sync off, the next start looks into the keychain by itself.** Before, `is_on()` said no until somebody called `setup_stage()` or `sync_if_on()`, so an app that asked it first never synced again. A keychain that is locked then does not stop the start: `status()` says so, and the next sync looks again.
- **`status().server` is there from the start of your app**, and not only after the first sync. A file from before gets it with the first sync.

## 0.2.0

One user can no longer fill the server's disk, and one address can no longer use up its requests. The server notices a restore by itself, and its log says much more. **Devices with 0.1.0 keep working with the new server**, and the format is the same.

**Breaking:** the server needs new values in its config. To update it, as [the guide](https://github.com/mpereira/bellhop/blob/main/docs/deploy.md) shows:

1. In the config, change `anonymous_requests_per_minute = 600` to `anonymous_requests_per_minute = 6_000`. It has to be well above the new limit for one address.
2. Add these above `[files]`. They are the ones of the example, for a server behind nginx or Caddy:

   ```toml
   account_changes_per_day = 50
   address_requests_per_minute = 600
   client_address = "X-Forwarded-For"
   log_clients = false
   ```

3. Behind nginx, add the new line of [`nginx.conf`](https://github.com/mpereira/bellhop/blob/main/deploy/linux/nginx.conf), which passes on the address of the client.
4. Run `migrate` before `serve`.

### The server

- **A limit for each address.** One address can no longer use up the requests of everybody who is not signed in. [The guide](https://github.com/mpereira/bellhop/blob/main/docs/server.md#requests-from-strangers) explains `address_requests_per_minute` and `client_address`.
- **A limit for each account's disk space.** `account_changes_per_day` counts new and removed devices and new recovery words. An account has one unfinished pairing at a time, so a new code ends the one before. `purge` makes the removal log smaller, so it must be able to write into the folder of the log. [This is what one account can take](https://github.com/mpereira/bellhop/blob/main/docs/server.md#what-one-account-can-take).
- **A log that says what happened.** Each request has its microseconds, bytes and number of records, and why it was refused. New and removed accounts and devices have a line too. With `log_clients = true`, the log also says who asked. The field `kind` is now `call`, and `milliseconds` is `microseconds`. [This is what it looks like](https://github.com/mpereira/bellhop/blob/main/docs/server.md#the-log).
- **The server notices a restore** that nobody finished with `restored`, and finishes it. It looks when it starts and stops, every hour, and before `purge`. Still run the command, because [some restores leave no trace](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md#g9-a-restore-can-go-unnoticed).
- **A removed device stays out after a restore**, also when the server or the database stopped in the middle of the removal. 0.1.0 cannot read a removal log with such a line. To go back to it after a removal, first take the lines out that start with `{"asked"`.
- **Breaking** for a server with small limits: it does not start when `record_bytes` or `batch_bytes` has no room for the keys of `account_devices` devices. The error names the sizes that it needs. Those of the example config are large enough. If you raise them behind nginx, raise `client_max_body_size` too.
- The recovery words now open an account that has as many devices as the server allows, and the user can keep all of them.

### The library

- **A device refuses what a removed device writes together with the server**, once it has synced since the removal, and puts its own version back. Before, the two could change each note. [The threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md#g1-a-new-device-can-hand-on-what-a-removed-one-wrote) says what a new device does.
- **A lying server can no longer fill the disk of a device.** A device now decrypts each row before it stores it. `refused_rows` also counts rows of collections that the app does not sync.
- **After a removal, old records get the new key** also in a collection that the device only receives. [A collection that no device syncs keeps the old one](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md#g16-a-collection-that-nobody-syncs-keeps-the-old-key). An edit that is too large, or a deletion that waits for the user, no longer holds that up. A version that has no room any more does not hold up the smaller edit or the deletion that replaces it.
- **An edit whose answer was lost counts as done** when a restore then ends its batch. So what the user does next is an edit on top of it, also when it goes back to the old text, and a file that the app loses comes back with the edit. When such an edit never arrived and another device edited the same record, an app that could merge the two before can now get both versions.
- When the server refuses an invite, the folder example asks for another one and keeps the 24 words. An app should do the same.
- An upload to a server without a store for files now fails with an error that says so.

## 0.1.0

The first release. **Bellhop is new, so use it at your own risk.** Only Knowie uses it so far, and nobody outside the project has reviewed it yet.

- **`bellhop-sync`** is the library for your app. It keeps the records of each user, such as notes, in sync between that user's devices, and encrypts names and contents before they leave a device. It also adds a device, removes a lost one, and gets an account back with 24 words.
- **`bellhop-files`** is optional. It encrypts images and other files, and sends them in parts to a store that speaks S3. So far only Garage is tested.
- **`bellhop-server`** serves many users and cannot read what it stores. It is a download and a Docker image, for Intel, AMD and ARM, and needs Postgres 18. [This guide](https://github.com/mpereira/bellhop/blob/main/docs/deploy.md) sets it up.
- **`bellhop-protocol`** is what the library and the server share. It writes and reads [format 2](https://github.com/mpereira/bellhop/blob/main/FORMAT.md). Format 1 was never in a release.

Users cannot share with each other, and a device gets changes only when the app syncs. The [threat model](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md) says what Bellhop protects, and which gaps are known.
