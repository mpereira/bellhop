//! Devices that edit, crash, retry and lose replies in random order.
//!
//! `BELLHOP_SEEDS=5000` runs more seeds, and `BELLHOP_SEED=17` one of them.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use bellhop_sync::{CallError, CancelToken, Error};
use common::{Device, Fault, Rng, World, text, words};

const STEPS: usize = 60;

struct Run {
    rng: Rng,
    world: World,
    devices: Vec<Device>,
    backups: Vec<bellhop_sync::testing::Database>,
    /// The words that users wrote, and those that a user saw and removed.
    typed: BTreeSet<String>,
    removed: BTreeSet<String>,
    names: BTreeSet<String>,
    /// The device and the name of each record that a user wrote.
    edited: BTreeSet<(String, String)>,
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
            story: Vec::new(),
        }
    }

    fn tell(&mut self, device: usize, what: impl std::fmt::Display) {
        self.story
            .push(format!("{} {what}", self.devices[device].name));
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
        let device = self.devices[at].name.clone();
        self.edited.insert((device, name.clone()));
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
            CancelToken::default()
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
        if matches!(result, Err(Error::Cancelled)) {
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
                assert_eq!(report.refused_rows, 0);
                assert!(report.failed.is_empty(), "{:?}", report.failed);
            }
            Err(Error::Cancelled | Error::Call(CallError::Network(_))) => {}
            Err(error) => panic!("{error}"),
        }
    }

    fn step(&mut self) {
        let at = self.rng.below(self.devices.len());
        match self.rng.below(100) {
            0..35 => self.edit(at),
            35..42 => self.delete(at),
            42..82 => self.sync(at),
            82..86 => {
                self.devices[at].lose_state();
                self.tell(at, "loses its state file");
            }
            86..91 => {
                self.devices[at].link.deliver_late();
                self.tell(at, "has its late requests delivered");
            }
            91..96 => {
                self.backups.push(self.world.server.backup());
                self.tell(at, "sees a backup being made");
            }
            _ => {
                if let Some(backup) = self.rng.pick(&self.backups) {
                    self.world.server.restore(backup);
                    self.tell(at, "sees the server restored");
                }
            }
        }
    }

    fn finish(&mut self) {
        for round in 0..4 {
            for at in 0..self.devices.len() {
                let report = self.devices[at].try_sync(&CancelToken::default());
                self.tell(at, format_args!("ends with {report:?}"));
                let report = report.unwrap();
                assert!(!report.unfinished, "the devices never agree");
                assert!(round < 3 || report.uploaded == 0, "the devices never agree");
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
        assert!(lost.is_empty(), "lost edits: {lost:?}");
        assert!(kept.is_subset(&self.typed), "words that nobody wrote");

        let mut copies: BTreeMap<_, BTreeSet<String>> = BTreeMap::new();
        for device in &self.devices {
            let written = device.notes.written.lock().unwrap();
            for proposal in device.notes.proposals.lock().unwrap().iter() {
                self.names.insert(proposal.copy.clone());
                // After a crash, a copy that the user has edited looks like a
                // record of their own, and the conflict gets another one.
                let edited = (device.name.clone(), proposal.copy.clone());
                if written.contains(&proposal.copy) && !self.edited.contains(&edited) {
                    let conflict = (
                        device.name.clone(),
                        proposal.state,
                        proposal.record.clone(),
                        proposal.remote,
                    );
                    copies
                        .entry(conflict)
                        .or_default()
                        .insert(proposal.copy.clone());
                }
            }
        }
        for (conflict, copies) in copies {
            assert_eq!(
                copies.len(),
                1,
                "one conflict made {copies:?}: {conflict:?}"
            );
        }
        for name in end.keys() {
            assert!(self.names.contains(name), "nobody made {name}");
        }

        let empty = self.world.device("new");
        empty.sync();
        assert_eq!(end, empty.notes.all(), "a new device differs");
    }
}

fn run(seed: u64) {
    let mut run = Run::new(seed);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..STEPS {
            run.step();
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
