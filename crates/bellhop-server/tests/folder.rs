//! The example with two folders against a real server.

mod common;
#[path = "../../bellhop-sync/examples/folder.rs"]
mod folder;

use std::fs;

use common::{Postgres, Server};

#[test]
fn two_folders_stay_the_same() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (one, two) = (home.path().join("one"), home.path().join("two"));
    fs::create_dir_all(one.join("sub")).unwrap();
    fs::create_dir(&two).unwrap();
    fs::write(one.join("a.txt"), "first").unwrap();
    fs::write(one.join("sub/b.txt"), "second").unwrap();
    folder::create(&one, &server.url, &server.invite()).unwrap();
    folder::join(&two, &one).unwrap();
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
