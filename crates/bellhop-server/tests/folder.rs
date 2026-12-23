//! The example with two folders against a real server.

mod common;
#[path = "../../bellhop-sync/examples/folder.rs"]
mod folder;

use std::fs;
use std::sync::mpsc;

use bellhop_sync::{Joiner, RecoveryWords};
use common::{Postgres, Server};

#[test]
fn two_folders_stay_the_same() {
    // The encrypted keys of two devices and the words need this much.
    let Some(server) = Postgres::new(|config| config.record_bytes = 10_000) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = (home.path().join("one"), home.path().join("two"));
    fs::create_dir_all(one.join("sub")).unwrap();
    fs::create_dir(&two).unwrap();
    fs::write(one.join("a.txt"), "first").unwrap();
    fs::write(one.join("sub/b.txt"), "second").unwrap();
    let words = RecoveryWords::random();
    folder::create(&one, &server.url, &server.invite(), &words).unwrap();
    let (send_code, code) = mpsc::channel();
    let (send_digits, digits) = mpsc::channel();
    std::thread::scope(|scope| {
        let one = &one;
        scope.spawn(move || {
            let show = |code: &str| send_code.send(code.to_owned()).unwrap();
            let same = |joiner: &Joiner| {
                assert_eq!(joiner.name, "two");
                Ok(digits.recv()? == joiner.digits)
            };
            folder::pair(one, show, same).unwrap();
        });
        let show = |digits: &str| send_digits.send(digits.to_owned()).unwrap();
        folder::join(&two, &code.recv().unwrap(), show).unwrap();
    });
    folder::sync(&one).unwrap();
    folder::sync(&two).unwrap();
    let read = |path: &str| fs::read_to_string(home.path().join(path)).ok();
    assert_eq!(read("two/a.txt").unwrap(), "first");
    assert_eq!(read("two/sub/b.txt").unwrap(), "second");

    // Both edit one file, and the other one is deleted.
    fs::write(one.join("a.txt"), "from one").unwrap();
    fs::write(two.join("a.txt"), "from two").unwrap();
    fs::remove_file(two.join("sub/b.txt")).unwrap();
    for side in [&one, &two, &one] {
        folder::sync(side).unwrap();
    }
    for side in ["one", "two"] {
        assert_eq!(read(&format!("{side}/a.txt")).unwrap(), "from two");
        assert_eq!(
            read(&format!("{side}/a (from one).txt")).unwrap(),
            "from one"
        );
        assert_eq!(read(&format!("{side}/sub/b.txt")), None);
    }

    // A folder that is not there is an error and deletes nothing.
    fs::rename(&two, home.path().join("away")).unwrap();
    assert!(folder::sync(&two).is_err());
    fs::rename(home.path().join("away"), &two).unwrap();
    fs::remove_dir_all(two.join(".bellhop")).unwrap();
    assert!(folder::sync(&two).is_err());
    folder::sync(&one).unwrap();
    assert_eq!(read("one/a.txt").unwrap(), "from two");
}
