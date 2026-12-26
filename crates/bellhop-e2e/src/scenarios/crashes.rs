use std::fs;

use crate::process::wait_until;
use crate::world::{Device, World};

fn rows(world: &World) -> u64 {
    world.number("SELECT count(*) FROM records")
}

/// Every write that the server ever took from the account.
fn writes(world: &World) -> u64 {
    world.number("SELECT counter FROM accounts")
}

fn write_many(device: &Device, count: usize) {
    for number in 0..count {
        fs::write(
            device.folder.join(format!("{number:03}.txt")),
            format!("file {number}"),
        )
        .unwrap();
    }
}

pub fn a_device_dies_while_it_applies_changes(world: &World) {
    const FILES: usize = 300;
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    laptop.write("plan.txt", "first");
    let phone = world.pair(&laptop, "phone");
    world.settle(&[&laptop, &phone]);
    write_many(&laptop, FILES);
    laptop.write("plan.txt", "the laptop's plan");
    phone.write("plan.txt", "the phone's plan");
    laptop.sync();

    let mut deaths = 0;
    for files in [2, FILES / 3, FILES * 2 / 3] {
        let before = phone.files().len();
        let mut sync = phone.start(&["sync"]);
        wait_until("the phone has more files", || {
            phone.files().len() > files || sync.has_ended()
        });
        let killed = sync.kill();
        let there = phone.files().len();
        world.tell(&format!("killed: {killed}, with {there} files"));
        deaths += usize::from(killed && before < there && there < FILES);
    }
    assert!(deaths > 0, "the phone was always faster than its death");
    world.settle(&[&phone, &laptop]);
    phone.has_kept(&["the laptop's plan", "the phone's plan"]);
    // Both plans, and each other file once.
    assert_eq!(phone.files().len(), FILES + 2);
}

pub fn a_device_dies_before_it_hears_the_answer(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    // The first request of a day writes the day, and must not be the one that waits.
    laptop.sync();
    write_many(&laptop, 20);
    let hold = world.hold_writes();
    let sync = laptop.start(&["sync"]);
    world.wait_for_held_write();
    assert_eq!(rows(world), 0);
    // It stands still while the server commits and answers, and then dies.
    sync.signal("STOP");
    drop(hold);
    wait_until("the server has the rows", || rows(world) == 20);
    assert!(sync.kill());
    world.tell("the laptop is killed before it reads the answer");

    let phone = world.pair(&laptop, "phone");
    world.settle(&[&laptop, &phone]);
    assert_eq!(phone.files().len(), 20);
    assert_eq!(writes(world), 20);
    let log = world.server_log();
    let sent = log.lines().filter(|line| line.contains("call=\"records\""));
    assert_eq!(sent.count(), 1, "the batch was sent again");
}

pub fn the_server_dies_in_the_middle_of_a_write(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("000.txt", "from before");
    world.settle(&[&laptop, &phone]);
    write_many(&laptop, 20);
    let hold = world.hold_writes();
    let sync = laptop.start(&["sync"]);
    world.wait_for_held_write();
    world.kill_server();
    let said = sync.finish().unwrap_err();
    assert!(said.contains("no answer from the server"), "{said}");
    drop(hold);
    world.wait_for_no_connection();
    assert_eq!((rows(world), writes(world)), (1, 1));

    world.start();
    world.settle(&[&laptop, &phone]);
    assert_eq!(phone.files().len(), 20);
    assert_eq!((rows(world), writes(world)), (20, 21));
}

pub fn a_server_that_is_stopped_finishes_its_answer(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    // The first request of a day writes the day, and must not be the one that waits.
    laptop.sync();
    write_many(&laptop, 20);
    let hold = world.hold_writes();
    let sync = laptop.start(&["sync"]);
    world.wait_for_held_write();
    world.ask_to_stop();
    wait_until("the server takes nobody new", || world.health().is_none());
    drop(hold);
    let said = sync.finish().unwrap();
    assert!(said.contains("\"uploaded\":20"), "{said}");
    world.wait_for_stop();
    assert_eq!(rows(world), 20);
}
