//! Compares the format with the files in `tests/vectors/`, which another
//! implementation can use too. `BELLHOP_WRITE_VECTORS=1` writes them again, and
//! a change in them is a change of the format.

use std::path::PathBuf;

use chacha20poly1305::aead::{Aead, KeyInit, Payload as AeadPayload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::de::DeserializeOwned;
use serde_json::{Value, from_value, json};

use crate::bundle::{self, KeyBundle, KeyError, KeyPair, Member};
use crate::envelope::{Body, LAYOUT, OpenError, Payload, Place, associated_data};
use crate::file::{FileKey, FileRecord, PART, Padded};
use crate::history::History;
use crate::ids::{
    AccountId, Author, BatchId, Bytes, CollectionId, DeviceId, FileId, Generation, PairingId,
    PartHash, RecordId, RowHash, RowsSum, Token, WriteId,
};
use crate::keys::{ContentHash, Keys, Secret};
use crate::pairing::{Join, Opening, PairingCode, open_finish, seal_finish};
use crate::recovery::RecoveryWords;
use crate::wire::{Version, Write, WriteBatch};

fn check(name: &str, make: impl Fn(Option<&Value>) -> Value) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/vectors/{name}.json"));
    if std::env::var("BELLHOP_WRITE_VECTORS").is_ok() {
        let text = serde_json::to_string_pretty(&make(None)).unwrap();
        std::fs::write(&path, text + "\n").unwrap();
    }
    let file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(make(Some(&file)), file, "{name}");
}

/// HPKE takes a random key each time, so these messages come from the file.
fn message(file: Option<&Value>, name: &str, new: impl FnOnce() -> Bytes) -> Bytes {
    file.map_or_else(new, |file| read(&file[name]))
}

fn read<T: DeserializeOwned>(value: &Value) -> T {
    from_value(value.clone()).unwrap()
}

fn keys() -> Keys {
    Keys {
        account: AccountId([1; 16]),
        id_key: Secret([2; 32]),
        account_keys: [(1, Secret([3; 32])), (2, Secret([4; 32]))].into(),
    }
}

fn phone() -> (Member, KeyPair) {
    let pair = KeyPair::from_seed(&Secret([5; 32]));
    let member = Member {
        id: DeviceId([6; 16]),
        name: "Phone".into(),
        public_key: pair.public(),
        recovery: None,
    };
    (member, pair)
}

#[test]
fn ids() {
    check("ids", |_| {
        let keys = keys();
        let collection = keys.collection_id("notes");
        let record = keys.record_id(collection, "shopping.txt");
        json!({
            "keys": keys,
            "collection_name": "notes",
            "collection_id": collection,
            "record_name": "shopping.txt",
            "record_id": record,
            "confirmation_id": keys.confirmation_id(collection),
        })
    });
}

/// The number is in no message. Another client needs the same one to find the copy
/// that this one made.
#[test]
fn copies() {
    check("copies", |_| {
        let keys = keys();
        let record = keys.record_id(keys.collection_id("notes"), "shopping.txt");
        let version = WriteId([7; 16]);
        let device = DeviceId([6; 16]);
        let number = |attempt| {
            let number = keys.copy_number(device, record, version, attempt);
            format!("{number:032x}")
        };
        json!({
            "keys": keys,
            "device": device,
            "record_id": record,
            "write_id": version,
            "numbers": { "0": number(0), "1": number(1), "9": number(9) },
        })
    });
}

#[test]
fn batches() {
    check("batch", |_| {
        // The protocol has its own name, so nothing here comes from the format.
        let first = Write {
            collection: CollectionId([15; 32]),
            record: RecordId([16; 32]),
            base: None,
            write_id: WriteId([17; 16]),
            key_epoch: 2,
            deleted: false,
            file_id: None,
            ciphertext: Bytes(vec![18; 5]),
        };
        let second = Write {
            record: RecordId([25; 32]),
            base: Some(Version {
                seq: 258,
                write_id: WriteId([19; 16]),
            }),
            write_id: WriteId([20; 16]),
            deleted: true,
            ..first.clone()
        };
        let with_file = |id| Write {
            file_id: Some(FileId(id)),
            ..first.clone()
        };
        let batch = |previous, writes| {
            let batch = WriteBatch {
                id: BatchId([21; 16]),
                previous,
                generation: Generation([22; 16]),
                writes,
            };
            json!({ "batch": batch, "digest": batch.digest() })
        };
        json!([
            batch(None, vec![first.clone()]),
            batch(Some(BatchId([23; 16])), vec![first.clone(), second]),
            batch(None, vec![with_file([0; 16])]),
            batch(None, vec![with_file([24; 16])]),
        ])
    });
}

#[test]
fn sums_of_rows() {
    check("rows", |_| {
        let first = Version {
            seq: 258,
            write_id: WriteId([19; 16]),
        };
        let second = Version {
            seq: 259,
            write_id: WriteId([20; 16]),
        };
        let sum = |rows: Vec<Version>| {
            let mut sum = RowsSum::default();
            rows.iter().for_each(|row| sum.toggle(*row));
            json!({ "rows": rows, "sum": sum })
        };
        json!([sum(vec![]), sum(vec![first]), sum(vec![first, second])])
    });
}

/// State files keep them, so they never change.
#[test]
fn hashes_of_rows() {
    check("row_hash", |_| {
        let ciphertext = Bytes(vec![7; 40]);
        json!([1, 258, u32::MAX].map(|key_epoch| {
            let hash = RowHash::of(key_epoch, &ciphertext);
            json!({ "key_epoch": key_epoch, "ciphertext": ciphertext, "hash": hash })
        }))
    });
}

#[test]
fn envelopes() {
    check("envelope", |_| {
        let keys = keys();
        let collection = keys.collection_id("notes");
        let mark = keys.content_mark(
            keys.record_id(collection, "shopping.txt"),
            ContentHash::of(b"milk"),
        );
        let (record, _) = file(b"milk");
        let mut of_zeros = record.clone();
        of_zeros.file.id = FileId([0; 16]);
        let bodies = [
            ("content", Body::Content(b"milk".to_vec()), None),
            ("deleted", Body::Deleted(mark), None),
            (
                "confirmation",
                Body::Confirmation(Generation([7; 16])),
                None,
            ),
            ("file", Body::File(record.clone()), Some([24; 16])),
            ("file", Body::File(of_zeros), Some([0; 16])),
            // Missing for now: the server does not have it.
            ("file", Body::File(record), None),
        ];
        let cases = bodies.map(|(kind, body, file_id)| {
            let deleted = kind == "deleted";
            let payload = Payload {
                name: "shopping.txt".into(),
                device: "Laptop".into(),
                repair: false,
                history: History(vec![(Author([8; 16]), 3), (Author([7; 16]), 1)]),
                body,
            };
            let record = if kind == "confirmation" {
                keys.confirmation_id(collection)
            } else {
                keys.record_id(collection, &payload.name)
            };
            let place = Place {
                collection,
                record,
                write_id: WriteId([9; 16]),
                key_epoch: 2,
                deleted,
                file_id: file_id.map(FileId),
            };
            let ciphertext = payload
                .seal_with_nonce(&keys, &place, 64, [10; 24])
                .unwrap();
            assert_eq!(
                Payload::open(&keys, &place, &ciphertext).as_ref(),
                Ok(&payload)
            );
            json!({
                "kind": kind,
                "collection": collection,
                "record": record,
                "write_id": place.write_id,
                "key_epoch": place.key_epoch,
                "deleted": deleted,
                "file_id": place.file_id,
                "name": payload.name,
                "device": payload.device,
                "history": payload.history,
                "plaintext": Bytes(payload.encode()),
                "ciphertext": ciphertext,
            })
        });
        json!({ "keys": keys, "padding": 64, "cases": cases })
    });
}

fn file_key() -> FileKey {
    FileKey {
        id: FileId([24; 16]),
        key: Secret([26; 32]),
        prefix: [27; 19],
    }
}

/// Encrypts a content, and returns its record with the encrypted parts.
fn file(content: &[u8]) -> (FileRecord, Vec<Vec<u8>>) {
    let (account, file) = (keys().account, file_key());
    let size = Padded::of(content.len() as u64);
    // Past the content there can be parts with only zeros.
    let part = |index: u32| content.chunks(PART).nth(index as usize).unwrap_or_default();
    let seal = |index| file.seal(account, size, index, part(index)).unwrap();
    let sealed: Vec<_> = (0..size.parts().unwrap()).map(seal).collect();
    let record = FileRecord {
        size: content.len() as u64,
        content: ContentHash::of(content),
        parts: sealed.iter().map(|part| PartHash::of(part)).collect(),
        key_epoch: 2,
        returned: 1,
        about: b"image.jpg".to_vec(),
        file,
    };
    for (index, sealed) in (0..).zip(&sealed) {
        let opened = record.open_part(account, index, sealed).unwrap();
        assert_eq!(opened, part(index));
    }
    assert_eq!(FileRecord::decode(&record.encode()).as_ref(), Some(&record));
    (record, sealed)
}

fn file_case(what: &str, record: &FileRecord) -> Value {
    json!({
        "content": what,
        "size": record.size,
        "sha_256": Bytes(record.content.0.to_vec()),
        "padded_size": Padded::of(record.size).0,
        "parts": record.parts,
        "key_epoch": record.key_epoch,
        "returned": record.returned,
        "about": Bytes(record.about.clone()),
        "record": Bytes(record.encode()),
        "content_hash": Bytes(Body::File(record.clone()).hash().unwrap().0.to_vec()),
    })
}

#[test]
fn files() {
    check("file", |_| {
        let (small, sealed) = file(b"milk");
        let (empty, _) = file(b"");
        let (zeros, _) = file(b"milk\0\0");
        let long: Vec<u8> = (0..9_000_000).map(|at: u32| (at % 251) as u8).collect();
        let (long, _) = file(&long);
        assert_eq!(long.parts.len(), 3);
        let sizes = [0, 4096, 4097, 65_537, 9_000_000, 4_000_000_000];
        let sizes = sizes.map(|size| {
            let padded = Padded::of(size);
            json!({ "size": size, "padded_size": padded.0, "parts": padded.parts() })
        });
        json!({
            "account": keys().account,
            "file_id": small.file.id,
            "key": small.file.key,
            "prefix": Bytes(small.file.prefix.to_vec()),
            "small": file_case("milk", &small),
            "small_encrypted": Bytes(sealed[0].clone()),
            "empty": file_case("nothing", &empty),
            "zeros": file_case("milk, and two bytes that are zero", &zeros),
            "long": file_case("9,000,000 bytes: 0 to 250, again and again", &long),
            "sizes": sizes,
        })
    });
}

#[test]
fn file_records_that_a_reader_refuses() {
    check("refused_files", |_| {
        let good = file(b"milk").0.encode();
        // After the layout, the id, the key and the prefix.
        let (size, count) = (68, 68 + 8 + 32);
        let with = |at: usize, new: &[u8]| [&good[..at], new, &good[at + new.len()..]].concat();
        let two_hashes = [&with(count, &[0, 0, 0, 2])[..], &[0; 32]].concat();
        let cases = [
            ("nothing", Vec::new()),
            ("another layout", with(0, &[2])),
            ("no part", with(count, &[0; 4])),
            ("more parts than the size has", two_hashes),
            ("fewer parts than the size has", with(size + 3, &[1])),
            ("more parts than there can be", with(size, &[255; 8])),
            ("it ends in a hash", good[..count + 20].to_vec()),
            (
                "it ends before what the app says",
                good[..count + 43].to_vec(),
            ),
        ];
        let cases = cases.map(|(why, record)| {
            assert_eq!(FileRecord::decode(&record), None, "{why}");
            json!({ "why": why, "record": Bytes(record) })
        });
        json!({ "accepted": Bytes(good), "cases": cases })
    });
}

#[test]
fn bundles() {
    check("bundle", |file| {
        let (member, pair) = phone();
        let words = words();
        let bundle = KeyBundle {
            keys: keys(),
            members: vec![member.clone(), words.member()],
            exposed: false,
        };
        let sealed = message(file, "for_the_phone", || bundle.seal(&member).unwrap());
        let proof = bundle.keys.proof_key(1).unwrap();
        let opened = KeyBundle::open(&sealed, 2, member.id, &pair, (1, &proof));
        assert_eq!(opened.as_ref(), Ok(&bundle));
        let recovery = message(file, "for_the_words", || {
            bundle.seal(&words.member()).unwrap()
        });
        let proof = words.proof();
        let words_pair = KeyPair::from_seed(&words.seed());
        let id = words.member().id;
        let opened = KeyBundle::open(&recovery, 2, id, &words_pair, (0, &proof));
        assert_eq!(opened.as_ref(), Ok(&bundle));
        json!({
            "phone_seed": Secret([5; 32]),
            "words": &*words.to_text(),
            "bundle": bundle,
            "plaintext": Bytes(bundle.encode().to_vec()),
            "for_the_phone": sealed,
            "for_the_words": recovery,
        })
    });
}

/// The words for 32 zero bytes.
fn words() -> RecoveryWords {
    RecoveryWords::parse(&(["abandon"; 23].join(" ") + " art")).unwrap()
}

#[test]
fn recovery() {
    check("recovery", |_| {
        let words = words();
        json!({
            "words": &*words.to_text(),
            "token": words.token(),
            "token_hash": words.token().hash(),
            "seed": words.seed(),
            "member": words.member(),
        })
    });
}

#[test]
fn pairing() {
    check("pairing", |file| {
        let (member, phone) = phone();
        let voucher = Secret([11; 32]);
        let opening = Opening::with_number([12; 32], &voucher);
        let code = PairingCode {
            server: "https://sync.example".into(),
            pairing: PairingId([13; 16]),
            secret: Secret([14; 32]),
            commitment: opening.commitment(),
        };
        let join = Join {
            member: member.clone(),
            token: Token([15; 32]).hash(),
        };
        let first = join.seal_with_nonce(&code, [16; 24]);
        assert_eq!(Join::open(&first, &code).as_ref(), Ok(&join));
        assert_eq!(Opening::check(&opening.message(), &code), Ok(opening));
        let bundle = KeyBundle {
            keys: keys(),
            members: vec![member],
            exposed: false,
        };
        let finish = message(file, "finish_message", || {
            seal_finish(&bundle, &code, (&join, &first), &opening, &voucher).unwrap()
        });
        let opened = open_finish(&finish, &code, &first, &opening, &phone);
        assert_eq!(opened.as_ref(), Ok(&bundle));
        json!({
            "code": code.to_text(),
            "pairing": code.pairing,
            "secret": code.secret,
            "voucher": voucher,
            "phone_seed": Secret([5; 32]),
            "join": join,
            "join_message": first,
            "answer_message": opening.message(),
            "digits": code.digits(&first, &opening),
            "bundle": bundle,
            "finish_message": finish,
        })
    });
}

/// Changes the only place that has `from`.
fn change(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let found = |at: &usize| bytes[*at..].starts_with(from);
    let places: Vec<_> = (0..bytes.len()).filter(found).collect();
    let [at] = places[..] else {
        panic!("{from:?} is there {} times", places.len())
    };
    [&bytes[..at], to, &bytes[at + from.len()..]].concat()
}

/// Encrypts any bytes as a record, also ones that no device makes.
fn seal_bytes(layout: u8, keys: &Keys, place: &Place, plain: &[u8]) -> Vec<u8> {
    let key = keys.record_key(place.key_epoch).unwrap();
    let message = AeadPayload {
        msg: plain,
        aad: &associated_data(layout, keys, place),
    };
    let sealed = XChaCha20Poly1305::new(&key.0.into())
        .encrypt(&XNonce::from([10; 24]), message)
        .unwrap();
    [&[layout][..], &[10; 24], &sealed].concat()
}

/// Every device can make these records, and every reader refuses them.
#[test]
fn records_that_a_reader_refuses() {
    check("refused_records", |_| {
        let keys = keys();
        let collection = keys.collection_id("notes");
        let place = Place {
            collection,
            record: keys.record_id(collection, "shopping.txt"),
            write_id: WriteId([9; 16]),
            key_epoch: 2,
            deleted: false,
            file_id: None,
        };
        let payload = Payload {
            name: "shopping.txt".into(),
            device: "Laptop".into(),
            repair: false,
            history: History(vec![(Author([8; 16]), 3)]),
            body: Body::Content(b"milk".to_vec()),
        };
        let good = payload.encode();
        let sealed = seal_bytes(LAYOUT, &keys, &place, &good);
        let opened = Payload::open(&keys, &place, &Bytes(sealed.clone()));
        assert_eq!(opened, Ok(payload.clone()));

        let author = |at: usize| Author(u128::try_from(at).unwrap().to_be_bytes());
        let with = |history: usize| Payload {
            history: History((0..history).map(|at| (author(at), 3)).collect()),
            ..payload.clone()
        };
        let (name, body) = (b"\0\0\0\x0cshopping.txt", b"\0\0\0\x04milk");
        let deleted = Place {
            deleted: true,
            ..place
        };
        let confirmation = Place {
            record: keys.confirmation_id(collection),
            ..place
        };
        let mut other_kind = good.clone();
        other_kind[0] = 4;
        let mut no_file_record = good.clone();
        no_file_record[0] = 3;
        let with_file = |place: Place, id| Place {
            file_id: Some(FileId(id)),
            ..place
        };
        let about = |body| Payload {
            body,
            ..payload.clone()
        };
        let a_file = about(Body::File(file(b"milk").0)).encode();
        let mark = keys.content_mark(place.record, ContentHash::of(b"milk"));
        let deletion = about(Body::Deleted(mark)).encode();
        let mut other_repair = good.clone();
        other_repair[1] = 2;
        let mut short_mark = change(&good, body, b"\0\0\0\x03abc");
        short_mark[0] = 1;
        let mut short_generation = change(&good, body, b"\0\0\0\x03abc");
        short_generation[0] = 2;
        let malformed = [
            ("kind is 4", place, other_kind),
            ("repair is 2", place, other_repair),
            ("a history without an entry", place, with(0).encode()),
            ("a history with 257 entries", place, with(257).encode()),
            (
                "padding that is not zero",
                place,
                [&good[..], &[0, 1]].concat(),
            ),
            (
                "a part ends after the plaintext",
                place,
                change(&good, body, b"\0\0\0\x05milk"),
            ),
            (
                "a name that is not UTF-8",
                place,
                change(&good, name, b"\0\0\0\x0cshopping.tx\xff"),
            ),
            ("kind 1 without 32 bytes", deleted, short_mark),
            ("kind 2 without 16 bytes", confirmation, short_generation),
            ("content in a deleted row", deleted, good.clone()),
            ("kind 3 without a file record", place, no_file_record),
            (
                "a file in a row that names another one",
                with_file(place, [25; 16]),
                a_file,
            ),
            (
                "content in a row that names a file",
                with_file(place, [24; 16]),
                good.clone(),
            ),
            (
                "a deletion in a row that names a file",
                with_file(deleted, [24; 16]),
                deletion,
            ),
        ];
        let sealed_cases = malformed
            .map(|(why, place, plain)| (why, place, seal_bytes(LAYOUT, &keys, &place, &plain)))
            .into_iter();
        let old_layout = seal_bytes(3, &keys, &place, &good);
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        let other_name = change(&good, name, b"\0\0\0\x0cshopping.md\0");
        let moved = Place {
            write_id: WriteId([25; 16]),
            ..place
        };
        let cases = sealed_cases.chain([
            ("the first byte is 3", place, old_layout),
            (
                "shorter than a nonce and a tag",
                place,
                sealed[..40].to_vec(),
            ),
            ("the last byte is another one", place, changed),
            (
                "the name of another record",
                place,
                seal_bytes(LAYOUT, &keys, &place, &other_name),
            ),
            ("another write_id", moved, sealed.clone()),
            (
                "a file_id of zeros, and it had none",
                with_file(place, [0; 16]),
                sealed.clone(),
            ),
        ]);
        let cases = cases.map(|(why, place, ciphertext)| {
            let ciphertext = Bytes(ciphertext);
            let error = match Payload::open(&keys, &place, &ciphertext) {
                Err(OpenError::Malformed) => "malformed",
                Err(OpenError::Forged) => "forged",
                other => panic!("{why}: {other:?}"),
            };
            json!({
                "why": why,
                "error": error,
                "collection": place.collection,
                "record": place.record,
                "write_id": place.write_id,
                "key_epoch": place.key_epoch,
                "deleted": place.deleted,
                "file_id": place.file_id,
                "ciphertext": ciphertext,
            })
        });
        json!({ "keys": keys, "cases": cases.collect::<Vec<_>>() })
    });
}

/// The JSON of a bundle has one way to write it.
#[test]
fn bundles_that_a_reader_refuses() {
    check("refused_bundles", |file| {
        let bundle = KeyBundle {
            keys: keys(),
            members: vec![phone().0],
            exposed: false,
        };
        let good = bundle.encode();
        assert_eq!(KeyBundle::decode(&good), Ok(bundle.clone()));
        let good = String::from_utf8(good.to_vec()).unwrap();
        let key = serde_json::to_string(&Secret([3; 32])).unwrap();
        let first = format!(r#""1":{key}"#);
        let second = serde_json::to_string(&Secret([4; 32])).unwrap();
        let second = format!(r#""2":{second}"#);
        let account = serde_json::to_string(&AccountId([1; 16])).unwrap();
        let account = format!(r#""account":{account}"#);
        let id_key = serde_json::to_string(&Secret([2; 32])).unwrap();
        let id_key = format!(r#""id_key":{id_key}"#);
        let none = KeyBundle {
            keys: Keys {
                account_keys: [].into(),
                ..keys()
            },
            ..bundle.clone()
        };
        let none = String::from_utf8(none.encode().to_vec()).unwrap();
        let cases = [
            ("an epoch twice", &first[..], format!("{first},{first}")),
            (
                "an epoch with a zero in front",
                &first,
                format!(r#""01":{key}"#),
            ),
            (
                "epochs from high to low",
                &format!("{first},{second}"),
                format!("{second},{first}"),
            ),
            (
                "two fields in another order",
                &format!("{account},{id_key}"),
                format!("{id_key},{account}"),
            ),
            (
                "a field twice",
                r#""exposed":false"#,
                r#""exposed":false,"exposed":false"#.into(),
            ),
            (
                "a new field",
                r#""exposed":false"#,
                r#""exposed":false,"new":1"#.into(),
            ),
            ("a field is missing", r#","exposed":false"#, String::new()),
            (
                "a space",
                r#""exposed":false"#,
                r#""exposed": false"#.into(),
            ),
            (
                "a new field in a member",
                r#"{"id":"#,
                r#"{"extra":"","id":"#.into(),
            ),
            (
                "a letter as a number",
                r#""Phone""#,
                r#""\u0050hone""#.into(),
            ),
        ];
        let cases = cases.map(|(why, from, to)| {
            assert_eq!(good.matches(from).count(), 1, "{why}");
            (why, good.replace(from, &to))
        });
        let cases = cases.into_iter().chain([("no epoch", none)]);
        let cases = cases.map(|(why, text)| {
            let read = KeyBundle::decode(text.as_bytes());
            assert_eq!(read, Err(KeyError::Malformed), "{why}");
            json!({ "why": why, "plaintext": text })
        });
        let cases: Vec<_> = cases.collect();

        // Right but for the first proof, which comes after the number of proofs
        // and the epoch.
        let (member, pair) = phone();
        let name = "for_the_phone_with_a_wrong_proof";
        let wrong = message(file, name, || {
            let mut sealed = bundle.seal(&member).unwrap();
            sealed.0[8] ^= 1;
            sealed
        });
        let proof = keys().proof_key(1).unwrap();
        let open = |sealed: &Bytes| KeyBundle::open(sealed, 2, member.id, &pair, (1, &proof));
        assert_eq!(open(&wrong), Err(KeyError::Untrusted));
        let mut right = wrong.clone();
        right.0[8] ^= 1;
        assert_eq!(open(&right).as_ref(), Ok(&bundle));
        json!({
            "accepted": good,
            "cases": cases,
            "for_the_phone_with_a_wrong_proof": wrong,
        })
    });
}

/// The points of X25519 that give zero with every key, from
/// <https://cr.yp.to/ecdh.html>. ML-KEM would be alone with them. A test in
/// `bundle.rs` puts each into a message, too.
#[test]
fn keys_that_a_sender_refuses() {
    check("refused_keys", |_| {
        let point = |start: u8, middle: u8, end: u8| {
            let mut point = [middle; 32];
            (point[0], point[31]) = (start, end);
            point
        };
        let order_8 = [
            [
                0xe0, 0xeb, 0x7a, 0x7c, 0x3b, 0x41, 0xb8, 0xae, 0x16, 0x56, 0xe3, 0xfa, 0xf1, 0x9f,
                0xc4, 0x6a, 0xda, 0x09, 0x8d, 0xeb, 0x9c, 0x32, 0xb1, 0xfd, 0x86, 0x62, 0x05, 0x16,
                0x5f, 0x49, 0xb8, 0x00,
            ],
            [
                0x5f, 0x9c, 0x95, 0xbc, 0xa3, 0x50, 0x8c, 0x24, 0xb1, 0xd0, 0xb1, 0x55, 0x9c, 0x83,
                0xef, 0x5b, 0x04, 0x44, 0x5c, 0xc4, 0x58, 0x1c, 0x8e, 0x86, 0xd8, 0x22, 0x4e, 0xdd,
                0xd0, 0x9f, 0x11, 0x57,
            ],
        ];
        let points = [
            point(0, 0, 0),
            point(1, 0, 0),
            point(0xec, 0xff, 0x7f),
            point(0xed, 0xff, 0x7f),
            point(0xee, 0xff, 0x7f),
        ];
        let (phone, _) = phone();
        let part = phone.public_key.0.len() - 32;
        assert!(bundle::seal(&phone.public_key, b"info", b"keys").is_ok());
        let points: Vec<_> = points.into_iter().chain(order_8).collect();
        for point in &points {
            let mut weak = phone.public_key;
            weak.0[part..].copy_from_slice(point);
            let refused = bundle::seal(&weak, b"info", b"keys");
            assert_eq!(refused, Err(KeyError::Malformed), "{point:x?}");
        }
        let points = points.iter().map(|point| Bytes(point.to_vec()));
        json!({ "x25519": points.collect::<Vec<_>>() })
    });
}

/// What a person can type or scan.
#[test]
fn texts_that_a_reader_refuses() {
    check("refused_texts", |_| {
        let voucher = Secret([11; 32]);
        let code = PairingCode {
            server: "https://sync.example".into(),
            pairing: PairingId([13; 16]),
            // With both letters that only this alphabet has.
            secret: Secret([251; 32]),
            commitment: Opening::with_number([12; 32], &voucher).commitment(),
        };
        let code = code.to_text();
        let start = &format!("bellhop-{}:", crate::FORMAT);
        let rest = code.strip_prefix(start).unwrap();
        assert!(rest.contains(['_', '-']) && !rest.len().is_multiple_of(4));
        // The letter after a last letter with free bits that are zero.
        let last = char::from(code.as_bytes()[code.len() - 1] + 1);
        let more_bits = format!("{}{last}", &code[..code.len() - 1]);
        let codes = [
            ("nothing", String::new()),
            ("another format", code.replace(start, "bellhop-v9:")),
            (
                "the format before the names",
                code.replace(start, "bellhop2:"),
            ),
            ("another start", code.replace(start, "belltower:")),
            ("too short", code[..70].into()),
            (
                "another alphabet",
                start.to_owned() + &rest.replacen('_', "/", 1).replacen('-', "+", 1),
            ),
            ("bits after the last byte", more_bits),
        ];
        let words = |count, last: &str| ["abandon"; 24][..count].join(" ") + last;
        let words = [
            ("nothing", String::new()),
            ("a wrong checksum", words(24, "")),
            ("12 words", words(11, " about")),
            ("a word that is not in the list", words(23, " bellhop")),
        ];
        for (why, text) in &codes {
            let is_known = !why.contains("format");
            let error = if is_known {
                KeyError::Code
            } else {
                KeyError::OtherFormat
            };
            assert_eq!(PairingCode::parse(text), Err(error), "{why}");
        }
        for (why, text) in &words {
            assert_eq!(RecoveryWords::parse(text), Err(KeyError::Words), "{why}");
        }
        let list = |texts: &[(&str, String)]| -> Vec<_> {
            let one = |(why, text): &_| json!({ "why": why, "text": text });
            texts.iter().map(one).collect()
        };
        json!({ "codes": list(&codes), "words": list(&words) })
    });
}
