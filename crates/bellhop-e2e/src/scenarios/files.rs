use std::collections::BTreeSet;
use std::fs;

use crate::process::wait_until;
use crate::world::World;

/// More than one part of 4 MiB, and none like another.
fn picture(parts: usize) -> String {
    (0..parts * 4 * 1024 * 1024 / 8 + 1)
        .map(|at| format!("{at:08}"))
        .collect()
}

pub fn an_image_goes_to_another_device(world: &World) {
    world.with_files();
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("photo.jpg", &picture(1));
    laptop.write("small.png", "a small picture");
    laptop.write("note.txt", "a note");
    world.settle(&[&laptop, &phone]);
    assert_eq!(phone.files().len(), 3);

    let dump = fs::read_to_string(world.back_up("stolen.sql")).unwrap();
    assert!(dump.contains("COPY public.files"));
    for place in [dump, world.server_log(), world.garage.said()] {
        assert!(!place.contains("photo.jpg") && !place.contains("a small picture"));
    }
}

/// The paths of the parts that the store was asked to take, in order.
fn sent(world: &World) -> Vec<String> {
    let account = world.sql("SELECT encode(id, 'base64') FROM accounts");
    let account = account
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_");
    let start = format!(" PUT /bellhop/{account}/");
    let log = world.garage.said();
    let lines = log.lines().filter(|line| !line.contains("error"));
    let paths = lines.filter_map(|line| line.split_once(&start));
    paths
        .map(|(_, path)| path.split('?').next().unwrap().to_owned())
        .collect()
}

pub fn a_killed_upload_goes_on(world: &World) {
    const PARTS: usize = 9;
    world.with_files();
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("film.webp", &picture(PARTS - 1));
    let mut sync = laptop.start(&["sync"]);
    wait_until("some parts are up", || {
        sent(world).len() > 3 || sync.has_ended()
    });
    assert!(sync.kill(), "the upload was faster than its end");
    let before = sent(world).len();
    world.tell(&format!("killed, with {before} of {PARTS} parts"));
    assert!(before < PARTS);
    // It must not take the place of the one that has begun.
    laptop.write("another.png", "a small picture");
    world.settle(&[&laptop, &phone]);
    let sent = sent(world);
    assert_eq!(sent.iter().collect::<BTreeSet<_>>().len(), PARTS + 1);
    // Only the part that was on its way at the end goes twice.
    assert!(sent.len() <= PARTS + 2, "{sent:?}");
}

/// The backup is from before the uploads. One image changes before the device
/// hears of the restore.
pub fn an_image_outlives_a_restore(world: &World) {
    world.with_files();
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let backup = world.back_up("backup.sql");
    laptop.write("photo.jpg", "a picture");
    laptop.write("sea.jpg", "the sea");
    laptop.sync();
    world.stop();
    world.restore(&backup);
    world.server(&["restored"]).unwrap();
    laptop.write("sea.jpg", "the sea in winter");
    world.start();
    world.settle(&[&laptop]);
    let phone = world.pair(&laptop, "phone");
    world.settle(&[&laptop, &phone]);
    phone.has_kept(&["a picture", "the sea in winter"]);
}

pub fn a_server_without_files_still_syncs_the_rest(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("photo.jpg", "a picture");
    laptop.write("note.txt", "a note");
    let said = format!("{:?}", laptop.sync());
    assert!(said.contains("this server takes no files"), "{said}");
    phone.sync();
    assert_eq!(phone.files().into_keys().collect::<Vec<_>>(), ["note.txt"]);
    // The server gets a store later.
    world.stop();
    world.with_files();
    world.start();
    world.settle(&[&laptop, &phone]);
    phone.has_kept(&["a picture", "a note"]);
}
