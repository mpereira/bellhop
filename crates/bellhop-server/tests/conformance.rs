//! The same rules for the in-memory server and for Postgres.
//!
//! The Postgres half runs when `TEST_DATABASE_URL` is set, in a schema of its
//! own for each test. In CI a missing value is a failure.

mod common;

use bellhop_protocol::file::Padded;
use bellhop_protocol::ids::{
    AccountId, BatchId, Bytes, CollectionId, DeviceId, FileId, PairingId, PartHash, RecordId,
    RowHash, RowsSum, Token, WriteId,
};
use bellhop_protocol::wire::{
    Answer, Call, Changes, DeviceState, FileCall, FinishPairing, NewAccount, NewDevice,
    OpenedPairing, PairingState, ROW, RaiseEpoch, Refusal, Version, Write, WriteBatch, WriteResult,
};
use bellhop_server::config::Config;
use bellhop_sync::internal::CallError;
use common::{Server, each_server, each_server_with, each_server_with_files};
use serde::de::DeserializeOwned;

/// One device of one account, which speaks the protocol by hand.
struct Client<'a> {
    server: &'a dyn Server,
    token: Token,
    id: DeviceId,
    last: Option<BatchId>,
}

fn new_device(token: &Token) -> NewDevice {
    NewDevice {
        id: DeviceId::random(),
        token: token.hash(),
        recovery: false,
        bundle: Bytes(b"keys".to_vec()),
    }
}

impl<'a> Client<'a> {
    fn new(server: &'a dyn Server) -> Self {
        Self::with(server, AccountId::random()).unwrap()
    }

    fn with(server: &'a dyn Server, account: AccountId) -> Result<Self, CallError> {
        let token = Token::random();
        let device = new_device(&token);
        let account = NewAccount {
            invite: server.invite(),
            account,
            devices: vec![device.clone()],
        };
        server.send(None, &Call::CreateAccount(account))?;
        Ok(Self {
            server,
            token,
            id: device.id,
            last: None,
        })
    }

    fn ask<T: DeserializeOwned>(&self, call: &Call) -> Result<Answer<T>, Refusal> {
        match self.server.send(Some(&self.token), call) {
            Ok(answer) => Ok(serde_json::from_slice(&answer).unwrap()),
            Err(CallError::Refused(refusal)) => Err(refusal),
            Err(error) => panic!("{error}"),
        }
    }

    fn state(&self) -> Answer<DeviceState> {
        self.ask(&Call::DeviceState).unwrap()
    }

    fn batch(&self, writes: Vec<Write>) -> WriteBatch {
        WriteBatch {
            id: BatchId::random(),
            previous: self.last,
            generation: self.state().generation,
            writes,
        }
    }

    fn write(&mut self, writes: Vec<Write>) -> Result<Vec<WriteResult>, Refusal> {
        let batch = self.batch(writes);
        let results = self.ask(&Call::Write(batch.clone()))?.value;
        self.last = Some(batch.id);
        Ok(results)
    }

    fn changes(&self, after: u64) -> Changes {
        self.page(after, u64::MAX)
    }

    fn page(&self, after: u64, bytes: u64) -> Changes {
        self.ask(&Call::Changes { after, bytes }).unwrap().value
    }

    /// Writes one record for each of these sizes, one after the other.
    fn write_sizes(&mut self, sizes: &[usize]) {
        for (record, size) in (1..).zip(sizes) {
            let mut write = write(record, None);
            write.ciphertext = Bytes(vec![record; *size]);
            let results = self.write(vec![write]).unwrap();
            assert!(matches!(results[0], WriteResult::Accepted { .. }));
        }
    }

    fn raise(&self, add: Option<NewDevice>, remove: Vec<DeviceId>) -> RaiseEpoch {
        let answer: Answer<Vec<DeviceId>> = self.ask(&Call::Devices).unwrap();
        let stay = answer.value.into_iter().filter(|id| !remove.contains(id));
        RaiseEpoch {
            from: answer.key_epoch,
            to: answer.key_epoch + 1,
            add,
            bundles: stay.map(|id| (id, Bytes(b"new keys".to_vec()))).collect(),
            remove,
        }
    }

    fn add(&self) -> Self {
        let token = Token::random();
        let device = new_device(&token);
        let id = device.id;
        let raise = self.raise(Some(device), Vec::new());
        self.ask::<()>(&Call::RaiseEpoch(raise)).unwrap();
        Self {
            server: self.server,
            token,
            id,
            last: None,
        }
    }

    fn remove(&self, id: DeviceId) {
        let raise = self.raise(None, vec![id]);
        self.ask::<()>(&Call::RaiseEpoch(raise)).unwrap();
    }

    /// Lets a device in with a pairing. It has not signed in yet.
    fn pair(&self) -> (PairingId, Self) {
        let pairing: OpenedPairing = self.ask(&Call::OpenPairing).unwrap().value;
        let join = Call::JoinPairing(pairing.id, Bytes(vec![1]));
        self.server.send(None, &join).unwrap();
        let answer = Call::AnswerPairing(pairing.id, Bytes(vec![2]));
        self.ask::<()>(&answer).unwrap();
        let token = Token::random();
        let new = new_device(&token);
        let id = new.id;
        let raise = self.raise(Some(new), Vec::new());
        let message = Bytes(vec![3]);
        let finish = Call::FinishPairing(pairing.id, FinishPairing { raise, message });
        self.ask::<()>(&finish).unwrap();
        let new = Self {
            server: self.server,
            token,
            id,
            last: None,
        };
        (pairing.id, new)
    }

    /// A write under the account's current key.
    fn new_write(&self, record: u8, base: Option<Version>) -> Write {
        Write {
            key_epoch: self.state().key_epoch,
            ..write(record, base)
        }
    }
}

fn write(record: u8, base: Option<Version>) -> Write {
    Write {
        collection: CollectionId([1; 32]),
        record: RecordId([record; 32]),
        base,
        write_id: WriteId::random(),
        key_epoch: 1,
        deleted: false,
        file_id: None,
        ciphertext: Bytes(vec![record; 40]),
    }
}

fn is_open(server: &dyn Server, pairing: PairingId) -> bool {
    server.send(None, &Call::ReadPairing(pairing)).is_ok()
}

fn accepted(result: &WriteResult, write: &Write) -> Option<Version> {
    match result {
        WriteResult::Accepted { seq } => Some(Version {
            seq: *seq,
            write_id: write.write_id,
        }),
        _ => None,
    }
}

#[test]
fn writes_are_accepted_or_refused_on_their_own() {
    each_server(|server| {
        let mut a = Client::new(server);
        let first = [write(1, None), write(2, None)];
        let results = a.write(first.to_vec()).unwrap();
        assert_eq!(
            results,
            [
                WriteResult::Accepted { seq: 1 },
                WriteResult::Accepted { seq: 2 }
            ]
        );
        let version = accepted(&results[0], &first[0]);
        let wrong_id = version.map(|v| Version {
            write_id: WriteId([0; 16]),
            ..v
        });
        let mut old_key = write(2, None);
        old_key.key_epoch = 0;
        let results = a
            .write(vec![write(1, wrong_id), old_key, write(3, None)])
            .unwrap();
        assert_eq!(
            results,
            [
                WriteResult::Stale { current: version },
                WriteResult::OldEpoch,
                WriteResult::Accepted { seq: 3 },
            ]
        );
        let rows = a.changes(0).rows;
        let numbers: Vec<_> = rows.iter().map(|row| row.seq).collect();
        assert_eq!(numbers, [1, 2, 3]);
        assert_eq!(rows[0].ciphertext, first[0].ciphertext);
        assert_eq!(rows[0].write_id, first[0].write_id);
        assert_eq!(rows[0].generation, a.state().generation);
    });
}

/// No server has files yet. A write that names one does not stop the others.
#[test]
fn a_write_that_names_a_file_is_refused_on_its_own() {
    each_server(|server| {
        let mut a = Client::new(server);
        let named = |record, file| Write {
            file_id: Some(FileId([file; 16])),
            ..write(record, None)
        };
        let batch = a.batch(vec![named(1, 0), write(2, None), named(3, 7)]);
        let results = [
            WriteResult::NoFile,
            WriteResult::Accepted { seq: 1 },
            WriteResult::NoFile,
        ];
        for _ in 0..2 {
            let answer = a.ask::<Vec<WriteResult>>(&Call::Write(batch.clone()));
            assert_eq!(answer.unwrap().value, results);
        }
        a.last = Some(batch.id);
        let last = a.state().value.last_batch.unwrap();
        assert_eq!(last.results, results);
        let rows = a.changes(0).rows;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].record, rows[0].file_id), (RecordId([2; 32]), None));
        // The same batch with another file is another batch.
        let mut other = batch;
        other.writes[0].file_id = None;
        let answer = a.ask::<Vec<WriteResult>>(&Call::Write(other));
        assert_eq!(answer.unwrap_err(), Refusal::BatchReused);
        assert_eq!(
            a.write(vec![write(1, None)]).unwrap(),
            [WriteResult::Accepted { seq: 2 }]
        );
    });
}

#[test]
fn a_repeated_batch_gets_its_first_results() {
    each_server(|server| {
        let mut a = Client::new(server);
        let mut b = a.add();
        let write_a = a.new_write(1, None);
        let batch = a.batch(vec![write_a.clone(), a.new_write(2, None)]);
        let call = Call::Write(batch.clone());
        let first: Vec<WriteResult> = a.ask(&call).unwrap().value;
        let version = accepted(&first[0], &write_a);
        b.write(vec![a.new_write(1, version)]).unwrap();
        assert_eq!(a.ask::<Vec<WriteResult>>(&call).unwrap().value, first);
        let last = a.state().value.last_batch.unwrap();
        assert_eq!((last.id, last.results), (batch.id, first));

        let mut other = batch.clone();
        other.writes.pop();
        let again = a.ask::<Vec<WriteResult>>(&Call::Write(other));
        assert_eq!(again.unwrap_err(), Refusal::BatchReused);

        a.last = Some(batch.id);
        let late = a.batch(vec![a.new_write(3, None)]);
        a.write(vec![a.new_write(4, None)]).unwrap();
        let answer = a.ask::<Vec<WriteResult>>(&Call::Write(late));
        assert_eq!(answer.unwrap_err(), Refusal::BatchOutOfOrder);
        assert_eq!(a.changes(0).rows.len(), 3);
    });
}

#[test]
fn a_batch_for_another_generation_is_refused() {
    each_server(|server| {
        let mut a = Client::new(server);
        a.write(vec![write(1, None)]).unwrap();
        let before = a.batch(vec![write(2, None)]);
        server.new_generation();
        let answer = a.ask::<Vec<WriteResult>>(&Call::Write(before));
        assert_eq!(answer.unwrap_err(), Refusal::GenerationChanged);
        a.write(vec![write(2, None)]).unwrap();
        let rows = a.changes(0).rows;
        assert_ne!(rows[0].generation, rows[1].generation);
    });
}

#[test]
fn limits_hold() {
    each_server(|server| {
        let mut a = Client::new(server);
        let mut large = write(1, None);
        large.ciphertext = Bytes(vec![0; 1001]);
        let refused = [
            (0..11).map(|record| write(record, None)).collect(),
            vec![large.clone()],
        ];
        for writes in refused {
            assert_eq!(a.write(writes).unwrap_err(), Refusal::TooLarge);
        }
        let twice = vec![write(1, None), write(1, None)];
        assert_eq!(a.write(twice).unwrap_err(), Refusal::BadRequest);

        // The account has room for 12 records and 3,000 bytes.
        let small = (0..10).map(|record| write(record, None)).collect();
        a.write(small).unwrap();
        let more = (10..13).map(|record| write(record, None)).collect();
        let results = a.write(more).unwrap();
        assert_eq!(results[2], WriteResult::Full);
        let rows = a.changes(0).rows;
        let grow = |index: usize| {
            let row = &rows[index];
            let mut write = write(row.record.0[0], None);
            write.base = Some(Version {
                seq: row.seq,
                write_id: row.write_id,
            });
            write.ciphertext = Bytes(vec![0; 1000]);
            write
        };
        let results = a.write(vec![grow(0), grow(1)]).unwrap();
        assert!(matches!(results[1], WriteResult::Accepted { .. }));
        assert_eq!(a.write(vec![grow(2)]).unwrap(), [WriteResult::Full]);
    });
}

#[test]
fn changes_come_in_pages_and_in_order() {
    each_server(|server| {
        let mut a = Client::new(server);
        for record in 0..9 {
            a.write(vec![write(record, None)]).unwrap();
        }
        let mut seen = Vec::new();
        let mut after = 0;
        loop {
            let page = a.changes(after);
            assert!(page.rows.len() <= 4);
            seen.extend(page.rows.iter().map(|row| row.seq));
            after = page.next;
            if !page.more {
                break;
            }
        }
        assert_eq!(seen, (1..=9).collect::<Vec<_>>());
        let end = a.changes(9);
        assert_eq!((end.rows.len(), end.next, end.more), (0, 9, false));
    });
}

#[test]
fn the_sum_is_of_the_rows_that_are_there() {
    each_server(|server| {
        let mut a = Client::new(server);
        let mut bases = [None, None];
        for record in [0, 1, 0, 0] {
            let base = &mut bases[usize::from(record)];
            let next = write(record, *base);
            let results = a.write(vec![next.clone()]).unwrap();
            *base = accepted(&results[0], &next);
            let page = a.changes(0);
            let mut sum = RowsSum::default();
            for row in &page.rows {
                sum.toggle(Version {
                    seq: row.seq,
                    write_id: row.write_id,
                });
            }
            assert_eq!(page.sum, sum);
        }
        // A refused write changes nothing.
        let before = a.changes(0).sum;
        a.write(vec![write(0, None)]).unwrap();
        assert_eq!(a.changes(0).sum, before);
    });
}

#[test]
fn an_account_needs_an_unused_invite() {
    each_server(|server| {
        let token = Token::random();
        let account = |invite: &str| {
            Call::CreateAccount(NewAccount {
                invite: invite.into(),
                account: AccountId::random(),
                devices: vec![new_device(&token)],
            })
        };
        let refused = |call: &Call| match server.send(None, call) {
            Err(CallError::Refused(refusal)) => refusal,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(&account("guess")), Refusal::BadInvite);
        let invite = server.invite();
        let call = account(&invite);
        // Two devices with one token, or with one id, and nothing stays of them.
        for other in [token.clone(), Token::random()] {
            let Call::CreateAccount(mut twice) = call.clone() else {
                unreachable!()
            };
            let mut second = new_device(&other);
            if other != token {
                second.id = twice.devices[0].id;
            }
            twice.devices.push(second);
            let refusal = refused(&Call::CreateAccount(twice));
            assert_eq!(refusal, Refusal::BadRequest);
        }
        server.send(None, &call).unwrap();
        // A lost answer makes the client ask again.
        server.send(None, &call).unwrap();
        assert_eq!(refused(&account(&invite)), Refusal::BadInvite);

        // The words of an account make no second one, and the invite is not used up.
        let (words, invite) = (Token::random(), server.invite());
        let with_words = |invite: &str| {
            let mut devices = vec![new_device(&Token::random()), new_device(&words)];
            devices[1].recovery = true;
            Call::CreateAccount(NewAccount {
                invite: invite.into(),
                account: AccountId::random(),
                devices,
            })
        };
        server.send(None, &with_words(&invite)).unwrap();
        let next = server.invite();
        assert_eq!(refused(&with_words("guess")), Refusal::BadInvite);
        assert_eq!(refused(&with_words(&next)), Refusal::WordsInUse);
        let mut other = with_words(&next);
        if let Call::CreateAccount(new) = &mut other {
            new.devices.pop();
        }
        server.send(None, &other).unwrap();

        let Call::CreateAccount(mut thief) = call else {
            unreachable!()
        };
        thief.devices = vec![new_device(&Token::random())];
        assert_eq!(refused(&Call::CreateAccount(thief)), Refusal::BadInvite);
    });
}

#[test]
fn an_epoch_changes_devices_and_keys_in_one_step() {
    each_server(|server| {
        let mut a = Client::new(server);
        let (b, c) = (a.add(), a.add());
        let mut ids = vec![a.id, b.id, c.id];
        ids.sort();
        assert_eq!(a.ask::<Vec<DeviceId>>(&Call::Devices).unwrap().value, ids);
        let good = a.raise(None, vec![c.id]);
        let with = |change: &dyn Fn(&mut RaiseEpoch)| {
            let mut raise = good.clone();
            change(&mut raise);
            Call::RaiseEpoch(raise)
        };
        let bundle = |id| (id, Bytes::default());
        let new = new_device(&Token::random());
        let refused = [
            (with(&|r| r.from = 2), Refusal::EpochChanged),
            (with(&|r| r.from = 4), Refusal::EpochChanged),
            (with(&|r| r.to = 3), Refusal::BadRequest),
            (with(&|r| r.remove.push(a.id)), Refusal::BadRequest),
            (with(&|r| drop(r.bundles.pop())), Refusal::DevicesChanged),
            (
                with(&|r| r.bundles.push(bundle(c.id))),
                Refusal::DevicesChanged,
            ),
            (
                with(&|r| r.bundles.push(r.bundles[0].clone())),
                Refusal::DevicesChanged,
            ),
            (
                with(&|r| r.bundles[0].1 = Bytes(vec![0; 1001])),
                Refusal::TooLarge,
            ),
            (
                with(&|r| {
                    r.add = Some(NewDevice {
                        id: b.id,
                        ..new.clone()
                    })
                }),
                Refusal::BadRequest,
            ),
            (
                with(&|r| {
                    r.add = Some(new.clone());
                    r.remove.push(new.id);
                }),
                Refusal::BadRequest,
            ),
            (
                with(&|r| {
                    r.add = Some(NewDevice {
                        token: c.token.hash(),
                        ..new.clone()
                    });
                }),
                Refusal::BadRequest,
            ),
            (
                with(&|r| {
                    r.add = Some(NewDevice {
                        token: b.token.hash(),
                        ..new.clone()
                    })
                }),
                Refusal::BadRequest,
            ),
        ];
        for (call, refusal) in refused {
            assert_eq!(a.ask::<()>(&call).unwrap_err(), refusal, "{call:?}");
        }
        assert_eq!(c.state().key_epoch, 3);

        let answer = a.ask::<()>(&with(&|_| {})).unwrap();
        assert_eq!(answer.key_epoch, 4);
        let gone = c.ask::<DeviceState>(&Call::DeviceState);
        assert_eq!(gone.unwrap_err(), Refusal::Unauthorized);
        let state = b.state();
        assert_eq!((state.key_epoch, state.value.bundle.key_epoch), (4, 4));
        assert_eq!(state.value.bundle.sealed.0, b"new keys");
        assert_eq!(
            a.write(vec![write(1, None)]).unwrap(),
            [WriteResult::OldEpoch]
        );
        // A second device that removes the same one comes too late.
        let late = b.ask::<()>(&with(&|_| {}));
        assert_eq!(late.unwrap_err(), Refusal::EpochChanged);

        for _ in 0..3 {
            a.add();
        }
        let sixth = Call::RaiseEpoch(a.raise(Some(new.clone()), Vec::new()));
        assert_eq!(a.ask::<()>(&sixth).unwrap_err(), Refusal::TooManyDevices);
        // One that takes the place of another fits.
        let instead = Call::RaiseEpoch(a.raise(Some(new.clone()), vec![b.id]));
        a.ask::<()>(&instead).unwrap();
    });
}

/// Else a user in a full account could not get back in without shutting another
/// device out. The words are no way to add devices without an end.
#[test]
fn the_words_have_room_in_a_full_account() {
    each_server(|server| {
        let a = Client::new(server);
        let token = Token::random();
        let words = NewDevice {
            recovery: true,
            ..new_device(&token)
        };
        let id = words.id;
        let add = |from: &Client, new| {
            let raise = from.raise(Some(new), Vec::new());
            from.ask::<()>(&Call::RaiseEpoch(raise)).map(|_| ())
        };
        add(&a, words).unwrap();
        for _ in 0..3 {
            a.add();
        }
        let new = || new_device(&Token::random());
        let words = Client {
            server,
            token,
            id,
            last: None,
        };
        for _ in 0..5 {
            assert_eq!(add(&a, new()), Err(Refusal::TooManyDevices));
            add(&words, new()).unwrap();
        }
        assert_eq!(add(&words, new()), Err(Refusal::TooManyDevices));
        // New words make the account no larger.
        let raise = a.raise(Some(new()), vec![id]);
        a.ask::<()>(&Call::RaiseEpoch(raise)).unwrap();
    });
}

#[test]
fn a_pairing_goes_one_way_and_once() {
    each_server(|server| {
        let a = Client::new(server);
        let stranger = Client::new(server);
        let pairing: OpenedPairing = a.ask(&Call::OpenPairing).unwrap().value;
        let message = |text: &str| Bytes(text.as_bytes().to_vec());
        let open = |call: &Call| match server.send(None, call) {
            Ok(answer) => Ok(serde_json::from_slice::<serde_json::Value>(&answer).unwrap()),
            Err(CallError::Refused(refusal)) => Err(refusal),
            Err(error) => panic!("{error}"),
        };
        let read = || {
            let answer = server.send(None, &Call::ReadPairing(pairing.id)).unwrap();
            serde_json::from_slice::<Answer<PairingState>>(&answer)
                .unwrap()
                .value
        };
        assert_eq!(read(), PairingState::default());
        assert_eq!(
            open(&Call::ReadPairing(PairingId::random())),
            Err(Refusal::PairingClosed)
        );

        let large = Bytes(vec![0; 1001]);
        let refused = open(&Call::JoinPairing(pairing.id, large.clone()));
        assert_eq!(refused, Err(Refusal::TooLarge));
        let refused = a.ask::<()>(&Call::AnswerPairing(pairing.id, large));
        assert_eq!(refused.unwrap_err(), Refusal::TooLarge);

        let answer = Call::AnswerPairing(pairing.id, message("number"));
        assert_eq!(a.ask::<()>(&answer).unwrap_err(), Refusal::PairingClosed);
        open(&Call::JoinPairing(pairing.id, message("phone"))).unwrap();
        open(&Call::JoinPairing(pairing.id, message("phone"))).unwrap();
        let second = open(&Call::JoinPairing(pairing.id, message("thief")));
        assert_eq!(second, Err(Refusal::PairingClosed));
        assert_eq!(read().join, Some(message("phone")));

        let finish = || {
            let new = new_device(&Token::random());
            Call::FinishPairing(
                pairing.id,
                FinishPairing {
                    raise: a.raise(Some(new), Vec::new()),
                    message: message("keys"),
                },
            )
        };
        let early = a.ask::<()>(&finish());
        assert_eq!(early.unwrap_err(), Refusal::PairingClosed);
        let foreign = stranger.ask::<()>(&answer);
        assert_eq!(foreign.unwrap_err(), Refusal::PairingClosed);
        a.ask::<()>(&answer).unwrap();
        let call = finish();
        let foreign = stranger.ask::<()>(&call);
        assert_eq!(foreign.unwrap_err(), Refusal::PairingClosed);
        // A change of devices that comes first leaves the pairing open.
        a.add();
        assert_eq!(a.ask::<()>(&call).unwrap_err(), Refusal::EpochChanged);
        assert_eq!(read().finish, None);
        assert_eq!(a.ask::<()>(&finish()).unwrap().key_epoch, 3);
        let again = a.ask::<()>(&finish());
        assert_eq!(again.unwrap_err(), Refusal::PairingClosed);
        assert_eq!(read().finish, Some(message("keys")));
        assert_eq!(
            a.ask::<Vec<DeviceId>>(&Call::Devices).unwrap().value.len(),
            3
        );

        // Now it has no time limit any more.
        server.expire_pairings();
        assert_eq!(read().finish, Some(message("keys")));
        open(&Call::JoinPairing(pairing.id, message("phone"))).unwrap();
    });
}

/// The answer with the keys can be lost, and the new device can come back a week later.
#[test]
fn a_finished_pairing_waits_until_the_new_device_signs_in() {
    each_server(|server| {
        let a = Client::new(server);
        // Its first request ends it, also one that only reads or is refused.
        let reads = Call::Changes {
            after: 0,
            bytes: u64::MAX,
        };
        let refused = Call::AnswerPairing(PairingId::random(), Bytes(vec![1]));
        for call in [reads, refused] {
            let (pairing, new) = a.pair();
            server.expire_pairings();
            a.state();
            assert!(is_open(server, pairing));
            let _ = server.send(Some(&new.token), &call);
            assert!(!is_open(server, pairing));
            a.remove(new.id);
        }

        // So does the removal of the device, and not the one of another.
        let ((first, b), (second, _), other) = (a.pair(), a.pair(), a.add());
        for gone in [other.id, b.id] {
            assert!(is_open(server, first));
            a.remove(gone);
        }
        assert!(!is_open(server, first) && is_open(server, second));

        // One without a yes ends in time.
        let unfinished: OpenedPairing = a.ask(&Call::OpenPairing).unwrap().value;
        assert!(is_open(server, unfinished.id));
        server.expire_pairings();
        assert!(!is_open(server, unfinished.id) && is_open(server, second));
        a.ask::<()>(&Call::DeleteAccount).unwrap();
        assert!(!is_open(server, second));
    });
}

/// An app chooses the ids of its devices, and can choose one that is there.
#[test]
fn a_device_ends_no_pairing_of_another_account() {
    each_server(|server| {
        let (a, other) = (Client::new(server), Client::new(server));
        let (pairing, b) = a.pair();
        let token = Token::random();
        let same = NewDevice {
            id: b.id,
            ..new_device(&token)
        };
        let raise = other.raise(Some(same), Vec::new());
        other.ask::<()>(&Call::RaiseEpoch(raise)).unwrap();
        server.send(Some(&token), &Call::DeviceState).unwrap();
        assert!(is_open(server, pairing));
        a.remove(b.id);
        assert!(!is_open(server, pairing));
    });
}

#[test]
fn a_restore_brings_a_pairing_back_only_for_a_device_that_is_in() {
    each_server(|server| {
        let a = Client::new(server);
        let ((first, b), (second, c)) = (a.pair(), a.pair());
        let put_back = server.back_up();
        b.state();
        a.remove(c.id);
        assert!(!is_open(server, first) && !is_open(server, second));
        put_back();
        assert!(is_open(server, first) && !is_open(server, second));
        b.state();
        assert!(!is_open(server, first));
    });
}

/// Or an account could open pairings until the disk is full.
#[test]
fn an_account_has_one_unfinished_pairing() {
    each_server(|server| {
        let (a, other) = (Client::new(server), Client::new(server));
        let b = a.add();
        let start = |by: &Client| {
            let pairing: OpenedPairing = by.ask(&Call::OpenPairing).unwrap().value;
            pairing.id
        };
        let is_open = |pairing| is_open(server, pairing);
        let (first, foreign) = (start(&a), start(&other));
        let second = start(&b);
        assert!(!is_open(first) && is_open(second) && is_open(foreign));
        // The new device can still ask for the end of one that is finished.
        let message = Bytes(vec![1; 9]);
        let join = Call::JoinPairing(second, message.clone());
        server.send(None, &join).unwrap();
        let answer = Call::AnswerPairing(second, message.clone());
        a.ask::<()>(&answer).unwrap();
        let raise = a.raise(Some(new_device(&Token::random())), Vec::new());
        let finish = Call::FinishPairing(second, FinishPairing { raise, message });
        a.ask::<()>(&finish).unwrap();
        assert!(is_open(start(&a)) && is_open(second));
    });
}

/// `docs/server.md` tells an app how large an answer can be.
#[test]
fn a_finished_pairing_fits_in_an_answer_for_two_records() {
    each_server(|server| {
        let a = Client::new(server);
        let pairing: OpenedPairing = a.ask(&Call::OpenPairing).unwrap().value;
        let largest = Bytes(vec![255; 1000]);
        let join = Call::JoinPairing(pairing.id, largest.clone());
        server.send(None, &join).unwrap();
        let answer = Call::AnswerPairing(pairing.id, Bytes(vec![255; 64]));
        a.ask::<()>(&answer).unwrap();
        let mut raise = a.raise(Some(new_device(&Token::random())), Vec::new());
        for (_, bundle) in &mut raise.bundles {
            *bundle = largest.clone();
        }
        let message = largest.clone();
        let finish = Call::FinishPairing(pairing.id, FinishPairing { raise, message });
        a.ask::<()>(&finish).unwrap();

        let answer = server.send(None, &Call::ReadPairing(pairing.id)).unwrap();
        assert!(answer.len() > 2 * 1000 * 4 / 3);
        assert!(answer.len() <= 2 * 1000 * 4 / 3 + 300, "{}", answer.len());
        let state = Call::DeviceState;
        let answer = server.send(Some(&a.token), &state).unwrap();
        assert!(answer.len() <= 1000 * 4 / 3 + 500, "{}", answer.len());
    });
}

/// Not the recovery words, which are no device, and not another user's devices.
#[test]
fn a_device_hears_which_devices_of_the_account_have_synced() {
    each_server(|server| {
        let a = Client::new(server);
        let b = a.add();
        a.add();
        let token = Token::random();
        let words = NewDevice {
            recovery: true,
            ..new_device(&token)
        };
        let words_id = words.id;
        let raise = a.raise(Some(words), Vec::new());
        a.ask::<()>(&Call::RaiseEpoch(raise)).unwrap();
        let synced = |client: &Client| -> Vec<DeviceId> {
            let days = client.state().value.last_synced;
            client.changes(0);
            days.into_keys().collect()
        };
        assert_eq!(synced(&a), []);
        assert_eq!(synced(&a), [a.id]);
        let mut both = [a.id, b.id];
        both.sort();
        assert_eq!(synced(&b), [a.id]);
        assert_eq!(synced(&b), both);
        let words = Client {
            server,
            token,
            id: words_id,
            last: None,
        };
        assert_eq!(synced(&words), both);
        let other = Client::with(server, AccountId::random()).unwrap();
        assert_eq!(synced(&other), []);
        assert_eq!(synced(&other), [other.id]);
        assert_eq!(synced(&a), both);
    });
}

#[test]
fn a_user_never_reaches_another_users_data() {
    each_server(|server| {
        let mut a = Client::new(server);
        let account = AccountId::random();
        let mut b = Client::with(server, account).unwrap();
        let first = write(1, None);
        let results = a.write(vec![first.clone()]).unwrap();
        let version = accepted(&results[0], &first);
        assert_eq!(b.changes(0).rows, []);
        assert_eq!(b.changes(0).sum, RowsSum::default());

        // The same ids name another row in another account.
        let mut attack = write(1, version);
        attack.deleted = true;
        assert_eq!(
            b.write(vec![attack]).unwrap(),
            [WriteResult::Stale { current: None }]
        );
        b.write(vec![write(1, None)]).unwrap();
        assert_eq!(a.changes(0).rows[0].write_id, first.write_id);

        let raise = |remove: Vec<DeviceId>, stay: Vec<DeviceId>| {
            let keys = |id| (id, Bytes(b"stolen".to_vec()));
            Call::RaiseEpoch(RaiseEpoch {
                from: 1,
                to: 2,
                add: None,
                remove,
                bundles: stay.into_iter().map(keys).collect(),
            })
        };
        let refused = b.ask::<()>(&raise(vec![], vec![a.id, b.id]));
        assert_eq!(refused.unwrap_err(), Refusal::DevicesChanged);
        // Naming a foreign device removes nothing.
        b.ask::<()>(&raise(vec![a.id], vec![b.id])).unwrap();
        assert_eq!(a.state().key_epoch, 1);
        assert_eq!(a.state().value.bundle.sealed.0, b"keys");
        assert_eq!(
            a.ask::<Vec<DeviceId>>(&Call::Devices).unwrap().value,
            [a.id]
        );

        b.ask::<()>(&Call::DeleteAccount).unwrap();
        let gone = b.ask::<DeviceState>(&Call::DeviceState);
        assert_eq!(gone.unwrap_err(), Refusal::Unauthorized);
        let again = Client::with(server, account);
        let refused = |error| matches!(error, CallError::Refused(Refusal::BadInvite));
        assert!(again.is_err_and(refused));
        assert_eq!(a.changes(0).rows.len(), 1);
        for call in [Call::DeviceState, Call::Devices, Call::DeleteAccount] {
            let answer = server.send(None, &call);
            assert!(matches!(
                answer,
                Err(CallError::Refused(Refusal::Unauthorized))
            ));
        }
    });
}

#[test]
fn a_file_is_there_when_all_its_parts_are() {
    each_server_with_files(|server| {
        let mut a = Client::new(server);
        let (file, size) = (FileId::random(), Padded(4096));
        let call = |a: &Client<'_>, call| a.ask::<serde_json::Value>(&Call::File(call));
        let reserve = |a: &Client<'_>, size| {
            let missing = call(a, FileCall::Reserve { file, size });
            missing.map(|answer| serde_json::from_value::<Vec<u32>>(answer.value).unwrap())
        };
        let links = |a: &Client<'_>, asked| {
            let links = call(a, asked);
            links.map(|answer| serde_json::from_value::<Vec<String>>(answer.value).unwrap())
        };
        let part = [7; 4112];
        let upload = |bytes: &[u8]| FileCall::Upload {
            file,
            parts: vec![(0, PartHash::of(bytes))],
        };
        let download = || FileCall::Download {
            file,
            parts: vec![0],
        };
        let finish = |a: &Client<'_>| call(a, FileCall::Finish { file }).map(drop);
        let no_file = Err(Refusal::NoFile);
        assert_eq!(links(&a, upload(&part)), no_file);
        assert_eq!(finish(&a), Err(Refusal::NoFile));
        assert_eq!(reserve(&a, Padded(1 << 40)), Err(Refusal::TooLarge));
        assert_eq!(reserve(&a, Padded(4097)), Err(Refusal::BadRequest));
        assert_eq!(reserve(&a, size), Ok(vec![0]));
        assert_eq!(reserve(&a, Padded(8192)), Err(Refusal::BadRequest));
        assert_eq!(finish(&a), Err(Refusal::Unfinished));
        assert_eq!(links(&a, download()), no_file);

        let short = links(&a, upload(&part[..9])).unwrap();
        assert!(!server.put(&short[0], &part[..9]));
        let link = links(&a, upload(&part)).unwrap();
        assert!(!server.put(&link[0], &[8; 4112]));
        assert!(server.put(&link[0], &part));
        assert_eq!(reserve(&a, size), Ok(vec![]));
        let names = Write {
            file_id: Some(file),
            ..write(1, None)
        };
        assert_eq!(a.write(vec![names.clone()]).unwrap(), [WriteResult::NoFile]);
        assert_eq!(finish(&a), Ok(()));
        assert_eq!(finish(&a), Ok(()));
        assert_eq!(links(&a, upload(&part)), Ok(vec![]));
        assert_eq!(server.get(&links(&a, download()).unwrap()[0]), part);
        assert!(accepted(&a.write(vec![names.clone()]).unwrap()[0], &names).is_some());

        let mut b = Client::new(server);
        assert_eq!(links(&b, download()), no_file);
        assert_eq!(b.write(vec![names]).unwrap(), [WriteResult::NoFile]);
        assert_eq!(reserve(&b, size), Ok(vec![0]));
    });
}

/// The numbers of the rows in each page, with a minus for one that was left out.
fn pages(client: &Client, bytes: u64) -> Vec<Vec<i64>> {
    let (mut pages, mut after) = (Vec::new(), 0);
    loop {
        let page = client.page(after, bytes);
        assert!(!page.rows.is_empty());
        let rows = page.rows.iter().map(|row| {
            assert!(row.left_out.is_none() || row.ciphertext.0.is_empty());
            let seq = i64::try_from(row.seq).unwrap();
            if row.left_out.is_some() { -seq } else { seq }
        });
        pages.push(rows.collect());
        after = page.next;
        if !page.more {
            return pages;
        }
    }
}

/// The device says how much it takes, and gets every row once.
#[test]
fn a_page_fits_what_the_device_takes() {
    each_server(|server| {
        let mut a = Client::new(server);
        a.write_sizes(&[100, 200, 10, 300, 100]);
        for bytes in [620, 700, 1000, 5000] {
            let (mut seen, mut after, mut more) = (Vec::new(), 0, true);
            while more {
                let call = Call::Changes { after, bytes };
                let answer = server.send(Some(&a.token), &call).unwrap();
                assert!(answer.len() as u64 <= bytes.div_ceil(3) * 4 + 300);
                let page = a.page(after, bytes);
                seen.extend(page.rows.iter().map(|row| row.seq));
                (after, more) = (page.next, page.more);
            }
            assert_eq!(seen, [1, 2, 3, 4, 5], "{bytes}");
        }
        // Exactly the first two, and one byte less.
        assert_eq!(pages(&a, 300 + 2 * ROW)[0], [1, 2]);
        assert_eq!(pages(&a, 299 + 2 * ROW)[0], [1]);
    });
}

#[test]
fn a_row_above_that_comes_without_its_content() {
    each_server(|server| {
        let mut a = Client::new(server);
        a.write_sizes(&[100, 500, 100]);
        let whole = a.changes(0).rows.remove(1);
        assert_eq!(whole.left_out, None);
        assert_eq!(pages(&a, 500 + ROW), [vec![1], vec![2], vec![3]]);
        assert_eq!(pages(&a, 499 + ROW), [vec![1, -2], vec![3]]);
        let row = a.page(1, 499 + ROW).rows.remove(0);
        let hash = RowHash::of(whole.key_epoch, &whole.ciphertext);
        assert_eq!(row.left_out, Some(hash));
        assert_eq!(
            (row.seq, row.write_id, row.key_epoch, row.generation),
            (whole.seq, whole.write_id, whole.key_epoch, whole.generation)
        );
    });
}

/// Also for a device that takes nothing at all, so none is ever stuck.
#[test]
fn a_page_of_rows_that_were_left_out_fits() {
    each_server(|server| {
        let mut a = Client::new(server);
        a.write_sizes(&[400, 400, 400]);
        assert_eq!(pages(&a, 2 * ROW), [vec![-1, -2], vec![-3]]);
        assert_eq!(pages(&a, 0), [vec![-1], vec![-2], vec![-3]]);
    });
}

/// The server reads a row for its hash. So a small answer is no cheap way to make it
/// read much.
#[test]
fn a_page_reads_only_so_much() {
    let change = |config: &mut Config| config.page_bytes = 2 * (400 + 320);
    each_server_with(change, |server| {
        let mut a = Client::new(server);
        a.write_sizes(&[400, 400, 400]);
        assert_eq!(pages(&a, 700), [vec![-1, -2], vec![-3]]);
        assert_eq!(pages(&a, u64::MAX), [vec![1, 2], vec![3]]);
    });
}

#[test]
fn the_first_row_comes_also_above_the_page_of_the_server() {
    let change = |config: &mut Config| config.page_bytes = 500;
    each_server_with(change, |server| {
        let mut a = Client::new(server);
        a.write_sizes(&[900, 10]);
        assert_eq!(pages(&a, u64::MAX), [vec![1], vec![2]]);
    });
}
