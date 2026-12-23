# The format of Bellhop

This is every byte of the encryption. [`THREAT_MODEL.md`](THREAT_MODEL.md) says what it protects, from whom, and where it fails. This page is written for a reviewer and for somebody who writes another client. The code is in [`crates/bellhop-protocol`](crates/bellhop-protocol/src), and [`tests/vectors/`](crates/bellhop-protocol/tests/vectors) holds an example of each message with all keys.

Nobody outside the project has reviewed it yet.

## What it is made of

| | Used for | Why this one |
| --- | --- | --- |
| [XChaCha20-Poly1305](https://datatracker.ietf.org/doc/html/draft-irtf-cfrg-xchacha) | Encrypting each record | It also detects every change, and its nonces are long enough to pick at random |
| [HKDF](https://www.rfc-editor.org/rfc/rfc5869) with SHA-256 | Making keys from keys | Each purpose gets a key of its own |
| [HMAC](https://www.rfc-editor.org/rfc/rfc2104) with SHA-256 | The ids of records and collections | The same name gives the same id on all devices, and without the key nobody can test a guess |
| [HPKE](https://www.rfc-editor.org/rfc/rfc9180) with X25519 | Giving the keys to a device | An open standard for encrypting to a public key |
| [BIP-39](https://github.com/bitcoin/bips/blob/master/bip-0039.mediawiki) words | Recovery | People can write them down, and a checksum finds most typing mistakes |
| A code and six digits | Pairing | The first message is fixed before the digits can be known, so an attacker has one guess in a million |
| [Postgres](https://www.postgresql.org/) | The server's storage | Its transactions keep the numbers of the writes in order, and backups are well known |
| [`axum`](https://github.com/tokio-rs/axum) | The server's HTTP | Small, and the usual choice with `tokio` |
| [`sqlx`](https://github.com/launchbadge/sqlx) | The server's queries | Plain SQL, and it runs the migrations |
| [SQLite](https://sqlite.org/) | The state file on each device | A crash leaves the old state or the new one |

Bellhop puts two things together from these itself: the pairing, and the proof that new keys come from a device of the account. A review should start there.

## Notation

`‖` joins byte strings. Numbers are big-endian, `u32` has 4 bytes and `u64` has 8. `"text\0"` ends with a zero byte. `part(x)` is the length of `x` as `u32`, and then `x`. JSON holds byte strings as URL-safe base64 without padding.

- `HKDF(key, salt, label)` is HKDF-SHA256 with 32 bytes of output.
- `MAC(key, …)` is HMAC-SHA256.
- `AEAD` is XChaCha20-Poly1305 with a random nonce of 24 bytes.
- `HPKE` is RFC 9180 in one shot, with DHKEM(X25519, HKDF-SHA256), HKDF-SHA256 and ChaCha20-Poly1305, and without associated data. The result is the encapsulated key, 32 bytes, and then the ciphertext. A key pair comes from a 32-byte seed with the RFC's `DeriveKeyPair`.

There is one suite and no negotiation. A new one gets a new format number and new labels.

## Keys

An account has a random id of 16 bytes and these keys, each of 32 random bytes:

- The **id key** turns names into ids. It never changes, because the ids must not.
- A **vault key** for each **epoch**. Epochs count from 1, and each change of the list of devices starts one. When a device leaves, the new epoch gets a new random key. When one is added, it keeps the key of the last epoch, and no record needs new encryption. Devices keep the keys of all epochs.

```text
collection_id   = MAC(id_key, "bellhop/v1/collection-id\0" ‖ name)
record_id       = MAC(id_key, "bellhop/v1/record-id\0" ‖ collection_id ‖ name)
confirmation_id = MAC(id_key, "bellhop/v1/confirmation-id\0" ‖ collection_id)
content_mark    = MAC(id_key, "bellhop/v1/content-mark\0" ‖ record_id ‖ SHA-256(content))
record_key      = HKDF(vault_key, account_id, "bellhop/v1/record-key")
```

Each device has an id of 16 random bytes, a token of 32 random bytes for the server, which stores its SHA-256, and a seed of 32 random bytes for its X25519 key pair.

## A record

```text
ciphertext = 0x01 ‖ nonce ‖ AEAD(record_key, nonce, padded plaintext, data)
data       = "bellhop/v1/record" ‖ account_id ‖ collection_id ‖ record_id
             ‖ epoch as u32 ‖ write_id ‖ (0x01 when it is deleted, else 0x00)
plaintext  = kind ‖ repair ‖ history ‖ part(device name) ‖ part(name) ‖ part(body)
history    = count as u32, and for each entry: generation (16 bytes) ‖ revision as u64
```

| `kind` | `body` |
| --- | --- |
| 0 | The content |
| 1 | The `content_mark` of the content that was deleted. Such a row is marked as deleted |
| 2 | The generation that a collection's only sender confirms, 16 bytes. The record id is the `confirmation_id` |

Zeros after the plaintext bring it to a multiple of a size that the app chooses. `write_id` is 16 random bytes for each version. `repair` is 1 when a device puts a version back that a restore took from the server, and else 0.

A reader computes the record id from the name inside and refuses a row where it differs. It refuses other lengths, other values of `kind` and `repair`, an empty history, and padding that is not zero.

A **generation** names one life of the server's database, and a restore starts another. The history ends with the generation and the revision of the version itself. The entries before it say what else its author had seen, with one entry for each generation. Version A has seen version B when A has an entry with B's last generation and at least its revision. If only one has seen the other, that one is newer. If neither or both have, the two are in conflict.

## A bundle

A bundle gives one device all keys and the list of devices. The plaintext is JSON:

```text
{ "keys": { "account", "id_key", "vault": { "<epoch>": key, … } },
  "members": [ { "id", "name", "public_key", "recovery" }, … ] }
```

`recovery` is `null`, except for the recovery words, where it is their proof secret. The bundle's epoch is the highest one in `vault`.

```text
info    = "bellhop/v1/bundle\0" ‖ epoch as u32 ‖ id of the receiving device
sealed  = HPKE.SealBase(public key of the device, info, plaintext)
proof_e = MAC(key_e, "bellhop/v1/bundle-proof\0" ‖ e as u32 ‖ info ‖ sealed)
message = number of proofs as u32 ‖ (e as u32 ‖ proof_e) … ‖ sealed
```

There is a proof for each older epoch `e` with its vault key as `key_e`. A bundle for the recovery words also has one for `e = 0`, with their proof secret.

A public key is not a secret, and whoever has one could encrypt a bundle for it. A device therefore takes a bundle only when:

1. its epoch is higher than the newest one that the device has,
2. the proof for the device's own newest epoch is there and correct, and
3. the account and the id key are the ones that it has.

The first bundle comes with the pairing, below.

**Changing the devices.** A device asks the server for the ids of the account's devices, and makes the new list from the ones that both it and the server know, without the one to remove and with the one to add. It asks the server to remove a device that only the server knows, and gives that one no bundle. If the server leaves out the device that asks, nothing changes. If anybody leaves, the new epoch gets a new vault key. The device sends one request with the epoch that it knows, the next one, who comes and who goes, and a bundle for each device that stays. The server does all of it or, when the epoch or the devices are not the ones that the request names, nothing. From then on it refuses writes under older epochs.

**After a restore** the server can be behind its devices. A device whose epoch is higher than the server's, or than its own bundle there, sends all bundles again under a new epoch. A device whose epoch is lower and that gets no bundle stops and waits for another one.

## Pairing

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/pairing-dark.svg">
  <img src="docs/pairing-light.svg" alt="Pairing in five steps. 1: the old device shows a code with a secret and the hash of a random number, and the server never sees it. 2: the new device sends its name and public key, encrypted with the secret. 3: the old device sends the number, which must match the hash. 4: both show six digits, and a person compares them and says yes on the old device. 5: the old device sends all keys, encrypted for the new device.">
</picture>

The old device makes a key pair for this pairing and 32 random bytes, `number`. It opens a slot at the server, which has an id of 16 random bytes and ends after some minutes, and shows a code.

```text
opening    = number ‖ public key of the pairing
commitment = SHA-256("bellhop/v1/pairing-commitment\0" ‖ opening)
code       = "bellhop1:" ‖ base64(slot id ‖ secret ‖ commitment ‖ address of the server)
```

`secret` is 32 random bytes that never go to the server. Then three messages go through the slot. The server takes each once and in this order.

1. **The new device names itself.** The plaintext is JSON: `{ "member": { "id", "name", "public_key", "recovery": null }, "token": SHA-256 of its token }`.

   ```text
   join = nonce ‖ AEAD(HKDF(secret, slot id, "bellhop/v1/pairing-join"), nonce, plaintext, slot id)
   ```

2. **The old device sends `opening`.** The new one compares it with the commitment. Both now show six digits: the first 8 bytes of this MAC as `u64`, modulo 1,000,000.

   ```text
   MAC(secret, "bellhop/v1/pairing-digits\0" ‖ opening ‖ SHA-256(join))
   ```

3. **After the person has compared them, the old device sends the keys**, and adds the new device in the same request.

   ```text
   info   = "bellhop/v1/pairing-finish\0" ‖ slot id ‖ SHA-256(join) ‖ opening
   finish = HPKE.SealAuth(public key of the new device, key pair of the pairing, info, bundle)
   ```

Somebody who has the code and controls the server can replace the first message with one of their own. They must choose it before they see `number`, so the digits on the two screens are the same only by chance. They cannot send `number` early or change it, because the code holds its hash. They cannot send the new device false keys, because the last message needs the private key of the pairing.

## Recovery words

The words are 32 random bytes `w` in the English list of BIP-39, which adds a checksum. They stand for a device that has nothing else:

```text
token = HKDF(w, "", "bellhop/v1/recovery-token")
seed  = HKDF(w, "", "bellhop/v1/recovery-key")
proof = HKDF(w, "", "bellhop/v1/recovery-proof")
id    = the first 16 bytes of HKDF(w, "", "bellhop/v1/recovery-id")
```

The words are in the list of devices, with `proof`, from the start. Every change of the keys makes a bundle for them, so nobody has to type them for that. This holds for as long as the server names them in its list, see [G4](THREAT_MODEL.md#g4-the-recovery-words-can-stop-working-without-a-word). Whoever types them signs in with the token, opens the bundle, and adds a new device.

## What the devices do with it

The rules for writing, for conflicts and for restores are in [`accept.rs`](crates/bellhop-protocol/src/accept.rs) and [`engine.rs`](crates/bellhop-sync/src/engine.rs). In short: a write names the version that it replaces, and the server refuses it when that is no longer the newest one. A missing row is never a deletion. When two rules disagree, the one that keeps both versions wins.
