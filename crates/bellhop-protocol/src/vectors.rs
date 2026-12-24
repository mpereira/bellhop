//! Compares the format with the files in `tests/vectors/`, which another
//! implementation can use too. `BELLHOP_WRITE_VECTORS=1` writes them again, and
//! a change in them is a change of the format.

use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde_json::{Value, from_value, json};

use crate::bundle::{KeyBundle, KeyPair, Member};
use crate::envelope::{Body, Payload, Place};
use crate::history::History;
use crate::ids::{
    AccountId, Author, BatchId, Bytes, DeviceId, FileId, Generation, RowsSum, SlotId, Token,
    WriteId,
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
        vault: [(1, Secret([3; 32])), (2, Secret([4; 32]))].into(),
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

#[test]
fn batches() {
    check("batch", |_| {
        let keys = keys();
        let collection = keys.collection_id("notes");
        let first = Write {
            collection,
            record: keys.record_id(collection, "shopping.txt"),
            base: None,
            write_id: WriteId([17; 16]),
            key_epoch: 2,
            deleted: false,
            file_id: None,
            ciphertext: Bytes(vec![18; 5]),
        };
        let second = Write {
            record: keys.record_id(collection, "old.txt"),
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

#[test]
fn envelopes() {
    check("envelope", |_| {
        let keys = keys();
        let collection = keys.collection_id("notes");
        let mark = keys.content_mark(
            keys.record_id(collection, "shopping.txt"),
            ContentHash::of(b"milk"),
        );
        let bodies = [
            ("content", Body::Content(b"milk".to_vec()), None),
            ("deleted", Body::Deleted(mark), None),
            (
                "confirmation",
                Body::Confirmation(Generation([7; 16])),
                None,
            ),
            ("content", Body::Content(b"milk".to_vec()), Some([0; 16])),
            ("content", Body::Content(b"milk".to_vec()), Some([24; 16])),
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
            slot: SlotId([13; 16]),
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
            "slot": code.slot,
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
