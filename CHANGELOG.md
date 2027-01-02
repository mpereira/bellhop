# Changes

Each release has a part here, and `release.yml` copies it to GitHub. What has changed since the last one is in [`changes/`](changes/README.md), and each change adds a file of its own there. [`docs/releasing.md`](docs/releasing.md) says how they get here.

<!-- towncrier release notes start -->

## 0.3.1

### For an app

- **A yes to paused deletions is for exactly the records that your user saw.** `approve_deletes` counted only how many they were. When one record came back and another one was deleted before the next sync, the yes deleted the other one. Now nothing is deleted then, and the next report asks again. Your app has nothing to change.
- **New recovery words never have the code of a paper that the device knows**: neither that of the words in use, nor one from `RecoveryWordsStatus::written_short_ids`. Before, about 1 of 4096 new papers had the code of an older one, and then your user could not tell which one to destroy. Only when the device knows papers with all 4096 codes, no other is left. A paper from another device can still have the same code, so keep saying which one is the newest.
- **`SyncedFolder::bring_back` also takes a deletion back.** It did nothing for a record that your user had deleted, so your app had to keep the bytes of the file to undo that. Now the next sync writes the server's version again. It works until a sync tries to send the deletion, also for one that waits in `SyncReport::paused`. An edit that no sync has sent does not come back. A large file comes when `FolderStore::auto_download` says so, and else is in `SyncedFolder::waiting_files` again.
- **`start_sync` finishes a new account that was cut off**, such as by a lost answer or a restart. Your app does not call `wait_setup` for it any more. While the server cannot be reached, the pause between two tries grows up to `Config::background_interval`, and no try touches the keychain. After a refused invite it stops, and the status is `Failed` with the reason `NewInvite`. Ask your user for another invite, and call `retry_with_invite`. [The guide](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-a-new-account-is-made) has a table of the tries.

## 0.3.0

**Your users set up sync again, and the server and the apps need this release together.** Most calls of the library have changed. The tables say what each call of 0.2 is now, and [the guide](https://github.com/mpereira/bellhop/blob/main/docs/app.md) shows all of it.

- **Format: it is called `v1alpha1` now**, and what 0.2 stored cannot be read any more. **Your app has to look for the old account itself:** call `bellhop.setup_stage()` once, at the first start after the update. For the keychain item of 0.2 it fails with the action `ResetSync`. Without this call, your user hears nothing when `Config::data_dir` has no `state.db` from 0.2: `status()` says `Off`, and `sync_if_on` returns `None`. Say that sync has changed, and call `Bellhop::disconnect` when your user says yes. Delete the state file of 0.2 yourself, and your own list of files. When your app kept anything of its own in `FileRecord::app`, such as a caption, move it into a record of its own first. Then your app creates a new account with a new invite, shows new recovery words, and pairs the other devices again. Everything that is on a device stays there. A file that is only in the file store goes, so let each device download what it lacks before the update.
- **Protocol: it is called `v1alpha1` now**, and each path starts with `/api/v1alpha1/`. The old accounts stay in the server's database, where no app can reach them, and take up room. To get the room back, start with an empty database and an empty folder for the removal log, run `migrate`, and make new invites. `purge` then deletes each old file from the file store that is older than `file_keep_days`, so many can go on its first run. Copy the file store before that if you may go back to 0.2.
- [What the two names mean](https://github.com/mpereira/bellhop/blob/main/docs/releasing.md#the-names-of-the-format-and-the-protocol), and what alpha, beta and stable promise.

### For an app

- **Everything public has a description.** [The reference on docs.rs](https://docs.rs/bellhop-sync) says what each call returns and when it fails, and what your app does after each kind of error. The calls that open Bellhop, set up an account, start sync and keep records have an example that you can copy. The tests run each of them.
- **Breaking: there is one object, `Bellhop`**, that your app opens once and keeps also while there is no account. It alone touches the keychain item and the state file. Every call that asks the server takes a `CancelToken` as its last argument, so a button can stop it. [What it does](https://github.com/mpereira/bellhop/blob/main/docs/app.md#one-object-from-start-to-end).

  | Before | Now |
  | --- | --- |
  | `Vault::open(config, transport, store)` | `Bellhop::open(config, store)`, which works also without an account |
  | `Vault::create(config, transport, store, invite, words)` | `bellhop.create_account(server, invite, &typed, &cancel)`. `typed` is what your user gives back of the words from `bellhop.prepare_first_recovery_words()` |
  | `Vault::recover(…)` | `bellhop.start_recovery(server, &words, &cancel)`, and then `recovery.finish_keeping(&ids, &cancel)` |
  | `vault.sync(&collections, &cancel)` | `bellhop.sync_if_on(&stores, &cancel)`, which returns `None` without an account. Or `bellhop.start_sync(…)`, which syncs by itself |
  | `vault.devices()`, `vault.know(&ids)` | `bellhop.devices()`, `bellhop.acknowledge_devices(&ids)`. `bellhop.refresh_devices(&cancel)` asks the server |
  | `vault.remove_device(id)` | `bellhop.remove_device(id, &cancel)`. It returns what your user does about the recovery words now |
  | `vault.approve_deletes(&paused)` | `bellhop.approve_deletes(&paused)`. The value knows its account, so a late yes deletes nothing in the next one |
  | `vault.delete_account()` | `bellhop.delete_account(&account, &cancel)`, with the `bellhop.current_account()` from before the question. It says how it ended |
  | Deleting the keychain item and the state file | `bellhop.disconnect()`, at any time. It stops a sync that is running, and nothing from before can bring the item back |
  | The server's address in a file of your app | It is in the keychain item, and `bellhop.status().server` has it |
- **Breaking: each error says what your app does now.** `Error` has no variants any more. One `match` on `error.action()` serves all calls, and `action.sentence()` has a sentence for your user. When your own storage failed, `error.source()` is its error. [The actions](https://github.com/mpereira/bellhop/blob/main/docs/app.md#after-an-error).

  | Before | Now |
  | --- | --- |
  | `Error::Call(CallError::Network(_))` | `RetryLater(Unreachable)` |
  | `Refusal::RateLimited`, `Refusal::Unavailable` | `RetryLater(ServerBusy)`. `error.retry_after()` says how long the server wants your app to wait, when the server has said it |
  | `Refusal::Unauthorized` | `PromptUser(Removed)` |
  | `Refusal::BadInvite` | `PromptUser(NewInvite)` |
  | `Error::HasAccount` | `PromptUser(AlreadyOn)` |
  | `Error::Behind` | `PromptUser(OtherDeviceFirst)` |
  | `Error::Cancelled` | `Ignore` |
  | `KeyError`, `OpenError`, `StateError` | An action too. Their text is in the text of the error |
- **Breaking: one set of settings.** `Config::new(folder)` has a value for each, and your app changes what it needs otherwise. `Bellhop::open` refuses values that cannot work together. [All settings](https://github.com/mpereira/bellhop/blob/main/docs/app.md#settings).

  | Before | Now |
  | --- | --- |
  | `VaultConfig { … }` with each value | `let mut config = Config::new(folder);`, and then its fields |
  | `VaultConfig::state_file` | `Config::data_dir`, a folder that is only for Bellhop |
  | `VaultConfig::record_bytes` | `Config::max_record_bytes` |
  | `HttpConfig::timeout`, `HttpConfig::answer_bytes` | `Config::request_timeout`, `Config::max_answer_bytes` |
  | `HttpConfig::server` | An argument of `create_account` and `start_recovery` |
- **Breaking: an HTTP client of your own carries requests and knows nothing about them.** `Transport::send` gets an `http::Request` and returns an `http::Response`, for records and for files. Bellhop makes the addresses, reads the refusals and stops at its own limit, so about 60 lines go from your app. Pass the client to `Bellhop::open_with`. In `Transport::accepts`, say no to an address with `http://` that is not this computer: without your own answer, every address is allowed, and `is_this_computer` is not public any more. [How to write one](https://github.com/mpereira/bellhop/blob/main/docs/app.md#your-own-http-client).
- **Breaking: a storage of your own implements `RecordStore`**, in place of `Collection`, and works from more than one thread.

  | Before | Now |
  | --- | --- |
  | `name()` | `collection_name()`. Two that are open with one name are an error |
  | `direction()` | Optional. It says `Direction::Both` |
  | `list()` and `deleted()` | One `list()`, so that no change of your user comes in between. Each name has a `RecordState`: `There(hash)`, `Deleted`, or `Blocked(reason)` for a record that cannot be read now |
  | `apply(name, Some(&content), expected)` | `apply_write(name, content, expected)` |
  | `apply(name, None, Some(expected))` | `apply_delete(name, expected)` |
  | `merge(name, base, local, remote)`, which returns a `Merge` | `merge(&conflict)`, which returns a `Result<MergeOutcome, _>`. After an error both versions wait, and `SyncReport::failed` has the reason |
  | `Merge::KeepBoth { copy }` | `conflict.keep_both_uuid()` or `conflict.keep_both_suffixed()`. For another name, make it from `conflict.copy_number`, and the content only from `conflict.remote`. Your app does not look for a free name any more, and a conflict that comes back finds its copy again |
  | Nothing | `MergeOutcome::KeepRemote`, when only one version may stay |
  | `file(content)`, `FileRecords` | Nothing. Large files are in `bellhop.synced_folder()` |
- **`bellhop.kv()` keeps the records of an app without a database of its own**, with sync and without it: `put`, `get`, `delete` and `keys`. A text that stood open in an editor goes in with `put_if_unchanged`, so it overwrites no edit of another device. A policy says what becomes of two edits: `keep_one`, `keep_both` or `merge_with`. [Where the records are](https://github.com/mpereira/bellhop/blob/main/docs/app.md#where-the-records-are).
- **`bellhop.synced_folder()` is for records that are files**, which other programs change too. A file that is away for a moment is not a deletion, your app may list one that has just gone, and only a file that has changed is read. Before a change from another device replaces or deletes a file, your app makes a backup of it, with `BackupDir` or in its own way. `FolderStore::delete_after(name)` says for each file how long it can be away until it counts as deleted, and it is one hour when your app does not say it. A sync that has nothing to do calls your `scan` only once. [Files that other programs change too](https://github.com/mpereira/bellhop/blob/main/docs/app.md#files-that-other-programs-change-too).
- **A subfolder that is gone deletes nothing, and your app can ask your user about it.** Each record that was in it is a problem of the kind `ProblemKind::FolderGone`. `ServerHas` in it says whether the server has the latest version, an older one or nothing. `SyncedFolder::bring_back` lets the next sync write the server's version again, and `mark_deleted` deletes the record on all devices, unless another one has edited it meanwhile. The kind is `Failed` with the reason "its folder is not there" only when this device cannot know what would come back: it cannot read the newest version, or the server went back to a backup and the record has a large file that is newer than the backup. A record that another device has deleted is no problem, because there is nothing to ask. Only one with an edit that the other device did not have still is, with `ServerHas::Nothing`. [How to ask](https://github.com/mpereira/bellhop/blob/main/docs/app.md#a-subfolder-that-is-gone).
- **Large files in a synced folder need no code of yours**, such as pictures and videos. Your app marks them in `scan` and says in `path_of` where they belong. They go in parts after the notes, a stop loses nothing, one that is not downloaded yet never counts as deleted, and a new name moves no bytes. [Large files in a folder](https://github.com/mpereira/bellhop/blob/main/docs/app.md#large-files-in-a-folder).
- **A device can leave large files on the server**, such as a phone without Wi-Fi. `FolderStore::auto_download` says which ones come by themselves. `waiting_files()` lists the others, `read_range()` plays one without a download, `download()` gets one, `delete_waiting()` deletes one on all devices, and `remove_download()` frees the room of one that is here, once the server has confirmed that it has all of it. [Large files that stay on the server](https://github.com/mpereira/bellhop/blob/main/docs/app.md#large-files-that-stay-on-the-server).
- **`bellhop.start_sync()` syncs by itself**: at once, two seconds after an edit, and every few seconds. Your app needs no timer. Keep the `SyncGuard` that it returns, because sync stops when it is dropped. After an edit in a storage of your own, call its `mark_edited()`. Only `sync_now()`, for a click of your user, comes before the time that a busy server names. `start_sync` takes the stores as `Vec<Arc<dyn RecordStore>>`. [When to sync](https://github.com/mpereira/bellhop/blob/main/docs/app.md#when-to-sync).
- **`bellhop.status()` is one value for the window**: what sync does, when it last worked, which records it changed in your app, and each problem with a sentence for your user and the path of its file. [What to show](https://github.com/mpereira/bellhop/blob/main/docs/app.md#what-to-show).
- **Breaking: a report names each record with its collection.** The compiler warns when nobody looks at one, and `problems()` has what your user has to know of, with a `kind` for the words of your app.

  | Before | Now |
  | --- | --- |
  | `failed`, with pairs of texts | A `FailedRecord` each, with its `RecordId`, the reason, and the path of a file in a synced folder |
  | `no_file` | They are in `failed` too, and `is_lost_file()` tells them apart |
  | `copies`, `refused_rows`, `old_keys` | `conflict_copies`, `refused_versions`, `under_old_key` |
  | Nothing | `replaced` has what `KeepRemote` took away, `needs_update` what a newer version of your app wrote, and `too_large` how many records this version cannot take |
- **Breaking: a pairing waits by itself, and survives a lost answer.** The new device also goes on after a restart. When the old one restarts before the yes, show a new code. [This is how](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-a-device-is-added).

  | Before | Now |
  | --- | --- |
  | `vault.pair(server)` | `bellhop.start_pairing(&cancel)` |
  | `pairing.poll()` in a loop, `pairing.confirm()` | `pairing.wait(&cancel)` returns the `Joiner`, and `joiner.confirm(&cancel)` lets it in |
  | `joiner.name`, `joiner.digits`, `pairing.seconds` | `joiner.name()`, `joiner.digits()`, `pairing.valid_for()` |
  | `Joining::new(config, transport, store, code)` | `bellhop.join_account(code)` |
  | `joining.digits()` and `joining.finish()` in a loop | `bellhop.wait_setup(&cancel)` until it says `Done`. It goes on after a restart, and also when the new device hears the yes a day later |

  An app with a loop of its own calls `poll` and `poll_setup`. A lost request is an error there, so leave the digits on the screen and ask again.
- **Breaking: Bellhop says which paper with recovery words counts**, also after a lost answer or a restart. [This is how](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-recovery-words-are-replaced).

  | Before | Now |
  | --- | --- |
  | `vault.new_words()` | `bellhop.prepare_recovery_words(&cancel)`, which returns the same ones until they work, until other words are in use, or until your app ends. When a paper is unsure, it asks the server first, and your user reads what became of it before they get others |
  | `vault.replace_words(&new, &typed)` | `bellhop.replace_recovery_words(&typed, &cancel)` |
  | `vault.words()` | `bellhop.recovery_words_status()`. Its `state` says whether your user needs new ones, `written` says what to do with the papers, and `acknowledge_recovery_words(&status)` ends that. For void words, `acknowledge_void_words(&status)` does, when your user may not have the words from the other device |
  | `WordsState::Replaced(id)`, `vault.know(&[id])` | `WordsState::Replaced`, `bellhop.acknowledge_recovery_words(&status)` |
  | `NewWords` | `PendingRecoveryWords`. Its `choices` has four buttons for each word that your app asks for |

  `RecoveryWords::parse` reads a list with numbers too, and `RecoveryWords::list` has all words, so that an app can complete what a user types.
- **Breaking: a recovery has two steps**, so your user sees the devices before anything changes, also on a device that still has an account. The second step can be called again after an error, and adds one device however often that is. Words with a typing mistake are `PromptUser(Words)`, and words without an account are `PromptUser(UnknownWords)`. [This is how](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-an-account-is-recovered).
- **The first recovery words come from one call.** `bellhop.prepare_first_recovery_words()` returns them for the page, and `create_account` takes the three that your user gives back. Bellhop keeps the words, so your app does not have to. A page that opens again shows the same ones, also after an invite that the server refused, until your app restarts. When your app starts and `setup_stage()` says `Creating`, call `wait_setup` and do not open this page, because it would end that setup and show other words. [How it works](https://github.com/mpereira/bellhop/blob/main/docs/app.md#while-a-new-account-is-made).
- **A new account survives a lost answer and a restart.** `bellhop.setup_stage()` says `Creating`, and `wait_setup` goes on without a word from your user. After a refused invite, `retry_with_invite(server, invite, &cancel)` keeps the recovery words that your user has written down. `cancel_setup` ends a setup, and never an account.
- **An account from before your app was installed again waits for your user.** `setup_stage()` says `Leftover`, and nothing syncs until your app calls `resume_account` or `disconnect`. A setup that was not finished is over then.
- **Breaking: `SecretStore::delete` is new.** It deletes the keychain item, and no item is no error. From this release on, an older version of your app gets the action `UpdateApp` for the item of a newer one, and no new setup replaces it. Never offer `disconnect` then, because that deletes the item.
- **Breaking: the crate `bellhop-files` ends.** Put your large files in a folder, and mark them as large in [`bellhop.synced_folder()`](https://github.com/mpereira/bellhop/blob/main/docs/app.md#large-files-in-a-folder). Version 0.2.0 stays on crates.io.

  | Before | Now |
  | --- | --- |
  | A collection of file records | A folder of files |
  | `Files::prepare`, `upload`, `download`, `give_back` | Nothing. A sync does it |
  | `Files::read` | `SyncedFolder::read_range` |
  | `FileRecord::app` | The name of the file. Keep anything else in a record of its own |
  | `Carrier`, `HttpCarrier` | Files go through the same HTTP client as records |
- **A file that only the file store still has comes back** in the next sync of any device, after a restore of the server.
- **A file of which the file store has lost a part goes up again** from any device that has it. Before, the other devices never got it.
- **Breaking: other names** say what they mean, with the words of [the glossary](https://github.com/mpereira/bellhop/blob/main/docs/glossary.md): `Applied` is `ApplyOutcome`, `StoreError` and `CollectionError` are `BoxError`, and `Plaintext` is a plain `Vec<u8>` or `&[u8]`. A record's name is a `String`, and a pairing code is a text. `DeviceId` is a type of its own, and is one text also in JSON. The library exports only `ContentHash` of `bellhop-protocol` any more.
- **Breaking, only for a program that uses `bellhop-protocol` itself:** a `Padded` size is always padded. `Padded::of(size)` makes one, and `bytes()` gives its number. The field is private, and JSON with another size is an error. `MOST_AUTHORS` and `ids::random` are not part of the public API any more.
- **Breaking: only `MemoryServer` is left for the tests of your app**, in the feature `testing`. A clone of it is the `Transport` of a device, and `invite()` makes a code. `new()` takes no limits any more, and `advance_clock` takes a `Duration`. `MemoryStore` is `MemorySecretStore` now, a part of the library that prints no secret. [How to test your app](https://github.com/mpereira/bellhop/blob/main/docs/app.md#test-your-app-without-a-server).
- **Your user can tell devices apart.** `Device::last_synced` has the day of the last sync, `Device::short_id` three characters such as `K7M`, and `bellhop.rename_device` gives any device another name. An empty `Config::device_name` becomes the kind of device, such as "Mac". [How to show them](https://github.com/mpereira/bellhop/blob/main/docs/app.md#the-list-of-devices).
- **Each paper with recovery words has a code too**, such as "Paper K7M". `RecoveryWords::short_id` has it for the words that your app shows, and `recovery_words_status()` for the words that are in use and for each paper that is unsure or void.
- **A late yes to paused deletions counts only when the last report still asks the same.** Before, an answer to an older question let a later sync delete as many records without asking.
- A server's address with a space, a port that is no number, or anything after a `?` or `#` is refused at once, and not at the first request.
- **[The same small app, with Bellhop and with Etebase](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-sync/examples/two_devices/README.md)** is a complete example for a laptop and a phone: the account, the sync, two edits of one list, a video that stays on the server, and a phone that is locked out.
- **[The folder example](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-sync/examples/folder.rs) has each function that a button can call**: pairing, the list of devices, new recovery words, a recovery, turning sync off and deleting the account. It writes nothing through a link in the folder any more. When your app has a copy of its `file_in`, take the new one.
- **Two devices with the same image have no conflict**, and your user sees one.
- An upload with a file record of another account no longer takes room at the server.
- **When a new name of a file has no room at the server, or your app cannot read it, each report has it** in `no_room` or `failed`, such as that of a copy in a full account. The server keeps the file without a name for `file_keep_days`, and then deletes it. [The other cases](https://github.com/mpereira/bellhop/blob/main/THREAT_MODEL.md#a-malicious-or-careless-app).

### For an operator

- **Breaking: the server's config has a new value, `refused_request_bytes`.** Add `refused_request_bytes = 20_000_000` below `record_bytes`, and above `[files]`, as in the [example config](https://github.com/mpereira/bellhop/blob/main/crates/bellhop-server/bellhop.example.toml). A device hears that its request is too large for each one between the server's limit and this value. Until now the server could close the connection first, and the device saw a network error and tried again. nginx still refuses a request above its own limit by itself.
- **Run `migrate` before `serve`.** The server keeps the day of each device's last sync, and the last message of a pairing until the device signs in.
- **You can allow records of up to 8 MB without a new version of the app**, when it keeps the standard value of `Config::max_record_bytes`. Each device says how much it takes, so no page is too large for it. A larger record stops nothing: the device keeps what it had, and its report counts it. [How to raise the limit](https://github.com/mpereira/bellhop/blob/main/docs/server.md#larger-records).
- **The server refuses `account_devices = 1`**, because the recovery words count too and nobody could make an account.
- **From this release on, a server says whether it or the app is too old** when they do not speak the same protocol. In a pairing, the new device says that one of the two apps needs an update. Version 0.2 does not know this yet: between 0.2 and 0.3, the server only says that it does not understand the request.
- A device that asks too often hears in `Retry-After` when to come back, and the first line of the log has the `protocol`.
- `purge` no longer says that it is still running when it notices a restore first, or when it starts right after `restored`.
- The error messages and the server's help use the words of the guides, such as "keychain item", "file store" and "recovery words". Whoever compares their text finds other ones.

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
