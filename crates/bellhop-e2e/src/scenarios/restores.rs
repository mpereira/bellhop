use std::fs::File;

use crate::world::World;

pub fn a_restore_loses_no_edit(world: &World) {
    restore(world, &|it| it.stop(), true);
    assert!(!world.server_log().contains(NOTICED));
}

/// Who stops the server gets a mark that is newer than the backup.
pub fn a_restore_that_the_server_notices_loses_no_edit(world: &World) {
    restore(world, &|it| it.stop(), false);
    assert!(world.server_log().contains(NOTICED));
}

/// The backup is from the last hour, and the server had no time to leave a mark.
pub fn a_restore_that_nobody_notices_loses_no_edit(world: &World) {
    restore(world, &|it| it.kill_server(), false);
    assert!(!world.server_log().contains(NOTICED));
}

const NOTICED: &str = "the database is older than the removal log";

fn restore(world: &World, stop: &dyn Fn(&World), with_the_command: bool) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("plan.txt", "one");
    laptop.write("old.txt", "in the backup");
    world.settle(&[&laptop, &phone]);
    let backup = world.back_up("backup.sql");

    // Both have synced something that the backup does not know, and both have
    // something that no server has seen.
    phone.write("phone.txt", "new on the phone");
    phone.sync();
    laptop.write("plan.txt", "two from the laptop");
    laptop.sync();
    laptop.write("offline.txt", "not synced on the laptop");
    phone.write("plan.txt", "three from the phone");
    stop(world);
    world.restore(&backup);
    if with_the_command {
        world.server(&["restored"]).unwrap();
    }
    world.start();
    // The phone goes first and takes the number that the laptop's edit had.
    world.settle(&[&phone, &laptop]);
    laptop.has_kept(&[
        "two from the laptop",
        "three from the phone",
        "new on the phone",
        "not synced on the laptop",
        "in the backup",
    ]);
}

/// The laptop takes the deletion that wins, and the phone the edit. Then the
/// server goes back to the edit.
pub fn unnoticed_restores_in_a_row_come_to_rest(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("plan.txt", "one");
    world.settle(&[&laptop, &phone]);
    let first = world.back_up("first.sql");
    laptop.write("plan.txt", "two");
    laptop.sync();
    let edited = world.back_up("edited.sql");
    let restore_unnoticed = |backup| {
        world.kill_server();
        world.restore(backup);
        world.start();
    };

    restore_unnoticed(&first);
    phone.delete("plan.txt");
    phone.sync();
    laptop.delete("plan.txt");
    laptop.sync();
    restore_unnoticed(&edited);
    phone.sync();
    // It refuses the old row once, and reports it.
    laptop.sync();
    // This fails when they do not come to rest.
    world.settle(&[&laptop, &phone]);
    assert_eq!(phone.files()["plan.txt"], "two");
}

pub fn a_device_removed_after_the_backup_stays_out(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("a.txt", "one");
    world.settle(&[&laptop, &phone]);
    let backup = world.back_up("backup.sql");
    laptop.run(&["remove", "phone"]).unwrap();
    laptop.write("a.txt", "two");
    laptop.sync();

    world.stop();
    world.restore(&backup);
    assert_eq!(world.number("SELECT count(*) FROM devices"), 3);
    world.server(&["restored"]).unwrap();
    world.start();
    let said = phone.try_sync().unwrap_err();
    assert!(said.contains("does not know this device"), "{said}");
    world.settle(&[&laptop]);
    assert_eq!(laptop.files()["a.txt"], "two");
}

pub fn a_restore_without_the_removal_log_leaves_only_the_words(world: &World) {
    world.migrate_and_start();
    let (laptop, words) = world.account("laptop");
    laptop.write("a.txt", "one");
    laptop.sync();
    let backup = world.back_up("backup.sql");
    world.stop();
    world.tell("the removal log is lost with the disk");
    std::fs::remove_file(world.removal_log()).unwrap();
    world.restore(&backup);
    let said = world.server(&["restored"]).unwrap_err();
    assert!(said.contains("must stay removed"), "{said}");
    world.server(&["restored", "--removal-log-lost"]).unwrap();
    File::create(world.removal_log()).unwrap();
    world.start();
    let said = laptop.try_sync().unwrap_err();
    assert!(said.contains("does not know this device"), "{said}");
    let new = world.recover("new", &words, &[]).unwrap();
    new.sync();
    assert_eq!(new.files(), laptop.files());
}
