# Threat model

What Bellhop protects, against whom, and where it falls short. This is the project's own assessment for security reviewers; Bellhop has not had an independent security audit. [`FORMAT.md`](FORMAT.md) specifies every byte, and [`SECURITY.md`](SECURITY.md) explains how to report a security vulnerability.

**Jump to:** [What Bellhop protects](#what-bellhop-protects) · [Who is involved](#who-is-involved) · [What the server sees](#what-the-server-sees) · [Known gaps](#known-gaps)

Diagrams use one shape per concept. Arrows ending in a cross are blocked; dotted arrows represent attacks that succeed. In sequence diagrams, dotted arrows pass directly from a screen to a camera.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  a([Device]):::device ~~~ d{{Key or secret}}:::key
  b[Server]:::server ~~~ e(Readable data):::plain
  c[/Ciphertext/]:::cipher ~~~ f[/Attacker\]:::attacker
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

**The tables** use these words. A test's name can be found with `grep -rn <name> crates`.

| Word | Meaning |
| --- | --- |
| Refused | The app's data stays as it is |
| **Open** | The attack works today, and Bellhop should stop it. See [known gaps](#known-gaps) |
| Not stopped | Bellhop does not try |
| No test | The answer comes from reading the code |

The report counts most refused rows in `refused_versions`, but not all, so a report without any is no proof of an honest server. A row that does not open always counts. An old one that opens does not in these cases: its collection waits for its sender, or the app does not name it, it is a deletion that waits for a yes, the server gives it another generation, a device once stored it again, this device never got the answer to its own newer write, or the app cannot read the record now.

## What Bellhop protects

| | What must hold |
| --- | --- |
| The records | Only the account's devices, and whoever has the recovery words, read contents and names |
| | Nobody else changes, makes up or deletes a record |
| | An edit is not lost without a trace |
| The keys | They leave a device only encrypted for another device of the account |
| The list of devices | Nobody gets on it without the yes of a user who has a device or the words |
| The account | It can be opened again after all devices are lost |

A server can always refuse to answer, so that is not on the list.

## Who is involved

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  subgraph D["The user's device: trusted"]
    app("App and its data"):::plain <-->|"1"| lib([Bellhop]):::device
    chain{{"Keychain"}}:::key --- lib
  end
  lib -->|"3"| new([New device]):::device
  lib <-->|"2"| srv
  new <-->|"2"| srv
  subgraph S["The server: not trusted"]
    srv[Server]:::server <-->|"4"| db[("Postgres,<br/>log, backups")]:::server
  end
  class D,S area
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

| Boundary | Crosses it readable | Crosses it encrypted |
| --- | --- | --- |
| 1. App and library | Everything. There is no protection between the two | |
| 2. Device and server | Ids, sizes, times, tokens | Records, names, keys |
| 3. Old and new device, by camera or clipboard | The pairing code. The user compares six digits that each device works out | |
| 4. Server and its database. The server believes what it says | The same as 2, with hashes in place of tokens | Records, names, keys |

| Who | Trusted with |
| --- | --- |
| The app, a device, the recovery words | Everything in the account. All devices have equal rights |
| The user | Comparing the digits, keeping the words safe, noticing a lost device |
| The server and its operator | No secret. Only to store records, to answer, and to tell the truth about their order |
| Everybody else | Nothing |

## What Bellhop assumes

- The device's operating system isolates other processes and provides a cryptographically secure RNG.
- The app stores the keychain item securely and surfaces sync reports and the device list to your user.
- XChaCha20-Poly1305, HMAC-SHA256, HKDF-SHA256, SHA-3, and HPKE are secure, along with at least one of X25519 and ML-KEM-768.
- Their Rust implementations have no exploitable bugs. None of the [key-exchange crates](FORMAT.md#the-key-exchange) have had an independent audit.
- Your user actually compares the six digits on two devices they hold.
- HTTPS works properly. The client trusts standard public root CAs and does not pin certificates.

## What the server sees

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  subgraph D["On the device"]
    r("Collection: notes<br/>Name: shopping.txt<br/>Content: milk<br/>Written by: Laptop"):::plain
  end
  r -->|"encrypt"| c
  r -->|"hash with a key"| m
  subgraph S["On the server"]
    c[/"Ciphertext,<br/>padded"/]:::cipher
    m("Record 8fKx in collection Qz31<br/>Sent by device 5 at 14:02<br/>Epoch 2, in place of version 17<br/>Deleted: no"):::plain
  end
  class D,S area
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

| It sees | It does not see |
| --- | --- |
| How many collections, records and devices there are | Any name of a collection, record or device |
| Each record's size, rounded up as the app chooses. With `padding_bytes = 1` nothing is rounded | Any content |
| When a record changes, who sent it, what came together, which version it replaces, and whether it is a deletion. A write that is based on another version can tell that two devices worked on one record | Any key |
| When each device comes, goes and syncs, and its network address. The database keeps the day of its last sync, for the list of devices | |
| That a device was renamed, by which one, and how much longer or shorter the names got | Any name, old or new |
| When somebody uses the recovery words | The words |
| Tokens and invites, while they are used. The database keeps only hashes | |
| Files: how many, which record names which one, so also that one got another name, the size of each, rounded up to 4 KB, and above that by at most 12%, and when a device asks for which part. With `read_range`, that is roughly the place of a video that somebody plays | Their names, kinds, contents and keys |

The file store sees which account a file belongs to, its size, and the network address of each device that sends or gets a part of it.

Shown by `the_server_gets_no_name_no_content_and_no_key`, and for files by `neither_the_server_nor_the_store_gets_a_name_a_content_or_a_key`.

The server's own log has a line for each request, and one for each new or removed device or account. A web server in front may log more.

| In the log | `log_clients = false` | `log_clients = true` |
| --- | --- | --- |
| When, which kind of call, its result, how long it took, how many bytes and how many records | Yes | Yes |
| The first 8 characters of the account's id, when the server knows the device | No | Yes |
| The client's address, as the server [counts it](docs/server.md#requests-from-strangers) | No | Yes |
| Tokens, the rest of a path, ciphertexts, keys | No | No |

`the_log_says_what_was_asked_and_no_secret` shows it. With `true`, whoever gets the log can tell when somebody uses the app and from which network.

## The attackers

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  t[/"Thief of<br/>a device"\]:::attacker ~~~ a[/"Hostile<br/>app"\]:::attacker
  w[/"Finder of<br/>the words"\]:::attacker ~~~ p[/"Photographer<br/>of the code"\]:::attacker
  t --- D
  w --- D
  a --- D
  p --- D
  D([The user's devices]):::device --- h[/"HTTPS"/]:::cipher --- S[Server]:::server
  n[/"Somebody on<br/>the network"\]:::attacker --- h
  S --- o[/"The operator"\]:::attacker
  S --- u[/"Another<br/>user"\]:::attacker
  S --- r[/"Removed<br/>device"\]:::attacker
  S --- k[/"Thief of<br/>a backup"\]:::attacker
  o ~~~ r
  u ~~~ k
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

### Somebody on the network

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  d([Device]):::device --> h[/"HTTPS traffic"/]:::cipher --> s[Server]:::server
  e[/"On the network"\]:::attacker --x|"read, change"| h
  e -.->|"see who, when and<br/>how much, or block"| h
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

| They try to | What happens | Shown by |
| --- | --- | --- |
| Read or change the traffic | HTTPS stops it. The library refuses other addresses, except on the same computer, and follows no redirect | `plain_http_works_only_for_this_computer`, and `a_store_cannot_send_a_device_somewhere_else` for a redirect on the way to the file store. No test for one from the server or for the certificate check, which is the work of `ureq` and `rustls` |
| Send a batch of writes twice, or late | Nothing changes. Other requests have only HTTPS against that | `a_repeated_batch_gets_its_first_results`, `a_request_that_arrives_after_the_next_batch_changes_nothing` |
| See who syncs, when and how much | Not stopped | |
| Block the connection | Not stopped. Edits wait on the device | |

With a valid certificate for the server's name they are a lying server, and also have the device's token. With that they can lock the devices out and delete the account, but read nothing. An app with its own `Transport` has to do the work of HTTPS itself, and says in `accepts` which addresses it uses: only `https://`, but for this computer.

### The server, when it only looks

It sees [the table above](#what-the-server-sees) and can retain every historical ciphertext forever. That matters if a key leaks later: Bellhop provides [no forward secrecy](#what-bellhop-does-not-promise).

### The server, when it lies

This is also somebody who breaks into the server, or who can write to its database.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart LR
  s[/"Lying server"\]:::attacker
  subgraph D["At the user's device"]
    a("Changed, false or swapped rows"):::plain
    b("False keys"):::plain
    c("Keys for a device of its own"):::plain
    g("Old versions, a pretended restore"):::plain
    e("Silence"):::plain
    f("An old state for a new device"):::plain
  end
  s --x a
  s --x b
  s --x c
  s --x g
  s -.-> e
  s -.-> f
  class D area
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef area fill:none,stroke:#8b949e,stroke-dasharray:4 3
```

| It tries to | What happens | Shown by |
| --- | --- | --- |
| Change a record or make one up | Refused: it has no key. The device reads the row again at the next sync | `a_damaged_or_short_ciphertext_is_an_error`, `a_changed_row_is_counted_and_changes_nothing`, `a_row_that_was_damaged_once_is_read_again`, `a_sender_that_cannot_read_a_row_confirms_nothing` |
| Swap rows, move one to another name, account or epoch, or change its [`file_id`](FORMAT.md#a-record) | Refused. The encryption binds all of these | `a_ciphertext_opens_only_in_its_own_place`, `a_name_that_belongs_to_another_record_is_refused`, `a_changed_row_is_counted_and_changes_nothing` |
| Mark a record as deleted | Refused. Only a device can | `a_changed_row_is_counted_and_changes_nothing` |
| Leave a record out | Nothing is deleted. A device that may write uploads it again when it lists everything again or edits it | `a_missing_row_or_file_deletes_nothing` |
| Replay an old version | A device that had a newer one keeps it, and puts it back if it may write. One that had none cannot tell. After 256 restores between edits of one record, see [G13](#g13-a-full-history-lets-an-old-version-back) | `a_changed_row_is_counted_and_changes_nothing`, `an_edit_whose_answer_was_lost_cannot_undo_what_came_after` |
| Pretend that it was restored, and replay | The same. Each version says [which ones its author had seen](FORMAT.md#a-conflict), whatever the server says about its past | `a_pretended_restore_changes_nothing` |
| Show each device another state | The devices drift apart while it does. When it shows one the other's edits, neither side is lost | `a_server_with_two_states_loses_no_edit` |
| Hide changes, or throw away what it accepted | Not stopped. A device cannot tell this from silence | |
| Give a new device an old state | Not stopped. It has nothing to compare with | |
| Change the order between records | Not stopped. Each record is judged on its own | |
| Add a device of its own | Alone, it gets no keys for it. The next change of devices asks the server to remove it, which a lying server need not do. With a removed device it gets the keys when somebody recovers with the old words: [G5](#g5-old-recovery-words-can-open-a-false-account) | `a_device_that_the_server_adds_gets_no_keys` |
| Give a device false keys | Refused: a bundle needs a proof from a key that the server does not have | `a_bundle_that_no_device_made_is_refused`, `a_bundle_opens_only_for_its_member_with_a_proof` |
| Take part in a pairing | It cannot read or make the first message without the code's secret. With it, see [the photographer](#somebody-who-photographs-the-pairing-code) | `a_pairing_accepts_only_its_own_messages` |
| Name a wrong day for the last sync of a device | Not stopped. Nothing in Bellhop decides by it, but your user could remove the wrong one of two devices with one name | |
| Refuse a device, or leave it off the list | Not stopped. The device keeps its data and pairs again. Recovery words that are left off the list are reported and can be replaced. That the server refuses them shows only when somebody tries. Your app then says that the device was removed, so [it asks before it turns sync off](docs/app.md#after-an-error). While an account is made it does not say that | `a_device_that_the_server_leaves_out_stays_in_its_own_list`, `words_that_are_gone_are_reported_and_can_be_replaced`, `nobody_is_removed_from_an_account_that_is_not_there_yet` |
| Change, swap or cut the parts of a file, or give an old one | Refused, before anything reads it. The record has the hash of each part. The device asks once more and then says that the file is damaged | `a_false_part_is_thrown_away`, `a_part_with_another_hash_is_refused_also_from_who_has_the_key` |
| Keep a file back, lose it, or say that one is finished that is not | Not stopped. The device says that the server does not have it, and cannot tell these apart | `a_file_that_the_server_does_not_have_is_named_as_that` |
| Say that it lost a file that it has | Not stopped. A device with the file sends the same ciphertext again, which costs traffic. One without it has the record in `failed`. No device deletes anything | No test |
| Send a device to another address for a file | The address must have HTTPS and gets no token, and the answer is read up to the size of a part. It learns the device's network address and sees ciphertext | `a_link_goes_only_over_https_or_to_this_computer`, `a_part_comes_without_a_token_and_never_longer_than_it_can_be`, `a_store_cannot_send_a_device_somewhere_else` |
| Refuse to work, lose everything | Not stopped. The devices keep their data | |
| Keep a device busy | Simple loops fail with an error. Otherwise not stopped: a single corrupted row or bogus checksum forces a full re-list on every sync, so the app must stop endless pagination. Until it does, the device retains about 100 bytes per unreadable row. | `a_server_that_leads_nowhere_is_an_error` |
| Fill the disk of a device | Stopped. A device stores only rows that open, and only a device can make one. It also stores none above the app's own limit, and notes about 250 bytes for each of those. With more than a million of them the sync stops with an error | `rows_that_no_device_wrote_are_not_stored`, `rows_that_are_too_large_do_not_fill_the_disk` |
| Say that a row is too large, or for how long to wait | Not stopped. It keeps the row back, as when it hides changes. Each report counts it in `too_large`, and nothing here changes. The device asks for it again after a restore, a newer version of the record or an update that takes more. A wait is at most one day | `a_record_that_is_too_large_here_holds_up_no_other`, `a_time_to_wait_comes_only_from_the_server` |

### An honest server after a restore from a backup

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  b[("Backup is back")]:::server --> q("Did somebody run restored,<br/>or does the server notice?"):::plain
  q -->|"neither"| x("Edits are nearly always safe,<br/>but removed devices get in"):::plain
  q -->|"one of them"| l("Is the removal log there?"):::plain
  l -->|"yes"| y("Removed devices stay out.<br/>Newer versions come back"):::plain
  l -->|"no"| st("The command stops"):::plain
  st -->|"run again with<br/>--removal-log-lost"| w("Only the words sign in.<br/>Then the others pair again"):::plain
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| What could go wrong | What happens | Shown by |
| --- | --- | --- |
| A removed device gets in again | `restored` reads the removal log and keeps it out, also when the removal stopped halfway. When the device was still there after that and the account's devices have changed again, it stays | `a_removed_device_stays_out_when_the_log_missed_its_line`, `a_device_that_stayed_after_all_is_there_after_a_restore`, `a_restore_keeps_removed_devices_and_deleted_accounts_out`, `a_restore_does_not_bring_a_removed_device_back` |
| A removal failed halfway, because a device gave up, or the server or the database stopped | Nobody was told that it worked. A restore takes no account and no recovery words away that are in use. It can remove a device, as in the row above, because the user asked for that | `an_account_stays_when_the_client_gives_up_during_its_deletion`, `a_device_stays_when_the_database_fails_during_its_removal`, `a_removal_that_broke_off_stops_no_other_device`, `a_crash_at_any_step_leaves_a_log_that_is_true`, `nobody_hears_of_a_removal_that_the_log_does_not_have` |
| The messages of a pairing return | Only for a device that is in the account. They are encrypted for that device, and go when it signs in again or is removed | `a_restore_brings_a_pairing_back_only_for_a_device_that_is_in` |
| Old contents or deleted records return | Devices that had newer ones, and may write, put them back. The exception is a record with [a full history](#g13-a-full-history-lets-an-old-version-back). One that only receives never goes back to a version it knows | `a_restore_brings_back_the_newest_content_and_deletions_in_any_order`, `a_withdrawn_password_does_not_come_back_after_a_restore`, `an_old_backup_does_not_give_a_withdrawn_record_to_a_receiver` |
| The removal log is lost | The command stops. With `--removal-log-lost` only the words sign in, and they are the ones that the backup knows. Accounts deleted after the backup come back, and their words work again | `the_command_does_not_finish_a_restore_without_the_log`, `a_restore_keeps_removed_devices_and_deleted_accounts_out` |
| The newest keys are lost with the only device that had them | The removal log has a copy of them, encrypted for the words. So the words open the account, also those that replaced others after the backup | `the_new_words_survive_a_restore`, `a_restore_keeps_the_words_that_replaced_others`, `a_restore_brings_back_only_the_last_words`, `the_words_help_when_nobody_has_the_newest_keys` |
| Two devices ended a conflict differently before the restore | It is a conflict again, and they come to rest. An edit wins over a deletion, so a deleted record can come back | `devices_that_ended_a_conflict_differently_come_to_rest`, `a_deletion_that_came_from_another_device_stays_after_a_restore` |
| A version comes back that was in a conflict, and has a conflict copy | The device finds that copy. When the user has edited it, there is a second one, and a deleted one comes back | `a_conflict_that_comes_back_finds_its_copy` |
| An app loses its file at the same time | The device puts its own version back. When another device changed the record after the restore, the edit can be lost: **open**, [G10](#g10-a-lost-file-can-lose-an-edit) | `a_restored_deletion_does_not_take_the_last_copy_of_an_edit`, `an_edit_is_lost_when_an_app_loses_its_file_after_a_restore` |
| The server lost a file that a record names | The record is stored without it, and so is each later edit. The app hears of it at each sync, on every device that has the record. One that has the bytes brings the file back. When the file store still has them, any of these devices can | `a_record_goes_on_without_its_lost_file`, `a_file_that_the_server_lost_comes_back_from_the_device_that_has_it`, `a_file_that_the_store_still_has_comes_back_without_its_bytes`, `a_newer_file_does_not_wait_for_a_lost_one` |
| The file store lost a part, and the server's database does not know it | The first device that misses the part makes the server look. A device that has the file sends it again. No record changes, except when the file store refuses the right part because a wrong one is in its place: then the content goes up as a new file. A false claim costs one look, and an outage changes nothing. **A part with the right size and wrong bytes stays**, because the server cannot tell: the devices refuse it | `a_part_that_the_store_lost_goes_up_again`, `a_part_with_another_size_goes_up_as_a_new_file`, `only_a_part_that_is_really_gone_makes_a_file_unfinished`, `a_store_that_gives_no_clear_answer_loses_no_file`, `a_part_with_wrong_bytes_stays_until_the_file_changes` |
| The server has two files of one image, from two devices, and the one that the app keeps is broken | The other device still has its image. Others hear that the file is damaged, until your user adds the image again on a device that has it | `the_same_new_image_in_two_folders_is_there_once` |
| The backup does not know a file, or knows it as unfinished or as deleted | `restored` forgets every file that no record names, because a `purge` can have deleted it since. `purge` deletes nothing that the database does not know for `file_keep_days` after `restored`, and the two never run at once. Until then each device can name its files again, also without the bytes. It needs a backup that is not older than that | `after_a_restore_each_device_has_time_to_hold_its_files`, `a_restore_does_not_bring_back_a_file_without_its_parts`, `no_order_of_events_loses_a_file_or_leaves_one_behind` |
| Nobody runs the command | The server notices a restore when the removal log, or the mark next to it, is newer than its database, and does the same as the command. It looks when it starts and stops, every hour, and before `purge` | `a_server_notices_that_its_database_was_restored`, `a_server_that_stops_leaves_a_mark` |
| Nobody runs the command, and the server does not notice either | Edits are safe, unless [something else goes wrong too](#g9-a-restore-can-go-unnoticed): a device sees that [the rows are not the ones it knows](FORMAT.md#a-restore), and puts its newer versions back. But a removed device can sign in until a device that knows of the removal syncs, or the account can split: **open**, [G9](#g9-a-restore-can-go-unnoticed) | `a_forgotten_command_loses_no_edit_in_any_order`, `an_edit_after_a_refused_retry_is_not_taken_for_it`, `a_deleted_record_does_not_come_back_with_a_new_key`, `who_only_read_an_edit_puts_it_back`, `an_edit_under_a_number_that_was_read_before_arrives`, `a_forgotten_command_after_a_removal_loses_no_edit`, and the [random test](crates/bellhop-sync/tests/interleavings.rs) |
| The same, and there are files | `purge` trusts a list that is older than the file store. A file that was free in the backup, and that a record has named since, can be deleted: **open**, [G9](#it-can-lose-a-file). A file that a record named in the backup stays | `a_restore_that_nobody_notices_can_lose_a_file`, `no_order_of_events_loses_a_file_or_leaves_one_behind` |

### Somebody with a copy of the database or a backup

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  k{{"A key that leaks later"}}:::key -.->|"opens all of it"| c
  t[/"Thief"\]:::attacker --x|"read"| c[/"Ciphertexts"/]:::cipher
  t -.->|"see"| h("Hashes of tokens,<br/>sizes and times"):::plain
  c --- b[("Copy of the database")]:::server
  h --- b
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| They try to | What happens | Shown by |
| --- | --- | --- |
| Read records or keys | They have only ciphertext, until a device's secret or the words leak | `the_server_gets_no_name_no_content_and_no_key` |
| Sign in | The database has only SHA-256 hashes of long random tokens and invites | No test. See [`schema.sql`](crates/bellhop-server/schema.sql) |
| Find older versions | The tables keep only the latest. Postgres keeps old rows until its next vacuum, and longer in its log and in backups | `no_table_keeps_an_old_ciphertext`, `a_deletion_leaves_no_old_ciphertext_on_the_server` |
| See the metadata | Not stopped. They see most of what the server sees, without network addresses | |
| Block a pairing that is open right now | Not stopped. The first message needs only the pairing's id | |

Who can also write to the database is a lying server. Who can write to the removal log decides who stays out after a restore.

### Another user of the same server

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart LR
  u[/"Another user"\]:::attacker -->|"own token"| s[Server]:::server
  s --> a("Their account"):::plain
  s --x y("The user's account"):::plain
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

| They try to | What happens | Shown by |
| --- | --- | --- |
| Read, change or delete rows or devices of another account | Refused. The account comes from the token and never from the request | `a_user_never_reaches_another_users_data` |
| Answer or finish a pairing of another account | Refused | `a_pairing_goes_one_way_and_once` |
| Make an account with the id of a deleted one, to get what is left of its files | Refused. The removal log has the id | `nobody_gets_the_id_of_a_deleted_account` |
| Get, replace or name a file of another account | Refused. The same `file_id` in two accounts means two files, in two places | `a_user_never_reaches_another_users_files` |
| Make more accounts | Each needs an invite, which works once. A restore brings back one that was used after the backup, until it expires | `an_account_needs_an_unused_invite`. No test for the restore |
| Use up the server | See [denial of service](#somebody-who-wants-to-stop-or-fill-the-server) | |

### A device that was removed

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  p[/"Removed phone"\]:::attacker --- a{{"Old key"}}:::key
  l([Laptop]):::device --- a
  l --- b{{"New key"}}:::key
  p --x|"never gets"| b
  a --> o[/"What it already had"/]:::cipher
  b --> n[/"New records, and the old<br/>ones encrypted again"/]:::cipher
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

It keeps its data, all keys up to then, the names of the other devices, and the secret with which the recovery words check new keys. It never had the words.

| It tries to | What happens | Shown by |
| --- | --- | --- |
| Sign in, or get a link to a file | Refused. A link from before works until its time is over: with the example config, one hour to get a part and a day to store one | `a_new_device_costs_no_new_encryption_and_a_removed_one_does`, `an_epoch_changes_devices_and_keys_in_one_step`, `a_removed_device_gets_no_link_and_no_later_file` |
| Change a finished file, with a link that it asked for before | Works for a day at a file store that [takes a second upload](docs/server.md#files), if it asked for two links for one part. At others it is refused. The record has the hash of each part, so a changed one is never taken for the right one | `a_link_from_before_can_change_a_file_at_some_stores` |
| Read what is written with the new key | It cannot. The next sync of any device that has a collection encrypts its old records again. There are exceptions: [G16](#g16-a-collection-that-nobody-syncs-keeps-the-old-key). **A large file is not encrypted again.** The device keeps the keys of the files that it knew, so with a copy of the file store it can still read those | `a_new_device_costs_no_new_encryption_and_a_removed_one_does`, `a_record_gets_the_new_key_from_any_device_that_has_it` |
| Write under its old key, at an honest server | Refused | `a_write_needs_the_current_epoch` |
| Write under its old key, together with the server | Refused by each device that has synced since the removal. **Open** through a new device, and through one that has not: [G1](#g1-a-new-device-can-hand-on-what-a-removed-one-wrote) | `a_removed_device_and_the_server_cannot_change_what_a_device_has` |
| Read what a device writes that has not heard of the removal, together with the server | Not stopped. The server can keep the news from that device, which goes on with the old key. The two can also give it false keys | |
| Make later edits look old, together with the server | Stopped, for each edit of a device that has seen the false version. Before that, it is [G1](#g1-a-new-device-can-hand-on-what-a-removed-one-wrote) | `an_edit_wins_over_a_version_that_claims_to_have_seen_it` |
| Make a record too large to edit, together with the server | A history adds at most 6 KB to it. A version with a longer one is refused, and then the record waits, as when the server refuses to work. A full history also lets an old version back, see [G13](#g13-a-full-history-lets-an-old-version-back) | `a_long_history_does_not_freeze_a_record` |
| Take over a later recovery, together with the server | Stopped, once the words are replaced. Each device asks for that after a removal. Until then, or with the old paper, it works: [G5](#g5-old-recovery-words-can-open-a-false-account) | `a_removed_device_cannot_take_over_a_recovery_with_the_new_words`, `every_device_knows_whether_the_words_have_to_be_replaced` |
| Leave the list by itself, so that nobody replaces the words | Each device sees who is gone and asks for new words | `a_device_that_disappears_exposes_the_words_too` |
| Recognize a record by its name, together with the server | Not stopped. The `id_key` never changes | |

### A stolen device that is still in the account

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart LR
  t[/"Thief with an<br/>open device"\]:::attacker
  t -.-> r("Read and change everything"):::plain
  t -.-> a("Add devices"):::plain
  t -.-> o("Remove all others,<br/>and replace the words"):::plain
  t -.-> x("Delete the account"):::plain
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

Bellhop stops none of this. The system's lock and keychain have to. Remove the device from another one, or recover with the words and do not keep it. A thief can use up the [changes of the day](docs/server.md#limits) for all devices. Then only the words can still remove it, and new words have to wait until the next day. **Then look at the list of devices**: the thief may have added one. Bellhop marks each device that another one added, and says when another one replaced the words. `a_device_that_somebody_else_added_is_reported` shows it. **A thief can also rename devices**, so that the laptop is called "Phone". No code changes with a name, so before a removal your user compares the code in the list with the one that the device in their hand shows.

### Somebody who photographs the pairing code

The code holds a secret for this one pairing and no key of the account. It works for as long as the server's `pairing_seconds`, and only for the first device that uses it. The picture shows the strongest case, in which the photographer also controls the server.

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant O as Old device
  end
  box rgba(220,38,38,0.2)
  participant X as Attacker with<br/>code and server
  end
  box rgba(37,99,235,0.2)
  participant N as New device
  end
  O-->>X: Code, in a photograph
  O-->>N: 1. Code on the screen: a secret and a hash
  N->>X: 2. My name and public key
  X->>O: 2. The attacker's instead
  O->>X: 3. Number, hash of the voucher
  X->>N: 3. Both must match the hash
  Note over O: 482 913
  Note over N: 077 215
  Note over O,X: The user sees that they differ and says no.<br/>No key of the account was sent
```

The attacker has to send their own key before they know the number, so the digits are the same only by chance.

| They try to | What happens | Shown by |
| --- | --- | --- |
| Join first, without the server | The old device shows the digits of the thief's device, and the new one shows none. Without a yes the thief gets nothing | `who_reads_the_code_first_shows_other_digits_or_none` |
| Replace the new device's message, with the server | The digits differ, except by a chance of one in a million for each try | `a_server_that_exchanges_the_first_message_changes_the_digits` |
| Give the new device false keys, with the server | Refused, unless the digits were the same by chance. The last message needs a secret, the [voucher](FORMAT.md#pairing), that the old device gives only to the device with the yes | `a_pairing_accepts_only_its_own_messages` for the voucher |
| Read the messages | They learn the new device's name and public key, and when it signs in for the first time, because [the messages wait until then](FORMAT.md#how-long-the-server-keeps-a-pairing). The keys are encrypted for the new device | `a_pairing_accepts_only_its_own_messages`, `a_finished_pairing_waits_until_the_new_device_signs_in` |
| Block the pairing | Not stopped. The user makes a new code | `who_reads_the_code_first_shows_other_digits_or_none` |

A user who says yes without comparing the digits gives the account away.

### Somebody who gets the recovery words

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  w{{"24 recovery words"}}:::key --> t[/"Finder"\]:::attacker
  t -.->|"at the server,<br/>or in a copy"| e("Everything"):::plain
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

Nothing stops them, until the words are replaced. They can also remove all devices in one step. That is nothing new for them: they can add a device, and any device can remove the others. Any device can do that at any time, also the only one, and the account key changes with them. If the finder only reads, nobody is told, because reading adds no device. `the_old_words_work_until_the_new_ones_are_typed_back` shows both. Guessing them is hopeless, because they stand for 32 random bytes. `the_words_bring_everything_back_when_all_devices_are_gone` also tries wrong words.

### Somebody who records now and has a quantum computer later

They keep all that the server stores and receives today, and wait. A large quantum computer finds the private key for an X25519 public key.

**With X25519 alone**, as in an earlier format, the recording and one public key were enough. A removed device knows such keys.

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  r[/"Recording"/]:::cipher --> q[/"Quantum computer"\]:::attacker
  p{{"One public key"}}:::key -.-> q
  q -.-> s{{"Its private key"}}:::key -.-> v{{"Account keys so far"}}:::key -.-> e("Records"):::plain
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

**Now, with X25519 and ML-KEM-768** ([FIPS 203](https://csrc.nist.gov/pubs/fips/203/final)), they get only one of two secrets. Nobody knows an attack for the other:

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  r[/"Recording"/]:::cipher --> q[/"Quantum computer"\]:::attacker
  p{{"One public key"}}:::key -.-> q
  q -.-> s{{"X25519 secret"}}:::key --> v{{"Account keys: need both"}}:::key
  q --x m{{"ML-KEM-768 secret"}}:::key --> v
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

| They try to | What happens | Shown by |
| --- | --- | --- |
| Open a recorded bundle, or the last message of a pairing | They have to break ML-KEM-768 as well as X25519, even when they know the public key | `a_message_needs_both_parts_of_the_key`, `the_key_exchange_is_the_one_of_the_hpke_draft` |
| Send a message or a public key with only one part of the exchange, or in an earlier format | Refused | `a_message_needs_both_parts_of_the_key` |
| Decrypt the records, or find the secret in a hash or a proof | They have to guess 256 random bits, which is not possible with a quantum computer either | No test |
| Read the HTTPS traffic around it | Not stopped by Bellhop. The library normally offers a hybrid key exchange next to older ones. The web server in front chooses, and Bellhop does not check. When it chose an older one, they find the metadata, and the tokens of the devices and the words, which work for as long as the server knows them | No test |

**What this rests on.** Nobody can prove that ML-KEM holds. If it breaks and no quantum computer exists, X25519 still protects the keys. If both break, nothing does. The two parts come from one library, `x-wing`, so a mistake there can hurt both at once.

### Somebody who shows a user a false code or address

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  c[/"Attacker's own<br/>pairing code"\]:::attacker -.->|"scan"| d([The user's device]):::device
  d -.->|"your records"| a("Attacker's account"):::plain
  f[/"Address of a<br/>false server"\]:::attacker -.->|"type words"| e([New device]):::device
  e -.->|"their token"| g("Remove devices, or<br/>delete the account"):::plain
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
```

Neither is stopped, and there is no test. In the first case the digits are the same, because both devices are honest about them, so the app has to say what joining an account means. In the second the false server can read nothing: the token does not lead back to the words.

### A malicious or careless app

A malicious app has everything, because the library runs inside it. A careless one can lose the protection by accident:

| The app | What happens | Shown by |
| --- | --- | --- |
| Fails to list some records | Nothing is deleted elsewhere, and they come back. In a collection that only sends, a missing record is a deletion | `a_missing_row_or_file_deletes_nothing` |
| Puts back an older `data.db`, and keeps the newer state file | Not stopped, also in a `RecordStore` of its own. Old texts go out as new edits. [The guide](docs/app.md#where-the-records-are) says what to do | `an_older_database_beside_a_newer_state_file_undoes_edits` |
| Finds a file missing that is only away for a moment, or whose drive is not there | With `bellhop.synced_folder()`, it is no deletion before its time, and none while its folder is away or another one has its place. A copy of the whole drive, block by block, looks like the drive itself. When a deletion or a change is wrong all the same, the other devices have a backup of the old file, for as long as the app leaves it there | `a_file_that_is_missing_for_a_moment_is_not_deleted`, `a_subfolder_that_is_gone_waits`, `a_new_folder_in_the_place_of_the_old_one_deletes_nothing`, `what_another_device_replaces_or_deletes_is_backed_up_first`, `no_text_is_nowhere_in_any_order` |
| Has a large file whose bytes are not here yet, or that somebody changes while Bellhop moves it | It is no deletion. Bellhop takes the old file out first, reads it again, and puts it back when it is not the one that it knows. Nothing goes over a file that appears in between, with one gap: **on a drive that cannot promise that, such as an exFAT stick, a file that another program puts there in the same moment is lost** | `a_file_that_is_not_downloaded_is_not_deleted`, `a_stop_at_any_step_loses_nothing`, `another_program_can_act_between_any_two_steps` |
| Leaves a large file on the server, or stops while it does | It is no deletion. The record names the file as before, and another file under its name goes up only after the first one has a new name on the server. If the file store itself loses its bytes, this device has no copy to send again. Once a device has noticed the loss, reports name the file, with up to 100 lost files at a time, until a device that has it sends it, or your user calls `delete_waiting` | `a_file_that_stays_on_the_server_is_not_deleted`, `a_waiting_file_stays_after_a_conflict_a_restore_and_a_new_file`, `a_stop_beside_a_mark_deletes_nothing`, `a_deletion_counts_until_the_file_is_at_its_place`, `a_full_account_lets_go_of_no_file_on_the_server`, `a_copy_that_the_server_has_not_heard_of_lets_go_of_no_file`, `a_restore_with_another_edit_lets_go_of_no_file`, `a_deleted_copy_that_waits_comes_back`, `nothing_that_waits_is_lost_in_any_order` |
| Removes a download, or stops while it does | It is no deletion. The device removes its copy only after the server has given its record once more, which has to name this file, and that its store has each part with the right size. It reads the file once more before that, and one that has changed stays. On all systems but Windows, what a program writes into its open file after the removal is lost. **A server that lies, or a part with wrong bytes, takes the last copy** when no other device has the file. Bellhop cannot check that without a download | `a_download_is_removed_only_when_the_server_has_all_of_it`, `a_removed_download_is_always_named_at_the_server`, `a_download_that_is_in_use_stays`, `a_write_into_an_open_file_after_its_removal_is_lost`, `a_removal_deletes_nothing_elsewhere_whatever_happens_at_any_step`, `wrong_bytes_at_the_server_show_only_after_a_removal`, `nothing_that_waits_is_lost_in_any_order` |
| Marks a file as large and later no more, after your user deleted it, **and the same content comes back under the same name once the server has deleted the bytes** | Not stopped. The other devices get no file, and the report names it. The content stays on this device, and goes out with its next edit | No test |
| Lets another program keep a file open while it writes | Not stopped. A version from another device can take the place of that file, and the rest of the text goes under | No test |
| Deletes a lot by mistake | Above a limit that the app sets, deletions wait for a yes, in both directions. A single one never waits, and a yes counts only for what the last report asks | `many_deletions_wait_for_a_yes_in_both_directions`, `deletions_of_waiting_files_wait_for_a_yes_too`, `a_yes_to_an_older_account_deletes_nothing_in_the_next_one`, `a_yes_that_comes_too_late_is_none_for_later_deletions` |
| Says that only one version may stay, with `keep_one()` or `MergeOutcome::KeepRemote` | The edit of this device is gone. `SyncReport::replaced` names the record, and has no content of it | `one_value_stays_and_the_report_names_the_other` |
| Cannot store its secret | A new account does not start. A device that joins or uses the words can stay in the list although nobody has it | `a_secret_that_cannot_be_kept_stops_everything` |
| Uses a record's name as a path without a check | Not stopped. Names come from other devices, and `../` is a valid one, as is one that leads through a link in the folder. `path_of` gets such names too. The [folder example](crates/bellhop-sync/examples/folder.rs) checks them | `a_name_stays_in_the_folder`, `two_names_for_one_file_are_not_mixed` |
| Edits the record of a file and forgets the file | Cannot happen, because no app writes one. Bellhop makes the record of a large file, and reads the file from it. A store without files does not get such a record | `every_edit_of_a_record_names_its_file`, `a_file_in_a_collection_without_files_needs_an_update` |
| Gives a file another name, swaps the names of two files, or has a conflict of two files, and **the new name does not reach the server for 30 days** | **The server deletes the file.** It keeps a file that no record names for `file_keep_days`, which is 30 in the example. A new name can stay away when the account is full, when the record is too large, when your app cannot read it, or when the device stops in the middle of a sync and stays away. In each sync until then, the report of that device has the record in `no_room` or `failed`, so tell your user. When a version from another device under that name is too large for this one, `too_large` only counts it. Until the name arrives, the other devices can be without the file. It is lost only when no device has its bytes any more: one that has them can send them again | `a_full_account_names_the_copy_of_a_file_in_each_report`, `a_new_name_without_room_is_in_each_report`, `a_new_name_behind_a_version_that_is_too_large_is_only_counted`, `a_new_name_that_cannot_be_read_is_in_each_report`, `a_swap_can_go_in_two_steps`, `a_deleted_copy_leaves_the_file_when_the_edit_still_waits` |
| Names the file of another record, or a file for a note | Refused by every device that reads it. A changed library can still say that a file is [missing for now](FORMAT.md#a-record) while the server has it, and the server then deletes it after `file_keep_days` | `records_that_a_reader_refuses` |
| Changes a file during its upload | A part leaves only with the hash that the record has, so the server never gets a mix. The next sync sends the new version | `an_edit_while_a_new_file_is_read_goes_up_too`, `bytes_that_changed_never_leave_the_device` |
| Treats `ReceiveOnly` as a permission | Not stopped. It is a rule on that device, which has all keys and could write | |
| Keeps the secret in a file, pads nothing, or hides the report | Not stopped | |

The library's own state file has no key and no content. It holds ciphertexts, ids, the address of the server and the time of the last sync. For `bellhop.synced_folder()` it also has the path, the name and a plain hash of each file, which lies readable next to it, and the name, the size and a plain hash of each large file that waits on the server. While a note is replaced or deleted, `state.db-old` has a readable copy of the old one, and after a stop until the next one. For a large file it also has the file record, encrypted with a key that comes from the keychain. The parts of its download are readable in `state.db-parts`, until the file is at its place. On the way there, the file is in `.bellhop-moving` in its folder. A deleted one leaves its name. That time says that the server answered, and not that it gave out everything. `data.db` next to it is there only for an app that uses `bellhop.kv()`. It has the contents, and the names of deleted records, as readable as any database of the app.

### Somebody who wants to stop or fill the server

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  a[/"Attacker"\]:::attacker --> b["Body limit, token lookup"]:::server --> m["Requests a minute"]:::server --> q["Records and bytes"]:::server --> d[("Disk")]:::server
  a -.->|"many or slow connections"| b
  m --> c["Changes of the<br/>devices a day"]:::server --> d
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

| They try to | What happens | Shown by |
| --- | --- | --- |
| Store too much in an account | Limits for records and bytes. A deleted record still counts as one | `limits_hold`, `a_full_account_can_still_delete`. No test that a deleted record counts |
| Add devices without an end | A limit of devices for each account. The recovery words can go up to twice that, so that they work in a full account too | `the_words_have_room_in_a_full_account`, `a_full_account_can_be_recovered` |
| Fill the disk with keys, pairings and lines of the removal log | A limit each day for changes of the devices and keys, and one unfinished pairing at a time. `purge` takes out of the log what no restore needs. [So much is left](docs/server.md#what-one-account-can-take). Somebody without an account makes no line | `an_account_adds_only_so_much_to_the_log`, `an_account_has_one_unfinished_pairing`, `a_stranger_makes_no_line_for_the_removal_log`. No test of the numbers |
| Store more in a file than the server counts | A link fits one length and one content. It needs a file store that [checks both](docs/server.md#files) | `a_link_takes_only_the_bytes_that_it_is_for`, `a_file_has_one_size_and_not_too_much_of_it` |
| Store many files | Limits for one file, for all files of an account, and for these with the deleted ones that wait for `purge`. Only a file that the file store has already is taken above them, because it adds nothing. One that has lost a part can come again above the limit for one file, with the same size and within the room of the account | `an_account_has_room_for_so_many_files` |
| Leave files behind that nobody can use | [`purge` deletes them](docs/server.md#when-a-file-is-deleted): a file that no record names, an upload that nobody finished, and all of a deleted account | `a_file_leaves_some_days_after_the_last_record_let_go_of_it`, `an_upload_that_nobody_ends_leaves_after_its_last_link`, `the_files_of_a_deleted_account_leave_at_once` |
| Send large requests | Limits for a request, a record and a page. A page always holds one record, also a larger one. A record that is left out of an answer counts whole for the page, because the server reads it. The server keeps nothing of a request that is too large, and stops reading it at `refused_request_bytes` | `a_body_that_is_too_large_or_not_json_is_refused`, `a_device_sends_all_of_a_large_request_before_the_answer`, `limits_hold`, `a_page_ends_before_it_grows_too_large`, `a_page_reads_only_so_much` |
| Send many requests | A limit each minute for each account. Requests without a known token have one for each address, and one for all together. Each of them still costs a look into the database, like `/health`, which has no limit | `an_account_and_strangers_have_a_limit_of_requests`, `one_address_does_not_use_up_the_requests_of_all_strangers` |
| Use one link to the file store again and again | Not stopped, and Bellhop does not see it. Each use is a request to the file store, and each download is traffic, so it can cost money where the file store charges for them. A link ends: with the example config, after an hour to get a part and a day to store one | No test |
| Keep strangers' requests at their limit | One address cannot, when the server [knows the addresses](docs/server.md#requests-from-strangers). Many together can: with the example config it takes ten. One IPv6 connection can have more than ten that count, and behind the Docker guide all of IPv6 can count as one. Nobody can then add a device with a code or make an account with the library. Signed-in devices and the words go on | The same tests |
| Open many connections, or send slowly | Not stopped. The web server in front has to limit both, and who may ask `/health` | |

## The same by STRIDE

| | What stops it | What is left |
| --- | --- | --- |
| **Spoofing** | Random tokens over HTTPS, proofs on new keys, six digits | A false code or address, a stolen device, the words |
| **Tampering** | Encryption that binds each record to its place | G1, G5, G13 |
| **Repudiation** | Nothing. Any device can write another's name on a version, and the server keeps no history | Bellhop does not say who did what |
| **Information disclosure** | Encryption on the device, padding, new keys after a removal | [What the server sees](#what-the-server-sees), no forward secrecy, G5, G16 |
| **Denial of service** | Limits for each account and request | G8, G9, a server that refuses, and connections |
| **Elevation of privilege** | The account comes from the token. A device that the server alone adds gets no keys | All devices are equal, so one that is taken over has everything |

## Known gaps

Here Bellhop is weaker than it should be. [Special cases](docs/special-cases.md#limits) has these and the limits without an attacker, each with its smallest steps. Each attack was tried against this code and works. Tests show each of them. A change that closes one should bring its test and take it off this list. The numbers stay, so G2 to G4, G6, G7, G11 and G14 are missing: they are closed.

| Gap | What it takes | Is an edit lost? |
| --- | --- | --- |
| [G1](#g1-a-new-device-can-hand-on-what-a-removed-one-wrote) | A removed device, together with the server, and a device that is new or has not synced since the removal | Yes, they can overwrite and delete |
| [G5](#g5-old-recovery-words-can-open-a-false-account) | A removed device, together with the server, and a user who recovers with words from before the removal | No, but the two read and change all that is written from then on |
| [G8](#g8-keys-that-have-grown-can-stop-a-recovery) | Very many changes of the devices, or a stolen device that fills up the keys while it is still in the account | No, but the words do not work until the operator raises a limit |
| [G9](#g9-a-restore-can-go-unnoticed) | A restore without the command, and a server that was killed within an hour after the backup, or whose database was replaced while it ran, or whose removal log is lost too | Only when [something else goes wrong too](#g9-a-restore-can-go-unnoticed). But [a file can be lost](#it-can-lose-a-file), or [the account can split](#the-account-can-split) |
| [G10](#g10-a-lost-file-can-lose-an-edit) | An app that loses a file, after a restore or a request that got lost, and a change on another device | **Yes** |
| [G12](#g12-a-device-can-forget-what-it-wrote) | A restore, a user who had gone back to an old text, and a device that lost its state file, or whose app stopped halfway | **Yes**: the newer text comes back. With a receiver the two differ |
| [G13](#g13-a-full-history-lets-an-old-version-back) | More than 256 restores between edits of one record, or a removed device with the server | No, but old content returns. When an old deletion returns and the edit has its text: **yes** |
| [G15](#g15-a-deleted-account-can-come-back) | A server or a device that stops in the moment between two steps of the deletion, a database that is lost before the next request, and an older backup | No, but a deleted account is back |
| [G16](#g16-a-collection-that-nobody-syncs-keeps-the-old-key) | A removed device that gets old versions from the server or a backup, of a collection that no device syncs any more, or whose only sender is gone when the server is restored | No, but it can read those versions |
| [G17](#g17-a-deleted-copy-can-take-the-other-text-with-it) | A conflict whose copy reaches the server while the note itself does not, such as a note that is too large, and a user who deletes that copy on another device. For a file, also two edits with that deletion between them | **Yes** |

Each one below is a chain of events. Most steps are harmless alone, and it takes all of them. A device notes in its state file what it has sent and got.

**Elsewhere** says which other tools have the same weakness. It answers the general question, such as "can a removed device still get data in?", and not whether they have the same rare chain. We read their documentation and code in December 2026, and ran nothing. "Said" means that the project says it, and "read" that we conclude it from its code or protocol. Seven were looked at: [Etebase](https://www.etebase.com/), [Jazz](https://jazz.tools/), [Syncular](https://github.com/syncular/syncular), [PowerSync](https://www.powersync.com/), [Joplin](https://joplinapp.org/) with encryption on, [Standard Notes](https://standardnotes.com/) and Firefox Sync, which here is the shared code of the desktop browser, without bookmarks. PowerSync has [no encryption of its own](https://github.com/powersync-ja/powersync-docs/blob/335551c2aa8e143de77f9eb931a95d08a14a5d0a/client-sdks/advanced/data-encryption.mdx#L193-L197), so it is named only where that does not matter.

[`sequences.rs`](crates/bellhop-sync/tests/sequences.rs) runs every short sequence of such events, and [`known_losses.txt`](crates/bellhop-sync/tests/known_losses.txt) lists each one that loses something, with the reason. `BELLHOP_SEQUENCE='<sequence>' cargo test -p bellhop-sync --test sequences -- --nocapture` replays one of those below.

### G1: A new device can hand on what a removed one wrote

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  t[/"The removed phone and the server:<br/>a false note, under the old key"/]:::bad --> q{"Has this device synced<br/>since the removal?"}
  q -->|"yes"| no("It refuses the note, and<br/>puts its own back"):::device
  q -->|"no, or it is new"| yes("It takes the note, and stores it<br/>again under the new key"):::bad
  yes --> all("Now the others take it too"):::bad
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef bad fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

1. A thief steals your user's phone, and your user removes it on the laptop. That alone is harmless: an honest server refuses the phone.
2. The thief also breaks into the server. It now hands out a false note that the phone wrote. The laptop has synced since the removal, so it refuses the note and puts its own back. That is harmless too.
3. Your user adds a new tablet. It has never seen the notes and cannot tell the false one from the true one, so it takes it.
4. The tablet stores the false note again under the new key. Now the laptop takes it too.

**The harm:** the two can change, delete and add notes, and nothing is reported once the tablet has handed them on. They cannot read what is encrypted with the new key.

A tablet that has not synced since the removal does the same, and so does one that has lost its state file. The server can also keep the news of the removal from a device. With the laptop alone it is closed after its first sync. `a_removed_device_and_the_server_cannot_change_what_a_device_has` shows what is refused, and `a_new_device_can_hand_on_what_a_removed_one_wrote` what is not.

Nothing of a refused version gets the new key, also not from a device that only sends, or when your user writes a note with the same name (`a_forged_note_does_not_get_into_a_new_one_of_the_user`). What a device could not take in at once is still taken later, but only the very same bytes (`what_waits_since_before_a_removal_is_no_forgery`, `a_deletion_that_waits_lets_no_other_version_in`).

**What the check costs.** A device refuses each version under the key of a removed device that it does not know, and counts it in `refused_versions`. Three honest cases look the same to it:

- The server is restored and has forgotten the removal, and a tablet that has not heard of it writes a note. The tablet sends it again at its next sync: `an_edit_of_a_device_that_has_not_heard_comes_back`. When the tablet is lost before that, the note is lost too.
- An operator restores an old backup, devices sync, and then the operator restores a newer one. The laptop refuses the notes in it that it has never seen. They are lost only when no other device has them.
- The laptop still has the phone's version of a note to settle, because your user edits the same note. Then a backup from before the last removal or the last new recovery words is restored, with an older version of that note. The laptop refuses it, and its own version goes up. The phone's text is lost only when no other device has it.

A row that arrives damaged at the first sync after a removal, and whole later, is refused too.

**Elsewhere:** we found no check in any of them that refuses new data under an old key. Etebase, Firefox Sync and Joplin keep their key: a new password only locks it again ([read](https://github.com/etesync/etebase-rs/blob/4087c69afe0316ae85d839d603f02fc7530b6305/src/service.rs#L338-L403), [said](https://github.com/mozilla/ecosystem-platform/blob/a9a3436dc98e32c58a2b18a69a73ab9b0f22e3b9/docs/explanation/onepw-protocol.md#L144), [said](https://github.com/laurent22/joplin/blob/0e2e191a5e762af9600584cd0fee27caee4a53b9/readme/dev/spec/e2ee/index.md#L79-L81)). Jazz and Standard Notes make a new one, and still read with every key that they have ([said](https://github.com/garden-co/jazz/blob/488d51b1528f483199753ce5da250102233163cf/crates/jazz/SPEC/E2EE_PROTOCOL.md#L3320-L3321), [read](https://github.com/standardnotes/app/blob/9cd8ddcf6aca08cca504310ad3b3aa144dc93079/packages/services/src/Domain/ItemsEncryption/ItemsEncryption.ts#L85-L94)). In Syncular the app makes the keys, and it is the same while the app keeps the old ones ([read](https://github.com/syncular/syncular/blob/60c0851d20fdd3b8342b859f3d9f9c0a6799d2f8/apps/docs/src/content/concepts-encryption.md#L148-L167)).

### G5: Old recovery words can open a false account

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  p[/"Removed phone and<br/>lying server"\]:::attacker -->|"make"| b[/"Bundle with<br/>a false key"/]:::cipher
  b -.->|"taken"| o{{"Old words"}}:::key
  b --x|"refused"| n{{"New words"}}:::key
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef attacker fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

1. A thief steals your user's phone. Your user removes it on the laptop, and writes 24 new words on new paper. The old paper stays in the drawer. That alone is harmless: an honest server does not take the old words any more.
2. The thief also breaks into the server. With what the phone knew, the two make a false account that the old words open. That is harmless too, as long as nobody uses them. The new words refuse it.
3. A year later the laptop breaks. Your user finds the old paper, and types those words into a new laptop.
4. The false account opens, and your user goes on writing in it.

**The harm:** the thief and the server read and change all that is written from then on.

| It also happens when | What helps |
| --- | --- |
| Your user types the old words, as above | Destroy the old paper once the server has the new words, which is when `Bellhop::replace_recovery_words` returns without an error, or `Bellhop::recovery_words_status` says `WrittenWords::KeepNewest`. The paper code on each says which one is old. A recovery shows the list of devices before it changes anything, but the attackers can choose the names in it |
| Your user stops before the new words are typed | The old ones still work, and Bellhop reports `Exposed` until they are replaced |
| The server gives no answer to the new words | Either words can be the ones that work, so your user keeps every paper until another try succeeds or `Bellhop::recovery_words_status` says `WrittenWords::KeepNewest`. It never says that of words that a removed device could know |
| All devices are lost before the words are replaced | Nothing. Only the old words are left |

`a_removed_device_cannot_take_over_a_recovery_with_the_new_words` shows it with the old words, and that it fails with the new ones.

**Elsewhere:** in Etebase and Joplin, an old password opens the account's keys with an old copy from the server, because the keys stay the same ([read](https://github.com/etesync/etebase-rs/blob/4087c69afe0316ae85d839d603f02fc7530b6305/src/service.rs#L338-L403), [read](https://github.com/laurent22/joplin/blob/0e2e191a5e762af9600584cd0fee27caee4a53b9/readme/dev/spec/e2ee/index.md#L79-L81)). In Firefox Sync, a new password changes neither the main key nor the recovery key ([said](https://github.com/mozilla/ecosystem-platform/blob/a9a3436dc98e32c58a2b18a69a73ab9b0f22e3b9/docs/explanation/onepw-protocol.md#L144), [said](https://github.com/mozilla/fxa/blob/ee2e2b0327a3620e921d1c2aa73156c56f1a5180/packages/db-migrations/databases/fxa/patches/patch-197-198.sql#L42-L47)). In Jazz, a removal retires the recovery keys of the device ([said](https://github.com/garden-co/jazz/blob/488d51b1528f483199753ce5da250102233163cf/docs/content/docs/e2ee/devices-and-recovery.mdx#L246-L251)), but a server can hide that from a new one ([said](https://github.com/garden-co/jazz/blob/488d51b1528f483199753ce5da250102233163cf/crates/jazz/SPEC/E2EE_PROTOCOL.md#L4867-L4878)). In Standard Notes a new password makes a new key, so the old one does not open what is written after that. But a lying server can still show the old state to somebody who types it ([read](https://github.com/standardnotes/app/blob/9cd8ddcf6aca08cca504310ad3b3aa144dc93079/packages/snjs/specification.md#L42-L59)). In Syncular, it is up to the app.

### G8: Keys that have grown can stop a recovery

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart LR
  c(["Each change of<br/>the devices"]):::device -->|"adds a key"| k{{"Keys of the account"}}:::key --> q{"Too large for<br/>the server?"}
  q -->|"no"| ok("The recovery words work"):::plain
  q -->|"yes"| bad("They do not, until you<br/>raise a limit"):::bad
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef key fill:#fde047,stroke:#a16207,color:#422006
  classDef plain fill:#ffffff,stroke:#6b7280,color:#1f2937
  classDef bad fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

Adding, removing and renaming a device each make a change, and so do new recovery words.

1. A thief steals your user's phone. Your user has not noticed yet, so the phone is still in the account.
2. The thief uses it to fill up the keys that all devices share, until they are nearly as large as the server takes.
3. The laptop breaks. Your user types the recovery words into a new one.
4. The recovery adds the new laptop to the keys. Now they are too large, and the server refuses them.

**The harm:** your user does not get in until you raise a limit. Nothing is lost, and the same words still work.

Without an attacker, an account with 20 devices hits the limit after about 1,500 membership changes under the example config, since each change adds about 100 bytes. With fewer devices it takes more. The governing limits are `record_bytes` for one device's bundle and `batch_bytes` for all devices together. Keeping fewer devices during recovery can help. `keys_that_have_grown_stop_a_recovery` shows it.

**Elsewhere:** not checked.

### G9: A restore can go unnoticed

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320}}}%%
flowchart TB
  b[("A backup is back, and<br/>nobody runs restored")]:::server --> q{"Is the removal log, or the<br/>mark next to it, newer?"}
  q -->|"yes"| ok("The server finishes<br/>the restore by itself"):::server
  q -->|"no"| bad("The server goes on as if<br/>nothing had happened"):::bad
  classDef server fill:#5b21b6,stroke:#a78bfa,color:#ffffff
  classDef bad fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

The server writes a mark into its database and into a file next to the removal log when it starts, every hour, before each `purge`, and when it stops. The log has every change of an account's devices. A backup has an older mark or misses a change, and so the server notices it when it writes the next mark: `a_server_notices_that_its_database_was_restored`. When nobody runs `restored`, this stays open:

| | How long |
| --- | --- |
| The server was killed within an hour after the backup, and no account's devices had changed | For good, but only a file can be lost |
| The database is replaced while the server runs | Up to an hour. Until then a removed device can sign in |
| The removal log is lost too, and somebody makes an empty one without `--removal-log-lost` | For good |

None of them loses an edit by itself. One can be lost when something else goes wrong too:

- An app loses a file: [G10](#g10-a-lost-file-can-lose-an-edit).
- A device loses its state file or an answer, or its app stops halfway: [G12](#g12-a-device-can-forget-what-it-wrote).
- The state file of a device goes back [to the same moment as the server](FORMAT.md#a-restore).
- The server has forgotten a removal, a device that has not heard of it writes, and that device is lost before it can [send the edit again](#g1-a-new-device-can-hand-on-what-a-removed-one-wrote).

**Elsewhere:** what five of the others do after a restore is in [the comparison](docs/comparison.md#a-server-that-is-restored-from-an-old-backup), and [G12](#g12-a-device-can-forget-what-it-wrote) has Joplin and Standard Notes. Syncular's server cannot notice one either, as its specification says. Etebase's server refuses a device that is ahead of the backup.

#### It can lose a file

1. Your user deletes a note with a photo. The server keeps the photo for 30 more days. That alone is harmless.
2. On day 29 the server's database is saved. Ten minutes later, your user puts the photo into another note, so it stays.
3. The power fails, and the disk breaks. The backup is put back, and nobody runs `restored`. The server cannot tell that ten minutes are missing. That is harmless too: at its next sync, the laptop says again that a note needs the photo.
4. But the laptop stays closed for two days. `purge` finds a photo that nobody has wanted for 30 days, and deletes it.

**The harm:** the note is there, and its photo is gone from the server. A device that still has the photo brings it back. When none has it, it is lost. `a_restore_that_nobody_notices_can_lose_a_file` shows it, and what prevents it.

#### The account can split

1. Your user removes a lost phone on the laptop. The account gets a new account key, the one of epoch 5. That is as it should be.
2. Somebody puts an older backup in place of the database while the server runs. The server has forgotten the removal, and will notice that within an hour.
3. Before it does, your user removes the phone on the tablet too. That makes another new account key, and that is also for epoch 5.
4. The laptop and the tablet now have two different account keys for one epoch. Neither can read what the other one writes.

**The harm:** each device keeps its edits and counts the rows that it cannot read in `refused_versions`, but the two no longer sync. When only one side has written since, pair the other one again: `two_keys_with_one_number_are_reported`. When both have, or the wrong one is paired, a key is lost with the last device that had it. Each device then keeps its own text of such a record for good. The same text in a new record syncs: `a_record_under_a_lost_key_stays_split`.

### G10: A lost file can lose an edit

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant A as Laptop
  end
  box rgba(124,58,237,0.2)
  participant S as Honest server
  end
  box rgba(37,99,235,0.2)
  participant B as Phone
  end
  A->>S: Edits a note
  Note over S: Does not have the edit:<br/>restored, or it never arrived
  B->>S: Deletes or edits the note
  Note over A: The app loses the file.<br/>Nobody deleted it
  A->>S: Sync
  S->>A: The phone's version
  Note over A,B: Nobody has the<br/>laptop's edit any more
```

1. Your user writes "milk" on the laptop, and it goes to the server.
2. The server breaks and is restored from yesterday's backup. "milk" is gone from the server. That alone is harmless, because the laptop would send it again.
3. Before it does, the note's file on the laptop disappears. Nobody deleted it.
4. The phone, which never saw "milk", changes the same note.
5. The laptop syncs, and takes the phone's text.

**The harm:** nobody has "milk" any more, and nothing is reported. With the note's file still there, the laptop keeps both. It takes an app that loses a file: with `bellhop.kv()` no single record goes missing, and a synced folder waits for `delete_after()` before a missing file counts as deleted.

`an_edit_is_lost_when_an_app_loses_its_file_after_a_restore` shows it. These forms are known:

| | Sequence |
| --- | --- |
| The phone deletes | `both write, a Put("a"), restore to 0, b Delete, a Lose` |
| The phone edits | `both write, a Put("a"), restore to 0, b Put("b"), a Lose` |
| The file is lost only after a sync that stopped halfway | `both write, a Put("a"), restore to 0, b Delete, a Nothing Stops(1), a Lose` |
| The server is restored a second time, to a newer backup | `both write, a Put("a"), restore to 0, b Put("b"), restore to 1, b Lose` |
| No restore: the edit never arrived | `both write, a Put("a") Write(0, LostRequest), b Delete, a Lose` |

**It stays open on purpose.** A device could write the lost file again from its state file first. This was tried in several forms. They closed most of these sequences, but the reviews kept finding rarer orders of events in which an old text took the place of a newer one, or the edit was still lost.

**Elsewhere:** some do not send an edit again that the server had already accepted, and then the other device's version takes its place. There the note's file does not have to disappear. That is so in Syncular, where a device drops what the backup lacks ([said](https://github.com/syncular/syncular/blob/60c0851d20fdd3b8342b859f3d9f9c0a6799d2f8/apps/docs/src/content/server-operations.md#L336-L347)), in Firefox Sync ([read](https://github.com/mozilla-firefox/firefox/blob/76881a5ec75f46263b00a2feb9d2d513c922b342/services/sync/modules/engines.sys.mjs#L1923-L1927), [read](https://github.com/mozilla-firefox/firefox/blob/76881a5ec75f46263b00a2feb9d2d513c922b342/services/sync/modules/engines.sys.mjs#L2001-L2004)) and in Joplin ([read](https://github.com/laurent22/joplin/blob/0e2e191a5e762af9600584cd0fee27caee4a53b9/packages/lib/models/BaseItem.ts#L870), [read](https://github.com/laurent22/joplin/blob/0e2e191a5e762af9600584cd0fee27caee4a53b9/packages/lib/Synchronizer.ts#L1276-L1278)). In Standard Notes it is so too ([read](https://github.com/standardnotes/app/blob/9cd8ddcf6aca08cca504310ad3b3aa144dc93079/packages/models/src/Domain/Runtime/Deltas/RemoteRetrieved.ts#L58-L65)), but it keeps both when its check against the server comes first ([read](https://github.com/standardnotes/app/blob/9cd8ddcf6aca08cca504310ad3b3aa144dc93079/packages/models/src/Domain/Runtime/Deltas/OutOfSync.ts#L44-L56)). Etebase and PowerSync leave it to the app ([said](https://github.com/etesync/etebase-docs/blob/acb811e66713680e4975d69a1e08961718a457de/docs/guides/using_items.mdx#L1034-L1040), [said](https://github.com/powersync-ja/powersync-docs/blob/335551c2aa8e143de77f9eb931a95d08a14a5d0a/handling-writes/handling-update-conflicts.mdx#L6-L14)). For Jazz we did not find out what happens to such an edit.

### G12: A device can forget what it wrote

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant A as Sender
  end
  box rgba(124,58,237,0.2)
  participant S as Honest server
  end
  box rgba(37,99,235,0.2)
  participant B as Receiver
  end
  A->>S: "two" in place of "one"
  S->>B: "two"
  Note over S: Restored to "one"
  Note over A: Loses its state file, and<br/>the user writes "one" again
  A->>S: Sync: nothing to send
  Note over B: Never goes back to<br/>an old version: keeps "two"
```

#### A lost state file

1. Your user writes "two" in place of "one" on the laptop. A tablet that only receives gets it.
2. The server breaks and is restored from a backup with "one". That alone is harmless, because the laptop would send "two" again.
3. Before it does, the laptop loses its state file, so it does not know what it has sent.
4. Your user changes the note back to "one".
5. The laptop compares the note with the server. Both have "one", so it sends nothing.

**The harm:** the laptop shows "one" and the tablet "two", until your user changes the note again. When the tablet writes too, it puts "two" back, and the return to "one" is lost.

The same happens when your user deletes the note in step 1, or when the state file is lost before the restore, without a sync in between:

- `b receives, a Put("two"), restore to 0, a Put("one") LosesStateFirst`
- `b receives, a Delete, restore to 0, a Put("one") LosesStateFirst`
- `both write, a Put("a"), b Nothing, restore to 0, a Put("one") LosesStateFirst`

A laptop that still has its state file knows what it has sent, also when the server's answer was lost. One rare order is left, when nobody notices the restore: the answer is lost, the restore takes "two", and another device that writes puts "two" back and changes it before the laptop syncs.

#### An app that stopped

1. Your user writes "a" on the laptop, and changes it back to "one". The server gets both.
2. The server breaks and is restored from a backup with "a". That alone is harmless, because the laptop sends "one" again.
3. Before it does, the phone gets "a" from the server. Its app stops right after it has stored "a", and before Bellhop has noted that.
4. The app starts again. The phone takes "a" for something that your user has written there, and sends it.

**The harm:** "a" is back on all devices, and the return to "one" is lost: `both write, a Put("a"), a Put("one"), restore to 1, b Nothing Unsaid(true)`.

The two sequences with a receiver are in [`known_losses.txt`](crates/bellhop-sync/tests/known_losses.txt), also without the command after the restore. Those where both write belong to the longer list, which the nightly run compares.

**It stays open on purpose.** After a lost state file nothing on the device tells what it had sent. The cure is to send every record again, and that costs much more than it saves. After an app that stopped, the device would have to take a text that it finds for its own. The user can have typed the same one, and then the cure loses an edit.

**Elsewhere:** after a restore, old text also comes back in Syncular ([said](https://github.com/syncular/syncular/blob/60c0851d20fdd3b8342b859f3d9f9c0a6799d2f8/apps/docs/src/content/server-operations.md#L336-L347)), where the devices take the state of the backup. In Firefox Sync and Joplin a device keeps its newer text and does not send it again, so a new device gets the old one ([read](https://github.com/mozilla-firefox/firefox/blob/76881a5ec75f46263b00a2feb9d2d513c922b342/services/sync/modules/engines.sys.mjs#L2001-L2004), [read](https://github.com/laurent22/joplin/blob/0e2e191a5e762af9600584cd0fee27caee4a53b9/packages/lib/models/BaseItem.ts#L870)). Standard Notes can put the old text back, with the newer one as a copy ([read](https://github.com/standardnotes/app/blob/9cd8ddcf6aca08cca504310ad3b3aa144dc93079/packages/models/src/Domain/Runtime/Deltas/OutOfSync.ts#L44-L56)). Etebase leaves it to the app. For PowerSync we found nothing. For Jazz we did not find out what happens to a changed text.

### G13: A full history lets an old version back

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant A as Laptop
  end
  box rgba(220,38,38,0.2)
  participant S as Lying server
  end
  box rgba(37,99,235,0.2)
  participant B as New tablet
  end
  A->>S: A note
  loop 256 times
    S->>A: "I was restored"
    A->>S: An edit of the note
  end
  A->>S: Deletes the note
  S->>B: The deletion
  S->>B: The first version
  Note over B: Takes it for a conflict,<br/>so the note is back
```

1. A thief has broken into the server. It tells the laptop more than 256 times that it was restored, and your user changes one note in between each time. That alone is harmless: the laptop counts as a new author after each restore, and the note's history has room for 256, so the first ones drop out.
2. Your user deletes the note on the laptop.
3. Your user adds a new tablet. The server gives it the deletion, and then the very first version of the note.
4. The tablet has never heard of that version, and the history does not name it any more. It takes the two for a conflict, and keeps the note.

**The harm:** the deleted note is back, with its first text. An edit is lost only when an old deletion comes back in this way and the edit has the very text that was deleted.

A removed device can fill up a history at once, together with the server. A device that knew the first versions refuses them, unless its app has the newest one unchanged: then it takes the two for [a conflict that was settled](FORMAT.md#a-restore). `a_full_history_lets_an_old_version_back` and `a_full_history_lets_an_old_deletion_take_an_edit` show it.

**Elsewhere:** a server that gives a new device only the old data, and never the newer one, gets away with it in all of those with encryption of their own, and [in Bellhop too](#the-server-when-it-lies). For Jazz, its protocol says so, and also that a device that has seen a newer state of an account refuses an older one ([said](https://github.com/garden-co/jazz/blob/488d51b1528f483199753ce5da250102233163cf/crates/jazz/SPEC/E2EE_PROTOCOL.md#L4867-L4878)). In the others we found nothing that ties data to its age: Etebase ([read](https://github.com/etesync/etebase-rs/blob/4087c69afe0316ae85d839d603f02fc7530b6305/src/encrypted_models.rs#L590-L609)), Firefox Sync ([read](https://github.com/mozilla-firefox/firefox/blob/76881a5ec75f46263b00a2feb9d2d513c922b342/services/sync/modules/record.sys.mjs#L208-L219)), Joplin ([read](https://github.com/laurent22/joplin/blob/0e2e191a5e762af9600584cd0fee27caee4a53b9/packages/lib/models/BaseItem.ts#L586-L610)), Standard Notes ([read](https://github.com/standardnotes/app/blob/9cd8ddcf6aca08cca504310ad3b3aa144dc93079/packages/encryption/src/Domain/Operator/004/UseCase/Symmetric/GenerateAuthenticatedData.ts#L23-L26)) and Syncular ([read](https://github.com/syncular/syncular/blob/60c0851d20fdd3b8342b859f3d9f9c0a6799d2f8/docs/SPEC.md#L4890-L4893)).

### G15: A deleted account can come back

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant A as Laptop
  end
  box rgba(124,58,237,0.2)
  participant S as Server
  participant D as Database
  participant L as Removal log
  end
  A->>S: Deletes the account
  S->>D: The account is gone,<br/>and a line waits
  Note over S,L: G15: something stops here,<br/>and the database is lost
  S->>L: The line
  S->>D: No line waits
  S->>A: Done
```

1. Your user deletes the account. The database removes it, and keeps a line about it that has to go into the removal log.
2. At that moment the power fails. That alone is harmless: the server writes the line into the log when it starts again.
3. But the disk with the database is broken. You put back yesterday's backup, which still has the account.
4. The removal log knows of no deletion, so the account stays.

**The harm:** a deleted account is back. Nobody was told that it was gone, so your user has to delete it again.

It also happens when the server goes on, because only the device gave up or the log could not be written. Then it lasts until the next answer about any account. `a_deleted_account_is_back_when_the_log_missed_its_line` shows it.

A removed device does not come back in this way, because the log names it before the database removes it. For an account that would be worse: when the deletion then fails, your user goes on with it, and a later restore would delete it. Recovery words that were just replaced can work again, so [the user keeps both papers](FORMAT.md#new-words) until the change has worked.

**Elsewhere:** not checked.

### G16: A collection that nobody syncs keeps the old key

```mermaid
%%{init: {"look": "classic", "flowchart": {"padding": 8, "nodeSpacing": 16, "rankSpacing": 32, "wrappingWidth": 320, "subGraphTitleMargin": {"top": 4, "bottom": 14}}}}%%
flowchart TB
  r([A device is removed]):::device --> s{"Does a device that is left<br/>sync this collection?"}
  s -->|"yes"| n[/"Its next sync stores them<br/>under the new key"/]:::cipher
  s -->|"no"| o[/"Versions under the old key"/]:::old
  o --> k[/"SyncReport.under_old_key counts them"/]
  classDef device fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
  classDef cipher fill:#6ee7b7,stroke:#047857,color:#064e3b
  classDef old fill:#7f1d1d,stroke:#f87171,color:#ffffff,stroke-width:2px
```

1. Your user's old laptop is the only device that syncs the drafts. The other devices sync only the notes.
2. The laptop is stolen, and your user removes it. The phone encrypts the notes again under a new key. Nobody does that with the drafts. That alone is harmless: an honest server gives the laptop nothing any more.
3. The thief gets hold of a copy of the server's database, even a new one.

**The harm:** the thief can read the drafts in it. The laptop mostly had them anyway. It ends when another device syncs the drafts too, because that encrypts them again. Older copies of the database keep the old ones.

| Records also keep the old key when | Until |
| --- | --- |
| The server was restored, and no sender has confirmed the collection since. A device that only receives waits for that | A sender syncs. It does not confirm while its report names a deletion that waits for the user, a record without room, a refused row, one that is too large for this device, or a record that your app cannot read now. When the only sender is gone, make another device the sender, with the whole collection |
| The record has no room any more, for example because you made the limits smaller. `no_room` names it | It has room |
| A restore brought back an older version than the receiver has | The sender syncs |

`SyncReport.under_old_key` counts them. It also counts what a sync has to leave: a change from another device that waits for the user, and an old version that a restore brought back, when the newer one is too large. New recovery words change the key too. `a_record_gets_the_new_key_from_any_device_that_has_it` and `a_restore_brings_rows_under_an_old_key_back` show it.

**Elsewhere:** not checked.

### G17: A deleted copy can take the other text with it

```mermaid
%%{init: {"look": "classic", "sequence": {"mirrorActors": false, "actorMargin": 30}}}%%
sequenceDiagram
  box rgba(37,99,235,0.2)
  participant A as Laptop
  end
  box rgba(124,58,237,0.2)
  participant S as Server
  end
  box rgba(37,99,235,0.2)
  participant B as Phone
  end
  A->>S: A note with "one"
  Note over B: Has a long text there.<br/>Makes a copy with "one"
  B->>S: The copy
  B--xS: The long text is too large
  S->>A: The copy
  Note over A: "one" is there twice.<br/>The user deletes the copy
  A->>S: The copy is deleted
  S->>B: The copy is deleted
  Note over B: The user makes<br/>the text shorter
  B->>S: The short text in the note
```

1. Your user has written "one" on the laptop, and a very long text on the phone, in the same note. The phone keeps the long text in the note, and puts "one" into a copy.
2. The phone sends the copy. The long text is larger than your app allows, so it stays on the phone, and the report names the note in `no_room`.
3. On the laptop, your user sees "one" twice, and deletes the copy.
4. The phone gets that deletion. Your user makes the long text shorter, and the phone sends it.

**The harm:** "one" is nowhere any more. Your user saw it twice, deleted one of them, and the phone replaced the other one.

Normally the phone sends the note before the copy or together with it, so nobody sees "one" twice. It also happens without a large text: the app stops right after it wrote the copy, the next sync sends the copy but cannot read the note, and the app stops again after the conflict is settled and before the note is sent. So does a phone that loses its state file in step 4: it finds its copy again and relies on it, and the deletion comes a moment later. `a_note_that_cannot_be_sent_can_lose_the_other_side` and `a_deleted_copy_does_not_take_the_other_side_with_it` show both ways.

**A file is safer than a text here**, because Bellhop knows which records name it. The copy comes back when the deletion and the edit cross, and `kept` names it. It is still lost when the user on the phone edits the record twice, with a sync after each edit, and the deletion reaches the server between the two: `a_second_edit_can_take_the_file_of_a_deleted_copy`. The laptop sees only the second edit, and cannot tell it from one that somebody made after the copy was gone. It is also lost when each of its two names gets something else: your user deletes one and gives that name to a note, while somebody replaces the file under the other one. `an_edit_waits_until_the_deleted_copy_is_back` shows it. Two devices that each replace one of its last two names do the same. Then only a device that had the file under the name that the other one replaced has a backup of it: `the_last_two_names_of_a_file_can_be_replaced_at_once`.

**Elsewhere:** not checked.

## What Bellhop does not promise

- **No forward secrecy.** A device's secret key decrypts all historical account ciphertexts if an adversary retained them. After device removal, the new key protects subsequent writes and re-encrypted records, though the server may still hold older ciphertexts. Large files from before the removal keep their own old keys.
- **Not everything is post-quantum safe.** Account key bundles are protected by both X25519 and ML-KEM-768, but outer HTTPS [can negotiate a weaker classical exchange](#somebody-who-records-now-and-has-a-quantum-computer-later).
- **Deleted is not immediately erased.** See [database backups and WAL](#somebody-with-a-copy-of-the-database-or-a-backup). Offline devices keep records until their next sync.
- **Device names are visible to all devices in the account.**
- **No non-repudiation.** Devices can tell that the recovery words were replaced, but not reliably which device did it or when. All devices share the same key, so a compromised device can spoof any device name. If your user did not initiate a change, they should remove every device they do not physically hold and replace the recovery words again.

**Out of scope:** compromised operating systems, coerced unlocking, side-channel attacks (power, acoustic, timing), bugs in third-party cryptographic crates, and attacks on Bellhop's source code, build pipeline, or dependencies (CI audits dependencies for known advisories).
