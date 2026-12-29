//! The example with two folders against a real server.

mod common;
#[path = "../../bellhop-sync/examples/folder.rs"]
mod folder;

use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use bellhop_protocol::ids::{AccountId, FileId};
use bellhop_server::config::Config;
use bellhop_sync::{
    Bellhop, CallError, DeleteAccountOutcome, Device, Joiner, MemorySecretStore, RecoveryWords,
    RecoveryWordsStatus, WordsState,
};
use common::{Postgres, Server, damage, files, lose};

/// The encrypted keys of two devices and the words need this much.
const KEYS: usize = 10_000;

/// Two folders with one account.
fn pair(server: &Postgres, home: &Path) -> (PathBuf, PathBuf) {
    let one = home.join("one");
    fs::create_dir_all(&one).unwrap();
    let words = RecoveryWords::random();
    let invite = server.invite();
    folder::create(&one, &server.url, &invite, &words, || unreachable!()).unwrap();
    let two = add(&one, "two");
    (one, two)
}

/// A new folder with the account of another one.
fn add(one: &Path, name: &'static str) -> PathBuf {
    let two = one.with_file_name(name);
    fs::create_dir(&two).unwrap();
    let (send_code, code) = mpsc::channel();
    let (send_digits, digits) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let show = |code: &str| send_code.send(code.to_owned()).unwrap();
            let same = |joiner: &Joiner| {
                assert_eq!(joiner.name, name);
                Ok(digits.recv()? == joiner.digits)
            };
            folder::pair(one, show, same).unwrap();
        });
        let show = |digits: &str| send_digits.send(digits.to_owned()).unwrap();
        folder::join(&two, &code.recv().unwrap(), show).unwrap();
    });
    two
}

/// A way to the server that loses the first request of each kind, but for the one
/// that starts a pairing. Returns its address, and what it has lost.
fn bad_network(server: &str) -> (String, Arc<Mutex<BTreeSet<String>>>) {
    let lost = Arc::new(Mutex::new(BTreeSet::from([
        "POST /api/v1alpha1/pairings".to_owned()
    ])));
    let all = lost.clone();
    let loses = move |kind: &str, _: &[u8]| all.lock().unwrap().insert(kind.to_owned());
    (network(server, loses), lost)
}

/// A way to the server that loses some requests. Returns its address.
fn network(server: &str, loses: impl FnMut(&str, &[u8]) -> bool + Send + 'static) -> String {
    network_without(server, loses, |_| false)
}

/// The same, and it also loses some answers.
fn network_without(
    server: &str,
    mut request_of: impl FnMut(&str, &[u8]) -> bool + Send + 'static,
    mut answer_of: impl FnMut(&str) -> bool + Send + 'static,
) -> String {
    let server = server.strip_prefix("http://").unwrap().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for device in listener.incoming() {
            let mut device: TcpStream = device.unwrap();
            let (head, body) = request(&device);
            let kind = head.split(" HTTP").next().unwrap().to_owned();
            if request_of(&kind, &body) {
                continue;
            }
            // Then the answer ends where the connection does.
            let head = head.replacen("\r\n", "\r\nconnection: close\r\n", 1);
            let mut there = TcpStream::connect(&server).unwrap();
            there.write_all(&[head.as_bytes(), &body].concat()).unwrap();
            let mut answer = Vec::new();
            there.read_to_end(&mut answer).unwrap();
            if !answer_of(&kind) {
                device.write_all(&answer).unwrap();
            }
        }
    });
    address
}

/// The head of a request, up to the empty line, and the body.
fn request(from: &TcpStream) -> (String, Vec<u8>) {
    let (mut from, mut head) = (BufReader::new(from), String::new());
    while !head.ends_with("\r\n\r\n") {
        assert!(from.read_line(&mut head).unwrap() > 0);
    }
    let size = head.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        let is_size = name.eq_ignore_ascii_case("content-length");
        is_size.then(|| value.parse().unwrap())
    });
    let mut body = vec![0; size.unwrap_or(0)];
    from.read_exact(&mut body).unwrap();
    (head, body)
}

/// The address is in the keychain item, which is a file in the example.
fn use_server(folder: &Path, from: &str, to: &str) {
    let file = folder.join(".bellhop/secret.json");
    let item = fs::read_to_string(&file).unwrap();
    assert!(item.contains(from));
    fs::write(file, item.replace(from, to)).unwrap();
}

#[test]
fn a_pairing_without_any_answer_ends() {
    let mut asked = 0;
    let lost = folder::wait(Duration::from_millis(700), || {
        asked += 1;
        Err::<Option<()>, _>(CallError::Network("lost".into()).into())
    });
    let error = lost.unwrap_err().to_string();
    assert_eq!(error, "no answer from the server: lost");
    assert!(asked > 1);
}

#[test]
fn a_lost_request_does_not_end_a_pairing() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let one = home.path().join("one");
    fs::create_dir(&one).unwrap();
    let (invite, words) = (server.invite(), RecoveryWords::random());
    folder::create(&one, &server.url, &invite, &words, || unreachable!()).unwrap();
    let (address, lost) = bad_network(&server.url);
    use_server(&one, &server.url, &address);
    let two = add(&one, "two");
    // Reading the code, the two messages before the digits, and the three requests
    // of the yes.
    assert_eq!(lost.lock().unwrap().len(), 7, "{lost:?}");
    fs::write(one.join("a.txt"), "first").unwrap();
    for side in [&one, &two] {
        use_server(side, &address, &server.url);
        let _ = folder::sync(side).unwrap();
    }
    assert_eq!(fs::read(two.join("a.txt")).unwrap(), b"first");
}

#[test]
fn a_refused_invite_does_not_cost_the_words() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    // It makes the folder too.
    let make = |name: &str, invite: &str, words: &RecoveryWords, more: &[String]| {
        let folder = home.path().join(name);
        // The token and the keys. The stage and the invite around them change.
        let secret = || {
            let item = fs::read(folder.join(".bellhop/secret.json")).unwrap();
            let item: serde_json::Value = serde_json::from_slice(&item).unwrap();
            let stage = item["stage"].as_object().unwrap().values().next();
            stage.unwrap()["access"].clone()
        };
        let (mut more, mut refused) = (more.iter().cloned(), Vec::new());
        folder::create(&folder, &server.url, invite, words, || {
            refused.push(secret());
            more.next().ok_or_else(|| "no other invite".into())
        })?;
        // One account for these words, whatever the server keeps of the refused tries.
        assert!(refused.iter().all(|it| *it == secret()));
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(refused.len())
    };
    let (used, words) = (server.invite(), RecoveryWords::random());
    assert_eq!(
        make("one", &used, &RecoveryWords::random(), &[]).unwrap(),
        0
    );
    let error = make("two", &used, &RecoveryWords::random(), &[]).unwrap_err();
    assert_eq!(error.to_string(), "no other invite");
    // Whoever gave up can start again, with other words.
    let more = [used.clone(), server.invite()];
    assert_eq!(make("two", &used, &words, &more).unwrap(), 2);
    // The words on the paper open the account.
    let config = bellhop_sync::Config::new(&server.url, home.path().join("three's own"));
    let three = Bellhop::open(config, MemorySecretStore::default()).unwrap();
    let recovery = three.start_recovery(&words).unwrap();
    recovery.finish_keeping(&[]).unwrap();
}

fn sync_all(sides: &[&Path]) {
    for _ in 0..2 {
        for side in sides {
            let _ = folder::sync(side).unwrap();
        }
    }
}

/// An operator allows more than before, and no app needs an update for it.
#[test]
fn the_standard_set_takes_larger_records_than_the_example_server() {
    let Some(server) = Postgres::new(|config| {
        config.record_bytes = 5_000_000;
        config.account_bytes = 50_000_000;
    }) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    let large = "x".repeat(3_000_000);
    fs::write(one.join("large.txt"), &large).unwrap();
    fs::write(one.join("small.txt"), "small").unwrap();
    sync_all(&[&one, &two]);
    assert!(fs::read_to_string(two.join("large.txt")).unwrap() == large);
    assert_eq!(fs::read_to_string(two.join("small.txt")).unwrap(), "small");
}

/// The devices as the command shows them.
fn listed(side: &Path) -> (Vec<String>, WordsState) {
    let mut seen = None;
    let show = |devices: &[Device], words: RecoveryWordsStatus| {
        assert!(devices.iter().all(|device| device.last_synced.is_some()));
        let names = devices.iter().map(|device| device.name.clone()).collect();
        seen = Some((names, words.state));
    };
    folder::devices(side, show).unwrap();
    seen.unwrap()
}

/// Each step on a network that loses the first request of each kind.
#[test]
fn a_user_loses_one_device_and_then_all_of_them() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    let new = |name: &str| home.path().join(name);
    fs::write(one.join("a.txt"), "first").unwrap();
    sync_all(&[&one, &two]);
    assert_eq!(listed(&one).1, WordsState::Current);

    let (bad, _) = bad_network(&server.url);
    use_server(&one, &server.url, &bad);
    assert!(folder::remove(&one, "three").is_err());
    folder::remove(&one, "two").unwrap();
    assert!(folder::sync(&two).is_err());
    assert_eq!(listed(&one), (vec!["one".into()], WordsState::Exposed));

    let (paper, mut asked) = (OnceCell::new(), 0);
    let show = |words: &str| paper.set(words.to_owned()).unwrap();
    folder::new_words(&one, show, |at| {
        asked += 1;
        let mut words = paper.get().unwrap().split(' ');
        // The user types nothing for the first of them.
        let word = words.nth(at - 1).filter(|_| asked > 1);
        Ok(word.unwrap_or_default().into())
    })
    .unwrap();
    assert_eq!(asked, 6);
    assert_eq!(listed(&one).1, WordsState::Current);

    // The user does not know a device, and stops.
    let words = RecoveryWords::parse(paper.get().unwrap()).unwrap();
    let three = new("three");
    let (address, _) = bad_network(&server.url);
    let stopped = folder::recover(&three, &address, &words, |_| Err("stopped".into()));
    assert_eq!(stopped.unwrap_err().to_string(), "stopped");
    use_server(&one, &bad, &server.url);
    assert_eq!(listed(&one).0, ["one"]);

    // Then two with one name.
    let keep = |devices: &[Device]| Ok(devices.iter().map(|device| device.id).collect());
    for folder in [&three, &new("else/three")] {
        let state = folder::recover(folder, &address, &words, keep).unwrap();
        assert_eq!(state, WordsState::Current);
        use_server(folder, &address, &server.url);
    }
    sync_all(&[&one, &three, &new("else/three")]);
    let mut id = None;
    let show = |devices: &[Device], _| {
        id = devices
            .iter()
            .find(|it| it.is_this_one)
            .map(|it| it.id.to_text());
    };
    folder::devices(&three, show).unwrap();
    let id = id.unwrap();
    let said = folder::remove(&one, "three").unwrap_err().to_string();
    assert!(said.contains(&id), "{said}");
    assert_eq!(listed(&one).0.len(), 3);
    folder::remove(&one, &id).unwrap();
    assert!(folder::sync(&three).is_err());
    let _ = folder::sync(&new("else/three")).unwrap();

    // All are gone.
    let four = new("four");
    let state = folder::recover(&four, &address, &words, |_| Ok(Vec::new())).unwrap();
    assert_eq!(state, WordsState::Exposed);
    use_server(&four, &address, &server.url);
    assert!(folder::recover(&four, &address, &words, |_| unreachable!()).is_err());
    let _ = folder::sync(&four).unwrap();
    assert_eq!(fs::read(four.join("a.txt")).unwrap(), b"first");
    assert!(folder::sync(&one).is_err());
}

/// What the user deleted while the folder had one account must not go from another one.
#[test]
fn a_folder_that_turns_sync_off_deletes_nothing_in_its_next_account() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, &home.path().join("a"));
    let (other, _) = pair(&server, &home.path().join("b"));
    for side in [&one, &other] {
        fs::write(side.join("plan.txt"), "a plan").unwrap();
        fs::write(side.join("same.txt"), "the same").unwrap();
    }
    sync_all(&[&one, &two, &other]);
    fs::remove_file(two.join("plan.txt")).unwrap();
    folder::off(&two).unwrap();
    // Once more does no harm.
    folder::off(&two).unwrap();
    assert!(!two.join(".bellhop").exists());
    assert_eq!(fs::read(two.join("same.txt")).unwrap(), b"the same");
    assert!(folder::sync(&two).is_err());

    let words = OnceCell::new();
    let show = |shown: &str| words.set(shown.to_owned()).unwrap();
    let typed = |at: usize| Ok(words.get().unwrap().split(' ').nth(at - 1).unwrap().into());
    folder::new_words(&other, show, typed).unwrap();
    let words = RecoveryWords::parse(words.get().unwrap()).unwrap();
    let keep = |devices: &[Device]| Ok(devices.iter().map(|device| device.id).collect());
    folder::recover(&two, &server.url, &words, keep).unwrap();
    sync_all(&[&two, &other]);
    for side in [&two, &other] {
        assert_eq!(fs::read(side.join("plan.txt")).unwrap(), b"a plan");
    }
}

#[test]
fn an_account_is_deleted_for_all_devices() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    let three = add(&one, "three");
    fs::write(one.join("a.txt"), "first").unwrap();
    sync_all(&[&one, &two, &three]);
    // A device that is out deletes nothing, and does not say that it did.
    folder::remove(&one, "three").unwrap();
    let ended = folder::delete_account(&three).unwrap();
    assert_eq!(ended, DeleteAccountOutcome::GoneOrRemoved);
    assert!(!three.join(".bellhop").exists());
    let _ = folder::sync(&one).unwrap();

    let mut answers = 0;
    let loses = move |kind: &str| {
        answers += usize::from(kind.starts_with("DELETE"));
        answers == 1
    };
    let address = network_without(&server.url, |_, _| false, loses);
    use_server(&one, &server.url, &address);
    // The account is gone, but the folder cannot know why.
    let ended = folder::delete_account(&one).unwrap();
    assert_eq!(ended, DeleteAccountOutcome::GoneOrRemoved);
    assert!(folder::sync(&two).is_err());
    assert!(!one.join(".bellhop").exists());

    // With an answer it can.
    let (one, _) = pair(&server, &home.path().join("again"));
    fs::write(one.join("a.txt"), "first").unwrap();
    assert_eq!(
        folder::delete_account(&one).unwrap(),
        DeleteAccountOutcome::Deleted
    );
    assert!(!one.join(".bellhop").exists());
    assert_eq!(fs::read(one.join("a.txt")).unwrap(), b"first");
}

/// Somebody looks for a lost device. That must send and bring no file.
#[test]
fn the_list_of_devices_leaves_the_files_alone() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    fs::write(one.join("a.txt"), "first").unwrap();
    sync_all(&[&one, &two]);
    fs::remove_file(one.join("a.txt")).unwrap();
    fs::write(two.join("b.txt"), "second").unwrap();
    let _ = folder::sync(&two).unwrap();
    assert_eq!(listed(&one).0, ["one", "two"]);
    assert!(!one.join("b.txt").exists());
    let _ = folder::sync(&two).unwrap();
    assert!(two.join("a.txt").exists());
}

#[test]
fn one_command_at_a_time_is_in_a_folder() {
    let home = tempfile::tempdir().unwrap();
    let first = folder::alone(home.path()).unwrap();
    assert!(folder::alone(home.path()).is_err());
    drop(first);
    folder::alone(home.path()).unwrap();
}

#[test]
fn two_folders_stay_the_same() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    fs::create_dir(one.join("sub")).unwrap();
    fs::write(one.join("a.txt"), "first").unwrap();
    fs::write(one.join("sub/b.txt"), "second").unwrap();
    let _ = folder::sync(&one).unwrap();
    let _ = folder::sync(&two).unwrap();
    let read = |path: &str| fs::read_to_string(home.path().join(path)).ok();
    assert_eq!(read("two/a.txt").unwrap(), "first");
    assert_eq!(read("two/sub/b.txt").unwrap(), "second");

    // Both edit one file, and the other one is deleted.
    fs::write(one.join("a.txt"), "from one").unwrap();
    fs::write(two.join("a.txt"), "from two").unwrap();
    fs::remove_file(two.join("sub/b.txt")).unwrap();
    for side in [&one, &two, &one] {
        let _ = folder::sync(side).unwrap();
    }
    let copies = |side: &Path| {
        let names = fs::read_dir(side)
            .unwrap()
            .map(|it| it.unwrap().file_name());
        let names = names.map(|name| name.into_string().unwrap());
        names
            .filter(|name| name.starts_with("a (from one "))
            .collect::<Vec<_>>()
    };
    let [copy] = &copies(&one)[..] else {
        panic!("no copy")
    };
    assert_eq!(copies(&two), [&**copy]);
    for side in ["one", "two"] {
        assert_eq!(read(&format!("{side}/a.txt")).unwrap(), "from two");
        assert_eq!(read(&format!("{side}/{copy}")).unwrap(), "from one");
        assert_eq!(read(&format!("{side}/sub/b.txt")), None);
    }

    // A folder that is not there is an error and deletes nothing.
    fs::rename(&two, home.path().join("away")).unwrap();
    assert!(folder::sync(&two).is_err());
    fs::rename(home.path().join("away"), &two).unwrap();
    fs::remove_dir_all(two.join(".bellhop")).unwrap();
    assert!(folder::sync(&two).is_err());
    let _ = folder::sync(&one).unwrap();
    assert_eq!(read("one/a.txt").unwrap(), "from two");
}

/// An editor can take the old file away before it has written the new one.
#[test]
fn a_file_that_is_away_for_a_moment_is_not_deleted() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    fs::write(one.join("a.txt"), "first").unwrap();
    for side in [&one, &two] {
        let _ = folder::sync(side).unwrap();
    }
    fs::remove_file(one.join("a.txt")).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            fs::write(one.join("a.txt"), "second").unwrap();
        });
        assert_eq!(folder::sync(&one).unwrap().uploaded, 1);
    });
    assert_eq!(folder::sync(&two).unwrap().applied, 1);
    assert_eq!(fs::read_to_string(two.join("a.txt")).unwrap(), "second");
    let backups = fs::read_dir(two.join(".bellhop/backups")).unwrap().next();
    let backup = backups.unwrap().unwrap().path().join("a.txt");
    assert_eq!(fs::read_to_string(backup).unwrap(), "first");
}

#[test]
fn images_go_through_the_store() {
    let Some(files) = files() else {
        return;
    };
    let with_files = |config: &mut Config| {
        (config.record_bytes, config.files) = (KEYS, Some(files));
        config.account_bytes = 100_000;
    };
    let Some(server) = Postgres::new(with_files) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    let sync = |order: &[&PathBuf]| {
        for side in order {
            let _ = folder::sync(side).unwrap();
        }
    };
    let read = |path: &str| fs::read(home.path().join(path)).ok();
    // Each copy also has some letters in its name that are its own.
    let copies = |side: &str| {
        let files = fs::read_dir(home.path().join(side).join("sub")).unwrap();
        let mut copies: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        copies.retain(|file| file.to_string_lossy().contains("a (from one "));
        copies
    };
    // More than one part.
    let large = vec![7; 5 << 20];
    fs::create_dir(one.join("sub")).unwrap();
    fs::write(one.join("sub/a.jpg"), &large).unwrap();
    fs::write(one.join("b.PNG"), "b").unwrap();
    sync(&[&one, &two]);
    assert!(read("two/sub/a.jpg").unwrap() == large);
    assert_eq!(read("two/b.PNG").unwrap(), b"b");

    // Both edit one image, and the other one is deleted.
    fs::write(one.join("sub/a.jpg"), "from one").unwrap();
    fs::write(two.join("sub/a.jpg"), "from two").unwrap();
    fs::remove_file(two.join("b.PNG")).unwrap();
    sync(&[&one, &two, &one]);
    for side in ["one", "two"] {
        assert_eq!(read(&format!("{side}/sub/a.jpg")).unwrap(), b"from two");
        let copies = copies(side);
        assert_eq!(copies.len(), 1);
        assert_eq!(fs::read(&copies[0]).unwrap(), b"from one");
        assert_eq!(read(&format!("{side}/b.PNG")), None);
    }

    // The store cannot be reached between the sync and the download. Meanwhile
    // the user edits the old image.
    fs::write(one.join("sub/a.jpg"), "new from one").unwrap();
    sync(&[&one]);
    let download = two.join(".bellhop/download");
    fs::create_dir(&download).unwrap();
    assert!(folder::sync(&two).is_err());
    fs::remove_dir(&download).unwrap();
    fs::write(two.join("sub/a.jpg"), "new from two").unwrap();
    fs::write(one.join("b.PNG"), "b again").unwrap();
    sync(&[&two, &one, &two]);
    for side in ["one", "two"] {
        assert_eq!(read(&format!("{side}/sub/a.jpg")).unwrap(), b"new from one");
        let copy = read(&format!("{side}/sub/a (from this device).jpg"));
        assert_eq!(copy.unwrap(), b"new from two");
        assert_eq!(read(&format!("{side}/b.PNG")).unwrap(), b"b again");
    }

    // Two images still have to come, and one has the name that a copy would get.
    // The user edits the old one meanwhile, and the other device deletes a third.
    fs::write(one.join("sub/a.jpg"), "third").unwrap();
    fs::write(one.join("sub/a (from this device 2).jpg"), "a name").unwrap();
    fs::write(one.join("c.gif"), "c").unwrap();
    sync(&[&one]);
    fs::create_dir(&download).unwrap();
    assert!(folder::sync(&two).is_err());
    fs::remove_file(one.join("c.gif")).unwrap();
    sync(&[&one]);
    assert!(folder::sync(&two).is_err());
    // It says in the same moment that this one is deleted.
    fs::remove_file(two.join("b.PNG")).unwrap();
    assert!(folder::sync(&two).is_err());
    fs::remove_dir(&download).unwrap();
    fs::write(two.join("sub/a.jpg"), "fourth").unwrap();
    // The same image comes back, while the other device deletes the old one.
    fs::write(two.join("b.PNG"), "b again").unwrap();
    fs::remove_file(one.join("b.PNG")).unwrap();
    sync(&[&two, &one, &two]);
    for side in ["one", "two"] {
        let read = |name: &str| read(&format!("{side}/{name}"));
        assert_eq!(read("sub/a.jpg").unwrap(), b"third");
        assert_eq!(read("sub/a (from this device 2).jpg").unwrap(), b"a name");
        assert_eq!(read("sub/a (from this device 3).jpg").unwrap(), b"fourth");
        assert_eq!(read("c.gif"), None);
        assert_eq!(read("b.PNG").unwrap(), b"b again");
    }

    // A device that came after the first copy was deleted has a conflict with the
    // same device.
    fs::remove_file(&copies("one")[0]).unwrap();
    sync(&[&one]);
    let three = add(&one, "three");
    sync(&[&three]);
    fs::write(one.join("sub/a.jpg"), "fifth").unwrap();
    fs::write(three.join("sub/a.jpg"), "sixth").unwrap();
    // One that is too large stops only itself.
    fs::write(one.join("0.jpg"), vec![7; 21_000_000]).unwrap();
    let said = folder::sync(&one).unwrap_err().to_string();
    assert_eq!(said, "no room on the server for [\"0.jpg\"]");
    sync(&[&three]);
    assert!(folder::sync(&one).is_err());
    for side in ["one", "three"] {
        let read = |name: &str| read(&format!("{side}/{name}"));
        assert_eq!(read("sub/a.jpg").unwrap(), b"sixth");
        let copies = copies(side);
        assert_eq!(copies.len(), 1);
        assert_eq!(fs::read(&copies[0]).unwrap(), b"fifth");
    }
}

/// Where the store has the only file for which this holds.
fn object(server: &Postgres, holds: &str) -> String {
    let file = format!("SELECT account_id, id FROM files WHERE {holds}");
    let file = sqlx::query_as(sqlx::AssertSqlSafe(file)).fetch_one(&server.pool);
    let (account, file): (Vec<u8>, Vec<u8>) = server.runtime.block_on(file).unwrap();
    let account = AccountId(account.try_into().unwrap()).to_text();
    format!("{account}/{}", FileId(file.try_into().unwrap()).to_text())
}

#[test]
fn a_damaged_image_holds_no_other_back() {
    let Some(mut files) = files() else {
        return;
    };
    files.file_bytes = 4096;
    let store = files.clone();
    let Some(server) = Postgres::new(|it| (it.record_bytes, it.files) = (KEYS, Some(files))) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    fs::write(one.join("a.jpg"), "a").unwrap();
    let _ = folder::sync(&one).unwrap();
    damage(&store, &format!("{}/0", object(&server, "true")));
    fs::write(one.join("b.jpg"), "b").unwrap();
    let _ = folder::sync(&one).unwrap();
    fs::write(two.join("c.jpg"), [7; 5000]).unwrap();
    let said = folder::sync(&two).unwrap_err().to_string();
    let no_room = "no room on the server for [\"c.jpg\"]";
    let missing = "the server does not have [\"a.jpg\"]";
    assert_eq!(said, format!("{no_room}, and {missing}"));
    assert_eq!(fs::read(two.join("b.jpg")).unwrap(), b"b");
}

/// Its folder is a link now, and a name from another device never leads through one.
#[cfg(unix)]
#[test]
fn an_image_without_its_place_holds_no_other_back() {
    let Some(files) = files() else { return };
    let with_files = |it: &mut Config| (it.record_bytes, it.files) = (KEYS, Some(files));
    let Some(server) = Postgres::new(with_files) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    fs::create_dir(one.join("sub")).unwrap();
    fs::write(one.join("sub/a.jpg"), "a").unwrap();
    sync_all(&[&one, &two]);
    fs::rename(two.join("sub"), home.path().join("away")).unwrap();
    std::os::unix::fs::symlink(home.path().join("away"), two.join("sub")).unwrap();
    // It is not deleted, and another one goes both ways.
    fs::write(two.join("b.jpg"), "b").unwrap();
    fs::write(one.join("c.jpg"), "c").unwrap();
    sync_all(&[&two, &one, &two]);
    assert_eq!(fs::read(one.join("sub/a.jpg")).unwrap(), b"a");
    assert_eq!(images_in(&one), ["b.jpg", "c.jpg"]);
    assert_eq!(images_in(&two), ["b.jpg", "c.jpg"]);
    // A new version of it has no place to go.
    fs::write(one.join("sub/a.jpg"), "a2").unwrap();
    sync_all(&[&one]);
    let failed = folder::sync(&two).unwrap().failed;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0, "sub/a.jpg");
    assert_eq!(fs::read(home.path().join("away/a.jpg")).unwrap(), b"a");
}

/// Goes back to before the first sync of two images. The store has all of `b.jpg`
/// and not all of `a.jpg`. `rows` puts something into the server's list of files.
fn after_a_lost_image(rows: &'static str, test: impl FnOnce(&Postgres, &Path, &Path)) {
    let Some(files) = files() else {
        return;
    };
    let store = files.clone();
    let with_files = |config: &mut Config| {
        (config.record_bytes, config.files) = (KEYS, Some(files));
        config.account_bytes = 100_000;
    };
    let Some(server) = Postgres::new(with_files) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    server.execute(
        "CREATE TABLE old_accounts AS TABLE accounts; CREATE TABLE old_devices AS TABLE devices",
    );
    let large = vec![7; 5 << 20];
    fs::write(one.join("a.jpg"), &large).unwrap();
    fs::write(one.join("b.jpg"), "b").unwrap();
    let _ = folder::sync(&one).unwrap();
    lose(&store, &format!("{}/1", object(&server, "size > 4194304")));
    // Back to the time before the images.
    server.execute(
        "DELETE FROM records;
         CREATE TABLE old_files AS TABLE files;
         DELETE FROM files;
         UPDATE accounts SET (counter, records, bytes, rows_sum) =
             (SELECT counter, records, bytes, rows_sum FROM old_accounts);
         UPDATE devices SET last_batch = old.last_batch
             FROM old_devices AS old WHERE old.id = devices.id",
    );
    server.new_generation();
    server.execute(rows);
    test(&server, &one, &two);
    let _ = folder::sync(&one).unwrap();
    let _ = folder::sync(&two).unwrap();
    assert!(fs::read(two.join("a.jpg")).unwrap() == large);
}

#[test]
fn an_upload_waits_until_there_is_room() {
    let Some(mut files) = files() else {
        return;
    };
    files.account_file_bytes = 4096;
    let Some(server) = Postgres::new(|it| (it.record_bytes, it.files) = (KEYS, Some(files))) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    fs::write(one.join("a.jpg"), "a").unwrap();
    let _ = folder::sync(&one).unwrap();
    // Two, because the program has one copy at a time.
    for name in ["b.jpg", "c.jpg"] {
        fs::write(one.join(name), name).unwrap();
        let mut rights = fs::metadata(one.join(name)).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(one.join(name), rights).unwrap();
    }
    let begun = || {
        assert!(folder::sync(&one).is_err());
        fs::read_to_string(one.join(".bellhop/images.json")).unwrap()
    };
    let first = begun();
    assert_eq!(first.matches("\"upload\":[").count(), 2, "{first}");
    assert_eq!(begun(), first);
    // There is room again for one of them, and then for the other.
    let room = "UPDATE files SET free_since = now() WHERE free_since IS NULL";
    server.execute(room);
    begun();
    server.execute(room);
    let _ = folder::sync(&one).unwrap();
    let _ = folder::sync(&two).unwrap();
    for name in ["b.jpg", "c.jpg"] {
        assert_eq!(fs::read(two.join(name)).unwrap(), name.as_bytes());
    }
}

/// Both add it before either has heard of the other. When the room is for one file, the
/// second folder has nothing to compare.
#[test]
fn the_same_new_image_in_two_folders_is_there_once() {
    for room in [1, 2] {
        let Some(mut files) = files() else {
            return;
        };
        files.account_file_bytes = room * 4096;
        let with_files = |it: &mut Config| (it.record_bytes, it.files) = (KEYS, Some(files));
        let Some(server) = Postgres::new(with_files) else {
            return;
        };
        let home = tempfile::tempdir().unwrap();
        let (one, two) = pair(&server, home.path());
        for side in [&one, &two] {
            fs::write(side.join("a.jpg"), "a").unwrap();
        }
        let _ = folder::sync(&one).unwrap();
        // With both files, the first sync looks at the other one and the second takes it.
        let waiting = folder::sync(&two).unwrap().undecided;
        assert_eq!(waiting.len(), usize::from(room == 2));
        for side in [&two, &two, &one] {
            let report = folder::sync(side).unwrap();
            assert_eq!((report.uploaded, report.undecided), (0, vec![]), "{room}");
            assert_eq!(images_in(side), ["a.jpg"]);
            let images = fs::read_to_string(side.join(".bellhop/images.json")).unwrap();
            assert!(!images.contains("\"upload\":["), "{images}");
            assert!(!side.join(".bellhop/upload").exists());
        }
    }
}

/// As with a server that takes only so many requests in a minute: here ten about
/// files, until the folder asks for something else.
#[test]
fn many_same_images_settle_under_a_limit() {
    let Some(files) = files() else { return };
    let with_files = |it: &mut Config| (it.record_bytes, it.files) = (KEYS, Some(files));
    let Some(server) = Postgres::new(with_files) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];
    for side in [&one, &two] {
        for name in names {
            fs::write(side.join(name), name).unwrap();
        }
    }
    let _ = folder::sync(&one).unwrap();
    let lost = Arc::new(AtomicUsize::new(0));
    let (all, mut asked) = (lost.clone(), 0);
    let address = network(&server.url, move |kind, body| {
        let is_check = asked > 0 || body.starts_with(br#"{"is_whole""#);
        asked = if is_check && kind.ends_with("/files") {
            asked + 1
        } else {
            0
        };
        all.fetch_add(usize::from(asked > 10), Ordering::Relaxed);
        asked > 10
    });
    use_server(&two, &server.url, &address);
    assert!((3..=5).contains(&syncs_until_settled(&two)));
    assert_eq!(images_in(&two), names);
    assert!(lost.load(Ordering::Relaxed) > 1);
}

/// As in a check of a large image, which stops a few times before anything settles.
#[test]
fn an_image_settles_after_a_check_that_stopped_often() {
    let Some(files) = files() else { return };
    let with_files = |it: &mut Config| (it.record_bytes, it.files) = (KEYS, Some(files));
    let Some(server) = Postgres::new(with_files) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    for side in [&one, &two] {
        fs::write(side.join("a.jpg"), "a").unwrap();
    }
    let _ = folder::sync(&one).unwrap();
    let lost = Arc::new(AtomicUsize::new(0));
    let all = lost.clone();
    let address = network(&server.url, move |_, body| {
        body.starts_with(br#"{"download""#) && all.fetch_add(1, Ordering::Relaxed) < 3
    });
    use_server(&two, &server.url, &address);
    assert_eq!(syncs_until_settled(&two), 5);
    assert!(lost.load(Ordering::Relaxed) > 3);
}

fn syncs_until_settled(side: &Path) -> usize {
    let sync = |_: &usize| folder::sync(side).unwrap().undecided.is_empty();
    (1..10).find(sync).expect("an image waits for ever")
}

fn images_in(side: &Path) -> Vec<String> {
    let names = fs::read_dir(side).unwrap().map(|it| it.unwrap());
    let names = names.filter(|it| it.path().is_file());
    let mut names: Vec<_> = names
        .map(|it| it.file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Both folders have the images, and their records are from another account. The
/// room is for this image and one more.
#[test]
fn images_from_another_account_stay_single() {
    let Some(mut files) = files() else {
        return;
    };
    files.account_file_bytes = 2 * 4096;
    let with_files = |it: &mut Config| (it.record_bytes, it.files) = (KEYS, Some(files));
    let Some(server) = Postgres::new(with_files) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = pair(&server, home.path());
    fs::write(one.join("a.jpg"), "a").unwrap();
    let _ = folder::sync(&one).unwrap();
    let _ = folder::sync(&two).unwrap();
    // The images and what the folder knows about them stay, and the rest goes.
    let new = home.path().join("new");
    fs::create_dir(&new).unwrap();
    let (new_one, new_two) = pair(&server, &new);
    for (from, to) in [(&one, &new_one), (&two, &new_two)] {
        for name in ["a.jpg", ".bellhop/images.json", ".bellhop/images.key"] {
            fs::copy(from.join(name), to.join(name)).unwrap();
        }
    }
    for side in [&new_one, &new_one, &new_two, &new_one] {
        let _ = folder::sync(side).unwrap();
    }
    for side in [&new_one, &new_two] {
        assert_eq!(images_in(side), ["a.jpg"]);
    }
    fs::write(new_two.join("b.jpg"), "b").unwrap();
    let _ = folder::sync(&new_two).unwrap();
}

/// The records are there, and only one of the files.
fn has_only_b(two: &Path) {
    let said = folder::sync(two).unwrap_err().to_string();
    assert_eq!(said, "the server does not have [\"a.jpg\"]");
    assert_eq!(fs::read(two.join("b.jpg")).unwrap(), b"b");
}

/// Somebody began to send it more than `upload_days` ago, so nobody can send the
/// rest.
#[test]
fn one_image_that_the_server_lost_holds_no_other_back() {
    let rows = "INSERT INTO files (account_id, id, size, created_at)
         SELECT account_id, id, size, now() - interval '8 days' FROM old_files
         WHERE size > 4194304";
    after_a_lost_image(rows, |_, one, two| {
        let mut lost = folder::sync(one).unwrap().no_file;
        lost.sort();
        assert_eq!(lost, ["a.jpg", "b.jpg"]);
        has_only_b(two);
    });
}

#[test]
fn nor_does_one_that_has_no_room() {
    let rows = "INSERT INTO files (account_id, id, size, finished_at)
         SELECT DISTINCT account_id, decode(repeat('00', 16), 'hex'), 200000000, now() FROM old_files";
    after_a_lost_image(rows, |server, one, two| {
        for _ in 0..2 {
            let said = folder::sync(one).unwrap_err().to_string();
            assert_eq!(said, "no room on the server for [\"a.jpg\"]");
        }
        has_only_b(two);
        server.execute("DELETE FROM files WHERE size = 200000000");
        let _ = folder::sync(one).unwrap();
    });
}

/// The answer is lost, and the invite is too old at the next try.
#[test]
fn an_account_that_was_begun_takes_another_invite() {
    let Some(server) = Postgres::new(|config| config.record_bytes = KEYS) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (folder, words) = (home.path().join("one"), RecoveryWords::random());
    let nobody = "http://127.0.0.1:9";
    folder::create(&folder, nobody, "too old", &words, || unreachable!()).unwrap_err();
    use_server(&folder, nobody, &server.url);
    assert!(folder::sync(&folder).is_err());
    let mut more = vec![server.invite()];
    folder::create_again(&folder, "too old", || Ok(more.pop().unwrap())).unwrap();
    let _ = folder::sync(&folder).unwrap();
}
