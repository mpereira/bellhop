# Connect your app

Everything to know before calling [`bellhop-sync`](https://docs.rs/bellhop-sync), alongside [the two traits](../README.md#connect-your-app-implement-two-rust-traits). In diagrams, rounded boxes are your app and rectangular boxes are Bellhop.

## One object from start to end

**Create one `Bellhop` instance at app startup and keep it**, even when no account is configured. Nothing else should touch the keychain item or the state file.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 48}}}%%
flowchart LR
  off(["Off<br/>no keychain item"]):::plain -->|"create"| making(["Creating<br/>no yes from the server yet"]):::device
  making -->|"the answer, or wait_step(),<br/>or another_invite()"| on(["On<br/>account() gives the Account"]):::device
  off -->|"join"| joining(["Joining<br/>nobody has said yes yet"]):::device
  joining -->|"wait_step()"| on
  off -->|"recover with the words"| on
  on -->|"forget"| off
  making -->|"cancel_setup"| off
  joining -->|"cancel_setup"| off
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| Situation | What to call |
| --- | --- |
| Periodic sync timer, and after each edit | Call `sync_if_on()`. While sync is off it does nothing and leaves the keychain alone, so the OS shows no prompt. After a crash or a restart during a setup, it looks once. `SyncReport::needs_attention()` tells you whether to show anything. |
| An icon or a menu shows whether sync is on | Call `is_on()`, which never waits. |
| User opens sync settings | Call `stage()`, which reads the keychain for the authoritative state. |
| User opens the list of devices | Call `refresh_devices()`. Without a network, `Account::devices` has the last known list. |
| `stage()` returns `On`, and then `is_on()` says no | The account is from before your app was installed again, because the keychain outlives the app. Ask your user: `account()` goes on with it, and `forget()` starts over. No timer touches it before that. |
| `stage()` returns `Creating` or `Joining` (even after a restart) | Call `wait_step(&cancel)` to resume with the server without asking your user to retype anything. |
| User cancels a setup | Call `cancel_setup()`. It ends a creation, a pairing or a recovery, and **never an account**. If it returns `On`, the yes came first. |
| User wants fresh recovery words during a creation | Call `cancel_setup()` first. **Show new recovery words only after it succeeds**, or a restart could resume the old ones. |
| User turns sync off | Call `forget()` outside any `Collection` callback (it waits for any active sync to finish). Local data stays untouched; other devices still see this device until removed. |
| User deletes the entire account | Call `delete_account(&account, &cancel)` with the account your user confirmed. Sync is off here afterwards. `Ended::GoneOrRemoved` means either the account was already deleted or this device was removed; explain both. After an error, call it again with the same account. |
| `Error::OldFormat` | Tell your user sync format changed and needs to be set up again. Call `forget()` after they confirm. |
| `Error::NewFormat` | Tell your user to update the app. **Do not offer `forget()`**: the account is valid. |
| `Error::Left` | Ignore; sync was turned off while this call was in flight. |

## SQLite

A binary can link SQLite only once. If your app depends on `rusqlite` directly, match the minor version used by `bellhop-sync` (currently `0.43`); Cargo fails the build if they differ.

## Settings

`Config::standard(server, folder)` is the **standard set**: one value for each setting, matching [the example server config](../crates/bellhop-server/bellhop.example.toml). Change what your app needs otherwise, and keep the rest:

```rust
let config = Config {
    device_name: name_from_the_system,
    ..Config::standard("https://sync.example.com", data_folder.join("sync"))
};
let bellhop = Bellhop::open(config, YourKeychain)?;
```

| Setting | Standard set | What it does |
| --- | --- | --- |
| `Config::server` | yours | Address for `create` and `recover`. A pairing code brings its own. If your user types the address, leave it empty and call `create_at` and `recover_at`. |
| `Config::folder` | yours | A folder in your app's data directory managed exclusively by Bellhop, with the state file `state.db`. Without it, the next sync re-compares everything, and a deletion that was not sent yet comes back. |
| `Config::device_name` | the kind of device, such as "Mac" | Initial name when joining the account. **Set the system's name for the device if you can read it**, or two phones look the same. Later changes go through `Account::rename_device`. |
| `Config::request_timeout` | 60 seconds | Per-request timeout including response body. A first-sync page can reach 11 MB, and the largest record needs as much. |
| `Config::answer_bytes` | `24_000_000` | Maximum accepted response size. The device asks for pages that fit. [Two other answers](server.md#limits) have to fit by themselves (5.4 MB with the example config). |
| `Config::padding_bytes` | `256` | Rounds encrypted record sizes up to hide exact lengths from the server. Larger values hide more at the cost of space. |
| `Config::record_bytes` | `8_000_000` | Maximum encrypted record size that this device takes. For what it sends, the server's limit counts too. A larger record [stays as it was here](#a-record-that-is-too-large). |
| `Config::delete_pause_count` | `20` | Minimum deletion count (per collection, inbound and outbound separately) that pauses for user confirmation. |
| `Config::delete_pause_percent` | `50` | Same threshold as a percentage of the collection. A single deletion never pauses. |

`Bellhop::open` returns `Error::Config` for values that cannot work: an empty device name, a record size with no room for one padded record, or an answer size with no room for a pairing (`2 * record_bytes` plus 1,500 bytes, plus one third). An app with its own HTTP calls `Bellhop::open_with` and passes a function that turns an address into its `Transport`.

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
| `Device::code` | Three characters distinguishing devices with the same name. Each device displays its own code for comparison before removal. With 10 devices, about 1 in 90 accounts has a collision. |
| `Device::is_this_one`, `Device::is_new` | Marks devices added by another device. Call `Account::mark_seen` once your user acknowledges a new device. |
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

Bellhop calls `merge`. Either return a combined result or keep both versions by placing the remote edit in a conflict copy. Two helpers name that copy:

| Record names in your app | Helper | The copy |
| --- | --- | --- |
| UUIDs | `Merge::keep_both_uuid(remote)` | Another UUID |
| Files, such as `plan.md` | `Merge::keep_both_suffixed(name, remote)` | `plan (from Phone 3f9a1c).md` |

For any other kind of name, build the copy yourself:

```rust
fn merge(&self, name, base, local, remote) -> Merge {
    // Example for an app whose record names are numbers.
    let copy = (remote.number >> 64).to_string();
    Merge::KeepBoth { copy, content: remote.content.clone() }
}
```

| Rule | Why |
| --- | --- |
| **Derive `copy` from `remote.number`** | The same conflict always gets the same number (even across crashes or restores), so retries find the same copy. Each device has its own numbering. |
| **Derive `content` strictly from `remote`** | You may include fields like `remote.device` or the ID, but avoid volatile values like today's date, which would produce duplicate copies after a crash. |
| **Need to defer?** | Return `Merge::Later`. Nothing is dropped; the record appears in `SyncReport::undecided` and `merge` runs again next sync. |
| **Name collisions** | You do not need to check whether `copy` already exists. Bellhop calls `merge` up to 10 times with different numbers to pick a free name. |

## A record that is too large

A server can allow larger records than an older version of your app takes. That version goes on with all others:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  r[/"A record of 9 MB"/]:::cipher --> q[["Larger than record_bytes?"]]:::check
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

Every call can be retried after an error without losing data. `error.can_retry()` tells you whether automatic retry makes sense:

| `can_retry` | Error | Action |
| --- | --- | --- |
| Yes | `CallError::Network` (no response) | Retry automatically and show offline status. |
| Yes | `CallError::RateLimited` | Retry after `error.retry_after()`: one second to one day, when the server says it. |
| Yes | `Refusal::Unavailable` | Back off and retry automatically. |
| No | `Refusal::DeviceTooOld` | Prompt your user to update the app. |
| No | `Refusal::ServerTooOld` | Explain that the server needs an upgrade. |
| No | `CallError::OtherRefusal` | Server returned an unknown refusal code; suggest updating the server or app. |
| No | `CallError::TooLarge` | Increase [`Config::answer_bytes`](#settings). |
| No | Any other error | Surface it to your user; retrying unchanged will fail the same way. |

If a reply is lost after the server already applied a write, retry with the exact same arguments where required:

| Call | Retry behavior |
| --- | --- |
| `Bellhop::create` | Repeat the same inputs after `Error::SecretStore` or `Error::State`. After a lost network reply, call `Bellhop::step` (even after restart) while `Bellhop::stage` returns `Creating`. On `Refusal::BadInvite`, call `Bellhop::another_invite` (**the saved recovery words stay valid**). On `Refusal::WordsInUse`, those words already belong to an account: generate new ones or call `Bellhop::recover`. |
| `Bellhop::replace_words` | Retry with the same words that your user typed; your user keeps every paper until it succeeds ([see below](#while-recovery-words-are-replaced)). |
| `Recovery::finish` | Retry with the same kept-device list ([see below](#while-an-account-is-recovered)). |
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
  Note over O: pair() gives the code
  Note over N: join(code)
  loop wait_step() until On
    N->>N: Waiting: shows that it waits
    O->>O: wait() gives the Joiner
    N->>N: Compare(digits): shows them
    Note over O,N: Your user compares the digits,<br/>and says yes on the old device
    O->>O: confirm()
    N->>N: On(account)
  end
```

| `Bellhop::wait_step` returns | Your app |
| --- | --- |
| `Step::Waiting` | Shows that it waits |
| `Step::Compare(digits)` | Shows the digits until the end. They never change |
| `Step::Offline` | Says that there is no connection, and **leaves the digits on the screen**. The next return is what holds then |
| `Step::On(account)` | Is done |

It returns only when there is something new, and after an error or a cancel it says what holds once more. So a page that opens again shows the digits again. **The new device survives restarts at any point:** `stage()` returns `Joining`, and `wait_step` returns the same digits again or the `Account`. After the yes there is no time limit. The old device keeps nothing: if it restarts before the yes, show a new code.

Errors from `Bellhop::wait_step` on the **new device**:

| Error | Action |
| --- | --- |
| `Refusal::PairingClosed` | Code expired or was already consumed. **This device did not join.** Request a new code and call `join`. |
| `Error::Cancelled` | Your app ended the wait. The pairing goes on with the next call, and `cancel_setup` ends it. |
| `Error::Left` | Sync was turned off meanwhile, or something else was begun. |
| `Error::State` or `Error::SecretStore` | Call it again once disk or keychain access succeeds. |
| `CallError::TooLarge` | Raise [`answer_bytes`](#settings), then call it again (this device may already be in the account). |
| `Error::OldFormat` or `Error::NewFormat` | Handle [as above](#one-object-from-start-to-end). |
| Any other error | Request a new code and call `join`. |

Errors from `Pairing::wait` and `Pairing::confirm` on the **old device** (**never call `forget()` here**, since this device holds the account):

| Error | Action |
| --- | --- |
| `can_retry()` is true | There was no answer until the code was too old. After `confirm`, sync and check the device list first, because the new device may be in it. Then show a new code. |
| `Refusal::PairingClosed` | The code is too old. Show a new one. |
| `Error::Cancelled` | Your app ended the wait. After `confirm`, the new device may be in the list. |
| `Refusal::TooManyDevices` | Let your user remove a device, then generate a new code. |
| Any other error | Notify your user and generate a new code. |

An app that draws in a loop of its own asks once with `Bellhop::step` and `Pairing::poll`. These return a lost request as an error, for which `can_retry()` is true.

`KeyError::Code` from `Bellhop::join` means the text is no pairing code. `KeyError::OtherFormat` means the two devices are running incompatible app versions; ask your user to update both.

Your user can cancel pairing on the new device with `Bellhop::cancel_setup`. If confirmation raced just before cancellation, the device list may contain an unused entry; remove it.

See `pair` and `join` in [the folder example](../crates/bellhop-sync/examples/folder.rs). `a_lost_request_does_not_end_a_pairing` verifies this flow when every request type drops once.

### While an account is recovered

Recovery happens in two steps so nothing changes until your user reviews the device list. Between them, `Bellhop::recovery` returns the one under way, so your app does not have to keep it:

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

| Case | Action |
| --- | --- |
| Wrong or replaced recovery words | Prompt again. The server cannot distinguish the two. |
| Running on a previously removed device | Step 1 inspects devices while the old account is still present. Call `forget()` before `finish()`, or `finish()` returns `Error::HasAccount`. |
| Your user picks other devices after a failed `finish()` | `finish()` returns `Error::Outdated`, because the first try may have worked. Call `recover` again and show the new list. |
| App exits before `finish()` completes | Check `Bellhop::stage()`, and restart recovery if sync is off. Ignore any orphaned entry with this device's name in the list. |

### While recovery words are replaced

`Bellhop::words()` says when your user needs new ones. After a lost answer, the old paper or the new one can be right, so **no paper goes before Bellhop says which one counts**:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 24, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  n(["new_words(): the same<br/>ones until they work"]):::device --> p>"Your user writes them down,<br/>and picks three of them"]:::person
  p --> r(["replace_words(typed)"]):::device --> a[["The answer"]]:::check
  a -->|"yes"| c("Counts: destroy the<br/>papers from before"):::plain
  a -->|"none"| u("Unsure: keep every paper"):::plain
  a -->|"another device<br/>was first"| v("Void: destroy the<br/>paper from here"):::plain
  u -->|"the same call again,<br/>or the next sync"| a
  c --> e("know_words(id), once<br/>your user has read it"):::plain
  v --> e
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef check fill:#5eead4,stroke:#0f766e,color:#134e4a
  classDef person fill:#fde047,stroke:#a16207,color:#422006
```

Show both answers of `words()`, because a device can be removed while a paper is unsure:

| `words().state`: what to do | |
| --- | --- |
| `Current` | Nothing |
| `Exposed` or `Missing` | Write down new words |
| `Replaced(id)` | Another device has new words. Your user has them, or writes down new ones |

| `words().paper`: what this device showed | Tell your user |
| --- | --- |
| None | Nothing |
| `Paper::Unsure` | "Keep every paper" |
| `Paper::Counts` | "The newest paper that you wrote on this device counts. Destroy the ones that you wrote before it" |
| `Paper::Void` | "The paper that you wrote on this device does not count" |

It says what this device last heard, so call `refresh_devices` before you show the page, and before `forget` while a paper is unsure. When your user has read it and has the words, call `know_words` with `words().id`.

| Case | Action |
| --- | --- |
| Three words without a field to type in | `NewWords::choices` has four buttons for each. After a wrong one, show all words again, because four buttons are quickly tried out. |
| `Error::OtherWords` | A word is wrong, or your app was restarted and the words are gone from memory. Show `new_words()`. |
| `Error::Outdated` | These words cannot be used any more. Show `words()`, then new ones. |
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
