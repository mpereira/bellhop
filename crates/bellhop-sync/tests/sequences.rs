//! Every short sequence of events, for one note at a time.
//!
//! An event is at most three things together: a restore, a change in the app of
//! one device, and a sync of that device. The sync completes, or it stops at
//! one of the places where that leaves another state. A sequence has at most
//! one that stops, or one device that loses its state file.
//!
//! What is left out, and why that is safe:
//!
//! - Two changes in one app without a sync between them, such as an edit and
//!   then a lost file. Bellhop looks at the app only during a sync, so it sees
//!   the last one alone. An edit that was never there during a sync is none
//!   that Bellhop can keep. After a sync that stopped, the next change is an
//!   event of its own.
//! - A change between other devices' events. It makes no difference before the
//!   device's own sync.
//! - A restore to the state that the server has.
//!
//! **Nothing is excused.** An edit is a text that a user wrote. It must be there
//! at the end, unless a user who had that very edit replaced or deleted it. The
//! devices must come to rest with the same, and a receiver must never go back.
//! What fails today is in `known_losses.txt`, a line for each sequence, with the
//! gap of `THREAT_MODEL.md` or the row of `FORMAT.md` that it belongs to. The
//! test fails when the list is another one, also when it is shorter.
//!
//! Many notes share one world, and each has other changes. This is sound only
//! while notes do not affect each other. They share the numbers of revisions
//! and batches, which only have to grow, and the sum of all rows, which only
//! makes a device list everything again. They also share the writes, so each
//! writing device edits a record of its own before each sync, and a write means
//! the same with one note as with many. A second test compares the two.
//!
//! | Variable | What it does |
//! | --- | --- |
//! | `BELLHOP_DEPTH` | The number of events |
//! | `BELLHOP_STOPS` | The number of events when a sync stops |
//! | `BELLHOP_SEQUENCE` | Runs one sequence alone, as the list has it |
//! | `BELLHOP_LOSSES` | Writes the whole list to this file |

mod common;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use bellhop_protocol::ids::{RecordId, WriteId};
use bellhop_protocol::keys::ContentHash;
use bellhop_sync::{CancelToken, Direction};
use common::{Device, Fault, Rng, World, state_file};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    Nothing,
    Put(&'static str),
    Delete,
    Lose,
}
use Change::{Delete, Lose, Nothing, Put};

/// How a sync ends. The app stops before the device applies what it got, before
/// it saves what it sends, or before its edits follow its repairs. Or it stops
/// after it wrote a record or a copy. Or the first or second write, or its
/// answer, is lost. None of this depends on what other notes do.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    Completes,
    LosesStateFirst,
    Stops(usize),
    Unsaid(bool),
    Write(usize, Fault),
}

const STOPS: [End; 10] = [
    End::LosesStateFirst,
    End::Stops(0),
    End::Stops(1),
    End::Stops(2),
    End::Unsaid(true),
    End::Unsaid(false),
    End::Write(0, Fault::LostRequest),
    End::Write(0, Fault::LostReply),
    End::Write(1, Fault::LostRequest),
    End::Write(1, Fault::LostReply),
];

#[derive(Clone, Copy, Debug)]
struct Event {
    /// The device that changes and syncs. When it only sends, the other one
    /// syncs after it.
    who: usize,
    /// The event before which the server goes back, and whether somebody runs
    /// the command.
    restore: Option<(usize, bool)>,
    end: End,
}

#[derive(Clone, Debug)]
struct Sequence {
    /// Whether the second device only receives.
    receives: bool,
    events: Vec<Event>,
    changes: Vec<Change>,
}

impl std::fmt::Display for Sequence {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            to,
            "{}",
            if self.receives {
                "b receives"
            } else {
                "both write"
            }
        )?;
        for (event, change) in std::iter::zip(&self.events, &self.changes) {
            match event.restore {
                Some((at, true)) => write!(to, ", restore to {at}")?,
                Some((at, false)) => write!(to, ", restore to {at} without the command")?,
                None => {}
            }
            write!(to, ", {} {change:?}", ["a", "b"][event.who])?;
            if event.end != End::Completes {
                write!(to, " {:?}", event.end)?;
            }
        }
        Ok(())
    }
}

/// No text has the words of another, or a lost one would seem to be there.
fn changes(receives: bool, who: usize) -> &'static [Change] {
    match (receives, who) {
        (false, 0) => &[Nothing, Put("one"), Put("a"), Delete, Lose],
        (false, _) => &[Nothing, Put("one"), Put("b"), Delete, Lose],
        (true, 0) => &[Nothing, Put("one"), Put("two"), Delete],
        (true, _) => &[Nothing, Put("own"), Lose],
    }
}

/// Every order of events. The first one is always of the first device.
fn orders(depth: usize, stops: bool) -> Vec<Vec<Event>> {
    let mut all = vec![Vec::new()];
    for at in 0..depth {
        let restores: Vec<_> = std::iter::once(None)
            .chain((0..at).flat_map(|to| [Some((to, true)), Some((to, false))]))
            .collect();
        let mut longer = Vec::new();
        for events in &all {
            for who in 0..2.min(at + 1) {
                for restore in &restores {
                    let mut events: Vec<Event> = events.clone();
                    let (restore, end) = (*restore, End::Completes);
                    events.push(Event { who, restore, end });
                    longer.push(events);
                }
            }
        }
        all = longer;
    }
    if !stops {
        return all;
    }
    let mut stopped = Vec::new();
    for events in all {
        for at in 0..depth {
            for end in STOPS {
                let mut events = events.clone();
                events[at].end = end;
                stopped.push(events);
            }
        }
    }
    stopped
}

fn combinations(receives: bool, events: &[Event]) -> Vec<Sequence> {
    let mut all = vec![Vec::new()];
    for event in events {
        let next = |before: &Vec<Change>| {
            let before = before.clone();
            changes(receives, event.who).iter().map(move |change| {
                let mut changes = before.clone();
                changes.push(*change);
                changes
            })
        };
        all = all.iter().flat_map(next).collect();
    }
    all.into_iter()
        .map(|changes| Sequence {
            receives,
            events: events.to_vec(),
            changes,
        })
        .collect()
}

struct Note<'a> {
    sequence: &'a Sequence,
    name: String,
    record: RecordId,
    /// Each text that a user wrote, by the number of its event. Zero is before
    /// the first one.
    edits: BTreeMap<usize, String>,
    /// The edit that each app has. Two edits can have the same text.
    has: [Option<usize>; 2],
    /// Each version that reached the server, with its edit. A deletion has none.
    versions: Vec<(WriteId, Option<usize>, Option<String>)>,
    /// The version that each device holds.
    held: [Option<WriteId>; 2],
    /// The newest version that the receiver has shown.
    seen: usize,
    /// Whether the receiver's app lost the file, and has not got it back.
    lost: bool,
    failures: Vec<String>,
}

impl Note<'_> {
    /// Returns whether the change is one.
    fn change(&mut self, at: usize, devices: &[Device]) -> bool {
        let (who, change) = (self.sequence.events[at].who, self.sequence.changes[at]);
        let notes = &devices[who].notes;
        let before = notes.get(&self.name);
        let had = self.has[who];
        match change {
            Nothing => return true,
            Delete | Lose if before.is_none() => return false,
            Put(content) if before.as_deref() == Some(content) => return false,
            Lose => {
                notes.lose(&self.name);
                self.lost |= who == 1;
                self.has[who] = None;
                return true;
            }
            Delete => {
                notes.delete(&self.name);
                self.has[who] = None;
            }
            Put(content) => {
                notes.put(&self.name, content);
                self.edits.insert(at + 1, content.into());
                self.has[who] = Some(at + 1);
            }
        }
        // The user saw this edit, and wanted something else.
        if let Some(had) = had {
            self.edits.remove(&had);
        }
        true
    }

    /// A device has synced. This finds out which edit its app has now, from the
    /// versions that the device and the server have.
    fn look(
        &mut self,
        who: usize,
        before: Option<&str>,
        now: Option<&str>,
        row: WriteId,
        held: Option<WriteId>,
    ) {
        if !self.versions.iter().any(|(id, ..)| *id == row) {
            (self.versions).push((row, self.has[who], now.map(Into::into)));
        }
        if before != now || held != self.held[who] {
            let of = |id: WriteId| self.versions.iter().find(|(of, ..)| *of == id);
            let found = [held, Some(row)].into_iter().flatten().filter_map(of);
            let edit = found
                .filter(|(.., text)| text.as_deref() == now)
                .map(|(_, edit, _)| *edit)
                .next();
            if before != now || edit.is_some() {
                self.has[who] = edit.flatten();
            }
        }
        self.held[who] = held;
    }

    /// The receiver has synced. It must not have a version from before one that
    /// it had.
    fn check_receiver(&mut self, device: &Device) {
        let now = device.notes.get(&self.name);
        self.lost &= now.is_none();
        // Without the file, having none tells nothing.
        if self.lost || now.as_deref() == Some("own") {
            return;
        }
        match (self.seen..self.versions.len()).find(|at| self.versions[*at].2 == now) {
            Some(at) => self.seen = at,
            None => self.failures.push("the receiver goes back".into()),
        }
    }
}

fn sync(device: &mut Device, end: End) {
    if end == End::LosesStateFirst {
        device.lose_state();
    }
    if let End::Write(at, fault) = end {
        let link = device.link.clone();
        let lose = move || *link.faults.lock().unwrap() = [fault].into();
        let link = device.link.clone();
        *device.link.before_write.lock().unwrap() = Some(if at == 0 {
            Box::new(lose)
        } else {
            Box::new(move || *link.before_write.lock().unwrap() = Some(Box::new(lose)))
        });
    }
    *device.notes.stops_at.lock().unwrap() = match end {
        End::Stops(at) => Some(at),
        End::Unsaid(_) => Some(1),
        _ => None,
    };
    *device.notes.unsaid.lock().unwrap() = match end {
        End::Unsaid(copies) => Some(copies),
        _ => None,
    };
    let result = device.try_sync(&CancelToken::default());
    if matches!(end, End::Completes | End::LosesStateFirst) {
        assert!(!result.unwrap().unfinished);
    }
    *device.link.before_write.lock().unwrap() = None;
    *device.notes.stops_at.lock().unwrap() = None;
    *device.notes.unsaid.lock().unwrap() = None;
}

/// Syncs one device, and looks at each note.
fn sync_and_look(
    world: &World,
    devices: &mut [Device],
    who: usize,
    end: End,
    notes: &mut [Option<Note>],
) {
    let before = devices[who].notes.all();
    sync(&mut devices[who], end);
    let rows = world.server.rows(world.keys.account).into_iter();
    let rows: BTreeMap<_, _> = rows.map(|row| (row.record, row.write_id)).collect();
    let state = rusqlite::Connection::open(state_file(&devices[who].config)).unwrap();
    let mut held = state
        .prepare("SELECT record, write_id FROM records")
        .unwrap();
    let held = held.query_map([], |row| Ok((RecordId(row.get(0)?), WriteId(row.get(1)?))));
    let held: BTreeMap<_, _> = held.unwrap().map(Result::unwrap).collect();
    for note in notes.iter_mut().flatten() {
        let before = before
            .get(&note.name)
            .map(|text| std::str::from_utf8(text).unwrap());
        let now = devices[who].notes.get(&note.name);
        let held = held.get(&note.record).copied();
        note.look(who, before, now.as_deref(), rows[&note.record], held);
        if devices[who].notes.direction == Direction::ReceiveOnly {
            // Without its state file it is a new device.
            if end == End::LosesStateFirst {
                note.seen = 0;
            }
            note.check_receiver(&devices[who]);
        }
    }
}

/// How a sequence ended: what each device has, and what failed.
#[derive(Debug, PartialEq)]
struct Outcome {
    ends: [Vec<String>; 2],
    failures: Vec<String>,
}

/// Runs sequences with the same events in one world, and gives the notes numbers
/// from the first one on. One with a change that is none has no outcome.
fn run(sequences: &[Sequence], first: usize) -> Vec<Option<Outcome>> {
    let (receives, events) = (sequences[0].receives, &sequences[0].events);
    let world = World::seeded(&mut Rng::new(1));
    let directions = if receives {
        [Direction::SendOnly, Direction::ReceiveOnly]
    } else {
        [Direction::Both; 2]
    };
    let mut devices: Vec<Device> = std::iter::zip(["a", "b"], directions)
        .map(|(name, direction)| world.device_with(name, "notes", direction, usize::MAX / 100))
        .collect();
    let collection = world.keys.collection_id("notes");
    let mut notes: Vec<Option<Note>> = std::iter::zip(sequences, first..)
        .map(|(sequence, number)| {
            Some(Note {
                sequence,
                // The app cannot merge these, so each edit must be there itself.
                name: format!("whole{number}"),
                record: world.keys.record_id(collection, &format!("whole{number}")),
                edits: [(0, "one".into())].into(),
                has: [Some(0); 2],
                versions: Vec::new(),
                held: [None; 2],
                seen: 0,
                lost: false,
                failures: Vec::new(),
            })
        })
        .collect();
    for note in notes.iter().flatten() {
        devices[0].notes.put(&note.name, "one");
    }
    let edit_its_own = |device: &Device, text: &str| {
        if device.notes.direction != Direction::ReceiveOnly {
            device.notes.put(&format!("whole of {}", device.name), text);
        }
    };
    devices.iter().for_each(|device| edit_its_own(device, "x"));
    for who in [0, 1, 0] {
        sync_and_look(&world, &mut devices, who, End::Completes, &mut notes);
    }
    let mut backups = Vec::new();
    for (at, event) in events.iter().enumerate() {
        backups.push(world.server.backup());
        match event.restore {
            Some((to, true)) => world.server.restore(backups[to].clone()),
            Some((to, false)) => world
                .server
                .restore_and_forget_the_command(backups[to].clone()),
            None => {}
        }
        for note in &mut notes {
            if note.as_mut().is_some_and(|note| !note.change(at, &devices)) {
                *note = None;
            }
        }
        edit_its_own(&devices[event.who], &format!("x{at}"));
        sync_and_look(&world, &mut devices, event.who, event.end, &mut notes);
        if receives && event.who == 0 {
            sync_and_look(&world, &mut devices, 1, End::Completes, &mut notes);
        }
    }
    let mut settle = || {
        for who in [0, 1, 0, 1, 0, 1] {
            sync_and_look(&world, &mut devices, who, End::Completes, &mut notes);
        }
        let rows = world.server.rows(world.keys.account).into_iter();
        rows.map(|row| (row.record, (row.seq, row.write_id)))
            .collect::<BTreeMap<_, _>>()
    };
    let (before, after) = (settle(), settle());
    let all = devices.iter().map(|device| device.notes.all());
    let all: Vec<_> = all.collect();
    let end = |mut note: Note| {
        // The note, and its copies from conflicts.
        let copies = format!("{}+", note.name);
        let of = |all: &BTreeMap<String, Vec<u8>>| -> BTreeMap<String, String> {
            (all.iter())
                .filter(|(name, _)| **name == note.name || name.starts_with(&copies))
                .map(|(name, text)| (name.clone(), String::from_utf8(text.clone()).unwrap()))
                .collect()
        };
        let [a, b] = [of(&all[0]), of(&all[1])];
        let moved = std::iter::once(&note.name).chain(a.keys()).any(|name| {
            let record = world.keys.record_id(collection, name);
            before.get(&record) != after.get(&record)
        });
        if moved {
            note.failures.push("no rest".into());
        }
        // A receiver keeps what its own user wrote.
        if a != b && !(receives && b.values().any(|text| text == "own")) {
            note.failures.push("the devices differ".into());
        }
        for (event, text) in note.edits.iter().filter(|_| !receives) {
            if !a.values().any(|there| there == text) {
                note.failures.push(match event {
                    0 => format!("the first {text:?} is lost"),
                    _ => format!("{text:?} of event {event} is lost"),
                });
            }
        }
        note.failures.sort();
        note.failures.dedup();
        Outcome {
            ends: [a, b].map(|end| {
                // The names of copies have random parts.
                let mut texts: Vec<_> = end.into_values().collect();
                texts.sort();
                texts
            }),
            failures: note.failures,
        }
    };
    notes.into_iter().map(|note| note.map(end)).collect()
}

/// Does something with every sequence of these orders, on all cores.
fn for_each(orders: Vec<Vec<Event>>, act: impl Fn(&[Sequence]) + Sync) {
    let orders: Vec<_> = (orders.into_iter())
        .flat_map(|events| [(false, events.clone()), (true, events)])
        .collect();
    let next = AtomicUsize::new(0);
    // The runs wait for the disk most of the time.
    let threads = std::thread::available_parallelism().map_or(4, |n| 2 * n.get().min(8));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some((receives, events)) =
                    orders.get(next.fetch_add(1, Ordering::Relaxed))
                {
                    // What changes must fit into one batch, which is lost or not.
                    for sequences in combinations(*receives, events).chunks(48) {
                        act(sequences);
                    }
                }
            });
        }
    });
}

const KNOWN: &str = include_str!("known_losses.txt");

#[test]
fn every_short_sequence_ends_as_expected() {
    let number = |name: &str, or: usize| {
        std::env::var(name).map_or(or, |value| value.parse().expect("a number"))
    };
    let (mut depth, mut stops) = (number("BELLHOP_DEPTH", 3), number("BELLHOP_STOPS", 2));
    let only = std::env::var("BELLHOP_SEQUENCE").ok();
    if let Some(only) = &only {
        let events = |who| only.matches(who).count();
        depth = events(", a ") + events(", b ");
        stops = depth;
    }
    let ran = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    for_each(
        [orders(depth, false), orders(stops, true)].concat(),
        |all| {
            let of =
                |sequence: &&Sequence| only.as_ref().is_none_or(|of| *of == sequence.to_string());
            let sequences: Vec<_> = all.iter().filter(of).cloned().collect();
            if sequences.is_empty() {
                return;
            }
            for (sequence, outcome) in std::iter::zip(&sequences, run(&sequences, 0)) {
                let Some(outcome) = outcome else { continue };
                ran.fetch_add(1, Ordering::Relaxed);
                if !outcome.failures.is_empty() {
                    let failures = outcome.failures.join(", ");
                    (failed.lock().unwrap()).push(format!("{sequence}: {failures}"));
                }
            }
        },
    );
    let mut failed = failed.into_inner().unwrap();
    failed.sort();
    failed.dedup();
    let list = failed.join("\n");
    let sum = ContentHash::of(list.as_bytes());
    let (ran, count) = (ran.into_inner(), failed.len());
    let line = format!(
        "{depth}/{stops}: {ran} sequences, {count} fail, {}",
        hex(&sum.0[..8])
    );
    println!("{line}");
    if only.is_some() {
        println!("{list}");
        return;
    }
    if let Ok(file) = std::env::var("BELLHOP_LOSSES") {
        std::fs::write(file, list + "\n").unwrap();
    }
    if (depth, stops) == (3, 2) {
        let known: Vec<_> = (KNOWN.lines())
            .filter_map(|line| Some(line.split_once(" | ")?.1.to_owned()))
            .collect();
        let new: Vec<_> = failed.iter().filter(|line| !known.contains(line)).collect();
        let gone: Vec<_> = known.iter().filter(|line| !failed.contains(line)).collect();
        assert!(
            new.is_empty() && gone.is_empty(),
            "new: {new:#?}\ngone: {gone:#?}"
        );
    }
    // A longer list is known by its sum. BELLHOP_LOSSES shows what is in it.
    assert!(
        KNOWN.lines().any(|known| known == line),
        "another list: {line}"
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The other test is worth nothing when notes in one world change each other.
#[test]
fn a_note_alone_ends_like_one_among_others() {
    // At night, with a depth, it takes all of two events and some of three.
    let night: &[_] = &[(2, 1), (3, 61)];
    let some = std::env::var("BELLHOP_DEPTH").map_or(&[(2, 29)][..], |_| night);
    for &(depth, every) in some {
        for_each(
            orders(depth, true).into_iter().step_by(every).collect(),
            |sequences| {
                for (at, outcome) in run(sequences, 0).into_iter().enumerate() {
                    let alone = run(std::slice::from_ref(&sequences[at]), at);
                    assert_eq!(alone, [outcome], "{}", sequences[at]);
                }
            },
        );
    }
}
