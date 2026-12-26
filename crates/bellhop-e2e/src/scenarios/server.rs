use std::path::Path;

use crate::process::wait_until;
use crate::world::World;

pub fn it_starts_only_after_migrate(world: &World) {
    let said = world.server(&["serve"]).unwrap_err();
    assert!(said.contains("run `migrate` first"), "{said}");
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    laptop.write("a.txt", "one");
    assert_eq!(laptop.sync()["uploaded"], 1);
}

pub fn it_survives_a_database_that_goes_away(world: &World) {
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    laptop.write("a.txt", "one");
    laptop.sync();
    world.tell("the database refuses connections");
    world.sql_from_outside("ALTER DATABASE THIS ALLOW_CONNECTIONS false");
    world.sql_from_outside(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'THIS'",
    );
    laptop.write("a.txt", "two");
    let said = laptop.try_sync().unwrap_err();
    assert!(said.contains("the server cannot answer now"), "{said}");
    assert_eq!(world.health(), Some(503));

    world.tell("the database is back");
    world.sql_from_outside("ALTER DATABASE THIS ALLOW_CONNECTIONS true");
    wait_until("the server is healthy again", || {
        world.health() == Some(200)
    });
    assert_eq!(laptop.sync()["uploaded"], 1);
}

/// Takes the tables back to those of the first version, with the data that
/// devices put there, and then updates as `docs/server.md` says.
pub fn an_update_changes_the_tables_under_old_accounts(world: &World) {
    let migrations = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bellhop-server/migrations");
    world.migrate_and_start();
    let (laptop, _) = world.account("laptop");
    let phone = world.pair(&laptop, "phone");
    laptop.write("a.txt", "one");
    phone.write("b.txt", "one");
    world.settle(&[&laptop, &phone]);
    laptop.delete("a.txt");
    world.settle(&[&laptop, &phone]);
    world.stop();

    world.tell("the tables go back to the first version");
    // Its foreign key and its index go with the column.
    world.sql("ALTER TABLE pairings DROP COLUMN device_id");
    world.sql("ALTER TABLE pairings ALTER COLUMN expires_at SET NOT NULL");
    world.sql("ALTER TABLE devices DROP COLUMN last_synced");
    world.sql("ALTER TABLE accounts DROP COLUMN rows_sum");
    world.sql("DROP TABLE mark");
    std::fs::remove_file(world.removal_log().with_extension("mark")).unwrap();
    world.sql("DROP TABLE removals");
    world.sql("ALTER TABLE server DROP COLUMN has_removal_log");
    world.sql("ALTER TABLE server DROP COLUMN restored_at");
    world.sql("DROP TABLE files");
    world.sql("ALTER TABLE records DROP COLUMN file_id");
    world.sql("DELETE FROM _sqlx_migrations WHERE version > 1");
    let first = world.tables_from(&migrations.join("0001_first_tables.sql"));
    assert_eq!(world.tables(), first, "this is not the first version");
    for command in ["serve", "restored"] {
        let said = world.server(&[command]).unwrap_err();
        assert!(said.contains("run `migrate` first"), "{said}");
    }

    world.migrate_and_start();
    for device in [&laptop, &phone] {
        let report = device.sync();
        assert_eq!(
            (&report["uploaded"], &report["applied"]),
            (&0.into(), &0.into())
        );
        assert_eq!(report["unfinished"], false);
    }
    phone.write("c.txt", "from after the update");
    world.settle(&[&phone, &laptop]);
}
