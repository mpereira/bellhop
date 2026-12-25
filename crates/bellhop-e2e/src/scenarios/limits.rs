use crate::world::World;

pub fn a_record_without_room_is_named_and_the_others_sync(world: &World) {
    world.set("account_devices", 5);
    world.set("record_bytes", 30_000);
    world.set("account_records", 3);
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("large.txt", &"x".repeat(40_000));
    for name in ["a.txt", "b.txt", "c.txt"] {
        laptop.write(name, "small");
    }
    let report = laptop.sync();
    assert_eq!(report["uploaded"], 3);
    assert_eq!(report["no_room"].to_string(), r#"["large.txt"]"#);
    laptop.write("a.txt", "an edit still has room");
    laptop.write("d.txt", "one too many");
    let report = laptop.sync();
    assert_eq!(report["uploaded"], 1);
    let mut without_room: Vec<_> = report["no_room"].as_array().unwrap().iter().collect();
    without_room.sort_by_key(|name| name.to_string());
    assert_eq!(without_room, ["d.txt", "large.txt"]);
    phone.sync();
    assert_eq!(phone.files().len(), 3);

    world.stop();
    world.set("record_bytes", 100_000);
    world.set("account_records", 5);
    world.start();
    world.settle(&[&laptop, &phone]);
    assert_eq!(phone.files().len(), 5);
}

pub fn an_account_has_no_room_for_another_device(world: &World) {
    // The laptop, the phone and the words.
    world.set("account_devices", 3);
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    let (tablet, (pairing, joining)) = world.start_to_pair(&laptop, "tablet");
    let said = pairing.finish().unwrap_err();
    assert!(
        said.contains("as many devices as the server allows"),
        "{said}"
    );
    world.tell("the time for the pairing is over");
    world.sql("UPDATE pairings SET expires_at = now()");
    let said = joining.finish().unwrap_err();
    assert!(
        said.contains("the pairing does not exist, has expired"),
        "{said}"
    );
    assert!(tablet.try_sync().is_err());

    laptop.write("a.txt", "one");
    world.settle(&[&laptop, &phone]);
    // A place that a removal frees can be used.
    laptop.run(&["remove", "phone"]).unwrap();
    let watch = world.pair(&laptop, "watch");
    world.settle(&[&laptop, &watch]);
}

pub fn too_many_requests_only_slow_a_device_down(world: &World) {
    // Each batch holds one file, so one sync needs more than a minute's worth.
    world.set("batch_writes", 1);
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    for number in 0..10 {
        laptop.write(&format!("{number}.txt"), "small");
    }
    world.stop();
    world.set("account_requests_per_minute", 6);
    let mut tries = 0;
    loop {
        // A new server counts from zero, like the next minute.
        world.start();
        tries += 1;
        let result = laptop.try_sync();
        world.stop();
        match result {
            Ok(_) => break,
            Err(said) => assert!(said.contains("too many requests"), "{said}"),
        }
        assert!(tries < 6, "the device does not get further");
    }
    assert!(tries > 1, "the limit did nothing");
    assert_eq!(world.number("SELECT counter FROM accounts"), 10);
}
