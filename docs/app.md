# Connect your app

What to know before you call [`bellhop-sync`](https://docs.rs/bellhop-sync), beside [the two traits](../README.md#connect-your-app-implement-two-rust-traits). A round box is your app, and a box with corners is Bellhop.

## One object from start to end

**Your app opens one `Bellhop` when it starts, and keeps it**, also while there is no account. Nothing else touches the keychain item and the state file.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 48}}}%%
flowchart LR
  off(["Off<br/>no keychain item"]):::plain -->|"create"| making(["Creating<br/>no yes from the server yet"]):::device
  making -->|"the answer, or step(),<br/>or another_invite()"| on(["On<br/>account() gives the Account"]):::device
  off -->|"join"| joining(["Joining<br/>nobody has said yes yet"]):::device
  joining -->|"step()"| on
  off -->|"recover with the words"| on
  on -->|"forget"| off
  making -->|"forget"| off
  joining -->|"forget"| off
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| When | Call |
| --- | --- |
| A timer wants to sync | `looks_on()` first. It only looks for a file, so the system never asks your user about the keychain. Then `account()` and `sync` |
| Your user opens the settings of sync | `stage()`. It reads the keychain, so it is certain |
| `stage()` says `Creating` or `Joining`, also after a restart | `step()`. It asks the server again, and your user types nothing |
| The same, and your user wants other words | `forget()` first. **Show the new words only when it has worked**, or a restart could go on with the old ones |
| Your user turns sync off | `forget()`, not from a method of a `Collection`, because it waits for the sync. Your user's data stays on the device. The other devices show this one until somebody removes it |
| Your user deletes the account, for all devices | `Account::delete_account`, and then `forget()`. After a lost answer, `Refusal::Unauthorized` can mean two things: the account is gone, or somebody has removed this device. So say both, and call `forget()` |
| `Error::OldFormat` | Say that sync has changed and has to be set up again. When your user says yes, `forget()` |
| `Error::NewFormat` | Say that your app needs an update. **Do not offer `forget()`**, because the account is good |
| `Error::Left` | Nothing. Your user turned sync off, and this is from before that |

## SQLite

A program can link SQLite only once. If your app uses `rusqlite` too, it needs the same minor version as `bellhop-sync`, which is `0.43` now. Cargo stops with an error when they differ.

## Settings

No setting has a default, so a missing one does not compile. These are good to start with, for a server with [the example config](../crates/bellhop-server/bellhop.example.toml):

| Setting | Start with | What it does |
| --- | --- | --- |
| `HttpConfig::timeout` | 60 seconds | For one request with its answer. One answer of a first sync can have 11 MB |
| `HttpConfig::answer_bytes` | `20_000_000` | A larger answer is an error, so [the largest answer of the server](server.md#limits) must fit. That is 11 MB with the example config |
| `Config::state_file` | | A file that Bellhop makes and deletes, in your app's data folder. Without it, the next sync compares everything again |
| `Config::device_name` | The name that the system gives the device | The first name of a device, when it gets into the account. After that, only `Account::rename_device` changes it |
| `Config::padding_bytes` | `256` | Rounds sizes up, so that the server learns less from them. A larger value hides more and takes more room |
| `Config::record_bytes` | `2_000_000` | The largest encrypted record. **It must be the same on all devices of a user**, or one of them refuses what another one sent |
| `Config::delete_pause_count` | `20` | More deletions than this wait for your user's yes. It counts them for each collection, and those that come in apart from those that go out |
| `Config::delete_pause_percent` | `50` | The same, for a part of a collection. A single deletion never waits |

## The list of devices

`Account::devices` has them, also without the server. Show four things of each one:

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

| What | Why |
| --- | --- |
| `Device::name` | The system can call every phone "iPhone", so two devices often have one name |
| `Device::code` | Three characters that tell them apart. The device shows the same ones itself, so your user can compare them before they remove one. With 10 devices, two have the same code in about 1 of 90 accounts |
| `Device::is_this_one`, `Device::is_new` | A new one was added by another device. Call `Account::mark_seen` when your user knows it |
| `Device::last_synced` | It says which of two devices with one name nobody uses any more. The server keeps only the day, in UTC, so compare it with today in UTC. It is `None` until the first sync or change of the devices after your app starts, and for a device that has never synced. For this device itself, it can be the day of the sync before |

**Let your user rename each device**, also another one, with `Account::rename_device`. The names are part of the account's keys, so this needs the server, and the others show the new name after their next sync. `Error::Outdated` says that the device was removed: show the list again. A name can be long or odd when somebody changed your app, so cut it on the screen.

**Pass the id to Bellhop and never the code**, because two devices can have the same one. A device that pairs again gets a new id, and nearly always a new code. If its old entry is still in the list, it stays there until your user removes it.

## How often a sync calls `list`

For most syncs once, or twice when something new came. But it can be many times, so **`list` must be fast**. Keep the hash of each record, and compute it again only when the record has changed.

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

| One time through the picture | Calls of `list` |
| --- | ---: |
| Nothing new | 1 |
| Something new came | 2 |
| Old versions or lost files have to go first | up to 5 |
| A collection that only sends, until the server has confirmed it | 1 more |
| A collection that only receives, while it waits for its sender | 0 |

## When two edits conflict

Bellhop calls `merge`. Your app returns one text with both edits, or keeps both, the other one as a conflict copy:

```rust
fn merge(&self, name, base, local, remote) -> Merge {
    // This example has names that are ids.
    let copy = Uuid::from_u128(remote.number).to_string();
    Merge::KeepBoth { copy, content: remote.content.clone() }
}
```

| | |
| --- | --- |
| **The name comes from `remote.number`** | The same conflict has the same number, also after a crash or a restore, so it finds its copy again. Each device has its own numbers |
| **The content comes only from `remote`** | It can have more than the text, such as `remote.device` or the id. A date of today would make a second copy after a crash |
| **It cannot say it yet** | Return `Merge::Later`. Nothing is dropped, the report names the record in `undecided`, and the next sync asks again |
| **The name can be taken** | You do not have to look. Bellhop calls `merge` up to ten times, each time with another number, and takes a name that is free |

## After an error

Each call can be made again after an error, and loses nothing. `error.can_retry()` says whether your app should do that by itself:

| `can_retry` | The error | What your app does |
| --- | --- | --- |
| Yes | No answer: `CallError::Network` | Tries again, and says that it is offline |
| Yes | `Refusal::RateLimited` or `Refusal::Unavailable` | Tries again a little later |
| No | `Refusal::DeviceTooOld` | Asks your user to update the app |
| No | `Refusal::ServerTooOld` | Says that the server needs an update. Whoever runs it has to do that |
| No | `CallError::OtherRefusal` | The same, or an update of the app. A newer server said no, for a reason that this version does not know |
| No | `CallError::TooLarge` | Has to allow [larger answers](#settings) |
| No | Any other | Tells your user. The same call gives the same error until something changes |

An answer can also get lost after the server has done its part. So these calls need the same input again:

| Call | After an error |
| --- | --- |
| `Bellhop::create` | The same input after `Error::SecretStore` and `Error::State`. After any lost answer nothing: `Bellhop::step` goes on, also after a restart, as long as `Bellhop::stage` says `Creating`. After `Refusal::BadInvite`, call `Bellhop::another_invite`. **The words on paper stay good.** After `Refusal::WordsInUse`, these words have an account already: show new ones, or call `Bellhop::recover` |
| `Account::replace_words` | The same `NewWords`, and your user keeps both papers until it works. After `Error::Outdated`, another device was faster: start with `Account::new_words` again |
| `Recovery::finish` | The same list of devices, as [below](#while-an-account-is-recovered) |
| `Account::sync`, `Account::remove_device` | Nothing special |

### While a device is added

The code stays valid for some minutes, so **one lost request must not end the pairing**. Both devices ask about every half second:

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant O as Old device
  end
  box rgba(37,99,235,0.2)
  participant N as New device
  end
  Note over O: Shows the code
  loop step() until On
    N->>N: Waiting: shows that it waits
    O->>O: poll(), until there is a Joiner
    N->>N: Compare(digits): shows them
    Note over O,N: Your user compares the digits,<br/>and says yes on the old device
    O->>O: confirm(), until it works
    N->>N: On(account)
  end
```

**The new device calls `Bellhop::join` once, and then `Bellhop::step`.** An error is not `Waiting`, so your app can say that it is offline. The old device calls `Pairing::poll`, and after the yes `Pairing::confirm`.

**The new device can end and start again at any point.** `stage` says `Joining`, and `step` shows the same digits or gets the account. The old device keeps nothing: when it ends before the yes, it shows a new code.

On the new device, `Bellhop::step` can give these:

| The error | What your app does |
| --- | --- |
| `can_retry` says yes | Calls it again. Digits that are on the screen stay there. After a yes there is no time limit, because the server keeps the new device's keys for it |
| `Refusal::PairingClosed` | The code is too old, or another device has read it. **This device is not in the account.** Asks for a new code, and calls `join` with it |
| `Error::State` or `Error::SecretStore` | Calls it again when the disk or the keychain works |
| `CallError::TooLarge` | Has to allow [larger answers](#settings). Then it goes on with `step`, because this device can be in the account already |
| `Error::OldFormat` or `Error::NewFormat` | [As always](#one-object-from-start-to-end) |
| Any other | Asks for a new code, and calls `join` with it |

On the old device, `Pairing::poll` and `Pairing::confirm` can give these. **Never call `forget` for one of them**, because this device has the account:

| The error | What your app does |
| --- | --- |
| `can_retry` says yes | Calls it again, and leaves the digits on the screen |
| `Refusal::PairingClosed` | Shows a new code. But after a `confirm` without an answer, the new device can be in the account: syncs, and looks at the list first |
| `Refusal::TooManyDevices` | Lets your user remove a device, and shows a new code |
| Any other | Tells your user, and shows a new code |

`KeyError::OtherFormat` from `PairingCode::parse` says that both devices need the same version of your app. Ask your user to update them.

Your user can give up on the new device, with `Bellhop::forget`. If the yes was just before that, the list of devices has one that never synced: remove it.

[The folder example](../crates/bellhop-sync/examples/folder.rs) does this for lost requests in its function `wait`. `a_lost_request_does_not_end_a_pairing` tries it on a network that loses each kind of request once.

### While an account is recovered

First your app looks, and nothing changes. Then it finishes:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  w("Your user types<br/>24 recovery words"):::plain --> l["Bellhop::recover"]:::server
  l -->|"UnknownWords"| w
  l --> d("Your app shows the devices.<br/>Which ones does your user still have?"):::plain
  d -->|"does not know one"| x("Stop. Nothing has changed"):::plain
  d -->|"names those to keep"| f["Recovery::finish"]:::server
  f -->|"can_retry, SecretStore or State:<br/>the same call again"| f
  f -->|"Outdated: the devices<br/>have changed"| l
  f --> v("An Account. Everybody else is out"):::plain
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| What happens | What your app does |
| --- | --- |
| The words are wrong, or replaced | Asks for them again. The server cannot say which one it is |
| It runs on a device that was removed | Looks while the old account is still there. Before `finish`, it calls `forget()`, or it gets `Error::HasAccount` |
| It ends before `finish` has worked | Asks `Bellhop::stage`, and looks again when sync is off. The list can have a device with this name that nobody has. Do not keep it |

## All of it in one example

[The folder example](../crates/bellhop-sync/examples/folder.rs) has every step of this page, as functions that a button of your app could call. Most go on by themselves when the network loses a request, and each can be called again:

| Your user | The function |
| --- | --- |
| Makes an account, or adds a device | `create`, `pair` and `join` in [`folder.rs`](../crates/bellhop-sync/examples/folder.rs) |
| Looks at the devices, or takes one out | `devices` and `remove` in [`devices.rs`](../crates/bellhop-sync/examples/folder/devices.rs) |
| Needs new recovery words, or has lost every device | `new_words` and `recover` |
| Turns sync off, or deletes the account | `off` and `delete_account` |
