# Threat model

This page says what Bellhop protects, from whom, and where it fails. It is written for a security reviewer. [`FORMAT.md`](FORMAT.md) has every byte of the encryption, and [`SECURITY.md`](SECURITY.md) says how to report a hole.

Nobody outside the project has reviewed Bellhop yet, and this page is the project's own view of itself.

**How to read it.** Each table says what stops an attack and which test shows it. A test's name can be found with `grep -rn <name> crates`. "No test" means that the answer comes from reading the code. **Open** means that the attack works today although Bellhop should stop it. These are listed under [known gaps](#known-gaps), G1 to G8. **Not stopped** means that Bellhop does not try.

**Refused** means that the app's data stays as it is. The report counts most refused rows in `refused_rows`, but not all: not while a collection waits for its sender, not while a deletion waits for a yes, not for a collection that the app does not name, and not for an old row that the server gives another generation or that once repaired a restore. A report without refused rows is therefore no proof that the server is honest.

## What Bellhop protects

| | What must hold |
| --- | --- |
| The records | Only the account's devices, and whoever has the recovery words, can read contents and names |
| | Nobody else can change, make up or delete a record |
| | An edit is not lost without a trace |
| The keys | They leave a device only encrypted for another device of the account |
| The list of devices | Nobody gets on it without the yes of a person who has a device or the words |
| The account | It can be opened again after all devices are lost |

Whether the server answers at all is not on this list. A server can always refuse.

## Who is involved

| | Trusted with |
| --- | --- |
| The app | Everything on its device. The library runs inside it |
| A device of the account | Everything in the account. All devices have equal rights, and there is no administrator |
| The recovery words | The same as a device |
| The person | Comparing six digits, keeping the words safe, and noticing a lost device |
| The server and who runs it | Nothing that is secret. It is trusted only to store rows, to answer, and to tell the truth about their order |
| The network, other users, everybody else | Nothing |

Data crosses a trust boundary in four places:

1. **Between the device and the server.** Records and keys are encrypted before this point, and the library checks what comes back.
2. **Between the old and the new device**, through the camera or the clipboard, and through a slot at the server.
3. **Between the library and the app.** There is no protection between the two.
4. **Between the server and its database, removal log and backups.** The server believes what they say.

## What Bellhop assumes

- The device's operating system works, keeps other programs out of the app's memory and gives good random numbers.
- The app keeps its secret in the system's keychain, and the keychain gives it to nobody else.
- XChaCha20-Poly1305, HMAC and HKDF with SHA-256, X25519 and HPKE are secure, and so are the libraries that implement them.
- The person really compares the six digits, on two devices that they hold.
- The app shows the person what the library reports, above all `refused_rows` and the list of devices.
- HTTPS works. The library checks the server's certificate against the usual public authorities and pins none.

## What the server sees

Whoever runs the server can see this for each account, and so can somebody who takes the server over:

- how many collections there are and how many records each has, under ids that are keyed hashes,
- the size of each record, rounded up to a multiple that the app chooses. It includes the names of the record and of the device and some history. With `padding_bytes = 1` nothing is rounded,
- when each record changes, which device sent the change, what was sent together, which version it replaces, under which epoch, and whether it was a deletion. A write that is based on another version than the stored one can tell it that two devices worked on one record,
- how many devices there are, when each comes, goes and syncs, and its network address,
- when somebody signs in with the recovery words, because the server knows which entry stands for them,
- each device's token and each invite while they are used. They let somebody act at the server and read nothing. The database keeps only their hashes.

It gets no name of a record, a collection or a device, no content and no key: `the_server_gets_no_name_no_content_and_no_key`. The server program writes only the kind of each call, its result and its duration to its log. A web server in front of it may log more.

## The attackers

### Somebody on the network

| They try to | What happens | Shown by |
| --- | --- | --- |
| Read or change the traffic | HTTPS stops it. The library refuses other addresses, except on the same computer, and follows no redirect | `plain_http_works_only_for_this_computer`. No test for redirects, or for the check of the certificate, which is the work of `ureq` and `rustls` |
| Send a batch of writes a second time, or after the next one | It changes nothing. Other requests, such as deleting the account, have only HTTPS to stop a repetition | `a_repeated_batch_gets_its_first_results`, `a_request_that_arrives_after_the_next_batch_changes_nothing` |
| See who syncs, when and how much | Not stopped | |
| Block the connection | Not stopped. Edits wait on the device | |

Somebody who has a valid certificate for the server's name can do what a lying server can do. They also see the device's token. With it they can lock the devices out and delete the account at the real server, but read nothing. An app that brings its own `Transport` has to do the work of HTTPS itself.

### The server, when it only looks

It sees [the list above](#what-the-server-sees) and can keep every old ciphertext for ever. That matters later, when a key leaks: there is [no forward secrecy](#what-bellhop-does-not-promise).

### The server, when it lies

This is also the case of somebody who breaks into the server, or who can write to its database.

| It tries to | What happens | Shown by |
| --- | --- | --- |
| Change a record or make one up | Refused: it has no key | `a_damaged_or_short_ciphertext_is_an_error`, `a_changed_row_is_counted_and_changes_nothing` |
| Swap two rows, or move a record to another name, account or epoch | Refused. The encryption binds all of these | `a_ciphertext_opens_only_in_its_own_place`, `a_name_that_belongs_to_another_record_is_refused`, `a_changed_row_is_counted_and_changes_nothing` |
| Mark a record as deleted | Refused. Only a device can make a deletion | `a_changed_row_is_counted_and_changes_nothing` |
| Leave a record out | Nothing is deleted. A device that may write uploads the record again when it lists everything again or edits the record | `a_missing_row_or_file_deletes_nothing` |
| Replay an old version | A device that had a newer one keeps it, and puts it back if it may write | `a_changed_row_is_counted_and_changes_nothing` |
| Say that it was restored from a backup, and replay old versions | **Open**, [G2](#g2-a-pretended-restore-brings-old-versions-back) | |
| Show each device another state, and bring them together later | **Open**, [G3](#g3-two-states-of-one-account-can-lose-an-edit) | |
| Hide changes, or throw away what it accepted | Not stopped. A device cannot tell this from silence | |
| Give a new device an old state of the account | Not stopped. A new device has nothing to compare with | |
| Deliver changes in another order | Not stopped between records. Each record is judged on its own | |
| Add a device of its own | It gets no keys. The next change of devices asks the server to remove it, and a lying server need not do that | `a_device_that_the_server_adds_gets_no_keys` |
| Give a device false keys | Refused: the bundle needs a proof made with a key that the server does not have | `a_bundle_that_no_device_made_is_refused`, `a_bundle_opens_only_for_its_member_with_a_proof` |
| Take part in a pairing | It cannot read the first message or make one, because it does not have the code's secret. With the code, see [below](#somebody-who-photographs-the-pairing-code) | `a_pairing_accepts_only_its_own_messages` |
| Shut a device out, or leave it off the list | Not stopped. The device keeps its data and has to join again. When the recovery words are left out, nobody notices: **Open**, [G4](#g4-the-recovery-words-can-stop-working-without-a-word) | `a_device_that_the_server_leaves_out_stays_in_its_own_list` covers only the device that asks |
| Refuse to work, lose everything | Not stopped. The devices keep their data | |
| Keep a device busy with answers that lead nowhere | The simple cases are errors. Endless pages are not, and the app has to stop such a sync. What it sends can fill the disk: **Open**, [G7](#g7-a-device-stores-rows-before-it-knows-them) | `a_server_that_leads_nowhere_is_an_error` |

### An honest server after a restore from a backup

| What could go wrong | What happens | Shown by |
| --- | --- | --- |
| A removed device gets in again | `bellhop-server restored` reads the removal log and keeps it out | `a_restore_keeps_removed_devices_and_deleted_accounts_out`, `a_restore_does_not_bring_a_removed_device_back` |
| Old contents or deleted records return | Devices that had newer ones, and may write, put them back | `a_restore_brings_back_the_newest_content_and_deletions_in_any_order`, `a_withdrawn_password_does_not_come_back_after_a_restore` |
| The removal log is lost | The command stops. With `--removal-log-lost` only the recovery words can sign in. Accounts that were deleted after the backup come back, and their words work again | `the_command_does_not_finish_a_restore_without_the_log`, `a_restore_keeps_removed_devices_and_deleted_accounts_out` |
| The newest keys are lost with the only device that had them | The words go on from older keys. A device that had the lost keys must join again, and rows under those keys stay unreadable. Nobody overwrites them | `the_words_help_when_nobody_has_the_newest_keys`, `rows_without_a_key_do_not_stop_the_sync` |
| Nobody runs the command | Most devices notice, keep their edits, and get copies that nobody needs. **Open**: some do not notice, and an edit can be lost, [G3](#g3-two-states-of-one-account-can-lose-an-edit). Deleted records can return, a removed device can sign in again, and a device that only receives goes back too, [G2](#g2-a-pretended-restore-brings-old-versions-back) | `a_restore_without_the_command_loses_no_edit`, `a_restore_without_the_command_keeps_both_lines_of_edits` |

### Somebody with a copy of the database or a backup

| They try to | What happens | Shown by |
| --- | --- | --- |
| Read records or keys | They have only ciphertext | `the_server_gets_no_name_no_content_and_no_key` |
| Sign in | The database has only SHA-256 hashes of the tokens and invites, which are random and too long to guess | No test. See [`schema.sql`](crates/bellhop-server/schema.sql) |
| Find older versions | The tables keep only the latest one. Postgres keeps old rows until its next vacuum, and longer in its log and in backups | `no_table_keeps_an_old_ciphertext`, `a_deletion_leaves_no_old_ciphertext_on_the_server` |
| See the metadata | Not stopped. They see most of what the server sees, without the network addresses | |
| Block a pairing that is open right now | Not stopped. The copy has the slot's id, and the first message needs nothing else | |

If a device's secret or the recovery words leak later, the copy can be read with them. Somebody who can also write to the database is a lying server. Somebody who can write to the removal log decides who stays out after a restore.

### Another user of the same server

| They try to | What happens | Shown by |
| --- | --- | --- |
| Read, change or delete rows or devices of another account | Refused. The account always comes from the token and never from the request | `a_user_never_reaches_another_users_data` |
| Answer or finish a pairing of another account | Refused | `a_pairing_goes_one_way_and_once` |
| Make more accounts | Each needs an invite, which works once. A restore brings back an invite that was used after the backup, until it expires | `an_account_needs_an_unused_invite`. No test for the restore |
| Use up the server | See [denial of service](#somebody-who-wants-to-stop-or-fill-the-server) | |

### A device that was removed

It keeps everything that it had: its data, all keys up to then, the names of the other devices, and the secret with which the recovery words check new keys. It never had the words, or anything with which to sign in as them.

| It tries to | What happens | Shown by |
| --- | --- | --- |
| Sign in | Refused | `a_new_device_costs_no_new_encryption_and_a_removed_one_does`, `an_epoch_changes_devices_and_keys_in_one_step` |
| Read what is written with the new key | It cannot. The next syncs of the devices that may write also encrypt the old records again. In a collection whose only sender is gone, they stay under the old key | `a_new_device_costs_no_new_encryption_and_a_removed_one_does` |
| Write under its old key, at an honest server | It cannot sign in, and the server refuses old epochs | `a_write_needs_the_current_epoch` |
| Write under its old key, together with the server | **Open**, [G1](#g1-a-removed-device-and-the-server-can-still-write) | |
| Read what a device writes that has not heard of the removal, together with the server | Not stopped. The server can keep the removal from that device, which then goes on with the old key. The removed device can also give it false keys | |
| Give false keys to the recovery words, together with the server | Not stopped. Every device must be able to write to the words. They then open an account that the two made up, or an old one | |
| Recognise a record by its name, together with the server | Not stopped. The key that turns names into ids never changes | |

### A stolen device that is still in the account

Whoever can use the app on it, or gets its secret, has the whole account. They can read and change everything, add devices of their own, remove all others and delete the account at the server. Bellhop stops none of this. The system's lock and keychain have to.

Remove the device from another one, or with the recovery words. **Then look at the list of devices**, because the thief may have added one, and nothing announces a new device. A thief who removes the other devices first can also shut out the words: [G4](#g4-the-recovery-words-can-stop-working-without-a-word).

### Somebody who photographs the pairing code

The code holds a secret for this one pairing, and no key of the account. It works for as long as the server's `pairing_seconds`.

| They try to | What happens | Shown by |
| --- | --- | --- |
| Join first, without control of the server | The old device shows the digits of the thief's device, and the new one shows none. Without a yes the thief gets nothing | `who_reads_the_code_first_shows_other_digits_or_none` |
| Block the pairing | Not stopped. The person makes a new code | The same test |
| Read the messages | They learn the new device's name and public key. The keys are encrypted for the new device, with X25519 alone | `a_pairing_accepts_only_its_own_messages` |
| Replace the new device's message, with control of the server | The digits differ, except by a chance of one in a million for each try. The message is fixed before the number behind the digits is known | `a_server_that_exchanges_the_first_message_changes_the_digits` |
| Give the new device false keys, with control of the server | Refused. The last message needs a private key that only the old device has | `a_pairing_accepts_only_its_own_messages` |

A person who says yes without comparing the digits gives the account away.

### Somebody who gets the recovery words

They have the whole account, like the thief of a device, and nothing stops them. With the words and a copy of the database they need no server at all. If they only read, nobody is told, because reading adds no device. The words cannot be replaced: [G5](#g5-the-recovery-words-cannot-be-replaced).

Guessing them is hopeless. They stand for 32 random bytes. `the_words_bring_everything_back_when_all_devices_are_gone` also tries words that are not the right ones.

### Somebody who records now and has a quantum computer later

A large quantum computer would break X25519: from a public key it finds the private one. It would not break XChaCha20-Poly1305, HKDF or HMAC with their keys of 256 bits. This attacker keeps all that the server stores and receives today, and waits.

X25519 protects two kinds of messages, and nothing else in the format:

| Message | What the server sees of it | What it never sees |
| --- | --- | --- |
| The bundle with all keys, one for each device and for the words, new at each change of the devices | The encapsulated key, the ciphertext, and the proofs with their epoch numbers, which are HMACs | The public key of the device or the words |
| The last message of a pairing, with the same content | The encapsulated key, the ciphertext, and the public key of the pairing, which the second message holds in the open | The public key of the new device |

The public keys of devices and words are only inside bundles, and in the first message of a pairing, which is encrypted with the code's secret. The library never sends one in the open.

| The attacker has | What they get |
| --- | --- |
| Only the recording | Nothing that we know of. To open a bundle, they need the public key that it was made for, and the encapsulated key does not tell it. This is a side effect of the format. No test holds it, and nobody has reviewed it |
| The recording and one public key of the account | **Everything in the recording**: that device's private key, so its bundles, so the vault keys of all epochs up to its last bundle and the public keys of the devices that were in the list with it, so their bundles too, and so on to every record that such a chain reaches |

One public key is easy to get for some. A device knows the public keys of all devices that were in the list when it last got its keys. So **a removed device with the recording can read what was written after its removal**, as long as one of those devices stayed. Whoever has the code of a pairing, even long after it ended, can open its first message in the recording and finds the public key of the new device there.

The code's secret encrypts the whole first message, and the digits depend on it. It does not encrypt the last message, with the keys. Against somebody who has the code, X25519 alone protects the keys.

On the network there is HTTPS around all this. The library's HTTPS normally offers a key exchange that also holds against quantum computers, next to older ones. The web server in front of Bellhop chooses, and Bellhop neither asks for the new one nor checks what was chosen. When it was an older one, somebody who records the traffic is in the place of the server.

There is no test for this section. It comes from reading [`bundle.rs`](crates/bellhop-protocol/src/bundle.rs) and [`pairing.rs`](crates/bellhop-protocol/src/pairing.rs), and from what is known about X25519.

### Somebody who shows a person a false code or address

| They try to | What happens |
| --- | --- |
| Have the person scan a code of the attacker's own account | Not stopped. The digits are the same, because both devices are honest about them. At the next sync the app's records go into the attacker's account. The app has to say what joining an account means |
| Have the person type the recovery words with a false server's address | The false server gets the token of the words. With it, it can fetch the ciphertexts from the real server, shut the devices out and delete the account. It cannot read anything, because the token does not lead back to the words |

There is no test for either.

### A malicious or careless app

The library runs inside the app. A malicious app has everything, and Bellhop cannot help. A careless one can lose the protection by accident:

| The app | What happens | Shown by |
| --- | --- | --- |
| Fails to list some records | Nothing is deleted elsewhere, and they come back. In a collection that only sends, a missing record is a deletion | `a_record_that_nobody_deleted_comes_back`, `a_missing_row_or_file_deletes_nothing` |
| Deletes a lot by mistake | Above a limit that the app sets, deletions wait for a yes, in both directions. A single deletion never waits | `many_deletions_wait_for_a_yes_in_both_directions` |
| Cannot store its secret | A new account does not start. When a device joins or uses the words, the server already knows it by then, so an entry can stay in the list that nobody has | `a_secret_that_cannot_be_kept_stops_everything` |
| Uses a record's name as a path without a check | Not stopped. Names come from other devices, and `../` is a valid one. The [folder example](crates/bellhop-sync/examples/folder.rs) checks them | No test |
| Treats `ReceiveOnly` as a permission | Not stopped. It is a rule of the library on that device. The device has all keys and could write | |
| Keeps the secret in a file, pads nothing, or hides the report | Not stopped | |

The library's own state file has no key and no content. It holds ciphertexts and ids, and the names of copies from conflicts in plain text.

### Somebody who wants to stop or fill the server

| They try to | What happens | Shown by |
| --- | --- | --- |
| Store too much in an account | Limits for records and bytes. A deleted record still counts as one | `limits_hold`, `a_full_account_can_still_delete`. No test that a deleted record counts |
| Store too much outside these limits | **Open**, [G6](#g6-a-pairing-can-store-data-outside-the-limits) | |
| Send large requests | Limits for a request, a record and a page. A page always holds one record, also when that is larger than the page's limit | `a_body_that_is_too_large_or_not_json_is_refused`, `limits_hold`, `a_page_ends_before_it_grows_too_large` |
| Send many requests | A limit each minute for each account, and one for all requests without a known token together. `/health` has none and asks the database | `an_account_and_strangers_have_a_limit_of_requests` |
| Keep strangers' requests at their limit | Not stopped. Nobody can then add a device with a code or make an account with the library. Devices that are signed in and the recovery words go on, because they count for their account | The same test |
| Open many connections, or send slowly | Not stopped by the server. It reads the body and looks up the token before it counts a request. The web server in front has to limit both, and who may ask `/health` | |

## The same by STRIDE

| | What stops it | What is left |
| --- | --- | --- |
| **Spoofing** | Random tokens over HTTPS, proofs on new keys, six digits | A false code or address, a stolen device, the words |
| **Tampering** | Authenticated encryption that binds each record to its place | G1, G2, G3 |
| **Repudiation** | Nothing. The name of the device on a version is what that device wrote, and any device can write another's. The server keeps no history | Bellhop does not say who did what |
| **Information disclosure** | Encryption on the device, padding, new keys after a removal | [What the server sees](#what-the-server-sees), no forward secrecy |
| **Denial of service** | Limits for each account and each request | G4, G6, G7, G8, a server that refuses, and connections |
| **Elevation of privilege** | The account comes from the token. A device that the server adds gets no keys | All devices are equal, so one that is taken over has everything |

## Known gaps

In these places Bellhop is weaker than it should be. Each attack was tried against this code and works. No test covers them yet. A change that closes one should bring its test and take it off this list.

### G1: A removed device and the server can still write

Devices keep the old keys, because a restore can bring back rows under them. A device refuses a row under an old key only when it already holds that record under a newer key, and when the server says that both rows are from the same generation. The server chooses what it says. So a removed device, or whoever took its keys, can work with the server and add, change and delete records, also on devices that know of the removal. This reaches every collection that takes changes from others. In one that only sends, the app's data stays as it is. Nothing is reported. This gives them nothing to read that is encrypted with the new key.

### G2: A pretended restore brings old versions back

When the server looks as if it went back without the command `restored`, a device stops trusting its own order of versions. That is right for an honest server and helps a lying one, which can then replay old rows that are real:

- On a device that goes both ways, an old version comes back as a conflict: the app merges it or keeps a copy. A deleted record comes back.
- On a device that only receives, the old version replaces the new one, and an old deletion deletes. Nothing is reported.

### G3: Two states of one account can lose an edit

A version counts how many edits came before it. While the server keeps one order, nobody can edit an old version, so the higher count is the newer one. When there are two orders in one generation, the version with the higher count replaces the other edit, without a copy and without a line in the report. This happens in two ways:

- A lying server shows one device an old state, takes its edit, and later shows both devices the version with the higher count.
- **An honest server is restored without the command `restored`.** A device writes an edit, and another one downloads it. Then the restore takes it away, and the first device is gone. When others edit the record often enough before the second device comes back, that device sees no sign of the restore and gives up the edit.

### G4: The recovery words can stop working without a word

The words are an entry in the list of devices. When the server leaves them out of its list, the next device that changes the list drops them for good, and no report or function of the library says so. They fail when somebody needs them. A device that is taken over can do the same: the library refuses to remove the words, and the server does not.

### G5: The recovery words cannot be replaced

When the words have leaked, the only way out is a new account.

### G6: A pairing can store data outside the limits

The messages of a pairing can each be as large as a record, and do not count as the account's bytes. An account can open as many pairings as it has requests. They stay until `bellhop-server purge` runs. The encrypted keys and the removal log do not count either.

### G7: A device stores rows before it knows them

A device writes downloaded rows into its state file before it decrypts them. Rows of a collection that the app does not have stay there. A lying server can fill the disk in this way.

### G8: The recovery words need a free place

The library uses the words to add a new device, and the server can refuse that for three reasons:

- The account has as many devices as `account_devices` allows. The words take one of the places themselves.
- The encrypted keys have grown larger than `record_bytes`. They hold the devices that are there, with their names, and every key so far. Each change of the devices adds a key and a proof that never go away again.
- All these encrypted keys together, one for each device and the words, are too large for one request. The server takes about a third more than the larger one of `batch_bytes` and `record_bytes`, and some room for ids.

When all devices are lost, the account can then stay closed until whoever runs the server raises the limit in question. A shorter name for the new device helps only when the keys are just above a limit. This protects from nobody: the words still sign in and open the keys, so somebody who found them can read everything.

## What Bellhop does not promise

- **No forward secrecy.** Whoever gets a device's secret can read all that the account has stored since the start, if they have the ciphertexts. Removing a device protects what is encrypted with the new key: what the devices write once they know of the removal, and the old records that one of them has encrypted again. A server can still have kept the old ciphertexts.
- **No protection from a quantum computer**, not even for what is recorded today. See [above](#somebody-who-records-now-and-has-a-quantum-computer-later).
- **Deleted is not gone at once.** See [the database](#somebody-with-a-copy-of-the-database-or-a-backup). A device that was offline has the record until its next sync.
- **Names of devices are not secret inside the account.** All its devices see them.

Out of scope, so not looked at here: a device whose operating system is taken over, somebody who forces a person to unlock it, attacks through power, sound or the timing of the processor, mistakes in the ciphers' libraries, and an attack on Bellhop's own source, its build or its dependencies. CI checks the dependencies for known holes, and there are no releases yet.
