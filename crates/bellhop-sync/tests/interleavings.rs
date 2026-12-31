//! Devices that edit, crash, lose replies, join and leave in random order.
//!
//! `BELLHOP_SEEDS=5000` runs more seeds, and `BELLHOP_SEED=17` one of them.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use bellhop_protocol::bundle::KeyError;
use bellhop_protocol::envelope::{Body, Payload, Place};
use bellhop_protocol::history::{History, Relation};
use bellhop_protocol::ids::{Author, RecordId, WriteId};
use bellhop_protocol::wire::{Call, Refusal};
use bellhop_sync::internal::{CallError, Cause};
use bellhop_sync::{CancelToken, Direction, RecoveryWords, WrittenWords};
use common::{Device, Fault, Rng, Why, World, answers, state_file, text, words};

const STEPS: usize = 60;

struct Run {
    rng: Rng,
    world: World,
    devices: Vec<Device>,
    /// Each with the newest epoch at that time.
    backups: Vec<(u32, bellhop_sync::testing::Database)>,
    /// The words that users wrote, and those that a user saw and removed.
    typed: BTreeSet<String>,
    removed: BTreeSet<String>,
    names: BTreeSet<String>,
    /// The device and the name of each record that a user wrote.
    edited: BTreeSet<String>,
    /// Somebody restored the server without the command that has to follow.
    forgotten: bool,
    /// Backups that are not from the server's own past, because somebody has
    /// restored an older one since.
    other_times: BTreeSet<usize>,
    /// Somebody then restored one of those, or a backup with an older key while a
    /// device had a newer version of a record waiting. Such a backup can have rows
    /// that a device sees for the first time, and refuses: G1 in the threat model.
    may_refuse: bool,
    refused: bool,
    /// All new recovery words that a user wrote down.
    papers: Vec<RecoveryWords>,
    /// Somebody has the keys and works together with the server.
    thief: bool,
    /// What each version of a record had seen that a device sent.
    sent: BTreeMap<(String, RecordId), BTreeMap<WriteId, History>>,
    story: Vec<String>,
}

impl Run {
    fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let world = World::seeded(&mut rng);
        let devices = ["a", "b", "c"][..2 + rng.below(2)]
            .iter()
            .map(|name| world.device(name))
            .collect();
        Self {
            rng,
            world,
            devices,
            backups: Vec::new(),
            typed: BTreeSet::new(),
            removed: BTreeSet::new(),
            names: BTreeSet::new(),
            edited: BTreeSet::new(),
            forgotten: false,
            other_times: BTreeSet::new(),
            may_refuse: false,
            refused: false,
            papers: Vec::new(),
            thief: seed % 4 == 3,
            sent: BTreeMap::new(),
            story: Vec::new(),
        }
    }

    fn tell(&mut self, device: usize, what: impl std::fmt::Display) {
        self.story
            .push(format!("{} {what}", self.devices[device].name));
    }

    /// A device has seen all that it sent before, with or without an answer. So
    /// a server cannot use one of its versions against a later one.
    fn check_sent(&mut self, at: usize) {
        let device = &self.devices[at];
        let calls = std::mem::take(&mut *device.link.sent.lock().unwrap());
        for call in calls {
            let Call::Write(batch) = call else { continue };
            for write in batch.writes {
                let place = Place {
                    collection: write.collection,
                    record: write.record,
                    write_id: write.write_id,
                    key_epoch: write.key_epoch,
                    deleted: write.deleted,
                    file_id: write.file_id,
                };
                let payload = Payload::open(&device.keys(), &place, &write.ciphertext).unwrap();
                let of = (device.name.clone(), write.record);
                let sent = self.sent.entry(of).or_default();
                // A batch can go out twice, and a repair is no new version.
                if payload.repair || sent.contains_key(&write.write_id) {
                    continue;
                }
                for other in sent.values() {
                    let relation = History::relation(other, &payload.history);
                    assert_eq!(relation, Relation::Newer, "a device forgot what it sent");
                }
                sent.insert(write.write_id, payload.history);
            }
        }
    }

    /// The device loses its state file, and with it all that it knows.
    fn starts_again(&mut self, at: usize) {
        self.check_sent(at);
        let name = &self.devices[at].name;
        self.sent.retain(|(device, _), _| device != name);
    }

    fn edit(&mut self, at: usize) {
        let notes = self.devices[at].notes.all();
        let existing: Vec<_> = notes.keys().cloned().collect();
        let name = if self.rng.chance(70) && !existing.is_empty() {
            self.rng.pick(&existing).unwrap()
        } else {
            // Few names, so that two devices also create the same record.
            let kind = if self.rng.chance(30) { "whole" } else { "n" };
            format!("{kind}{}", self.rng.below(4))
        };
        let mut content = notes.get(&name).map(|c| words(c)).unwrap_or_default();
        if self.rng.chance(30)
            && let Some(word) = self.rng.pick(&content.iter().cloned().collect::<Vec<_>>())
        {
            content.remove(&word);
            self.removed.insert(word);
        }
        let word = format!("w{}", self.typed.len());
        content.insert(word.clone());
        self.typed.insert(word);
        self.names.insert(name.clone());
        self.edited.insert(name.clone());
        let content = String::from_utf8(text(&content)).unwrap();
        self.devices[at].notes.put(&name, &content);
        self.tell(at, format_args!("writes {name}: {content}"));
    }

    fn delete(&mut self, at: usize) {
        let names: Vec<_> = self.devices[at].notes.all().into_keys().collect();
        if let Some(name) = self.rng.pick(&names) {
            let content = self.devices[at].notes.delete(&name).unwrap();
            self.removed.extend(words(&content));
            self.tell(at, format_args!("deletes {name}"));
        }
    }

    fn sync(&mut self, at: usize) {
        let mut faults = Vec::new();
        if self.rng.chance(50) {
            for _ in 0..8 {
                faults.push(match self.rng.below(12) {
                    0 => Fault::LostRequest,
                    1 => Fault::LostReply,
                    2 => Fault::Twice,
                    3 => Fault::Late,
                    _ => Fault::None,
                });
            }
        }
        let cancel = if self.rng.chance(40) {
            CancelToken::after(i64::try_from(self.rng.below(25)).unwrap())
        } else {
            CancelToken::new()
        };
        let edit = self.rng.chance(20).then(|| {
            let name = format!("n{}", self.rng.below(4));
            (name, format!("w{}", self.typed.len()))
        });
        let device = &mut self.devices[at];
        device
            .notes
            .edit_before_apply
            .lock()
            .unwrap()
            .clone_from(&edit);
        *device.link.faults.lock().unwrap() = faults.iter().copied().collect();
        let result = device.try_sync(&cancel);
        device.link.faults.lock().unwrap().clear();
        let unused = device.notes.edit_before_apply.lock().unwrap().take();
        if matches!(result, Err(Cause::Cancelled)) {
            device.restart();
        }
        if let (Some((name, word)), None) = (edit, unused) {
            self.tell(
                at,
                format_args!("adds {word} to {name} during the next sync"),
            );
            self.typed.insert(word);
            self.names.insert(name);
        }
        self.tell(at, format_args!("syncs with {faults:?}: {result:?}"));
        match result {
            Ok(report) => {
                // Without the command, the server's old rows look like a lie.
                assert!(report.refused_versions == 0 || self.forgotten || self.may_refuse);
                self.refused |= report.refused_versions > 0 && self.may_refuse;
                assert!(report.failed.is_empty(), "{:?}", report.failed);
            }
            // Another device has to sync first.
            Err(Cause::Cancelled | Cause::Behind | Cause::Call(CallError::Network(_))) => {}
            Err(error) if Self::is_out(&error) => self.join(at),
            Err(error) => panic!("{error}"),
        }
    }

    /// Lets a device in again, or a new one, with the notes that it has. The
    /// code comes from another device, or the words help.
    fn join(&mut self, at: usize) {
        self.starts_again(at);
        self.devices[at].leave();
        for _ in 0..2 {
            let other = self.rng.below(self.devices.len());
            let device = self.devices.remove(at);
            let with = self
                .devices
                .get(other)
                .filter(|other| other.bellhop.is_on());
            let result = with.map(|other| device.join(&other.bellhop));
            self.devices.insert(at, device);
            self.tell(at, format_args!("joins with {other}: {result:?}"));
            if let Some(Ok(())) = result {
                return;
            }
            self.devices[at].leave();
        }
        self.devices[at].recover(&self.world.words).unwrap();
        self.tell(at, "joins with the words");
    }

    /// A recovery that keeps no other device. Each of them is out, also with
    /// edits that it has not sent.
    fn recover_alone(&mut self, at: usize) {
        self.starts_again(at);
        self.devices[at].leave();
        let words = self.world.words.clone();
        let faults = [Fault::None, Fault::LostRequest, Fault::LostReply];
        let faults = (0..5).map(|_| self.rng.pick(&faults).unwrap()).collect();
        *self.devices[at].link.faults.lock().unwrap() = faults;
        for _ in 0..2 {
            let result = self.devices[at].recover_with(&words, &|_| Some(vec![]));
            self.devices[at].link.faults.lock().unwrap().clear();
            self.tell(at, format_args!("recovers alone: {result:?}"));
            if result.is_ok() {
                return;
            }
        }
        panic!("the words do not open the account");
    }

    /// The user tries again after an error, with the same words.
    fn replace_words(&mut self, at: usize) {
        let bellhop = &self.devices[at].bellhop;
        let mut shown = bellhop.prepare_recovery_words(&CancelToken::new()).why();
        if matches!(shown, Err(Cause::UnreadWords)) {
            let now = bellhop.recovery_words_status().unwrap();
            match now.written {
                Some(WrittenWords::DiscardAll) => bellhop.acknowledge_void_words(&now).unwrap(),
                _ => bellhop.acknowledge_recovery_words(&now).unwrap(),
            }
            shown = bellhop.prepare_recovery_words(&CancelToken::new()).why();
        }
        let new = match shown {
            Ok(new) => new,
            // An unsure paper asks the server, and a restore can have forgotten this device.
            Err(error) => return self.tell(at, format_args!("gets no words: {error}")),
        };
        self.papers.push(new.words().clone());
        let faults = [Fault::None, Fault::LostRequest, Fault::LostReply];
        let faults = (0..4).map(|_| self.rng.pick(&faults).unwrap()).collect();
        *self.devices[at].link.faults.lock().unwrap() = faults;
        for _ in 0..2 {
            let bellhop = &self.devices[at].bellhop;
            let result = bellhop.replace_recovery_words(&answers(&new), &CancelToken::new());
            self.devices[at].link.faults.lock().unwrap().clear();
            self.tell(at, format_args!("replaces the words: {result:?}"));
            if result.is_ok() {
                self.world.words = new.words().clone();
                return;
            }
        }
    }

    fn remove(&mut self, at: usize) {
        let mut others = self.devices[at].devices();
        others.retain(|other| !other.is_this_one && other.name != "owner");
        let Some(other) = self.rng.pick(&others) else {
            return;
        };
        // Sometimes two devices do it, and one of them has old news.
        let second = self.rng.below(self.devices.len());
        for at in [at, second] {
            let mut faults = vec![Fault::None; self.rng.below(4)];
            faults.push(match self.rng.below(6) {
                0 => Fault::LostRequest,
                1 => Fault::LostReply,
                2 => Fault::Twice,
                3 => Fault::Late,
                _ => Fault::None,
            });
            *self.devices[at].link.faults.lock().unwrap() = faults.iter().copied().collect();
            let result = self.devices[at]
                .bellhop
                .remove_device(other.id, &CancelToken::new());
            self.devices[at].link.faults.lock().unwrap().clear();
            let name = &other.name;
            self.tell(
                at,
                format_args!("removes {name} with {faults:?}: {result:?}"),
            );
            if self.rng.chance(60) {
                return;
            }
        }
    }

    /// Whether the device has to join again after this.
    fn is_out(error: &Cause) -> bool {
        matches!(
            error,
            Cause::Call(CallError::Refused(Refusal::Unauthorized))
                | Cause::Keys(KeyError::Untrusted)
        )
    }

    fn step(&mut self) {
        let at = self.rng.below(self.devices.len());
        match self.rng.below(100) {
            0..2 if self.thief => self.boast(),
            0..33 => self.edit(at),
            33..39 => self.delete(at),
            39..76 => self.sync(at),
            76..77 => self.replace_words(at),
            77..80 => self.remove(at),
            80..82 if self.devices.len() < 5 => {
                let name = ["d", "e", "f"][self.devices.len() - 2];
                let device = self.world.stranger(name, "notes", Direction::Both);
                self.devices.push(device);
                self.join(self.devices.len() - 1);
            }
            80..82 => self.recover_alone(at),
            82..86 => {
                self.starts_again(at);
                self.devices[at].lose_state();
                self.tell(at, "loses its state file");
            }
            86..91 => {
                self.devices[at].link.deliver_late();
                self.tell(at, "has its late requests delivered");
            }
            91..96 => {
                self.backups
                    .push((self.newest_epoch(), self.world.server.backup()));
                self.tell(at, "sees a backup being made");
            }
            _ => {
                let which: Vec<_> = (0..self.backups.len()).collect();
                if let Some(which) = self.rng.pick(&which) {
                    let (epoch, backup) = self.backups[which].clone();
                    let waits = self.devices.iter().any(Self::has_rows_waiting);
                    self.may_refuse |=
                        self.other_times.contains(&which) || waits && epoch < self.newest_epoch();
                    self.other_times.extend(which + 1..self.backups.len());
                    // Without the command, a change of the devices could give
                    // a second key the number of one that is in use. See G9 in
                    // the threat model.
                    if epoch == self.newest_epoch() && self.rng.chance(70) {
                        self.world.server.restore_and_forget_the_command(backup);
                        self.forgotten = true;
                        self.tell(at, "sees the server restored without the command");
                    } else {
                        self.world.server.restore(backup);
                        self.tell(at, "sees the server restored");
                    }
                }
            }
        }
    }

    fn has_rows_waiting(device: &Device) -> bool {
        let state = rusqlite::Connection::open(state_file(&device.config)).unwrap();
        let waits = "SELECT EXISTS (SELECT * FROM incoming)";
        // A device that is out has no tables.
        state
            .query_row(waits, [], |row| row.get(0))
            .unwrap_or(false)
    }

    /// A removed device and the server write a version that claims to have seen
    /// more of every author than there is. With that they can take away what is
    /// there (G1 in the threat model), but no edit of a device that has seen it.
    fn boast(&mut self) {
        let account = self.world.keys.account;
        let row = self.rng.pick(&self.world.server.rows(account));
        let mut in_account = self.devices.iter().filter(|d| d.bellhop.is_on());
        let Some((keys, row, mut payload)) = row.and_then(|row| {
            in_account.find_map(|device| {
                let keys = device.keys();
                let payload = Payload::open(&keys, &Place::from(&row), &row.ciphertext).ok()?;
                Some((keys, row.clone(), payload))
            })
        }) else {
            return;
        };
        for (_, revision) in &mut payload.history.0 {
            *revision = u64::MAX;
        }
        payload.history.0.push((Author::random(), 1));
        payload.repair = false;
        self.world.server.tamper(account, |rows| {
            let newest = rows.iter().map(|row| row.seq).max().unwrap();
            let at = rows.iter_mut().find(|other| other.write_id == row.write_id);
            let at = at.unwrap();
            (at.seq, at.write_id) = (newest + 1, WriteId::random());
            at.ciphertext = payload.seal(&keys, &Place::from(&*at), 64).unwrap();
        });
        let mut lost = vec![];
        if let Body::Content(content) = &payload.body {
            lost.extend(words(content));
        }
        for device in &self.devices {
            let notes = device.notes.all();
            lost.extend(
                notes
                    .get(&payload.name)
                    .into_iter()
                    .flat_map(|note| words(note)),
            );
        }
        self.removed.extend(lost);
        self.story
            .push(format!("a thief boasts in {}", payload.name));
        self.let_all_in();
    }

    /// The server knows it first: the answer to a change can get lost.
    fn newest_epoch(&self) -> u32 {
        self.world.server.key_epoch(self.world.keys.account)
    }

    /// Syncs until every device has the newest keys.
    fn let_all_in(&mut self) {
        for round in 0..6 {
            let mut all = true;
            for at in 0..self.devices.len() {
                let result = self.devices[at].try_sync(&CancelToken::new());
                self.tell(at, format_args!("gets the newest keys: {result:?}"));
                match result {
                    Ok(_) => continue,
                    Err(Cause::Behind) if round < 2 => {}
                    // The devices that knew the newest keys are all gone.
                    Err(Cause::Behind) => self.join(at),
                    Err(error) if Self::is_out(&error) => self.join(at),
                    Err(error) => panic!("{error}"),
                }
                all = false;
            }
            if all {
                return;
            }
        }
        panic!("the devices never have the same keys");
    }

    /// A new device takes what the others refuse, and hands it on.
    fn let_a_third_one_in(&mut self) {
        let new = self.world.stranger("late", "notes", Direction::Both);
        self.devices.push(new);
        self.join(self.devices.len() - 1);
    }

    /// Syncs until nothing changes any more. Returns whether a device still refuses
    /// a row.
    fn agree(&mut self) -> bool {
        self.let_all_in();
        let mut refuses = false;
        for round in 0..4 {
            refuses = false;
            for at in 0..self.devices.len() {
                let report = self.devices[at].try_sync(&CancelToken::new());
                self.tell(at, format_args!("ends with {report:?}"));
                let report = report.unwrap();
                assert!(!report.unfinished, "the devices never agree");
                assert!(round < 3 || report.uploaded == 0, "the devices never agree");
                refuses |= report.refused_versions > 0;
            }
        }
        refuses
    }

    fn finish(&mut self) {
        if self.refused {
            self.let_a_third_one_in();
        }
        // A late request can bring the first such row after the last step.
        if self.agree() && self.may_refuse && !self.refused {
            self.let_a_third_one_in();
            self.agree();
        }
        (0..self.devices.len()).for_each(|at| self.check_sent(at));
        for (at, device) in self.devices.iter().enumerate() {
            let words = device.bellhop.recovery_words_status().unwrap();
            if words.written == Some(WrittenWords::KeepNewest) {
                let mut papers = self.papers.iter();
                let paper = papers.find(|paper| common::id(paper) == words.id());
                let name = format!("looker {at}");
                let looker = self.world.stranger(&name, "notes", Direction::Both);
                assert!(
                    looker.look(paper.unwrap()).is_ok(),
                    "not the paper that counts"
                );
            }
        }
        let end = self.devices[0].notes.all();
        for device in &self.devices[1..] {
            assert_eq!(end, device.notes.all(), "the devices differ");
        }

        let kept: BTreeSet<String> = end.values().flat_map(|content| words(content)).collect();
        let lost: Vec<_> = self
            .typed
            .iter()
            .filter(|word| !kept.contains(*word) && !self.removed.contains(*word))
            .collect();
        // The others put their own version in the place of a refused one. When
        // the device that wrote it is gone, nobody has it any more.
        assert!(lost.is_empty() || self.refused, "lost edits: {lost:?}");
        let typed = kept.iter().all(|word| self.typed.contains(word));
        assert!(typed, "words that nobody wrote");

        // A conflict makes one copy on a device, also after a crash and after a
        // restore. One that joins again is a new device. The name can be taken by
        // one that the user has edited.
        let mut copies: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for (at, device) in self.devices.iter().enumerate() {
            let written = device.notes.written.lock().unwrap();
            for proposal in device.notes.proposals.lock().unwrap().iter() {
                self.names.insert(proposal.copy.clone());
                if let Some(content) = written.get(&proposal.copy)
                    && !self.edited.contains(&proposal.copy)
                {
                    assert_eq!(content, &proposal.content, "not the other side");
                    let device = (at, proposal.joined);
                    let conflict = (device, proposal.record.clone(), proposal.remote);
                    let names = copies.entry(conflict).or_default();
                    names.insert(proposal.copy.clone());
                }
            }
        }
        for (conflict, copies) in copies {
            assert!(copies.len() == 1, "{conflict:?} made {copies:?}");
        }
        for name in end.keys() {
            assert!(self.names.contains(name), "nobody made {name}");
        }

        let newest = self.devices[0].keys();
        for device in &self.devices[1..] {
            assert_eq!(device.keys().epoch(), newest.epoch());
        }
        let epoch = |key: u32| newest.account_keys[&key].clone();
        for row in self.world.server.rows(self.world.keys.account) {
            let key = epoch(row.key_epoch);
            assert_eq!(key, epoch(newest.epoch()), "a row has an old key");
        }

        let empty = self.world.stranger("new", "notes", Direction::Both);
        empty.recover(&self.world.words).unwrap();
        empty.sync();
        assert_eq!(end, empty.notes.all(), "a new device differs");
    }
}

fn run(seed: u64) {
    let mut run = Run::new(seed);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..STEPS {
            run.step();
            (0..run.devices.len()).for_each(|at| run.check_sent(at));
        }
        run.finish();
    }));
    if let Err(panic) = result {
        if std::env::var("BELLHOP_SEED").is_ok() {
            eprintln!("{}", run.story.join("\n"));
        }
        eprintln!("seed {seed} failed. Replay it with BELLHOP_SEED={seed}");
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn no_order_of_events_loses_an_edit() {
    let number = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|value| value.parse::<u64>().expect("a number"))
    };
    if let Some(seed) = number("BELLHOP_SEED") {
        return run(seed);
    }
    let first = number("BELLHOP_FIRST_SEED").unwrap_or(0);
    let end = first + number("BELLHOP_SEEDS").unwrap_or(300);
    let next = AtomicU64::new(first);
    // The runs wait for the disk most of the time.
    let threads = std::thread::available_parallelism().map_or(4, |n| 2 * n.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= end {
                        break;
                    }
                    run(seed);
                }
            });
        }
    });
}
