# Connect your app

Everything to know before calling [`bellhop-sync`](https://docs.rs/bellhop-sync), alongside [the readme](../README.md#the-rest-is-a-few-calls). In diagrams, rounded boxes are your app and rectangular boxes are Bellhop.

## One object from start to end

**Create one `Bellhop` instance at app startup and keep it**, even when no account is configured. Nothing else should touch the keychain item or the state file.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 40, "rankSpacing": 40, "wrappingWidth": 280}}}%%
flowchart TB
  off(["Off<br/>no keychain item"]):::plain
  making(["Creating<br/>no yes from the server yet"]):::device
  joining(["Joining<br/>nobody has said yes yet"]):::device
  on(["On<br/>every call works"]):::device
  left(["Leftover<br/>your user says what now"]):::device
  off -->|"create"| making
  off -->|"recover with the words"| on
  off -->|"join"| joining
  making -->|"the answer, start_sync(),<br/>or retry_with_invite()"| on
  joining -->|"wait_setup()"| on
  on -->|"your app is<br/>installed again"| left
  left -->|"resume_account()"| on
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

**Back to Off** go `cancel_setup()` from Creating and Joining, and `disconnect()` from On and Leftover.

**Without an account, five calls still answer:** `setup_stage()`, `is_on()`, `status()`, `current_account()` and `sync_if_on()`. Every other call about the account fails with the action `Ignore`. A call that asks the server takes a `CancelToken` as its last argument, so a button can stop it.

| Situation | What to call |
| --- | --- |
| Your app starts | Call [`start_sync()`](#when-to-sync) once, and keep what it returns. While sync is off it leaves the keychain alone, so the OS shows no prompt. After an error of the keychain, it looks again. It also [finishes a new account](#while-a-new-account-is-made) that was cut off. |
| Your app decides by itself when to sync | Call `sync_if_on()` instead, from a thread of your own. **Do not ask `is_on()` first**, because after an error of the keychain that says no until somebody has looked. |
| A window, an icon or a menu shows what sync does | Call [`status()`](#what-to-show), which never waits. For a plain yes or no there is `is_on()`. |
| User opens sync settings | Call `setup_stage()`, which reads the keychain for the authoritative state. |
| User opens the list of devices | Call `refresh_devices()`. Without a network, `devices()` has the last known list. |
| `setup_stage()` returns `Leftover` | The account is from before your app was installed again, because the keychain outlives the app. Ask your user: `resume_account()` goes on with it, and `disconnect()` starts over. Nothing syncs before that. A setup that was not finished is over then, and the stage is `Off`. |
| `setup_stage()` returns `Joining` (even after a restart) | Call `wait_setup(&cancel)` to resume with the server without asking your user to retype anything. |
| `setup_stage()` returns `Creating` (even after a restart) | Nothing: `start_sync()` goes on by itself. A page that waits for the account, or an app without `start_sync()`, calls `wait_setup(&cancel)`. |
| User cancels a setup | Call `cancel_setup()`. It ends a creation, a pairing or a recovery, and **never an account**. If it returns `On`, the yes came first. |
| The page with the first recovery words opens | Call `prepare_first_recovery_words()`, and show what it returns. [They are the same words while their account is being made](#while-a-new-account-is-made). It ends any other unfinished setup by itself, so do not open this page when your app starts and the stage is `Creating`. |
| User turns sync off | Call `disconnect()` outside any callback of a `RecordStore`, a `FolderStore` or `merge_with`. It stops a sync that runs and waits for the step under way, so your app cancels nothing first. Only a sync of its own, from `sync_if_on`, reads a new large file to the end unless you cancel its `CancelToken`. Local data stays untouched; other devices still see this device until removed. |
| Many deletions wait for a yes | Show `SyncReport::paused`, and call `approve_deletes` with **the same value that your user saw**. It knows its account and its records, so a late yes deletes nothing else. When other deletions wait by then, also as many, the next report asks again. It is small, and goes to a window and back as JSON |
| User deletes the entire account | Take `current_account()` before you ask, and call `delete_account(&account, &cancel)` after the yes. Sync is off here afterwards. `DeleteAccountOutcome::GoneOrRemoved` means either the account was already deleted or this device was removed; explain both. After an error, call it again with the same value. |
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
| Your app has more than one collection | **Give each one a name of its own.** Two with one name overwrite each other's edits. `bellhop.kv()` and `bellhop.synced_folder()` refuse a name that is open, until all clones that hold it are dropped. That includes the thread of `start_sync()`, which first ends its sync. `start_sync()` and `sync_if_on()` refuse a `RecordStore` of your own with the name of another one in the list, or of one that is open |
| Your app has records from before Bellhop | Call `put_if_new` for each of them before the first sync, which says whether it was new, and remove the old storage last. After a stop in between, do it all again: it replaces no edit, and brings back nothing that your user deleted since |
| Your user makes a record, such as a bookmark | Call `put` |
| Your user saves a text that stood open in an editor | Call `put_if_unchanged` with the `ContentHash::of` what the editor read, or with `None` when there was no record. On `ChangedLocally` nothing was saved, because another device has changed or deleted the record meanwhile. **Read it again and show both**, or merge them. With `put`, the edit of the other device would be gone. `delete_if_unchanged` does the same for a deletion |
| A window shows the records | Read them again each time `start_sync()` tells of a new status, also after an error. A sync that stopped can have changed some. With many records, there is [a shortcut](#which-records-to-read-again) |
| A backup of your app | **`data.db` is your user's only copy.** Copy it while your app is closed, or with the backup of SQLite. **After a backup came back, delete `state.db` with its `-wal` and `-shm` before the next start**, also when all files come from one backup. Else old texts can go out as new edits. Then call `resume_account()` once, as after a new installation |
| The records are files that your user can see | See [below](#files-that-other-programs-change-too) |
| Your app encrypts what it stores | Implement `RecordStore`. `data.db` is as readable as any database of your app |
| A record in your own storage cannot be read now | Return `RecordState::Blocked` with the reason in `list`. Nobody replaces or deletes the record, and the reason is in `SyncReport::failed` |
| Only one device writes a collection, and the others show it | `RecordStore::direction` returns `SendOnly` on that device, and `ReceiveOnly` on the others. They get nothing before the first one has synced. Until then `SyncReport::waiting` names the collection, and `status()` shows no problem |

### Files that other programs change too

**A file that is not there can be deleted, or away for a moment.** With `bellhop.synced_folder()` your app says which files there are, and Bellhop tells one from the other. It also reads only what has changed:

```rust
impl FolderStore for MyNotes {
    fn scan(&self) { … }                              // each record with a file, and its path
    fn read(&self, name) { … }
    fn back_up(&self, old) { self.backups.save(old) }
    fn apply_write(&self, name, content, expected) { … }
    fn apply_delete(&self, name, expected) { … }
    fn merge(&self, conflict) { … }                   // this one and the two above, as in RecordStore
    fn path_of(&self, name) { … }                     // optional: where a large file belongs
    fn auto_download(&self, file) { file.size < MAX } // optional: which large files come by themselves
    fn delete_after(&self, name) {                    // optional: how long a file is away until it counts as deleted
        if self.holds(name) { DAY } else { HOUR }     // longer for a file that your app asks your user about
    }
}

let backups = BackupDir::new(dir, keep_for, max);     // for what other devices replace or delete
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
  p -->|"no"| w(["It waits. Ask your user,<br/>when it is in the report"]):::device
  p -->|"yes"| m[["Away for delete_after()?"]]:::check
  m -->|"yes"| d
  m -->|"no"| y(["There, as before"]):::device
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
```

| Situation | What to do |
| --- | --- |
| The folder is not the right one, such as when a drive is not there | `scan` returns an error, and the sync stops. Look for a file of your own in it. Else each record waits by itself, and the report names them all |
| No sync finds a file for the whole `delete_after()` | It counts as deleted, also when it was there for a moment in between. The time begins once `scan` does not list the file, so list what is there now. Once it is back, it is a record again. A file that nobody could read, or that a sync was writing when it stopped, is written again instead |
| How long can a file be away? | `delete_after(name)` says it for each file, with the name of the record, as in your `scan` and in the reports. **The name can be new to your app**, when the record came from another device and its file could not be written. The default is one hour. Give a longer time to a file that your app holds for a while, and zero only when nobody but your app writes in the folder. Bellhop asks at each look for each file that it does not find, so answer fast. The newest answer counts from the first look that did not find the file: a shorter one can end the wait at once |
| A copy of the whole drive is there in its place, block by block | Nothing tells it from the drive itself. A file that is newer than the copy counts as deleted. [Many at once](#settings) wait for a yes |
| Two files have one id, or a file cannot be parsed | Put the reason into `FoundFile::problem`. Nobody replaces or deletes the record, no edit of it goes out, and the reason is in `SyncReport::failed` |
| A file is too large for one record, such as a photo | Mark it as [large](#large-files-in-a-folder). Without the mark it stays on this device, and the other files go on. `SyncReport::no_room` names it at each sync, and `status()` shows it. When an older version of it was sent, the other devices keep that one |
| Your user deletes a note in your app | Delete the file, and then call `notes.mark_deleted(name)`. So it counts at once |
| Your user takes a deletion back, and your app still has the file | Put the file back, and call `sync_now()` on the guard of `start_sync()`. The old deletion ends when a sync begins, also without a network. One that a sync has sent already still arrives, and then the file comes back to the other devices |
| Your user takes a deletion back, and the file is gone | Call `notes.bring_back(name)`, and the next sync writes the server's version again. It works until a sync tries to send the deletion, so also for [one that waits for a yes](#settings) and after days without a network. **After that, the record stays deleted.** An edit that no sync has sent went with the file |
| Your user deletes a whole subfolder outside of your app | Its records wait, because a drive can have been there. [Ask your user](#a-subfolder-that-is-gone) |
| Your app writes a file | Write a new file and move it to its place, or a stop leaves half a note |
| A name becomes a path | **Names come from other devices.** Check that the path stays in the folder, also when a link is on the way. [The example](../crates/bellhop-sync/examples/folder.rs) does it in `file_in` |
| There is a link in the folder | Leave it out of `scan`, or put a reason into `FoundFile::problem`. Bellhop reads each file that `scan` returns, also behind a link |
| A note stands open in an editor of your app | Save it as `apply_write` does: look whether the file still says what the editor read, and write only then, both under one lock with `apply_write` and `apply_delete`. **Otherwise read it again and show both**, or an edit of another device is gone |
| Your app syncs only when your user asks, and then ends | It has to see that a file is missing for the whole `delete_after()`. Call `list()` first, and wait that long when a file is not there. With a large file, wait for two seconds, or an edit right after a download goes out only with the next sync. The example does it in `sync` |
| Another program keeps a file open while it writes | A version from another device can take the file's place meanwhile, and the rest of the text goes under. No file system prevents that for every program |
| A file is away at the first look that Bellhop ever takes at it, and comes back right after a sync | It can happen on a new device, or after its state file was lost. When another device has a file of the same name, the sync writes that one here, and then the other program puts its own over it. **The text of the other device is lost, unless that device also uses `bellhop.synced_folder()`** and so makes a backup. To make it much less likely, call `list()` a few times before the first sync, some seconds apart. A file that it has found once is safe |
| Your app runs on Windows | An edit that keeps the size of the file and sets its time back is not noticed. On the other systems it is |

#### A subfolder that is gone

**Bellhop never counts it as a deletion, so ask your user.** Each record that was in it is a problem of the kind `FolderGone`, also when a new folder has the place of the old one. The kind says what the server has:

| `FolderGone(…)` | What `bring_back` brings | Tell your user |
| --- | --- | --- |
| `ServerHas::Latest` | What this device last read, or something newer | "5 notes can come back" |
| `ServerHas::Older` | A version without the last edit from this device, because no sync has sent it, or because a restore of the server took it | "1 note comes back without your last edit" |
| `ServerHas::Nothing` | Nothing. The record was never sent, the server has lost its [large file](#large-files-in-a-folder), or another device deleted it without an edit from here | "2 notes cannot come back from the server" |

```rust
let (mut comes, mut missing) = (Vec::new(), Vec::new());
for problem in bellhop.status().problems() {
    match problem.kind { // with several folders, look at `problem.collection` too
        ProblemKind::FolderGone(ServerHas::Nothing) => missing.extend(problem.record),
        ProblemKind::FolderGone(_) => comes.extend(problem.record),
        _ => {}
    }
}
match ask_about(&comes, &missing) {
    Answer::BringBack => comes.iter().try_for_each(|name| notes.bring_back(name)),
    Answer::DeleteEverywhere => comes.iter().chain(&missing).try_for_each(|name| notes.mark_deleted(name)),
    Answer::Later => Ok(()), // the records wait
}
```

| Question | Answer |
| --- | --- |
| What does `bring_back` do? | The next sync writes the server's version, also a newer one, and your `apply_write` makes the folder again. A [large file](#large-files-in-a-folder) comes when `auto_download` says so, and else waits on the server |
| What if the folder is back before that sync? | Nothing is lost. An edit in it goes out, and a newer version comes |
| What if the old folder comes back later? | Its files are like any others that your user puts there. One that replaces a file from the server is an edit of it |
| Are the notes on the other devices? | Bellhop knows what the server has, and not what each device has fetched. So say what can come back, and not where else a note is: `Latest` does not mean that it is on your other devices, and `Nothing` does not mean that it is on none |
| Does it know every edit? | No. It cannot count an edit or a new record that it never read, because the folder went before the next look |
| What if another device has deleted the record? | Then it is no problem any more, and there is nothing to ask. Only one with an edit that the other device did not have is still there, as `Nothing`. It stays deleted after both calls |
| Is `mark_deleted` always the end of a record? | No, as with every deletion. When another device has edited it, and this one has not taken that in, **the edit wins** and the record comes back |
| What if this device cannot read the newest version? | Then nobody here knows what would come back. The kind is `Failed` with the reason "its folder is not there", until your user has a newer version of your app |
| What if the server went back to a backup? | For a large file that is newer than the backup, the kind is `Failed` with the same reason, because nobody here knows whether the server still has it. It ends when another device sends the file again. You can also call `bring_back`, and then the next report says whether the file is lost |
| What if the name is not such a record? | `bring_back` [takes a deletion back](#files-that-other-programs-change-too) that no sync has tried to send. Else it changes nothing, also for a file that is only away, because an editor can be about to write it |
| What if sync is off? | It changes nothing. There are no problems then either |
| Is a record missing in the list? | A file that a sync has just written says "its file is not there now" instead, until a look has read it. It comes back by itself after `delete_after()` |
| What if the whole synced folder is gone? | `scan` returns an error, and the sync stops. Once your app has made the folder again, each record is `FolderGone` |

#### Large files in a folder

**Set `FoundFile::large` for pictures, recordings and videos, and Bellhop moves them itself.** It never asks your app to read or write one. The server needs [a store for files](server.md#files).

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 280}}}%%
flowchart TB
  a(["Laptop: nobody has changed<br/>the file for 2 seconds"]):::device
  a -->|"1: its parts"| s["Server"]:::server
  a -->|"2: its record"| s
  s -->|"3: its record,<br/>with those of the notes"| b(["Phone: the record waits,<br/>and the notes go on"]):::device
  s -->|"4: its parts"| w[["Is it whole, and is the old file<br/>still as the phone knows it?"]]:::check
  b --> w
  w -->|"yes"| y("The new file is at its place,<br/>and the old one is a backup"):::plain
  w -->|"no"| n("What is there stays"):::plain
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Question | Answer |
| --- | --- |
| What does your app do? | It sets the mark in `scan`, says in `path_of` where a file belongs, and makes the backup in `back_up`, as for a note. **The name in `path_of` comes from another device**, so check it as in `apply_write` |
| Do notes wait for a video? | No. Records go first, and then files for `Config::file_time`, the small ones first. The next sync goes on at the next part, also after a restart. The reading of a new file goes on when this time is over. When sync stops meanwhile, the next one reads the file from the start |
| What if a file is not here yet? | It is **not downloaded**, and never counts as deleted. An older version of it stays at its place until the new one is whole |
| What if two devices change one? | Both stay, and the one of the other device gets a new name. `merge` is never asked |
| What if it is on both devices already? | The same content is one file. It goes up once when the second device has seen the record of the first one, and nothing comes down |
| What if your user gives it a new name? | Nothing goes up again, unless the server has deleted the file meanwhile. Another device makes the new file from its old one, and then the old one is a backup. It downloads the file once more only when the old one has gone there already, or when two files have changed their names with each other |
| Can your app change the mark? | It counts for a new file, and for one with a new content. A file that has not changed stays what it was |
| Where is it during a move? | In `.bellhop-moving` next to its place, for a moment. **Bellhop takes this folder out of what `scan` finds.** Leave it out of searches too. After a stop, the next sync finishes the move, and `disconnect` puts the old file back. When another file has its place by then, or its drive is away, the old one stays in this folder |
| What if the server has lost a file? | See [the files guide](files.md#when-the-server-has-lost-a-file) |
| Where are the parts of a download? | In `state.db-parts` next to the state file, as readable as the file itself |

#### Large files that stay on the server

**Every large file comes by itself, unless `FolderStore::auto_download` says no.** Then it stays on the server, and your app shows it in a list of its own. There is no placeholder in the folder.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 280}}}%%
flowchart TB
  r(["The record of a large file<br/>comes to the phone"]):::device --> h[["Is any version<br/>of the file here?"]]:::check
  h -->|"yes"| y("The new version comes"):::plain
  h -->|"no"| q[["Does auto_download()<br/>say yes?"]]:::check
  q -->|"yes"| y
  q -->|"no"| w["It stays on the server,<br/>and is in waiting_files()"]:::server
  w -->|"your user wants it:<br/>download()"| y
  w -->|"your user deletes it:<br/>delete_waiting()"| d(["Deleted on all devices"]):::device
  w -->|"each sync asks again"| q
  y -->|"your user needs the room:<br/>remove_download()"| w
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

```rust
let waiting = notes.waiting_files()?;             // offline too, and it can go to a window as JSON
let start = notes.read_range(&waiting[0], 0..1_000_000, &cancel)?; // for a player, on a thread of its own
notes.download(&waiting[0].name)?;                // the next sync gets it, also after a restart
if !notes.delete_waiting(&waiting[1])? {
    // Nothing was deleted: a newer version has come, or it no longer waits. Show the list again.
}
if !notes.remove_download("trip.mov", &cancel)? {  // frees its room here, on a thread of its own
    // The file stays, such as with changes that are not on the server yet. Try again after a sync.
}
```

| Question | Answer |
| --- | --- |
| Can it count as deleted? | No, however long it stays away. `mark_deleted` changes nothing either, because the file was never here |
| What if another device changes or deletes it? | The list has the new version, or no longer has the file. Nothing is downloaded |
| What if your user puts a file with its name into the folder? | With the same content, it is that file. Else both stay: **the one on the server gets a new name first**, and only then the new one goes up |
| Can your user play a video that is not here? | Yes, with `read_range`, for any part of it. **This does not download the file**: nothing goes to the disk, the last 16 MB stay in memory, and a later `download` begins at the start. Each part is checked before your app gets a byte of it |
| What does `read_range` return? | The bytes, fewer at the end of the file, and none after it. `None` when this version does not wait any more, so ask `waiting_files()` again. An error when there is no network, or when the server has lost the file or gives wrong bytes. Ask for a few MB at once, because all of them are in memory. Your app never gets a part of the range |
| Does a file from this device stay here? | Yes, until your app calls `remove_download`. `auto_download` is only about files that are not here |

**Your user can also free the room of a file that is here.** `remove_download` first asks the server whether it has the whole file, so it works only with a network.

| Question | Answer |
| --- | --- |
| Is it a deletion? | No. The file waits on the server, and the other devices keep theirs. There is no backup, because that would free nothing |
| When does it come back? | After `download`. `auto_download` is not asked about it any more, and a newer version waits too. In [one rare case](special-cases.md#a-large-file-waits-on-the-server) it comes by itself: your app stops just as a newer version arrives |
| When does the file stay? | With `false`: it has changes that are not on the server yet, is in use, or another device has just changed something, so try again after the next sync. A name without a large file here gives `false` too. With an error: the server did not answer, or it has lost a part. `Error::action` says which |
| What if a program has it open? | Windows refuses to move it, so it stays. **The other systems let it go**: a player goes on until it closes the file, but what a program writes into its open file after the removal is lost |
| What if a program saves the file again? | It is a new file under that name, as in the table above, and nothing is deleted |
| What if your user removes it on every device? | Then only the server has it, and a backup of the file store is the only other copy |

#### When a file does not move

`SyncReport::failed` names a file that Bellhop cannot move now:

| The reason says | What helps |
| --- | --- |
| There is no room on the disk | More room. [`Config::min_free_bytes`](#settings) has to stay free |
| It has a damaged file | A new version from a device that has it. The next start of your app also tries it again |
| The download was damaged here | The next start of your app tries it again. When it comes again and again, the disk is broken |
| Something else has its place | The scan does not find the file that is there, or finds it under another name. Nothing is put over it |
| This server takes no files | The server gets a [file store](server.md#files) |
| Its folder is not there | The folder went away during the move. The move goes on once it is back |
| The error of your `back_up` | The old file stays, because nothing goes without a backup |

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
| Where do they go? | `BackupDir` puts them into a folder that your app names, and each into a folder of its own there. It must not be a part of what syncs. Your app can also move `old.path` to a place of its own, such as the Trash of the system. **It never moves or changes the file of the record itself**, or the change does not come through |
| What is in one? | A file with the same name at `old.path`, with what `read` gave for the record. When your `read` leaves something out, the backup does too |
| What if your app keeps old versions itself? | Then `back_up` returns `Ok(())` at once, and nothing waits for the disk. **Only for notes**: a large file would be gone for good, so give one with `old.large` to `BackupDir` |
| What if your app moves the file itself? | It calls `sync_all()` on the file before the move, so that a power cut leaves no half of it. Bellhop does not do that for you, and `BackupDir` does |
| How does your user get one back? | Show them by name and by time. The name of its folder begins with the time of the backup, such as `2026-12-29_14-05-33_UTC`. Show it in the time of the device. Copy the one that your user picks to its old place or beside it, and the next sync sends it as an edit |
| When may they go? | `BackupDir` deletes them after `keep_for`, such as 30 days, at the next backup of the same kind, a note or a large file. No sync reads them, so your app can delete them earlier. Until then a note that your user deleted on one device is still on the others |
| How much space do they take? | The size of each old version. The same file with the same content is there once. `max` is the limit for large files alone: the oldest go first, and the newest stays. Notes go only by age |

## SQLite

A binary can link SQLite only once. If your app depends on `rusqlite` directly, match the minor version used by `bellhop-sync` (currently `0.43`); Cargo fails the build if they differ.

## Settings

`Config::new(folder)` is the **standard set**: one value for each setting, matching [the example server config](../crates/bellhop-server/bellhop.example.toml). Change what your app needs otherwise, and keep the rest:

```rust
let mut config = Config::new(data_folder.join("sync"));
config.device_name = name_from_the_system;
let bellhop = Bellhop::open(config, YourKeychain)?;
```

| Setting | Standard set | What it does |
| --- | --- | --- |
| `Config::data_dir` | yours | A folder in your app's data directory managed exclusively by Bellhop, and never a folder for caches. The state file `state.db` can go while your app is closed. Then the account is `Leftover`, and after `resume_account()` the next sync compares everything again. A deletion that was not sent yet comes back. **`data.db` has the records of [`bellhop.kv()`](#where-the-records-are), and is their only copy.** |
| `Config::device_name` | `""` | Initial name when joining the account. **Set the system's name for the device if you can read it**, or two phones look the same. An empty one becomes the kind of device, such as "Mac". Later changes go through `rename_device`. |
| `Config::request_timeout` | 60 seconds | Per-request timeout including response body. A first-sync page can reach 11 MB, and the largest record needs as much. |
| `Config::max_answer_bytes` | `24_000_000` | Maximum accepted response size. The device asks for pages that fit. [Two other answers](server.md#limits) have to fit by themselves (5.4 MB with the example config). |
| `Config::padding_bytes` | `256` | Rounds encrypted record sizes up to hide exact lengths from the server. Larger values hide more at the cost of space. |
| `Config::max_record_bytes` | `8_000_000` | Maximum encrypted record size that this device takes. For what it sends, the server's limit counts too. A larger record [stays as it was here](#a-record-that-is-too-large). |
| `Config::delete_pause_count` | `20` | A sync that would delete more records than this asks your user first. It counts for each collection, and what goes out and what comes in separately. |
| `Config::delete_pause_percent` | `50` | The same for more than this percentage of a collection. Going over one of the two is enough. A single deletion never pauses. |
| `Config::edit_delay` | 2 seconds | How long [`start_sync()`](#when-to-sync) waits after an edit, so that several edits go together. |
| `Config::foreground_interval` | 5 seconds | How often it looks for changes of other devices while your user is at the app. Each look is two requests when nothing has changed. |
| `Config::background_interval` | 60 seconds | The same while your user is not there, and after an error. |
| `Config::file_time` | 10 seconds | How long one sync moves [large files](#large-files-in-a-folder), before it looks for changes again. At least one part goes each way. |
| `Config::min_free_bytes` | `1_000_000_000` | A download of a large file leaves this much room on the disk. On Windows it has no effect yet. When the folder is on another drive than `data_dir`, Bellhop looks there only before the download. A full disk is an error, and loses nothing. |

`Bellhop::open` returns an error for values that cannot work, and its text says which one: a record size with no room for one padded record, a `padding_bytes` of 0, a `delete_pause_percent` above 100, an answer size with no room for a pairing (`2 * max_record_bytes` plus 1,500 bytes, plus one third), or a look every 0 seconds.

**The server's address is no setting.** Your app gives it to `create_account` and `start_recovery`, as a constant or as what your user typed. A pairing code brings its own.

### Your own HTTP client

Bellhop has a client. When your app has one already, such as with its own certificates, leave out the feature `http` and pass yours to `Bellhop::open_with`. It carries requests, for records and for files, and knows nothing about them:

```rust
impl Transport for YourClient {
    fn send(&self, request, timeout) { … }  // every status is an answer, also 404 and 503
    fn accepts(&self, address) { … }        // optional: whether this address may be used
}
```

| Rule | Why |
| --- | --- |
| **Never follow a redirect** | The request can hold the device's token |
| **Refuse `http://` in `accepts`**, but for this computer | Everybody on the way could read the token. The client of Bellhop does the same |
| **Accept the file store too**, if `accepts` has a list of addresses | It is asked for the server, and for the link of each part of a file |
| Return the body unread | Bellhop stops at its own limit |
| An error means that no answer came | Bellhop tries again later |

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
| Sync is off | Not at all. A new account wakes it, and [one that was cut off](#while-a-new-account-is-made) is finished first |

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
  SettingUp --> Failed: the server refuses the invite
  Failed --> SettingUp: retry_with_invite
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
    SyncState::SettingUp => show_setup(), // setup_stage() says which one
    SyncState::Idle => show_last_sync(status.last_sync),
    SyncState::Syncing => show_syncing(),
    SyncState::Failed(action) => show(action.sentence(), action),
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
| `start_sync()` finishes a new account, and the server refuses its invite | `Failed(PromptUser(NewInvite))`. Ask for another invite, and call `retry_with_invite` |
| The last sync wrote or deleted records in your app | `changed` names them, **also when the sync ended with an error**. One that your app could not write is there too, because it can have changed. It is a shortcut for [two uses](#which-records-to-read-again) |
| A file in a synced folder is in `failed` | The problem has its `path`, because your app may not be able to read a title. For a file that is away, it is the last place that a look knows |
| A file is there, and your `scan` does not name it any more | The problem has the kind `NotARecord`, such as for a note whose id your user has deleted. Say in the words of your app what is wrong with the file at `path` |
| The subfolder of a file is gone | The problem has the kind `FolderGone`. [Ask your user](#a-subfolder-that-is-gone) whether it comes back or is deleted everywhere |
| `report` and `recovery_words` | Are there after the first sync since the start of your app |
| Your app starts after a crash in the middle of a setup or of turning sync off | `open` has looked into the keychain once, so this says what is there. With a locked keychain it says `Failed(PromptUser(Storage))`, and the next `sync_if_on()` looks again |

An action and a problem have a sentence in English for your user. For another language, write your own: match on the action, and on `Problem::kind` for a problem.

### Which records to read again

**Read all records again at each new status that `start_sync()` gives you**, also after an error. That is always right. A window that only asks `status()` from time to time reads all of them each time.

With many records, `Status::changed` is a shortcut. Each sync empties it when it begins, so it is complete only in two uses:

| Your app | What it can read instead |
| --- | --- |
| Syncs only with `start_sync()` | The records in `changed`, at each new status |
| Syncs only with `sync_if_on()`, from one thread | The records in `status().changed`, right after each call |

**Some can be missing from `changed`** in these cases. Then your app reads all records again:

| Your app | When it reads them |
| --- | --- |
| Calls `disconnect()` or `delete_account()` | After the call has returned |
| Calls `sync_if_on()` while `start_sync()` runs | After the call has returned |
| Drops what `start_sync()` returned, or calls it again | Once `status()` does not say `Syncing` any more, because the sync of before can still write a record |

## The list of devices

`devices()` returns the list offline as well as online. Display four fields per device:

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
| `Device::is_this_one`, `Device::is_new` | Marks devices added by another device. Call `acknowledge_devices` once your user acknowledges a new device. |
| `Device::last_synced` | Helps spot abandoned devices sharing a name. Stored as a UTC day; compare against today in UTC. Returns `None` until the first sync/membership change after startup or for devices that never synced, and may lag by one sync for the current device. |

**Allow renaming any device** via `rename_device`. Names live inside the account's encrypted membership state, so renaming requires the server and propagates on other devices' next sync. The action `RefreshAndRetry` means the device was removed; refresh the list. Truncate displayed names cleanly in UI, since a modified client can write long or unusual strings.

**Always pass `Device::id` to Bellhop, never the code from `short_id`**, because codes can collide. A device that pairs again receives a new ID (and usually a new code); its old entry stays listed until removed.

## How often a sync calls `list`

Typically once per sync (twice when remote changes arrive), though retries can call it more often. **`list` must be fast**: cache each record's hash and recompute it only when the record changes. With `bellhop.synced_folder()` a sync calls your `scan` before it asks the server, and again only when it has something to do. So `scan` has to be fast too. Bellhop reads only the files that have changed. What another program changes during a sync that has nothing to do goes out with the next one.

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
| `SyncReport::too_large` is above 0 | Tell your user to update the app. `problems()` has a sentence for it, with the number of records |
| Your user edits that record here | The edit stays on this device, and goes over nothing. After the update it meets the other version, as in any conflict |

## After an error

**No error loses data, and each one says what to do now.** One `match` on `error.action()` serves every call. It needs no branch for others, so a new action breaks your build and not your app. For your user, `action.sentence()` has a sentence in English. The text of the error itself is for you:

```rust
match error.action() {
    ErrorAction::RetryLater(reason) => show_waiting(reason, error.retry_after()),
    ErrorAction::PromptUser(reason) => ask(reason),
    action => show(action.sentence(), action), // or one branch for each row below
}
```

| `ErrorAction` | Your app |
| --- | --- |
| `RetryLater(reason)` | Makes the same call again by itself. After `Unreachable` no answer came. After `ServerBusy` the server cannot do it now, and `error.retry_after()` can say how long: one second to one day |
| `UpdateApp` | Asks your user to update it. **Never offer `disconnect()` here**: the account is good |
| `UpdateServer` | Says that the server needs an update |
| `ResetSync` | Says that sync has to be set up again, and calls `disconnect()` after a yes |
| `RefreshAndRetry` | Calls `refresh_devices()`, and shows the list again |
| `PromptUser(reason)` | Asks your user, see the next table |
| `Ignore` | Does nothing. Somebody turned sync off or stopped the call |
| `Fatal` | Shows the error, and keeps it for a report. When your own storage failed, `error.source()` is its error, and `downcast_ref` finds it. A state file that is damaged is no reason for `disconnect()` |

| `PromptReason` | Your user |
| --- | --- |
| `Address` | Types the server's address again |
| `NewInvite` | Asks for another invite. `retry_with_invite` goes on with **the same recovery words**, those of the last `create_account`. It takes the server from `SetupStage::Creating`. On the page with the words, `create_account` with the new invite does the same at this server. At another one it begins another account. Close this question when your user begins another account |
| `Words` | Has made a typing mistake: these are no recovery words. Types them again |
| `UnknownWords` | Has the wrong paper, or an old one: the server has no account for these words. Takes another paper, and destroys none |
| `Answers` | Compares the paper with the words once more, and gives the three back again. `prepare_first_recovery_words()` has them for a new account, and `prepare_recovery_words(&cancel)` for a replacement. After a restart of your app, both have other words |
| `WordsInUse` | Has an account with these words: `start_recovery` opens it. Or begins again: `prepare_first_recovery_words()` has other words then |
| `NewWords` | Reads what `recovery_words_status()` says about the papers, and then writes down others from `prepare_recovery_words(&cancel)` |
| `UnreadWords` | Reads the same first, because it is known now which paper counts and which one is void. Then your app calls `acknowledge_recovery_words(&status)`, or `acknowledge_void_words(&status)` for a void one, and `prepare_recovery_words(&cancel)` once more |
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
| `NoFile` | Hears that the server does not have this file any more, or that it is damaged there. Another try can work. Once a download or `read_range` has missed a part, a device that has the file sends it again by itself. A file that stays damaged comes back only with a new version of it |

If a reply is lost after the server already applied a write, retry with the exact same arguments where required:

| Call | Retry behavior |
| --- | --- |
| `Bellhop::create_account` | Repeat the same call after the reason `Storage`, with the three words that your user gave back before. After a lost network reply, `Bellhop::start_sync` goes on by itself (even after a restart). Without it, call `Bellhop::wait_setup` while `Bellhop::setup_stage` returns `Creating`. |
| `Bellhop::replace_recovery_words` | Retry with the same words that your user typed; your user keeps every paper until it succeeds ([see below](#while-recovery-words-are-replaced)). |
| `Recovery::finish_keeping` | Retry with the same kept-device list ([see below](#while-an-account-is-recovered)). |
| `Bellhop::delete_account` | Retry with the same `CurrentAccount`. It never deletes an account that came later. |
| `Bellhop::sync_if_on`, `Bellhop::remove_device` | Safe to call again directly. |

### While a new account is made

```rust
show(&bellhop.prepare_first_recovery_words()?);            // the page with the words opens
bellhop.create_account(server, invite, &typed, &cancel)?;  // your user gives three words back
```

**Bellhop keeps the words, and your app keeps only what is on its page.** Each time the page opens, ask for them again:

| What happened since the page was open | `prepare_first_recovery_words()` returns |
| --- | --- |
| Your user closed it, or typed a wrong word | The same words |
| The server refused the invite, or its answer got lost | The same words. The next `create_account` at the same server goes on with the same account, also with another invite |
| `create_account` has sent them, and then `cancel_setup()` or another setup ended that. Or it said `WordsInUse` | Other words. The server can have an empty account with the first ones, so the paper with those is void |
| Your app has restarted | Other words, because Bellhop never saves them. An account that was not finished is over |
| The keychain is locked | An error with the reason `Storage`, and no words |

**`start_sync()` finishes an account that was cut off**, also after a restart. So your app needs no code for that, and only asks for another invite when the server refuses the first one:

| The last try | The next one |
| --- | --- |
| Got no answer | After half a second, and then after twice as long each time, up to `Config::background_interval`. `sync_now()` tries at once. The keychain is left alone |
| Met a busy server | When the server says |
| Met a full disk or a locked keychain | After `Config::background_interval` |
| Was refused, such as for its invite | None. The status is `Failed` with the reason, and `retry_with_invite` goes on |

It waits while `pending_recovery()` has an account that your user looks at. `create_account` with the reason `AlreadyOn` says that it was faster than your user.

**When your app starts and `setup_stage()` is `Creating`, do not open this page**, or the paper that your user has goes to waste. Your user gives the three words back once: a refused invite goes on with `retry_with_invite`, and after a full disk or a locked keychain, `create_account` takes the same three again. `cancel_setup()` is only for your button "Cancel".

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
    O->>O: joiner.confirm()
    N->>N: Done
  end
```

| `Bellhop::wait_setup` returns | Your app |
| --- | --- |
| `SetupProgress::Waiting` | Shows that it waits |
| `SetupProgress::Compare(digits)` | Shows the digits until the end. They never change |
| `SetupProgress::Retrying` | Says that it goes on trying, because the server gives no answer or is busy, and **leaves the digits on the screen**. The next return is what holds then |
| `SetupProgress::Done` | Is done |

It returns only when there is something new, and after an error or a cancel it says what holds once more. So a page that opens again shows the digits again. **The new device survives restarts at any point:** `setup_stage()` returns `Joining`, and `wait_setup` returns the same digits again or `Done`. After the yes there is no time limit. The old device keeps nothing: if it restarts before the yes, show a new code.

Two things that [the action](#after-an-error) alone does not say:

| Device | Case |
| --- | --- |
| New | When your app ended the wait, the pairing goes on with the next call. `cancel_setup` ends it |
| Old | When `Joiner::confirm` ended without a yes, **the new device can be in the account**. Call `refresh_devices` and look before you show a new code |

An app that draws in a loop of its own asks once with `Bellhop::poll_setup` and `Pairing::poll`. These return a lost request as an error, with the action `RetryLater`.

`UpdateApp` from `Bellhop::join_account` means the two devices are running incompatible app versions; ask your user to update both.

Your user can cancel pairing on the new device with `Bellhop::cancel_setup`. If confirmation raced just before cancellation, the device list may contain an unused entry; remove it.

See `pair` and `join` in [the folder example](../crates/bellhop-sync/examples/folder.rs). `a_lost_request_does_not_end_a_pairing` verifies this flow when every request type drops once.

### While an account is recovered

Recovery happens in two steps so nothing changes until your user reviews the device list. **Keep the `Recovery` whose devices you showed, and finish that one**, because its list is what your user said yes to. When a window was closed and opened again, `Bellhop::pending_recovery` returns the one under way: show its devices once more.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  w("Your user types<br/>24 recovery words"):::plain --> l["Bellhop::start_recovery"]:::server
  l -->|"Words or UnknownWords"| w
  l --> d("Your app shows the devices.<br/>Which ones does your user still have?"):::plain
  d -->|"does not know one"| x("Stop. Nothing has changed"):::plain
  d -->|"names those to keep"| f["Recovery::finish_keeping"]:::server
  f -->|"RetryLater or Storage:<br/>the same call again"| f
  f -->|"RecoverAgain: the devices<br/>have changed"| l
  f --> v("Sync is on. Everybody else is out"):::plain
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Case | Action |
| --- | --- |
| Wrong or replaced recovery words | Prompt again. The server cannot distinguish the two. |
| Running on a previously removed device | Step 1 inspects devices while the old account is still present. Call `disconnect()` before `finish_keeping()`, or `finish_keeping()` says `AlreadyOn`. |
| Your user picks other devices after a failed `finish_keeping()` | `finish_keeping()` says `RecoverAgain`, because the first try may have worked. It says the same for a device that is not in its list. Call `start_recovery` again and show the new list. |
| App exits before `finish_keeping()` completes | Check `Bellhop::setup_stage()`, and restart recovery if sync is off. Ignore any orphaned entry with this device's name in the list. |

### While recovery words are replaced

`Bellhop::recovery_words_status()` says when your user needs new ones. After a lost answer, the old paper or the new one can be right, so **no paper goes before Bellhop says which one counts**:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  n(["prepare_recovery_words(&cancel): the<br/>same ones until they work"]):::device --> p>"Your user writes them down,<br/>and picks three of them"]:::person
  p --> r(["replace_recovery_words(typed)"]):::device --> a[["The answer"]]:::check
  a -->|"yes"| c("Counts: destroy the<br/>papers from before"):::plain
  a -->|"another device<br/>was first"| v("Void: destroy the<br/>paper from here"):::plain
  a -->|"none"| u("Unsure: keep every paper"):::plain
  u -->|"the same call again,<br/>or the next sync"| a
  c -->|"your user has read it"| e(["acknowledge_recovery_words(&status)"]):::device
  v -->|"your user has read it"| d(["acknowledge_void_words(&status)"]):::device
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef person fill:#fde047,stroke:#a16207,color:#422006
```

**An unsure paper is asked about first.** `prepare_recovery_words(&cancel)` asks the server then, and shows no words without an answer. When the answer is that a paper counts or is void, it says `UnreadWords`, so that your user reads that before they write down others.

Show both answers of `recovery_words_status()`, because a device can be removed while a paper is unsure:

| `recovery_words_status().state`: what to do | |
| --- | --- |
| `Current` | Nothing |
| `Exposed` or `Missing` | Write down new words |
| `Replaced` | Another device has new words. Your user has them, or writes down new ones |

| `recovery_words_status().written`: the papers with the words that this device showed, and with those from before them | Tell your user |
| --- | --- |
| None | Nothing |
| `WrittenWords::KeepAll` | "Keep the papers F2W and K7M" |
| `WrittenWords::KeepNewest` | "Paper K7M, the newest from this device, counts. Destroy paper F2W from before it" |
| `WrittenWords::DiscardAll` | "Newer words are in use, so the papers F2W and K7M are void". One of them can have worked before, and can be from another device. It also comes for words that your app only showed |

**`KeepAll` does not say why.** After a lost answer and after the removal of a device, your app can see the same:

| With `KeepAll` | |
| --- | --- |
| Your app knows | No paper may go yet. `state` says whether your user needs new words, whatever the reason is, and `short_id()` which words were in use when this device last heard from the server |
| Your app does not know | Whether an answer got lost, or a removed device could know the newest words. So do not say that the new words failed, or that they work |
| What ends it | `refresh_devices`, when it finds the new words (`KeepNewest`) or those of another device (`DiscardAll`). Else, and always while `state` is `Exposed` or `Missing` after it, new words that work |

**Each paper has a code of three characters**, so that your user finds the right one:

| Call | The code of |
| --- | --- |
| `RecoveryWords::short_id` | The words that your app shows. Show it above them, and ask your user to write it on the paper |
| `recovery_words_status().short_id()` | The words that are in use |
| `recovery_words_status().written_short_ids()` | The papers that `written` is about, with the newest last. When `written` is not `KeepAll`, each one that is not in use is void |

The code tells papers apart and proves nothing. **New words never have a code that `recovery_words_status()` has at that time**, neither that of the words in use nor one of `written_short_ids()`. Your app still says which paper is the newest from this device, because these can have the same code:

| Paper | Why |
| --- | --- |
| One that this device does not know any more | Your user should have destroyed it, and nobody remembers its code |
| One from another device | Both devices can make new words at the same time |
| Any, when this device knows papers with all 4096 codes | No other code is left |

It says what this device last heard, so call `refresh_devices` before you show the page, and before `disconnect` while a paper is unsure. When your user has read it and has the words, call `acknowledge_recovery_words` with **the status that you showed**. For void words, `acknowledge_void_words` says only that your user has read it, and `Replaced` stays until they have the new words too. When the status has changed meanwhile, your user sees the new one. `remove_device` and `finish_keeping` return the status too, because both can make new words necessary.

| Case | Action |
| --- | --- |
| The first paper | [`prepare_first_recovery_words()`](#while-a-new-account-is-made) returns the same type, and `create_account` takes three words back too. So one screen serves both. |
| Three words without a field to type in | `PendingRecoveryWords::choices` has four buttons for each. After a wrong one, show all words again, because four buttons are quickly tried out. |
| `replace_recovery_words` returns an error, whatever its action is | Your user keeps every paper, until `recovery_words_status().written` says something else. After a restart of your app, or a wrong word, call `prepare_recovery_words(&cancel)` again. |
| Your user types the words from a paper | `RecoveryWords::parse` also reads a list with numbers, such as `1. word 2. word`. |

`a_paper_counts_after_every_stop` tries each place where it can stop.

## Test your app without a server

The feature `testing` has a whole server in memory:

| For your test | What to take |
| --- | --- |
| The server | One `testing::MemoryServer::new()`. `address()` and `invite()` are what `create_account` takes |
| Each device | `Bellhop::open_with`, with a folder of its own, a `MemorySecretStore` and a clone of the server as the `Transport` |
| Time that passes at the server, such as until a pairing code is over | `advance_clock` |
| Lost answers | A `Transport` of your own around the clone |

## When something rare happens

[Special cases](special-cases.md) lists what Bellhop does after a stop, a lost answer, a restore of the server, a full disk and other rare events. Each case has its steps, what your user sees and a test. **Read [the limits](special-cases.md#limits) before you release your app**: these are the cases that Bellhop does not solve.

## All of it in one example

[The folder example](../crates/bellhop-sync/examples/folder.rs) has these actions as standalone functions, each safe to repeat after a lost answer:

| User action | Function |
| --- | --- |
| Create an account or pair a device | `create`, `pair`, and `join` in [`folder.rs`](../crates/bellhop-sync/examples/folder.rs) |
| List or remove devices | `devices` and `remove` in [`devices.rs`](../crates/bellhop-sync/examples/folder/devices.rs) |
| Replace recovery words or recover an account | `new_words` and `recover` |
| Turn sync off or delete the account | `off` and `delete_account` |
