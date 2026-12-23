//! What only a real database shows. See `conformance.rs` for when it runs.

mod common;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use bellhop_protocol::ids::{
    AccountId, BatchId, Bytes, CollectionId, DeviceId, RecordId, Token, WriteId,
};
use bellhop_protocol::wire::{
    Answer, Call, Changes, DeviceState, NewAccount, NewDevice, RaiseEpoch, Refusal, Version, Write,
    WriteBatch, WriteResult,
};
use bellhop_sync::{CallError, Transport};
use common::{Postgres, Server, transport};
use serde::de::DeserializeOwned;
use sqlx::Row;

fn ask<T: DeserializeOwned>(server: &dyn Transport, token: &Token, call: &Call) -> Answer<T> {
    serde_json::from_slice(&server.send(Some(token), call).unwrap()).unwrap()
}

fn device(token: &Token) -> NewDevice {
    NewDevice {
        id: DeviceId::random(),
        token: token.hash(),
        bundle: Bytes(b"keys".to_vec()),
    }
}

/// An account with this many devices. The server takes all but the first for
/// recovery words.
fn account(server: &Postgres, devices: usize) -> (AccountId, Vec<(DeviceId, Token)>) {
    let tokens: Vec<_> = (0..devices).map(|_| Token::random()).collect();
    let create = NewAccount {
        invite: server.invite(),
        account: AccountId::random(),
        devices: tokens.iter().map(device).collect(),
    };
    let ids: Vec<_> = create.devices.iter().map(|device| device.id).collect();
    let account = create.account;
    server.send(None, &Call::CreateAccount(create)).unwrap();
    (account, ids.into_iter().zip(tokens).collect())
}

fn batch(server: &dyn Transport, token: &Token, record: [u8; 32]) -> Call {
    let state: Answer<DeviceState> = ask(server, token, &Call::DeviceState);
    Call::Write(WriteBatch {
        id: BatchId::random(),
        previous: state.value.last_batch.map(|last| last.id),
        generation: state.generation,
        writes: vec![Write {
            collection: CollectionId([1; 32]),
            record: RecordId(record),
            base: None,
            write_id: WriteId::random(),
            key_epoch: state.key_epoch,
            deleted: false,
            ciphertext: Bytes(vec![7; 20]),
        }],
    })
}

fn signs_in(server: &dyn Transport, token: &Token) -> bool {
    match server.send(Some(token), &Call::DeviceState) {
        Ok(_) => true,
        Err(CallError::Refused(Refusal::Unauthorized)) => false,
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn of_100_simultaneous_writes_to_one_record_one_wins() {
    let Some(server) = Postgres::new(|config| config.account_devices = 100) else {
        return;
    };
    let (_, devices) = account(&server, 100);
    let calls: Vec<_> = devices
        .iter()
        .map(|(_, token)| (token, batch(&server, token, [9; 32])))
        .collect();
    let results: Vec<WriteResult> = std::thread::scope(|scope| {
        let threads: Vec<_> = calls
            .iter()
            .map(|(token, call)| {
                let server = &server;
                scope.spawn(move || ask::<Vec<WriteResult>>(server, token, call).value[0])
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let won = results
        .iter()
        .filter(|result| matches!(result, WriteResult::Accepted { seq: 1 }))
        .count();
    let lost = results
        .iter()
        .filter(|result| matches!(result, WriteResult::Stale { current: Some(_) }))
        .count();
    assert_eq!((won, lost), (1, 99));
}

#[test]
fn a_reader_never_sees_a_number_before_a_lower_one() {
    let Some(server) = Postgres::new(|config| {
        config.account_records = 10_000;
        config.account_bytes = 10_000_000;
        config.page_rows = 1000;
    }) else {
        return;
    };
    let (_, devices) = account(&server, 5);
    let writing = AtomicBool::new(true);
    std::thread::scope(|scope| {
        let writers: Vec<_> = devices[1..]
            .iter()
            .map(|(_, token)| {
                let server = &server;
                scope.spawn(move || {
                    for _ in 0..50 {
                        let call = batch(server, token, bellhop_protocol::ids::random());
                        ask::<Vec<WriteResult>>(server, token, &call);
                    }
                })
            })
            .collect();
        scope.spawn(|| {
            // Every record is written once, so a cursor must meet every number.
            let mut cursor = 0;
            loop {
                let last_look = !writing.load(Ordering::SeqCst);
                let call = Call::Changes { after: cursor };
                let page: Answer<Changes> = ask(&server, &devices[0].1, &call);
                for row in page.value.rows {
                    assert_eq!(row.seq, cursor + 1, "a gap");
                    cursor = row.seq;
                }
                if last_look {
                    break;
                }
            }
            assert_eq!(cursor, 200);
        });
        for writer in writers {
            writer.join().unwrap();
        }
        writing.store(false, Ordering::SeqCst);
    });
}

#[test]
fn a_restore_keeps_removed_devices_and_deleted_accounts_out() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 2);
    let (_, other) = account(&server, 1);
    let [(a, token_a), (words, token_words)] = &devices[..] else {
        unreachable!()
    };
    let (c, token_c) = (DeviceId::random(), Token::random());
    let bundles = || vec![(*a, Bytes::default()), (*words, Bytes::default())];
    let add = RaiseEpoch {
        from: 1,
        to: 2,
        add: Some(NewDevice {
            id: c,
            token: token_c.hash(),
            bundle: Bytes::default(),
        }),
        remove: Vec::new(),
        bundles: bundles(),
    };
    ask::<()>(&server, token_a, &Call::RaiseEpoch(add));
    // A copy of the tables stands for the backup.
    server.execute("CREATE TABLE old_accounts AS TABLE accounts");
    server.execute("CREATE TABLE old_devices AS TABLE devices");
    let raise = RaiseEpoch {
        from: 2,
        to: 3,
        add: None,
        remove: vec![c],
        bundles: bundles(),
    };
    ask::<()>(&server, token_a, &Call::RaiseEpoch(raise));
    ask::<()>(&server, &other[0].1, &Call::DeleteAccount);
    assert!(!signs_in(&server, &token_c));

    let restore = || {
        server.execute("TRUNCATE accounts CASCADE");
        server.execute("INSERT INTO accounts TABLE old_accounts");
        server.execute("INSERT INTO devices TABLE old_devices");
    };
    restore();
    assert!(signs_in(&server, &token_c), "the backup has the device");
    let before: Answer<DeviceState> = ask(&server, token_a, &Call::DeviceState);
    server.new_generation();
    let after: Answer<DeviceState> = ask(&server, token_a, &Call::DeviceState);
    assert_ne!(before.generation, after.generation);
    // The key that c does not have has number 3, so nothing may use number 2.
    assert_eq!((before.key_epoch, after.key_epoch), (2, 3));
    assert_eq!(after.value.bundle.key_epoch, 2);
    assert!(!signs_in(&server, &token_c));
    assert!(!signs_in(&server, &other[0].1));

    // Without the log, only the recovery words are left.
    restore();
    server
        .runtime
        .block_on(server.store.restored(None))
        .unwrap();
    assert!(!signs_in(&server, token_a));
    assert!(!signs_in(&server, &token_c));
    assert!(signs_in(&server, token_words));
}

#[test]
fn the_command_does_not_finish_a_restore_without_the_log() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let file = server.config.removal_log.with_file_name("config.toml");
    let config = format!(
        r#"
        listen = "127.0.0.1:0"
        database_url = "{}"
        database_connections = 2
        removal_log = "{}"
        batch_writes = 1
        batch_bytes = 1
        record_bytes = 1
        page_rows = 1
        page_bytes = 1
        account_records = 1
        account_bytes = 1
        account_devices = 1
        account_requests_per_minute = 1
        anonymous_requests_per_minute = 1
        pairing_seconds = 1
        invite_days = 1
        "#,
        server.config.database_url,
        server.config.removal_log.display()
    );
    std::fs::write(&file, &config).unwrap();
    let run = |arguments: &[&str]| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_bellhop-server"))
            .arg("--config")
            .arg(&file)
            .args(arguments)
            .output()
            .unwrap();
        let said = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        (output.status.success(), said)
    };
    let generation = || server.runtime.block_on(server.store.generation()).unwrap();
    let before = generation();
    let (done, said) = run(&["restored"]);
    assert!(!done && said.contains("must stay removed"), "{said}");
    assert_eq!(generation(), before);
    // `serve` makes the log of a new server, so that it is there for a restore.
    let open = || server.runtime.block_on(server.store.open_removal_log());
    open().unwrap();
    assert!(run(&["restored"]).0);
    account(&server, 1);
    open().unwrap();
    std::fs::remove_file(&server.config.removal_log).unwrap();
    let (served, said) = run(&["serve"]);
    assert!(!served && said.contains("is gone"), "{said}");
    assert_ne!(generation(), before);
    assert!(run(&["validate-config"]).0);

    std::fs::write(&file, config.replace("page_rows = 1", "")).unwrap();
    let (valid, said) = run(&["validate-config"]);
    assert!(!valid && said.contains("page_rows"), "{said}");
}

/// A replaced or deleted content must not stay anywhere in the tables.
#[test]
fn no_table_keeps_an_old_ciphertext() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 2);
    let mut base = None;
    let contents: [&[u8]; 3] = [b"first-content", b"second-content", b"marker"];
    for (index, content) in contents.into_iter().enumerate() {
        let token = &devices[0].1;
        let mut call = batch(&server, token, [1; 32]);
        if let Call::Write(batch) = &mut call {
            batch.writes[0].base = base;
            batch.writes[0].deleted = index == 2;
            batch.writes[0].ciphertext = Bytes(content.to_vec());
            let write_id = batch.writes[0].write_id;
            let results: Answer<Vec<WriteResult>> = ask(&server, token, &call);
            let WriteResult::Accepted { seq } = results.value[0] else {
                panic!("{results:?}")
            };
            base = Some(Version { seq, write_id });
        }
        let stale = batch(&server, &devices[1].1, [1; 32]);
        ask::<Vec<WriteResult>>(&server, &devices[1].1, &stale);
    }
    // A row as text shows its bytes in hexadecimal.
    let found = |content: &[u8]| -> i64 {
        let hex: String = content.iter().map(|byte| format!("{byte:02x}")).collect();
        let sql = "SELECT (SELECT count(*) FROM records r WHERE strpos(r::text, $1) > 0)
                        + (SELECT count(*) FROM devices d WHERE strpos(d::text, $1) > 0)
                        + (SELECT count(*) FROM accounts a WHERE strpos(a::text, $1) > 0)
                        + (SELECT count(*) FROM pairings p WHERE strpos(p::text, $1) > 0)";
        let count = sqlx::query_scalar(sql).bind(hex).fetch_one(&server.pool);
        server.runtime.block_on(count).unwrap()
    };
    assert_eq!(contents.map(found), [0, 0, 1]);
}

#[test]
fn a_purge_deletes_what_has_expired() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let open = || ask::<bellhop_protocol::wire::Slot>(&server, &devices[0].1, &Call::OpenPairing);
    let purge = || server.runtime.block_on(server.store.purge()).unwrap();
    open();
    server.invite();
    assert_eq!(purge(), 0);
    server.execute("UPDATE pairings SET expires_at = now()");
    server.execute("UPDATE invites SET expires_at = now()");
    open();
    assert_eq!(purge(), 2);
}

#[test]
fn an_account_and_strangers_have_a_limit_of_requests() {
    let Some(server) = Postgres::new(|config| {
        config.account_requests_per_minute = 5;
        config.anonymous_requests_per_minute = 4;
    }) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let (_, others) = account(&server, 1);
    let limited = |token: Option<&Token>| {
        let answers = (0..12).map(|_| server.send(token, &Call::DeviceState));
        let refused = answers
            .filter(|answer| matches!(answer, Err(CallError::Refused(Refusal::RateLimited))))
            .count();
        refused > 0
    };
    assert!(limited(Some(&devices[0].1)));
    assert!(
        signs_in(&server, &others[0].1),
        "another account still works"
    );
    assert!(limited(None));
    assert!(limited(Some(&Token::random())));
    assert!(signs_in(&server, &others[0].1));
}

#[test]
fn a_page_ends_before_it_grows_too_large() {
    let Some(server) = Postgres::new(|config| {
        config.page_rows = 100;
        config.page_bytes = 50;
    }) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let token = &devices[0].1;
    for record in 0..5 {
        let call = batch(&server, token, [record; 32]);
        ask::<Vec<WriteResult>>(&server, token, &call);
    }
    let page: Answer<Changes> = ask(&server, token, &Call::Changes { after: 0 });
    assert_eq!((page.value.rows.len(), page.value.more), (2, true));
}

#[test]
fn a_body_that_is_too_large_or_not_json_is_refused() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let mut call = batch(&server, &devices[0].1, [1; 32]);
    if let Call::Write(batch) = &mut call {
        batch.writes[0].ciphertext = Bytes(vec![0; 200_000]);
    }
    let answer = transport(&server.url).send(Some(&devices[0].1), &call);
    assert!(matches!(answer, Err(CallError::Refused(Refusal::TooLarge))));
}

/// An account from before the sum gets the one that the server would have.
#[test]
fn the_migration_adds_up_the_rows_that_are_there() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    for record in 0..3 {
        let call = batch(&server, &devices[0].1, [record; 32]);
        ask::<Vec<WriteResult>>(&server, &devices[0].1, &call);
    }
    let sums = || -> Vec<Vec<u8>> {
        let rows = sqlx::query("SELECT rows_sum FROM accounts").fetch_all(&server.pool);
        let rows = server.runtime.block_on(rows).unwrap();
        rows.iter().map(|row| row.get("rows_sum")).collect()
    };
    let kept = sums();
    assert_ne!(kept, [vec![0; 16]]);
    server.execute("UPDATE accounts SET rows_sum = decode(repeat('00', 16), 'hex')");
    let migration = include_str!("../migrations/0002_rows_sum.sql");
    server.execute(&migration[migration.find("UPDATE").unwrap()..]);
    assert_eq!(sums(), kept);
}

/// `schema.sql` is what people read, and the migrations are what runs.
#[test]
fn the_migrations_lead_to_the_schema() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let describe = || -> HashSet<String> {
        let rows = server.runtime.block_on(
            sqlx::query(
                "SELECT format('%s.%s %s %s %s', c.relname, a.attname,
                               format_type(a.atttypid, a.atttypmod), a.attnotnull,
                               pg_get_expr(d.adbin, d.adrelid)) AS line
                 FROM pg_attribute a
                 JOIN pg_class c ON c.oid = a.attrelid
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                 WHERE c.relnamespace = current_schema()::regnamespace AND c.relkind = 'r'
                   AND a.attnum > 0 AND NOT a.attisdropped AND c.relname <> '_sqlx_migrations'
                 UNION ALL
                 SELECT format('%s %s %s', conrelid::regclass, conname,
                               pg_get_constraintdef(oid))
                 FROM pg_constraint
                 WHERE connamespace = current_schema()::regnamespace
                   AND conrelid::regclass::text <> '_sqlx_migrations'
                 UNION ALL
                 SELECT regexp_replace(indexdef, ' ON [^ ]+\\.', ' ON ') FROM pg_indexes
                 WHERE schemaname = current_schema() AND tablename <> '_sqlx_migrations'",
            )
            .fetch_all(&server.pool),
        );
        rows.unwrap().iter().map(|row| row.get("line")).collect()
    };
    let migrated = describe();
    assert!(migrated.len() > 40);
    server.execute(
        "DROP TABLE server, devices, records, pairings, invites, accounts, _sqlx_migrations",
    );
    server.runtime.block_on(async {
        let schema = include_str!("../schema.sql");
        sqlx::raw_sql(schema).execute(&server.pool).await.unwrap();
    });
    assert_eq!(migrated, describe());
}
