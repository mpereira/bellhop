use std::fs;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;

use crate::world::World;

pub fn two_devices_share_records(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    laptop.write("laptop.txt", "written on the laptop");
    laptop.sync();
    let phone = world.pair(&laptop, "phone");
    phone.write("phone.txt", "written on the phone");
    world.settle(&[&phone, &laptop]);
    laptop.has_kept(&["on the laptop", "on the phone"]);
    assert_eq!(laptop.files().len(), 2);
    for device in [&laptop, &phone] {
        assert_eq!(device.run(&["devices"]).unwrap(), "devices: laptop phone\n");
    }
}

pub fn a_conflict_keeps_both_sides(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    laptop.write("plan.txt", "first");
    let phone = world.pair(&laptop, "phone");
    world.settle(&[&laptop, &phone]);
    laptop.write("plan.txt", "the laptop's plan");
    phone.write("plan.txt", "the phone's plan");
    world.settle(&[&laptop, &phone]);
    laptop.has_kept(&["the laptop's plan", "the phone's plan"]);
    assert_eq!(laptop.files().len(), 2);
}

pub fn a_deletion_reaches_a_device_that_was_away(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    for name in ["keep.txt", "delete.txt", "edit.txt"] {
        laptop.write(name, "first");
    }
    let phone = world.pair(&laptop, "phone");
    world.settle(&[&laptop, &phone]);

    laptop.delete("delete.txt");
    laptop.sync();
    world.stop();
    world.start();
    laptop.write("edit.txt", "second");
    laptop.sync();
    phone.write("away.txt", "written while away");
    world.settle(&[&phone, &laptop]);
    let files = phone.files();
    let names: Vec<_> = files.keys().map(String::as_str).collect();
    assert_eq!(names, ["away.txt", "edit.txt", "keep.txt"]);
    assert_eq!(files["edit.txt"], "second");
}

pub fn a_removed_device_is_refused(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let tablet = world.pair(&laptop, "tablet");
    let phone = world.pair(&laptop, "phone");
    laptop.write("a.txt", "from before");
    laptop.write("b.txt", "from before");
    world.settle(&[&laptop, &tablet, &phone]);

    laptop.run(&["remove", "phone"]).unwrap();
    let refused = |when: &str| {
        phone.write("late.txt", "too late");
        let said = phone.try_sync().unwrap_err();
        assert!(said.contains("does not know this device"), "{when}: {said}");
    };
    refused("at once");
    tablet.write("c.txt", "from after");
    world.settle(&[&laptop, &tablet]);
    assert_eq!(laptop.files().len(), 3);
    let under_an_old_key = "SELECT count(*) FROM records r JOIN accounts a ON a.id = r.account_id
         WHERE r.key_epoch < a.key_epoch";
    assert_eq!(world.number(under_an_old_key), 0);
    world.stop();
    world.start();
    refused("after a restart");
    phone.has_kept(&["from before", "too late"]);
}

pub fn the_words_open_the_account_when_all_devices_are_gone(world: &World) {
    world.migrate_and_start();
    let (laptop, words) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("laptop.txt", "written on the laptop");
    phone.write("phone.txt", "written on the phone");
    world.settle(&[&laptop, &phone]);
    let files = laptop.files();
    phone.lose();
    world.tell("a thief has the laptop");

    assert_eq!(words.split(' ').count(), 24);
    let new = world.recover("new", &words, &[]).unwrap();
    new.sync();
    assert_eq!(new.files(), files);
    let said = laptop.try_sync().unwrap_err();
    assert!(said.contains("does not know this device"), "{said}");
    // The account is a full one again.
    let other = world.pair(&new, "other");
    other.write("other.txt", "written afterwards");
    world.settle(&[&other, &new]);
}

pub fn new_words_take_the_place_of_the_old_ones(world: &World) {
    world.migrate_and_start();
    let (laptop, old) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("a.txt", "written on the laptop");
    world.settle(&[&laptop, &phone]);
    let backup = world.back_up("before.sql");
    laptop.run(&["remove", "phone"]).unwrap();
    let said = laptop.run(&["new-words"]).unwrap();
    let new = said.trim().strip_prefix("words: ").unwrap();
    world.settle(&[&laptop]);
    let only_the_new_ones_work = |name: &str| {
        let refused = world
            .recover(&format!("{name}-old"), &old, &[])
            .err()
            .unwrap();
        assert!(
            refused.contains("no account with these recovery words"),
            "{refused}"
        );
        let device = world.recover(name, new, &["laptop"]).unwrap();
        world.settle(&[&laptop, &device]);
        assert_eq!(device.files().len(), 1);
    };
    only_the_new_ones_work("tablet");
    // The backup has only the old words.
    world.stop();
    world.restore(&backup);
    world.server(&["restored"]).unwrap();
    world.start();
    only_the_new_ones_work("desktop");
}

/// The library's own test looks at each request. This one looks at what is
/// left: a dump as a thief finds it, and the log.
pub fn nothing_readable_leaves_the_device(world: &World) {
    world.migrate_and_start();
    let (laptop, words) = world.account("laptop-of-somebody");
    let phone = world.pair(&laptop, "phone-of-somebody");
    laptop.write("diary-of-somebody.txt", "a secret of somebody");
    world.settle(&[&laptop, &phone]);
    laptop.run(&["remove", "phone-of-somebody"]).unwrap();
    laptop.sync();

    // Everything secret that the device has: its token, its key and the account's.
    let stored = fs::read(laptop.folder.join(".bellhop/secret.json")).unwrap();
    let stored: Value = serde_json::from_slice(&stored).unwrap();
    let stored = &stored["stage"]["on"]["access"];
    let keys = &stored["bundle"]["keys"];
    let mut secrets = vec![&stored["token"], &stored["seed"], &keys["id_key"]];
    secrets.extend(keys["account_keys"].as_object().unwrap().values());
    let secrets = secrets.into_iter().map(|secret| {
        let bytes = URL_SAFE_NO_PAD.decode(secret.as_str().unwrap()).unwrap();
        assert_eq!(bytes.len(), 32);
        bytes
    });
    // One word alone can be a part of anything.
    let words: Vec<_> = words.split(' ').collect();
    let texts = words.windows(3).map(|part| part.join(" "));
    let texts = texts.chain(["somebody".to_owned()]).map(String::into_bytes);
    let dump = fs::read_to_string(world.back_up("stolen.sql")).unwrap();
    assert!(dump.contains("COPY public.records"));
    let removals = fs::read_to_string(world.removal_log()).unwrap();
    let places = [
        ("dump", dump),
        ("log", world.server_log()),
        ("removal log", removals),
    ];
    for readable in secrets.chain(texts) {
        // Postgres writes bytes as hexadecimal numbers.
        let hex: String = readable.iter().map(|byte| format!("{byte:02x}")).collect();
        let base64 = URL_SAFE_NO_PAD.encode(&readable);
        let text = String::from_utf8(readable).unwrap_or_else(|_| hex.clone());
        for (place, content) in &places {
            let found = [&hex, &base64, &text]
                .iter()
                .any(|it| content.contains(*it));
            assert!(!found, "the {place} contains {text:?}");
        }
    }
}
