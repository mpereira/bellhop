# Connect your app

Everything to know before calling [`bellhop-sync`](https://docs.rs/bellhop-sync), alongside [the readme](../README.md#connect-your-app). In diagrams, rounded boxes are your app and rectangular boxes are Bellhop.

## One object from start to end

**Create one `Bellhop` instance at app startup and keep it**, even when no account is configured. Nothing else should touch the keychain item or the state file.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 48}}}%%
flowchart LR
  off(["Off<br/>no keychain item"]):::plain -->|"create"| making(["Creating<br/>no yes from the server yet"]):::device
  making -->|"the answer, or wait_setup(),<br/>or retry_with_invite()"| on(["On<br/>account() gives the Account"]):::device
  off -->|"join"| joining(["Joining<br/>nobody has said yes yet"]):::device
  joining -->|"wait_setup()"| on
  off -->|"recover with the words"| on
  on -->|"disconnect"| off
  making -->|"cancel_setup"| off
  joining -->|"cancel_setup"| off
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Situation | What to call |
| --- | --- |
| Your app starts | Call [`start_sync()`](#when-to-sync) once, and keep what it returns. While sync is off it leaves the keychain alone, so the OS shows no prompt. After an error of the keychain, it looks again. |
| Your app decides by itself when to sync | Call `sync_if_on()` instead, from a thread of your own. **Do not ask `is_on()` first**, because after an error of the keychain that says no until somebody has looked. |
| A window, an icon or a menu shows what sync does | Call [`status()`](#what-to-show), which never waits. For a plain yes or no there is `is_on()`. |
| User opens sync settings | Call `setup_stage()`, which reads the keychain for the authoritative state. |
| User opens the list of devices | Call `refresh_devices()`. Without a network, `Account::devices` has the last known list. |
| `setup_stage()` returns `On`, and then `is_on()` says no | The account is from before your app was installed again, because the keychain outlives the app. Ask your user: `account()` goes on with it, and `disconnect()` starts over. `start_sync()` leaves it alone before that. |
| `setup_stage()` returns `Creating` or `Joining` (even after a restart) | Call `wait_setup(&cancel)` to resume with the server without asking your user to retype anything. |
| User cancels a setup | Call `cancel_setup()`. It ends a creation, a pairing or a recovery, and **never an account**. If it returns `On`, the yes came first. |
| User wants fresh recovery words during a creation | Call `cancel_setup()` first. **Show new recovery words only after it succeeds**, or a restart could resume the old ones. |
| User turns sync off | Call `disconnect()` outside any `RecordStore` callback (it waits for any active sync to finish). Local data stays untouched; other devices still see this device until removed. |
| Many deletions wait for a yes | Take the `Account`, show `SyncReport::paused`, and call `approve_deletes` on that same `Account`. **Do not take a new one after the answer**, because another account can be on by then, with as many deletions that wait |
| User deletes the entire account | Call `delete_account(&account, &cancel)` with the account your user confirmed. Sync is off here afterwards. `DeleteAccountOutcome::GoneOrRemoved` means either the account was already deleted or this device was removed; explain both. After an error, call it again with the same account. |
| Any call returns an error | Ask [`error.action()`](#after-an-error). |

## Where the records are

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 280}}}%%
flowchart TB
  q{"Does your app have<br/>a storage of its own?"}:::plain
  q -->|"no"| own["bellhop.kv()<br/>keeps them in data.db"]:::server
  q -->|"yes"| trait("Your app implements<br/>the trait RecordStore"):::plain
  own --> sync["start_sync() takes both kinds"]:::server
  trait --> sync
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

`bellhop.kv()` needs no account. Its calls never wait for a request, and turning sync off or joining another account changes no record.

| Two devices edit one record | What happens |
| --- | --- |
| `ConflictPolicy::keep_one()` | The version that the server had first stays on all devices, such as for a setting. **The other one is gone**, and `SyncReport::replaced` names its key on the device that had it |
| `ConflictPolicy::keep_both()` | The version of this device keeps its key, and the other one gets a new one: `trip (from Phone 3f9a1c)`, or another UUID when the key is one. For a list that your user sees |
| `ConflictPolicy::merge_with(…)` | Your function gets the version that both started from, when this device still has it, and then both edits. When it returns nothing, both stay |

| Situation | What to do |
| --- | --- |
| Your app has more than one collection | **Give each one a name of its own.** Two with one name overwrite each other's edits. `bellhop.kv()` and `bellhop.synced_folder()` refuse a name that is open, with `Error::CollectionOpen`, until all clones that hold it are dropped. That includes the thread of `start_sync()`, which first ends its sync. `start_sync()` and `sync_if_on()` refuse a `RecordStore` of your own with the name of another one in the list, or of one that is open |
| Your app has records from before Bellhop | Call `put_if_new` for each of them before the first sync, which says whether it was new, and remove the old storage last. After a stop in between, do it all again: it replaces no edit, and brings back nothing that your user deleted since |
| Your user makes a record, such as a bookmark | Call `put` |
| Your user saves a text that stood open in an editor | Call `put_if_unchanged` with the `ContentHash::of` what the editor read, or with `None` when there was no record. On `ChangedLocally` nothing was saved, because another device has changed or deleted the record meanwhile. **Read it again and show both**, or merge them. With `put`, the edit of the other device would be gone. `delete_if_unchanged` does the same for a deletion |
| A window shows the records | Read them again each time `start_sync()` tells of a new status, also after an error. A sync that stopped can have changed some |
| A backup of your app | **`data.db` is your user's only copy.** Copy it while your app is closed, or with the backup of SQLite. **After a backup came back, delete `state.db` with its `-wal` and `-shm` before the next start**, also when all files come from one backup. Else old texts can go out as new edits. Then call `account()` once, as after a new installation |
| The records are files that your user can see | See [below](#files-that-other-programs-change-too) |
| Your app encrypts what it stores | Implement `RecordStore`. `data.db` is as readable as any database of your app |

### Files that other programs change too

**A file that is not there can be deleted, or away for a moment.** With `bellhop.synced_folder()` your app says which files there are, and Bellhop tells one from the other. It also reads only what has changed:

```rust
impl FolderStore for MyNotes {
    fn scan(&self) { … }                              // each record with a file, and its path
    fn read(&self, name) { … }                        // these four are as in RecordStore
    fn apply_write(&self, name, content, expected) { … }
    fn apply_delete(&self, name, expected) { … }
    fn merge(&self, conflict) { … }
    fn back_up(&self, name, old) { self.backups.save(&self.path(name)?, old) }
    fn delete_after(&self) { Duration::from_secs(60) } // zero, when only your app writes there
}

let backups = BackupDir::new(dir, keep_for);          // for what other devices replace or delete
let notes = bellhop.synced_folder("notes", MyNotes { backups, … })?;
```

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 280}}}%%
flowchart TB
  f[["Is the file there?"]]:::check
  f -->|"yes"| k(["The record is there"]):::device
  f -->|"no"| u[["Did the app call<br/>mark_deleted()?"]]:::check
  u -->|"yes"| d(["Deleted on all devices"]):::device
  u -->|"no"| p[["Is the same folder there?"]]:::check
  p -->|"no"| w(["It waits, and is in failed"]):::device
  p -->|"yes"| m[["Away for delete_after()?"]]:::check
  m -->|"yes"| d
  m -->|"no"| y(["There, as before"]):::device
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
```

| Situation | What to do |
| --- | --- |
| The folder is not the right one, such as when a drive is not there | `scan` returns an error, and the sync stops. Look for a file of your own in it. Else each record waits by itself, and the report names them all |
| No sync finds a file for the whole `delete_after()` | It counts as deleted, also when it was there for a moment in between. Once it is back, it is a record again. A file that nobody could read, or that a sync was writing when it stopped, is written again instead |
| A copy of the whole drive is there in its place, block by block | Nothing tells it from the drive itself. A file that is newer than the copy counts as deleted. [Many at once](#settings) wait for a yes |
| Two files have one id, or a file cannot be parsed | Put the reason into `FoundFile::problem`. Nobody replaces or deletes the record, no edit of it goes out, and the reason is in `SyncReport::failed` |
| A file is too large for one record, such as a photo | It stays on this device, and the other files go on. `SyncReport::no_room` names it at each sync, and `status()` shows it. When an older version of it was sent, the other devices keep that one |
| Your user deletes a note in your app | Delete the file, and then call `notes.mark_deleted(name)`. So it counts at once |
| Your user deletes a whole subfolder outside of your app | Its records wait, because a drive can have been there. They also wait when a new folder has its name. Call `mark_deleted()` for each of them once your user says so |
| Your app writes a file | Write a new file and move it to its place, or a stop leaves half a note |
| A name becomes a path | **Names come from other devices.** Check that the path stays in the folder, also when a link is on the way. [The example](../crates/bellhop-sync/examples/folder.rs) does it in `file_in` |
| A note stands open in an editor of your app | Save it as `apply_write` does: look whether the file still says what the editor read, and write only then, both under one lock with `apply_write` and `apply_delete`. **Otherwise read it again and show both**, or an edit of another device is gone |
| Your app syncs only when your user asks, and then ends | It has to see that a file is missing for the whole `delete_after()`. Call `list()` first, and wait that long when a file is not there. The example does it in `sync` |
| Another program keeps a file open while it writes | A version from another device can take the file's place meanwhile, and the rest of the text goes under. No file system prevents that for every program |
| A file is away at the first look that Bellhop ever takes at it, and comes back right after a sync | It can happen on a new device, or after its state file was lost. When another device has a file of the same name, the sync writes that one here, and then the other program puts its own over it. **The text of the other device is lost, unless that device also uses `bellhop.synced_folder()`** and so makes a backup. To make it much less likely, call `list()` a few times before the first sync, some seconds apart. A file that it has found once is safe |
| Your app runs on Windows | An edit that keeps the size of the file and sets its time back is not noticed. On the other systems it is |

#### Backups of files

**Bellhop can be wrong about a deletion, so no file goes without a backup.** Before a change from another device replaces or deletes a file, it calls `back_up`:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 280}}}%%
flowchart TB
  c(["Another device changed or deleted the file"]):::device
  c --> k[["Could your app copy the file?"]]:::check
  k -->|"yes"| o("The copy is a backup"):::plain
  o --> n(["The change is here"]):::device
  k -->|"no"| s(["The file stays as it is, and is in failed"]):::device
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Question | Answer |
| --- | --- |
| Where do they go? | `BackupDir` puts them into a folder that your app names, and each into a folder of its own there. It must not be a part of what syncs. Your app can also write `old` to a place of its own, such as the Trash of the system. **It never moves or changes the file itself**, or the change does not come through |
| What is in one? | `old`, which is what `read` gave for the file. When your `read` leaves something out, the backup does too |
| How does your user get one back? | Show them by name and by the time of the file, which says when the copy was made. Copy the one that your user picks to its old place or beside it, and the next sync sends it as an edit |
| When may they go? | `BackupDir` deletes them after `keep_for`, such as 30 days, at the next backup. No sync reads them, so your app can delete them earlier. Until then a note that your user deleted on one device is still on the others |
| How much space do they take? | The size of each old version. The same content is there once |

## SQLite

A binary can link SQLite only once. If your app depends on `rusqlite` directly, match the minor version used by `bellhop-sync` (currently `0.43`); Cargo fails the build if they differ.

## Settings

`Config::new(server, folder)` is the **standard set**: one value for each setting, matching [the example server config](../crates/bellhop-server/bellhop.example.toml). Change what your app needs otherwise, and keep the rest:

```rust
let config = Config {
    device_name: name_from_the_system,
    ..Config::new("https://sync.example.com", data_folder.join("sync"))
};
let bellhop = Bellhop::open(config, YourKeychain)?;
```

| Setting | Standard set | What it does |
| --- | --- | --- |
| `Config::server` | yours | Address for `create_account` and `start_recovery`. A pairing code brings its own. If your user types the address, leave it empty and call `create_account_at` and `start_recovery_at`. |
| `Config::data_dir` | yours | A folder in your app's data directory managed exclusively by Bellhop, and never a folder for caches. The state file `state.db` can go: then the next sync re-compares everything, and a deletion that was not sent yet comes back. **`data.db` has the records of [`bellhop.kv()`](#where-the-records-are), and is their only copy.** |
| `Config::device_name` | the kind of device, such as "Mac" | Initial name when joining the account. **Set the system's name for the device if you can read it**, or two phones look the same. Later changes go through `Account::rename_device`. |
| `Config::request_timeout` | 60 seconds | Per-request timeout including response body. A first-sync page can reach 11 MB, and the largest record needs as much. |
| `Config::max_answer_bytes` | `24_000_000` | Maximum accepted response size. The device asks for pages that fit. [Two other answers](server.md#limits) have to fit by themselves (5.4 MB with the example config). |
| `Config::padding_bytes` | `256` | Rounds encrypted record sizes up to hide exact lengths from the server. Larger values hide more at the cost of space. |
| `Config::max_record_bytes` | `8_000_000` | Maximum encrypted record size that this device takes. For what it sends, the server's limit counts too. A larger record [stays as it was here](#a-record-that-is-too-large). |
| `Config::delete_pause_count` | `20` | Minimum deletion count (per collection, inbound and outbound separately) that pauses for user confirmation. |
| `Config::delete_pause_percent` | `50` | Same threshold as a percentage of the collection. A single deletion never pauses. |
| `Config::edit_delay` | 2 seconds | How long [`start_sync()`](#when-to-sync) waits after an edit, so that several edits go together. |
| `Config::foreground_interval` | 5 seconds | How often it looks for changes of other devices while your user is at the app. Each look is two requests when nothing has changed. |
| `Config::background_interval` | 60 seconds | The same while your user is not there, and after an error. |

`Bellhop::open` returns `Error::Config` for values that cannot work: an empty device name, a record size with no room for one padded record, an answer size with no room for a pairing (`2 * max_record_bytes` plus 1,500 bytes, plus one third), or a look every 0 seconds. An app with its own HTTP calls `Bellhop::open_with` and passes a function that turns an address into its `Transport`.

## When to sync

**`start_sync()` syncs from a thread of its own, until you drop what it returns:**

```rust
let sync = bellhop.start_sync(vec![Arc::new(notes)], move |status| window.show(status))?;

sync.mark_edited();           // after an edit in a storage of your own
sync.sync_now();              // "Sync now", or the network is back
sync.set_foreground(false);   // your user leaves the app, and true when they come back
sync.cancel_current_sync();   // stops the sync that runs
```

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 20, "rankSpacing": 32, "wrappingWidth": 260}}}%%
flowchart TB
  start(["Sync is on: your app starts,<br/>or a new account"]):::device --> s(["Sync"]):::device
  s --> u[["Can only your user help?<br/>UpdateApp, ResetSync, or<br/>the device was removed"]]:::check
  u -->|"no"| r[["Did it work?"]]:::check
  u -->|"yes"| p(["Wait for an edit<br/>or a click"]):::device
  r -->|"yes"| t(["Wait 5 seconds, or 60 while<br/>your user is not there"]):::device
  r -->|"no"| e(["Wait 60 seconds, or longer<br/>when the server says so"]):::device
  t --> again(["Sync again"]):::device
  e --> again
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
```

| What comes meanwhile | When it syncs |
| --- | --- |
| An edit in `bellhop.kv()`, which it sees by itself, or `mark_edited()` | 2 seconds after the first edit, so a user who types starts no sync at each letter. An edit during a sync gets another one |
| `set_foreground(false)` with an edit that waits | At once, before a phone stops your app |
| `sync_now()` | At once, and as the only one also before the time that a busy server named |
| Sync is off | Not at all. A new account wakes it |

The second argument gets each new [`status()`](#what-to-show), on that thread. It may call everything, also `disconnect()`. A panic in it or in a collection ends the thread, and then nothing syncs until your app calls `start_sync()` again.

## What to show

**`bellhop.status()` is one value for the whole window.** It answers at once, also during a sync, and reads no keychain:

```mermaid
%%{init: {"look": "classic"}}%%
stateDiagram-v2
  [*] --> Off
  Off --> SettingUp: create or join
  SettingUp --> Idle: the server said yes
  SettingUp --> Off: cancel_setup
  Idle --> Syncing: a sync begins
  Syncing --> Idle: it worked, or somebody stopped it
  Syncing --> Failed: an error, with its action
  Failed --> Syncing: the next sync
  Idle --> Off: disconnect
  Failed --> Off: disconnect
```

```rust
let status = bellhop.status();
match status.state {
    SyncState::Off => show_off(),
    SyncState::SettingUp => show_setup(), // wait_setup() goes on
    SyncState::Idle => show_last_sync(status.last_sync),
    SyncState::Syncing => show_syncing(),
    SyncState::Failed(action) => show(&action.to_string(), action),
}
for problem in status.problems() {
    show_problem(problem.collection.as_deref(), problem.record.as_deref(), &problem.sentence);
}
```

| Situation | What it says |
| --- | --- |
| An edit since the last sync | `Idle`, and `last_sync` is older than the edit. Show it as a time, and never as "all synced" |
| A sync every 5 seconds | `Syncing` for a moment each time. Show it only after a second, or an icon flickers |
| A record is too large, or a deletion waits for a yes | `Idle`, with the new time and a problem. It names the collection, and the record when it is about one |
| Your app starts again after an error | `Idle`, with the older time, until the first sync says the error again |
| The keychain is locked at the first sync | `Failed(PromptUser(Storage))` |
| `report` and `recovery_words` | Are there after the first sync since the start of your app |
| Your app starts after a crash in the middle of a setup or of turning sync off | `open` has looked into the keychain once, so this says what is there. With a locked keychain it says `Failed(PromptUser(Storage))`, and the next `sync_if_on()` looks again |

An action and a problem have a sentence in English for your user. For another language, match on the action and write your own.

## The list of devices

`Account::devices` returns the list offline as well as online. Display four fields per device:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 36}}}%%
flowchart LR
  d(["A device"]):::device --> n("Name: iPhone"):::plain
  d --> c("Code: K7M"):::plain
  d --> w("This one, or new"):::plain
  d --> s("Last synced: December 12"):::plain
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Field | Why show it |
| --- | --- |
| `Device::name` | Operating systems often report identical defaults like "iPhone", so two devices frequently share a name. |
| `Device::short_id` | Three characters distinguishing devices with the same name. Each device displays its own code for comparison before removal. With 10 devices, about 1 in 90 accounts has a collision. |
| `Device::is_this_one`, `Device::is_new` | Marks devices added by another device. Call `Account::acknowledge_devices` once your user acknowledges a new device. |
| `Device::last_synced` | Helps spot abandoned devices sharing a name. Stored as a UTC day; compare against today in UTC. Returns `None` until the first sync/membership change after startup or for devices that never synced, and may lag by one sync for the current device. |

**Allow renaming any device** via `Account::rename_device`. Names live inside the account's encrypted membership state, so renaming requires the server and propagates on other devices' next sync. `Error::Outdated` means the device was removed; refresh the list. Truncate displayed names cleanly in UI, since a modified client can write long or unusual strings.

**Always pass the device ID to Bellhop, never the device code**, because codes can collide. A device that pairs again receives a new ID (and usually a new code); its old entry stays listed until removed.

## How often a sync calls `list`

Typically once per sync (twice when remote changes arrive), though retries can call it more often. **`list` must be fast**: cache each record's hash and recompute it only when the record changes.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  d["Download"]:::server --> n{"Something new?"}:::server
  n -->|"yes"| l1("list, once"):::plain --> a["Apply it"]:::server --> l2
  n -->|"no"| l2("list, once"):::plain
  l2 --> u["Upload what differs"]:::server
  u -->|"something had to go first:<br/>up to 3 times more"| l2
  u -->|"another device wrote meanwhile:<br/>all of it again, up to 10 times"| d
  u --> e["Done"]:::server
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Scenario (single pass) | Calls to `list` |
| --- | ---: |
| No remote changes | 1 |
| Remote changes arrived | 2 |
| Old versions or missing files repaired first | up to 5 |
| Send-only collection awaiting server confirmation | +1 |
| Receive-only collection waiting for its sender | 0 |

## When two edits conflict

With `bellhop.kv()` this is [done for you](#where-the-records-are). Else Bellhop calls `merge`. Either return a combined result or keep both versions by placing the remote edit in a conflict copy. Two helpers name that copy:

| Record names in your app | Helper | The copy |
| --- | --- | --- |
| UUIDs | `conflict.keep_both_uuid()` | Another UUID |
| Files, such as `plan.md` | `conflict.keep_both_suffixed()` | `plan (from Phone 3f9a1c).md` |

For any other kind of name, build the copy yourself:

```rust
fn merge(&self, conflict: &Conflict<'_>) -> Result<MergeOutcome, BoxError> {
    // Example for an app whose record names are numbers.
    let copy = (conflict.copy_number >> 64).to_string();
    Ok(MergeOutcome::KeepBoth { copy, content: conflict.remote.to_vec() })
}
```

| Rule | Why |
| --- | --- |
| **Derive `copy` from `conflict.copy_number`** | The same conflict always gets the same number (even across crashes or restores), so retries find the same copy. Each device has its own numbering. |
| **Derive `content` strictly from `conflict.remote`** | You may include fields like `conflict.device` or the ID, but avoid volatile values like today's date, which would produce duplicate copies after a crash. |
| **Only one may stay?** | Return `Ok(MergeOutcome::KeepRemote)`. The local version is gone, and `SyncReport::replaced` names the record. |
| **Need to defer?** | Return `Ok(MergeOutcome::Later)`. Nothing is dropped; the record appears in `SyncReport::undecided` and `merge` runs again next sync. |
| **Something went wrong?** | Return an error. Both versions wait, `SyncReport::failed` has the reason, and `merge` runs again next sync. |
| **Name collisions** | You do not need to check whether `copy` already exists. Bellhop calls `merge` up to 10 times with different numbers to pick a free name. |

## A record that is too large

A server can allow larger records than an older version of your app takes. That version goes on with all others:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  r[/"A record of 9 MB"/]:::cipher --> q[["Larger than<br/>max_record_bytes?"]]:::check
  q -->|"no"| a("Your app gets it"):::plain
  q -->|"yes"| k("The device keeps what it had,<br/>and counts it in too_large"):::plain
  k -->|"your user updates the app"| q
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
```

| While it waits | |
| --- | --- |
| `SyncReport::too_large` is above 0 | Tell your user: "Update the app to get all records". `needs_attention` is true |
| Your user edits that record here | The edit stays on this device, and goes over nothing. After the update it meets the other version, as in any conflict |

## After an error

**No error loses data, and each one says what to do now.** One `match` on `error.action()` serves every call. It needs no branch for others, so a new action breaks your build and not your app:

```rust
match error.action() {
    ErrorAction::RetryLater => show_offline(error.retry_after()),
    ErrorAction::PromptUser(reason) => ask(reason),
    // One branch for each row below.
}
```

| `ErrorAction` | Your app |
| --- | --- |
| `RetryLater` | Makes the same call again by itself. `error.retry_after()` is one second to one day, when a busy server says it |
| `UpdateApp` | Asks your user to update it. **Never offer `disconnect()` here**: the account is good |
| `UpdateServer` | Says that the server needs an update |
| `ResetSync` | Says that sync has to be set up again, and calls `disconnect()` after a yes |
| `RefreshAndRetry` | Calls `refresh_devices()`, and shows the list again |
| `PromptUser(reason)` | Asks your user, see the next table |
| `Ignore` | Does nothing. Somebody turned sync off or stopped the call |
| `Fatal` | Shows the error, and keeps it for a report. An `Error::Collection` is your own, so your app knows more. A state file that is damaged is no reason for `disconnect()` |

| `PromptReason` | Your user |
| --- | --- |
| `Address` | Types the server's address again |
| `NewInvite` | Asks for another invite. `retry_with_invite` goes on with **the same recovery words** |
| `Words` | Types the recovery words again, and keeps every paper |
| `Answers` | Compares the paper with `prepare_recovery_words()` once more, and types the three words again. After a restart of your app these are other words |
| `WordsInUse` | Has an account with these words: `start_recovery` opens it. Or begins with other words |
| `NewWords` | Reads what `recovery_words_status()` says about the papers, and then writes down others from `prepare_recovery_words()` |
| `Name` | Types a name for the device |
| `Code` | Scans or copies the pairing code again |
| `NewCode` | Shows a new code on the old device. This pairing is over |
| `TooManyDevices` | Removes a device first |
| `RecoverAgain` | Looks at the devices again, which have changed: call `start_recovery` |
| `AlreadyOn` | Has sync on this device. After a removal, `disconnect()` comes first |
| `OtherDeviceFirst` | Syncs another device first. When there is none, recovers the account |
| `Removed` | Hears that this device was removed, or the account was deleted. **The server can lie, so ask before `disconnect()`** |
| `Storage` | Makes room on the disk or unlocks the keychain. Then the same call again |
| `NoRoom` | Makes room in the account for this file |

If a reply is lost after the server already applied a write, retry with the exact same arguments where required:

| Call | Retry behavior |
| --- | --- |
| `Bellhop::create_account` | Repeat the same inputs after `Error::SecretStore` or `Error::State`. After a lost network reply, call `Bellhop::poll_setup` (even after restart) while `Bellhop::setup_stage` returns `Creating`. |
| `Bellhop::replace_recovery_words` | Retry with the same words that your user typed; your user keeps every paper until it succeeds ([see below](#while-recovery-words-are-replaced)). |
| `Recovery::finish_keeping` | Retry with the same kept-device list ([see below](#while-an-account-is-recovered)). |
| `Bellhop::delete_account` | Retry with the same `Account`. It never deletes an account that came later. |
| `Account::sync`, `Account::remove_device` | Safe to call again directly. |

### While a device is added

Each device has calls that wait. **They ask twice a second, or when a busy server says, and go on after a lost request**, so your app needs no loop with a timer. Call them on a thread of their own, and end them with a `CancelToken`:

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant O as Old device
  end
  box rgba(37,99,235,0.2)
  participant N as New device
  end
  Note over O: start_pairing() gives the code
  Note over N: join_account(code)
  loop wait_setup() until Done
    N->>N: Waiting: shows that it waits
    O->>O: wait() gives the Joiner
    N->>N: Compare(digits): shows them
    Note over O,N: Your user compares the digits,<br/>and says yes on the old device
    O->>O: confirm()
    N->>N: Done(account)
  end
```

| `Bellhop::wait_setup` returns | Your app |
| --- | --- |
| `SetupProgress::Waiting` | Shows that it waits |
| `SetupProgress::Compare(digits)` | Shows the digits until the end. They never change |
| `SetupProgress::Retrying` | Says that it goes on trying, because the server gives no answer or is busy, and **leaves the digits on the screen**. The next return is what holds then |
| `SetupProgress::Done(account)` | Is done |

It returns only when there is something new, and after an error or a cancel it says what holds once more. So a page that opens again shows the digits again. **The new device survives restarts at any point:** `setup_stage()` returns `Joining`, and `wait_setup` returns the same digits again or the `Account`. After the yes there is no time limit. The old device keeps nothing: if it restarts before the yes, show a new code.

Two things that [the action](#after-an-error) alone does not say:

| Device | Case |
| --- | --- |
| New | When your app ended the wait, the pairing goes on with the next call. `cancel_setup` ends it |
| Old | When `confirm` ended without a yes, **the new device can be in the account**. Call `refresh_devices` and look before you show a new code |

An app that draws in a loop of its own asks once with `Bellhop::poll_setup` and `Pairing::poll`. These return a lost request as an error, for which `can_retry()` is true.

`UpdateApp` from `Bellhop::join_account` means the two devices are running incompatible app versions; ask your user to update both.

Your user can cancel pairing on the new device with `Bellhop::cancel_setup`. If confirmation raced just before cancellation, the device list may contain an unused entry; remove it.

See `pair` and `join` in [the folder example](../crates/bellhop-sync/examples/folder.rs). `a_lost_request_does_not_end_a_pairing` verifies this flow when every request type drops once.

### While an account is recovered

Recovery happens in two steps so nothing changes until your user reviews the device list. Between them, `Bellhop::pending_recovery` returns the one under way, so your app does not have to keep it:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  w("Your user types<br/>24 recovery words"):::plain --> l["Bellhop::start_recovery"]:::server
  l -->|"UnknownWords"| w
  l --> d("Your app shows the devices.<br/>Which ones does your user still have?"):::plain
  d -->|"does not know one"| x("Stop. Nothing has changed"):::plain
  d -->|"names those to keep"| f["Recovery::finish_keeping"]:::server
  f -->|"can_retry, SecretStore or State:<br/>the same call again"| f
  f -->|"Outdated: the devices<br/>have changed"| l
  f --> v("An Account. Everybody else is out"):::plain
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Case | Action |
| --- | --- |
| Wrong or replaced recovery words | Prompt again. The server cannot distinguish the two. |
| Running on a previously removed device | Step 1 inspects devices while the old account is still present. Call `disconnect()` before `finish_keeping()`, or `finish_keeping()` returns `Error::HasAccount`. |
| Your user picks other devices after a failed `finish_keeping()` | `finish_keeping()` returns `Error::Outdated`, because the first try may have worked. Call `start_recovery` again and show the new list. |
| App exits before `finish_keeping()` completes | Check `Bellhop::setup_stage()`, and restart recovery if sync is off. Ignore any orphaned entry with this device's name in the list. |

### While recovery words are replaced

`Bellhop::recovery_words_status()` says when your user needs new ones. After a lost answer, the old paper or the new one can be right, so **no paper goes before Bellhop says which one counts**:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  n(["prepare_recovery_words(): the same<br/>ones until they work"]):::device --> p>"Your user writes them down,<br/>and picks three of them"]:::person
  p --> r(["replace_recovery_words(typed)"]):::device --> a[["The answer"]]:::check
  a -->|"yes"| c("Counts: destroy the<br/>papers from before"):::plain
  a -->|"none"| u("Unsure: keep every paper"):::plain
  a -->|"another device<br/>was first"| v("Void: destroy the<br/>paper from here"):::plain
  u -->|"the same call again,<br/>or the next sync"| a
  c --> e("acknowledge_recovery_words(id), once<br/>your user has read it"):::plain
  v --> e
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef person fill:#fde047,stroke:#a16207,color:#422006
```

Show both answers of `recovery_words_status()`, because a device can be removed while a paper is unsure:

| `recovery_words_status().state`: what to do | |
| --- | --- |
| `Current` | Nothing |
| `Exposed` or `Missing` | Write down new words |
| `Replaced(id)` | Another device has new words. Your user has them, or writes down new ones |

| `recovery_words_status().written`: what this device showed | Tell your user |
| --- | --- |
| None | Nothing |
| `WrittenWords::KeepAll` | "Keep every paper" |
| `WrittenWords::KeepNewest` | "The newest paper that you wrote on this device counts. Destroy the ones that you wrote before it" |
| `WrittenWords::DiscardAll` | "The paper that you wrote on this device does not count" |

It says what this device last heard, so call `refresh_devices` before you show the page, and before `disconnect` while a paper is unsure. When your user has read it and has the words, call `acknowledge_recovery_words` with `recovery_words_status().id`.

| Case | Action |
| --- | --- |
| Three words without a field to type in | `PendingRecoveryWords::choices` has four buttons for each. After a wrong one, show all words again, because four buttons are quickly tried out. |
| `replace_recovery_words` returns an error, whatever its action is | Your user keeps every paper, until `recovery_words_status().written` says something else. After a restart of your app, or a wrong word, show `prepare_recovery_words()` again. |
| Your user types the words from a paper | `RecoveryWords::parse` also reads a list with numbers, such as `1. word 2. word`. |

`a_paper_counts_after_every_stop` tries each place where it can stop.

## All of it in one example

[The folder example](../crates/bellhop-sync/examples/folder.rs) implements every lifecycle action as a standalone function safe to retry across dropped requests:

| User action | Function |
| --- | --- |
| Create an account or pair a device | `create`, `pair`, and `join` in [`folder.rs`](../crates/bellhop-sync/examples/folder.rs) |
| List or remove devices | `devices` and `remove` in [`devices.rs`](../crates/bellhop-sync/examples/folder/devices.rs) |
| Replace recovery words or recover an account | `new_words` and `recover` |
| Turn sync off or delete the account | `off` and `delete_account` |
