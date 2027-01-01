//! What only a real database shows. See `conformance.rs` for when it runs.

mod common;

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write as _};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bellhop_protocol::file::Padded;
use bellhop_protocol::ids::{
    AccountId, BatchId, Bytes, CollectionId, DeviceId, FileId, PartHash, RecordId, Token, WriteId,
};
use bellhop_protocol::wire::{
    Answer, Call, Changes, DeviceState, FileCall, FinishPairing, NewAccount, NewDevice,
    OpenedPairing, RaiseEpoch, Refusal, Version, Write, WriteBatch, WriteResult,
};
use bellhop_server::config::Config;
use bellhop_server::removals::{self, Removal};
use bellhop_sync::internal::CallError;
use common::{Caller, Postgres, Server, files, over_http, put, stored};
use serde::de::DeserializeOwned;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

fn ask<T: DeserializeOwned>(server: &dyn Caller, token: &Token, call: &Call) -> Answer<T> {
    serde_json::from_slice(&server.send(Some(token), call).unwrap()).unwrap()
}

fn device(token: &Token) -> NewDevice {
    NewDevice {
        id: DeviceId::random(),
        token: token.hash(),
        recovery: false,
        bundle: Bytes(b"keys".to_vec()),
    }
}

/// An account with this many devices. The server takes all but the first for
/// recovery words.
fn account(server: &Postgres, devices: usize) -> (AccountId, Vec<(DeviceId, Token)>) {
    let tokens: Vec<_> = (0..devices).map(|_| Token::random()).collect();
    let mut create = NewAccount {
        invite: server.invite(),
        account: AccountId::random(),
        devices: tokens.iter().map(device).collect(),
    };
    // Every device after the first one stands for recovery words.
    for words in create.devices.iter_mut().skip(1) {
        words.recovery = true;
    }
    let ids: Vec<_> = create.devices.iter().map(|device| device.id).collect();
    let account = create.account;
    server.send(None, &Call::CreateAccount(create)).unwrap();
    (account, ids.into_iter().zip(tokens).collect())
}

fn batch(server: &dyn Caller, token: &Token, record: [u8; 32]) -> Call {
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
            file_id: None,
            ciphertext: Bytes(vec![7; 20]),
        }],
    })
}

fn signs_in(server: &dyn Caller, token: &Token) -> bool {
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
                let call = Call::Changes {
                    after: cursor,
                    bytes: u64::MAX,
                };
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
            recovery: false,
            bundle: Bytes::default(),
        }),
        remove: Vec::new(),
        bundles: bundles(),
    };
    ask::<()>(&server, token_a, &Call::RaiseEpoch(add));
    back_up(&server);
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

    restore(&server);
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
    restore(&server);
    server
        .runtime
        .block_on(server.store.restored(true))
        .unwrap();
    assert!(!signs_in(&server, token_a));
    assert!(!signs_in(&server, &token_c));
    assert!(signs_in(&server, token_words));
}

/// The command of the operator does what `Call::DeleteAccount` does. An id can
/// start with a hyphen, and is no option then.
#[test]
fn an_operator_deletes_an_account_as_its_own_device_does() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (file, _) = config_file(&server);
    let delete = |account: AccountId| {
        let mut program = Command::new(env!("CARGO_BIN_EXE_bellhop-server"));
        program.arg("--config").arg(&file).arg("delete-account");
        let output = program.arg(account.to_text()).output().unwrap();
        let said = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        (output.status.success(), said)
    };
    let tokens = [Token::random(), Token::random()];
    let create = NewAccount {
        invite: server.invite(),
        account: AccountId([0xfb; 16]),
        devices: tokens.iter().map(device).collect(),
    };
    let first = create.account;
    assert!(first.to_text().starts_with('-'));
    server.send(None, &Call::CreateAccount(create)).unwrap();
    let (second, others) = account(&server, 1);
    let (_, bystander) = account(&server, 1);
    write(&server, &tokens[0], 1);
    back_up(&server);

    let log = &server.config.removal_log;
    let away = log.with_extension("away");
    std::fs::rename(log, &away).unwrap();
    let (deleted, said) = delete(first);
    assert!(!deleted && said.contains("removals"), "{said}");
    assert!(signs_in(&server, &tokens[0]), "nothing without the log");
    std::fs::rename(&away, log).unwrap();

    let (deleted, said) = delete(first);
    assert!(deleted && said.contains("1 records, 20 bytes"), "{said}");
    let noted = removals::read(log).unwrap();
    assert_eq!(noted, [Removal::Account(first)], "before anybody else asks");
    // As if it had stopped before the log had the line.
    let line = std::fs::read_to_string(log).unwrap();
    std::fs::write(log, "").unwrap();
    let waits = sqlx::query("INSERT INTO removals VALUES ($1)").bind(line);
    let waits = waits.execute(&server.pool);
    server.runtime.block_on(waits).unwrap();
    let (deleted, said) = delete(first);
    assert!(!deleted && said.contains("no account"), "{said}");
    assert_eq!(removals::read(log).unwrap(), noted);

    ask::<()>(&server, &others[0].1, &Call::DeleteAccount);
    let both = [Removal::Account(first), Removal::Account(second)];
    let gone = || {
        assert_eq!(removals::read(log).unwrap(), both);
        for token in tokens.iter().chain([&others[0].1]) {
            assert!(!signs_in(&server, token));
        }
        assert!(signs_in(&server, &bystander[0].1));
    };
    gone();
    restore(&server);
    server.new_generation();
    gone();
}

/// The backup has only the old words. The new ones come back with the keys of
/// the last change, and not with those from when they were made.
#[test]
fn a_restore_keeps_the_words_that_replaced_others() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 2);
    let [(a, token_a), (old, token_old)] = &devices[..] else {
        unreachable!()
    };
    let backup = |name: &str| {
        for table in ["accounts", "devices"] {
            server.execute(format!("CREATE TABLE {name}_{table} AS TABLE {table}").leak());
        }
    };
    let restore = |name: &str| {
        server.execute("TRUNCATE accounts CASCADE");
        for table in ["accounts", "devices"] {
            server.execute(format!("INSERT INTO {table} TABLE {name}_{table}").leak());
        }
        server.new_generation();
    };
    backup("first");
    let token = Token::random();
    let new = NewDevice {
        recovery: true,
        ..device(&token)
    };
    let keys = |text: &str| Bytes(text.into());
    let mut raise = RaiseEpoch {
        from: 1,
        to: 2,
        add: Some(new.clone()),
        remove: vec![*old],
        bundles: vec![(*a, keys("second"))],
    };
    ask::<()>(&server, token_a, &Call::RaiseEpoch(raise.clone()));
    backup("second");
    (raise.from, raise.to, raise.add) = (2, 3, None);
    raise.remove.clear();
    raise.bundles = vec![(*a, keys("third")), (new.id, keys("third"))];
    ask::<()>(&server, token_a, &Call::RaiseEpoch(raise));
    backup("third");
    for name in ["first", "second", "third"] {
        restore(name);
        assert!(!signs_in(&server, token_old), "{name}");
        let state: Answer<DeviceState> = ask(&server, &token, &Call::DeviceState);
        assert_eq!(state.key_epoch, 3);
        let bundle = state.value.bundle;
        assert_eq!((bundle.key_epoch, bundle.sealed), (3, keys("third")));
    }
}

/// Replaces the words of an account whose first device is `by`.
fn replace(
    server: &Postgres,
    by: &(DeviceId, Token),
    from: u32,
    old: DeviceId,
    new: &Token,
) -> DeviceId {
    let new = NewDevice {
        recovery: true,
        ..device(new)
    };
    let raise = RaiseEpoch {
        from,
        to: from + 1,
        add: Some(new.clone()),
        remove: vec![old],
        bundles: vec![(by.0, Bytes::default())],
    };
    ask::<()>(server, &by.1, &Call::RaiseEpoch(raise));
    new.id
}

/// The log can stop after any byte, and the backup can have the last line while
/// the log does not. Some words always work, and never two sets.
#[test]
fn a_restore_brings_back_only_the_last_words() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 2);
    back_up(&server);
    let [second, third] = [(); 2].map(|()| Token::random());
    let id = replace(&server, &devices[0], 1, devices[1].0, &second);
    let file = &server.config.removal_log;
    let first_line = std::fs::read(file).unwrap();
    replace(&server, &devices[0], 2, id, &third);
    let whole = std::fs::read(file).unwrap();
    let works = || {
        server.new_generation();
        [&devices[1].1, &second, &third].map(|token| signs_in(&server, token))
    };
    for end in 0..=whole.len() {
        std::fs::write(file, &whole[..end]).unwrap();
        restore(&server);
        // An editor can take the last end of a line away.
        let lines = [first_line.len(), whole.len()].map(|line| end + 1 >= line);
        let expected = match lines {
            [false, _] => [true, false, false],
            [_, false] => [false, true, false],
            _ => [false, false, true],
        };
        assert_eq!(works(), expected, "{end} bytes");
    }

    // Both lines waited, the last one came first, and then the file stopped.
    std::fs::write(file, &whole[first_line.len()..]).unwrap();
    restore(&server);
    assert_eq!(works(), [false, false, true]);

    std::fs::write(file, &first_line).unwrap();
    restore(&server);
    let line = str::from_utf8(&whole[first_line.len()..]).unwrap();
    let insert = sqlx::query("INSERT INTO removals VALUES ($1)").bind(line);
    let insert = insert.execute(&server.pool);
    server.runtime.block_on(insert).unwrap();
    assert_eq!(works(), [false, false, true]);
}

/// The log has the keys for the words in each line. Without a limit and without
/// `purge`, one account could fill the disk with them.
#[test]
fn an_account_adds_only_so_much_to_the_log() {
    let Some(server) = Postgres::new(|config| config.account_changes_per_day = 3) else {
        return;
    };
    let (account_id, devices) = account(&server, 2);
    let (other, others) = account(&server, 1);
    let change = |by: usize, from| {
        let raise = RaiseEpoch {
            from,
            to: from + 1,
            add: None,
            remove: Vec::new(),
            bundles: (devices.iter())
                .map(|(id, _)| (*id, Bytes(vec![7; 1000])))
                .collect(),
        };
        server.send(Some(&devices[by].1), &Call::RaiseEpoch(raise))
    };
    let refused = |answer| matches!(answer, Err(CallError::RateLimited(_)));
    for from in 1..4 {
        change(0, from).unwrap();
        // One that changes nothing does not count.
        assert!(!refused(change(0, from)));
    }
    assert!(refused(change(0, 4)));
    // Somebody with a stolen device cannot keep the owner's words from working.
    for from in 4..7 {
        change(1, from).unwrap();
    }
    assert!(refused(change(1, 7)));
    replace(&server, &others[0], 1, DeviceId::random(), &Token::random());

    let length = || server.config.removal_log.metadata().unwrap().len();
    let one_line = 1500;
    assert!(length() > 6 * 1300);
    back_up(&server);
    server.runtime.block_on(server.store.purge()).unwrap();
    assert!(length() < 2 * one_line, "{}", length());
    // What a restore needs is still there.
    restore(&server);
    server.execute("UPDATE accounts SET key_epoch = 1; DELETE FROM devices WHERE recovery");
    server.new_generation();
    let state: Answer<DeviceState> = ask(&server, &devices[1].1, &Call::DeviceState);
    assert_eq!((state.key_epoch, state.value.bundle.key_epoch), (7, 7));
    // Nothing is left of a deleted account but its end.
    ask::<()>(&server, &devices[0].1, &Call::DeleteAccount);
    server.runtime.block_on(server.store.purge()).unwrap();
    let log = removals::read(&server.config.removal_log).unwrap();
    assert!(
        matches!(&log[..], [Removal::Epoch { account, .. }, Removal::Account(gone)]
        if *account == other && *gone == account_id)
    );
}

/// The backup has them at the account that gave them up.
#[test]
fn a_restore_gives_words_to_the_account_that_has_them_now() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, one) = account(&server, 2);
    let (account_two, two) = account(&server, 2);
    back_up(&server);
    let last = Token::random();
    let second = replace(&server, &one[0], 1, one[1].0, &Token::random());
    replace(&server, &two[0], 1, two[1].0, &one[1].1);
    replace(&server, &one[0], 2, second, &last);
    let log = std::fs::read_to_string(&server.config.removal_log).unwrap();
    let lines: Vec<_> = log.split_inclusive('\n').collect();
    let [a, b, c] = lines[..] else { unreachable!() };
    // In other orders, twice, and without the line that says who gave them up.
    let cases = [vec![a, b, c], vec![c, b, a], vec![b, c], vec![c, b]];
    for (lines, times) in cases.iter().flat_map(|lines| [(lines, 1), (lines, 2)]) {
        std::fs::write(&server.config.removal_log, lines.repeat(times).concat()).unwrap();
        restore(&server);
        server.new_generation();
        let owner = server.runtime.block_on(server.store.account(&one[1].1));
        assert_eq!(owner.unwrap(), Some(account_two));
        assert!(signs_in(&server, &last) && !signs_in(&server, &two[1].1));
    }
}

/// The config of the program, for the same database and the same log.
fn config_file(server: &Postgres) -> (PathBuf, String) {
    let file = server.config.removal_log.with_file_name("config.toml");
    let config = format!(
        r#"
        listen = "127.0.0.1:0"
        database_url = "{}"
        database_connections = 2
        removal_log = "{}"
        batch_writes = 1
        batch_bytes = 330_000
        record_bytes = 30_000
        refused_request_bytes = 1_000_000
        page_rows = 1
        page_bytes = 1000
        account_records = 10
        account_bytes = 1000
        account_devices = 5
        account_requests_per_minute = 1000
        account_changes_per_day = 1000
        anonymous_requests_per_minute = 2000
        address_requests_per_minute = 1000
        client_address = "connection"
        log_clients = {}
        pairing_seconds = 1
        invite_days = 1
        "#,
        server.config.database_url,
        server.config.removal_log.display(),
        server.config.log_clients,
    );
    std::fs::write(&file, &config).unwrap();
    (file, config)
}

/// The program itself, so that a test can kill it.
struct Program {
    process: Child,
    url: String,
    /// It goes on to write there.
    said: BufReader<ChildStdout>,
}

impl Program {
    fn serve(server: &Postgres) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_bellhop-server"))
            .arg("--config")
            .arg(config_file(server).0)
            .arg("serve")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(process.stdout.take().unwrap());
        let address = said.by_ref().lines().map(Result::unwrap).find_map(|line| {
            let (_, address) = line.split_once("listening on ")?;
            Some(address.to_owned())
        });
        let url = format!("http://{}", address.unwrap());
        Self { process, url, said }
    }
}

impl Program {
    /// Asks it to stop, as systemd and Docker do. Returns what it said since it
    /// listens.
    fn stop(mut self) -> String {
        let id = self.process.id().to_string();
        let sent = Command::new("kill").args(["-TERM", &id]).status();
        assert!(sent.unwrap().success());
        assert!(self.process.wait().unwrap().success());
        let mut said = String::new();
        self.said.read_to_string(&mut said).unwrap();
        said
    }

    /// Sends anything, and returns the answer's status.
    fn send_raw(&self, start: &str, token: &str, body: &str) -> String {
        let address = self.url.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(address).unwrap();
        let length = body.len();
        let request = format!(
            "{start} HTTP/1.1\r\nHost: a\r\nAuthorization: Bearer {token}\r\n\
             Content-Length: {length}\r\nConnection: close\r\n\r\n{body}"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer.split(' ').nth(1).unwrap().to_owned()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }
}

/// Stops each deletion from a table until the lock is free. Then it goes on, or
/// fails, which for the database is a server that ended there.
struct Halt<'a> {
    server: &'a Postgres,
    lock: PgConnection,
    number: i64,
    table: &'static str,
}

impl<'a> Halt<'a> {
    /// `when` is either before the row leaves, or during the commit.
    fn new(server: &'a Postgres, table: &'static str, during_the_commit: bool) -> Self {
        Self::with(server, table, during_the_commit, "RAISE 'halted'")
    }

    fn with(
        server: &'a Postgres,
        table: &'static str,
        during_the_commit: bool,
        then: &str,
    ) -> Self {
        let number = i64::from(u32::from_be_bytes(bellhop_protocol::ids::random()) >> 1);
        let (kind, after) = if during_the_commit {
            ("CONSTRAINT TRIGGER", "AFTER DELETE")
        } else {
            ("TRIGGER", "BEFORE DELETE")
        };
        let deferred = if during_the_commit {
            "DEFERRABLE INITIALLY DEFERRED"
        } else {
            ""
        };
        let sql = format!(
            "CREATE FUNCTION halt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                PERFORM pg_advisory_xact_lock({number}); {then}; END $$;
             CREATE {kind} halt {after} ON {table} {deferred}
                FOR EACH ROW EXECUTE FUNCTION halt();"
        );
        let lock = server.runtime.block_on(async {
            sqlx::raw_sql(AssertSqlSafe(sql))
                .execute(&server.pool)
                .await
                .unwrap();
            let url = &server.config.database_url;
            let mut lock = PgConnection::connect(url).await.unwrap();
            let take = sqlx::query("SELECT pg_advisory_lock($1)").bind(number);
            take.execute(&mut lock).await.unwrap();
            lock
        });
        Self {
            server,
            lock,
            number,
            table,
        }
    }

    fn wait_until_reached(&self) {
        let waiting = "SELECT EXISTS (SELECT FROM pg_locks
                       WHERE locktype = 'advisory' AND NOT granted AND objid::bigint = $1)";
        for _ in 0..500 {
            let reached = sqlx::query_scalar(waiting).bind(self.number);
            if self
                .server
                .runtime
                .block_on(reached.fetch_one(&self.server.pool))
                .unwrap()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("nothing was deleted from {}", self.table);
    }

    fn end(mut self) {
        self.server.runtime.block_on(async {
            let free = sqlx::query("SELECT pg_advisory_unlock($1)").bind(self.number);
            free.execute(&mut self.lock).await.unwrap();
            // This waits for the transactions that were halted.
            let sql = format!("DROP TRIGGER halt ON {}; DROP FUNCTION halt()", self.table);
            sqlx::raw_sql(AssertSqlSafe(sql))
                .execute(&self.server.pool)
                .await
                .unwrap();
        });
    }
}

fn log(server: &Postgres) -> usize {
    removals::read(&server.config.removal_log).map_or(0, |log| log.len())
}

/// A copy of the tables stands for the backup.
fn back_up(server: &Postgres) {
    server.execute("CREATE TABLE old_accounts AS TABLE accounts");
    server.execute("CREATE TABLE old_devices AS TABLE devices");
}

fn restore(server: &Postgres) {
    server.execute("TRUNCATE accounts, removals CASCADE");
    server.execute("INSERT INTO accounts TABLE old_accounts");
    server.execute("INSERT INTO devices TABLE old_devices");
}

fn write(server: &dyn Caller, token: &Token, record: u8) {
    let call = batch(server, token, [record; 32]);
    let results: Answer<Vec<WriteResult>> = ask(server, token, &call);
    assert!(matches!(results.value[0], WriteResult::Accepted { .. }));
}

fn write_with_a_file(server: &Postgres, token: &Token, record: u8) {
    let (file, part) = (FileId::random(), [7; 4112]);
    let hash = PartHash::of(&part);
    let size = Padded::of(1);
    let _: Answer<Vec<u32>> = ask(server, token, &Call::File(FileCall::Reserve { file, size }));
    let parts = vec![(0, hash)];
    let links = Call::File(FileCall::Upload { file, parts });
    let links: Answer<Vec<String>> = ask(server, token, &links);
    assert_eq!(put(&links.value[0], &part, &hash), 200);
    let _: Answer<()> = ask(server, token, &Call::File(FileCall::Finish { file }));
    let Call::Write(mut batch) = batch(server, token, [record; 32]) else {
        panic!("not a write");
    };
    batch.writes[0].file_id = Some(file);
    let results: Answer<Vec<WriteResult>> = ask(server, token, &Call::Write(batch));
    assert!(matches!(results.value[0], WriteResult::Accepted { .. }));
}

fn removal(devices: &[(DeviceId, Token)], from: u32) -> Call {
    Call::RaiseEpoch(RaiseEpoch {
        from,
        to: from + 1,
        add: None,
        remove: vec![devices[2].0],
        bundles: devices[..2]
            .iter()
            .map(|(id, _)| (*id, Bytes::default()))
            .collect(),
    })
}

/// The rows of an account take a while to go. Without an answer the user goes
/// on with the account, and a restore must not delete it later.
#[test]
fn an_account_stays_when_the_client_gives_up_during_its_deletion() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let token = &devices[0].1;
    write(&server, token, 1);
    let halt = Halt::with(&server, "records", false, "RETURN OLD");
    let mut device = TcpStream::connect(server.url.strip_prefix("http://").unwrap()).unwrap();
    let token_text = token.to_text();
    write!(
        device,
        "DELETE /api/v1alpha1/account HTTP/1.1\r\nHost: a\r\n\
         Authorization: Bearer {token_text}\r\n\r\n"
    )
    .unwrap();
    // Only now, or a slow server has not begun with the rows.
    halt.wait_until_reached();
    drop(device);
    // The server notices that nobody waits any more.
    std::thread::sleep(Duration::from_secs(1));
    halt.end();
    assert_eq!(log(&server), 0);
    write(&server, token, 2);
    server.new_generation();
    let page: Answer<Changes> = ask(
        &server,
        token,
        &Call::Changes {
            after: 0,
            bytes: u64::MAX,
        },
    );
    assert_eq!(page.value.rows.len(), 2);
}

/// Else the log would name a device that is still there, and a key that nobody
/// has. After a restore every device would wait for that key.
#[test]
fn a_device_stays_when_the_database_fails_during_its_removal() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 3);
    let halt = Halt::new(&server, "devices", true);
    std::thread::scope(|scope| {
        let answer = scope.spawn(|| server.send(Some(&devices[0].1), &removal(&devices, 1)));
        halt.wait_until_reached();
        halt.end();
        assert!(answer.join().unwrap().is_err());
    });
    assert_eq!(log(&server), 0);
    server.new_generation();
    for (_, token) in &devices {
        let state: Answer<DeviceState> = ask(&server, token, &Call::DeviceState);
        assert_eq!(state.key_epoch, 1);
    }
}

/// Kills the program at each step of a removal. What the log then has, what it
/// has after the next start, and whether the removal holds after a restore.
#[test]
fn a_crash_at_any_step_leaves_a_log_that_is_true() {
    for (table, during_the_commit, after_the_crash, after_the_start, gone) in [
        ("records", false, 0, 0, false),
        // The account is gone, and the log does not know it yet.
        ("removals", false, 0, 1, true),
        // The log knows it, and the line is still in the database.
        ("removals", true, 1, 2, true),
    ] {
        let files = files();
        let Some(server) = Postgres::new(|config| config.files.clone_from(&files)) else {
            return;
        };
        let (_, devices) = account(&server, 1);
        let token = &devices[0].1;
        write(&server, token, 1);
        if files.is_some() {
            write_with_a_file(&server, token, 2);
        }
        server.back_up();
        let program = Program::serve(&server);
        let halt = Halt::new(&server, table, during_the_commit);
        let http = over_http(&program.url);
        std::thread::scope(|scope| {
            let answer = scope.spawn(|| http.send(Some(token), &Call::DeleteAccount));
            halt.wait_until_reached();
            drop(program);
            assert!(answer.join().unwrap().is_err(), "nobody was told");
        });
        halt.end();
        assert_eq!(log(&server), after_the_crash, "{table}");
        let program = Program::serve(&server);
        assert_eq!(log(&server), after_the_start, "{table}");
        assert_eq!(signs_in(&over_http(&program.url), token), !gone, "{table}");
        drop(program);
        server.put_back();
        server.new_generation();
        assert_eq!(signs_in(&server, token), !gone, "{table}");
        if let Some(files) = files {
            server.set_clock(31);
            server.runtime.block_on(server.store.purge()).unwrap();
            assert_eq!(stored(&files), usize::from(!gone), "{table}");
        }
    }
}

/// An account with a phone that is lost, whose removal gets no answer.
fn a_removal_without_an_answer(
    server: &Postgres,
    halt: &'static str,
) -> (RaiseEpoch, Token, Token) {
    let (_, devices) = account(server, 1);
    let (laptop, token) = &devices[0];
    let phone = Token::random();
    let mut raise = RaiseEpoch {
        from: 1,
        to: 2,
        add: Some(device(&phone)),
        remove: Vec::new(),
        bundles: vec![(*laptop, Bytes::default())],
    };
    ask::<()>(server, token, &Call::RaiseEpoch(raise.clone()));
    back_up(server);
    let phone_id = raise.add.take().unwrap().id;
    (raise.from, raise.to, raise.remove) = (2, 3, vec![phone_id]);
    let halt = Halt::new(server, halt, halt == "devices");
    std::thread::scope(|scope| {
        let answer = scope.spawn(|| server.send(Some(token), &Call::RaiseEpoch(raise.clone())));
        halt.wait_until_reached();
        halt.end();
        assert!(answer.join().unwrap().is_err(), "nobody was told");
    });
    (raise, devices.into_iter().next().unwrap().1, phone)
}

/// The database is lost after the removal and before the server gets another
/// request. The log does not have the new keys, but it knows who was to go.
#[test]
fn a_removed_device_stays_out_when_the_log_missed_its_line() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (mut raise, laptop, phone) = a_removal_without_an_answer(&server, "removals");
    raise.remove.clear();
    // The user tries again after the first restore, when the phone is gone already.
    // The same backup is needed a second time.
    for again in [true, false] {
        restore(&server);
        server.runtime.block_on(server.store.purge()).unwrap();
        server.new_generation();
        assert!(signs_in(&server, &laptop) && !signs_in(&server, &phone));
        if again {
            ask::<()>(&server, &laptop, &Call::RaiseEpoch(raise.clone()));
        }
    }
}

/// The removal did not happen, and the user did not ask again. The next change of
/// the devices says that the phone is still one of them.
#[test]
fn a_device_that_stayed_after_all_is_there_after_a_restore() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (mut raise, laptop, phone) = a_removal_without_an_answer(&server, "devices");
    assert!(signs_in(&server, &phone));
    raise
        .bundles
        .push((raise.remove.pop().unwrap(), Bytes::default()));
    ask::<()>(&server, &laptop, &Call::RaiseEpoch(raise));
    server.runtime.block_on(server.store.purge()).unwrap();
    restore(&server);
    server.new_generation();
    assert!(signs_in(&server, &phone));
}

/// The known gap G15. The test shows that it is there, and not that it is right.
#[test]
fn a_deleted_account_is_back_when_the_log_missed_its_line() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    back_up(&server);
    let halt = Halt::new(&server, "removals", false);
    std::thread::scope(|scope| {
        let answer = scope.spawn(|| server.send(Some(&devices[0].1), &Call::DeleteAccount));
        halt.wait_until_reached();
        halt.end();
        assert!(answer.join().unwrap().is_err(), "nobody was told");
    });
    // The database is lost before the server gets another request.
    restore(&server);
    server.new_generation();
    assert!(signs_in(&server, &devices[0].1));
}

/// A client asks again after an error, and would take "unknown" for "gone".
#[test]
fn nobody_hears_of_a_removal_that_the_log_does_not_have() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 3);
    let (_, other) = account(&server, 1);
    let log_file = &server.config.removal_log;
    let away = log_file.with_extension("away");
    let halt = Halt::new(&server, "removals", false);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| server.send(Some(&devices[0].1), &removal(&devices, 1)));
        halt.wait_until_reached();
        halt.end();
        assert!(first.join().unwrap().is_err());
    });
    // Now the log is lost. A new one would not have what this one had.
    std::fs::rename(log_file, &away).unwrap();
    for (_, token) in devices.iter().chain(&other) {
        let answer = server.send(Some(token), &Call::DeviceState);
        assert!(matches!(
            answer,
            Err(CallError::Refused(Refusal::Unavailable))
        ));
    }
    assert!(!log_file.exists());
    std::fs::rename(&away, log_file).unwrap();
    assert!(!signs_in(&server, &devices[2].1));
    assert_eq!(log(&server), 1);
    assert!(signs_in(&server, &devices[0].1));
}

/// The removal log is on another disk, and knows what the backup does not.
#[test]
fn a_server_notices_that_its_database_was_restored() {
    type Change = fn(&Postgres, &[(DeviceId, Token)]);
    let changes: [(Change, bool); 4] = [
        (|server, _| assert!(!server.notices_a_restore()), true),
        (
            |server, devices| {
                ask::<()>(server, &devices[0].1, &removal(devices, 1));
            },
            true,
        ),
        (
            |server, devices| {
                ask::<()>(server, &devices[0].1, &Call::DeleteAccount);
            },
            true,
        ),
        // Nothing says that this one is older.
        (|_, _| {}, false),
    ];
    for (change, noticed) in changes {
        let Some(server) = Postgres::new(|_| {}) else {
            return;
        };
        let (_, devices) = account(&server, 3);
        assert!(!server.notices_a_restore());
        server.back_up();
        change(&server, &devices);
        let generation = server.runtime.block_on(server.store.generation());
        server.put_back();
        assert_eq!(server.notices_a_restore(), noticed);
        let now = server.runtime.block_on(server.store.generation());
        assert_eq!(now.unwrap() != generation.unwrap(), noticed);
        // After the command there is nothing to notice.
        server.put_back();
        server.new_generation();
        assert!(!server.notices_a_restore());
        // Once is enough. Then the same backup comes again.
        assert!(!server.notices_a_restore());
        server.put_back();
        assert!(server.notices_a_restore());
        assert!(!server.notices_a_restore());
    }
}

/// The server notices the restore while it runs, and an account is deleted in the
/// same moment.
#[test]
fn a_restore_waits_for_the_changes_that_have_begun() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (id, devices) = account(&server, 1);
    server.runtime.block_on(async {
        let mut tx = server.pool.begin().await.unwrap();
        let me = "SELECT pg_backend_pid() FROM server FOR SHARE";
        let me: i32 = sqlx::query_scalar(me).fetch_one(&mut *tx).await.unwrap();
        let change = async {
            waits_for(&server, me).await;
            let line = serde_json::to_string(&Removal::Account(id)).unwrap() + "\n";
            let line = sqlx::query("INSERT INTO removals VALUES ($1)").bind(line);
            line.execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        };
        let (restored, ()) = tokio::join!(server.store.restored(false), change);
        restored.unwrap();
    });
    assert!(!signs_in(&server, &devices[0].1));
}

/// Who waits for this connection.
async fn waits_for(server: &Postgres, pid: i32) -> i32 {
    let waits = "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))";
    for _ in 0..500 {
        let waits = sqlx::query_scalar(waits).bind(pid);
        if let Some(who) = waits.fetch_optional(&server.pool).await.unwrap() {
            return who;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nobody waits");
}

/// Its time ends while the yes is on its way. The new device either hears that it is
/// in, or nobody adds it.
#[test]
fn a_yes_at_the_last_second_counts_for_both_or_for_none() {
    for (has_begun, again) in [(true, false), (false, false), (true, true), (false, true)] {
        let Some(server) = Postgres::new(|_| {}) else {
            return;
        };
        let (_, devices) = account(&server, 1);
        let (a, new) = (&devices[0], Token::random());
        let pairing = ask::<OpenedPairing>(&server, &a.1, &Call::OpenPairing).value;
        let join = Call::JoinPairing(pairing.id, Bytes(vec![1]));
        server.send(None, &join).unwrap();
        ask::<()>(
            &server,
            &a.1,
            &Call::AnswerPairing(pairing.id, Bytes(vec![2])),
        );
        let raise = RaiseEpoch {
            from: 1,
            to: 2,
            add: Some(device(&new)),
            remove: Vec::new(),
            bundles: vec![(a.0, Bytes::default())],
        };
        let message = Bytes(vec![3]);
        let yes = Call::FinishPairing(pairing.id, FinishPairing { raise, message });
        server.execute("UPDATE pairings SET expires_at = now() + interval '1 second'");

        // The yes changes the device after the pairing, and reads the account before it.
        let lock = if has_begun { "devices" } else { "accounts" };
        // The new device asks, or sends its message again.
        let read = if again {
            Call::JoinPairing(pairing.id, Bytes(vec![1]))
        } else {
            Call::ReadPairing(pairing.id)
        };
        let (said, heard) = server.runtime.block_on(async {
            let mut tx = server.pool.begin().await.unwrap();
            let lock = AssertSqlSafe(format!("SELECT pg_backend_pid() FROM {lock} FOR UPDATE"));
            let me = sqlx::query_scalar(lock).fetch_one(&mut *tx).await.unwrap();
            let others = async {
                let yes = waits_for(&server, me).await;
                tokio::time::sleep(Duration::from_millis(1100)).await;
                if !has_begun {
                    let heard = server.store.answer(None, read).await;
                    tx.commit().await.unwrap();
                    return heard;
                }
                let release = async {
                    waits_for(&server, yes).await;
                    tx.commit().await.unwrap();
                };
                tokio::join!(server.store.answer(None, read), release).0
            };
            tokio::join!(server.store.answer(Some(&a.1), yes), others)
        });
        assert_eq!((said.is_ok(), heard.is_ok()), (has_begun, has_begun));
        assert_eq!(signs_in(&server, &new), has_begun);
    }
}

/// It has no device in its row, so it still ends in time.
#[test]
fn a_pairing_that_finished_before_the_update_stays_for_its_minutes() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let open = || {
        ask::<OpenedPairing>(&server, &devices[0].1, &Call::OpenPairing)
            .value
            .id
    };
    let is_open = |pairing| server.send(None, &Call::ReadPairing(pairing)).is_ok();
    let pairing = open();
    server.execute("UPDATE pairings SET finish_message = 'keys'");
    open();
    assert!(is_open(pairing));
    server.expire_pairings();
    assert!(!is_open(pairing));
}

/// Also when the server has no time for it: only a device that has its keys asks.
#[test]
fn a_first_request_over_the_limit_ends_the_pairing() {
    let Some(server) = Postgres::new(|config| config.account_requests_per_minute = 1) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let new = Token::random();
    let pairing = ask::<OpenedPairing>(&server, &devices[0].1, &Call::OpenPairing).value;
    server.runtime.block_on(async {
        let let_in = "UPDATE devices SET token_hash = $1";
        let let_in = sqlx::query(let_in).bind(&new.hash().0[..]);
        let_in.execute(&server.pool).await.unwrap();
    });
    server.execute("UPDATE pairings SET expires_at = NULL, device_id = (SELECT id FROM devices)");
    let read = Call::ReadPairing(pairing.id);
    assert!(server.send(None, &read).is_ok());
    let refused = server.send(Some(&new), &Call::DeviceState);
    assert!(matches!(refused, Err(CallError::RateLimited(_))));
    assert!(server.send(None, &read).is_err());
}

/// Most restores start with a stop, and the backup can be from minutes before.
#[test]
fn a_server_that_stops_leaves_a_mark() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    account(&server, 1);
    let program = Program::serve(&server);
    server.back_up();
    program.stop();
    server.put_back();
    let generation = server.runtime.block_on(server.store.generation()).unwrap();
    let _program = Program::serve(&server);
    let now = server.runtime.block_on(server.store.generation()).unwrap();
    assert_ne!(now, generation);
    assert!(!server.notices_a_restore());
}

/// Whoever reads the log can tell what went wrong, and learns nothing that a
/// client keeps for itself. Who asked is there only on request.
#[test]
fn the_log_says_what_was_asked_and_no_secret() {
    for names in [false, true] {
        let Some(server) = Postgres::new(|config| config.log_clients = names) else {
            return;
        };
        let program = Program::serve(&server);
        let http = over_http(&program.url);
        let (account, (token, words)) = (AccountId::random(), (&Token::random(), &Token::random()));
        let mut devices = vec![device(token), device(words)];
        devices[1].recovery = true;
        let (laptop, paper) = (devices[0].id, devices[1].id);
        let create = Call::CreateAccount(NewAccount {
            invite: server.invite(),
            account,
            devices,
        });
        http.send(None, &create).unwrap();
        let raise = |from, add, remove: &[DeviceId], left: &[DeviceId]| {
            Call::RaiseEpoch(RaiseEpoch {
                from,
                to: from + 1,
                add,
                remove: remove.to_vec(),
                bundles: left.iter().map(|id| (*id, Bytes::default())).collect(),
            })
        };
        let phone = device(&Token::random());
        let id = phone.id;
        ask::<()>(&http, token, &raise(1, Some(phone), &[], &[laptop, paper]));
        ask::<Vec<WriteResult>>(&http, token, &batch(&http, token, [7; 32]));
        ask::<Changes>(
            &http,
            token,
            &Call::Changes {
                after: 0,
                bytes: u64::MAX,
            },
        );
        ask::<()>(&http, words, &raise(2, None, &[id], &[laptop, paper]));
        let pairing = ask::<OpenedPairing>(&http, token, &Call::OpenPairing)
            .value
            .id;
        assert!(http.send(None, &Call::ReadPairing(pairing)).is_ok());

        let text = token.to_text();
        for (start, status) in [
            ("GET /health", "200"),
            ("GET /private-words", "400"),
            ("GET /api/v1alpha1/private-words?private-words", "400"),
            ("PRIVATE-WORDS /api/v1alpha1/devices", "400"),
            ("PUT /api/v1alpha1/devices", "400"),
            ("POST /api/v1alpha1/records", "400"),
        ] {
            let body = "private-words";
            assert_eq!(program.send_raw(start, &text, body), status, "{start}");
        }
        let unknown = Token::random().to_text();
        assert_eq!(
            program.send_raw("GET /api/v1alpha1/devices", &unknown, ""),
            "401"
        );
        ask::<()>(&http, token, &Call::DeleteAccount);

        let said = program.stop();
        for secret in [&text, &unknown, &pairing.to_text(), &account.to_text()] {
            assert!(!said.contains(secret), "{said}");
        }
        assert!(!said.to_lowercase().contains("private-words"), "{said}");
        // Without the times, the sizes of the answers, and who asked.
        let who = format!(" account=\"{}\"", &account.to_text()[..8]);
        let mut named = (0, 0);
        let lines = said.lines().map(|line| {
            let line = line.split_once(" INFO ").expect(line).1;
            named.0 += usize::from(line.contains(&who));
            named.1 += usize::from(line.contains(" address=127.0.0.1"));
            let hidden = ["microseconds=", "bytes_out=", "account=", "address="];
            let parts = line.split(' ');
            let kept = parts.filter(|part| !hidden.iter().any(|it| part.starts_with(it)));
            kept.collect::<Vec<_>>().join(" ")
        });
        let lines: Vec<_> = lines.collect();
        let expected = [
            "an account was made",
            r#"method="POST" call="accounts" status=200 bytes_in=323"#,
            "a device was added",
            r#"method="POST" call="epochs" status=200 bytes_in=228"#,
            r#"method="GET" call="device" status=200 bytes_in=0"#,
            r#"method="POST" call="records" status=200 bytes_in=348 records=1"#,
            r#"method="GET" call="changes" status=200 bytes_in=0 records=1"#,
            "the recovery words were used",
            "a device was removed",
            r#"method="POST" call="epochs" status=200 bytes_in=136"#,
            r#"method="POST" call="pairings" status=200 bytes_in=0"#,
            r#"method="GET" call="pairings" status=200 bytes_in=0"#,
            r#"status=400 refusal="no_such_call" bytes_in=13"#,
            r#"status=400 refusal="no_such_call" bytes_in=13"#,
            r#"call="devices" status=400 refusal="wrong_method" bytes_in=13"#,
            r#"call="devices" status=400 refusal="wrong_method" bytes_in=13"#,
            r#"method="POST" call="records" status=400 refusal="bad_request" bytes_in=13"#,
            r#"method="GET" call="devices" status=401 refusal="unauthorized" bytes_in=0"#,
            "an account was deleted",
            r#"method="DELETE" call="account" status=200 bytes_in=0"#,
        ];
        assert_eq!(lines, expected);
        // A stranger has no account, and an event has no address.
        assert_eq!(named, if names { (17, 15) } else { (0, 0) });
    }
}

/// A backup can have lines that wait, whether the log got them later or not.
#[test]
fn a_restore_keeps_the_lines_that_the_backup_has() {
    for logged in [false, true] {
        let Some(server) = Postgres::new(|_| {}) else {
            return;
        };
        let (gone, devices) = account(&server, 1);
        back_up(&server);
        ask::<()>(&server, &devices[0].1, &Call::DeleteAccount);
        // The newer backup is from between the commit and the line in the log.
        let line = std::fs::read_to_string(&server.config.removal_log).unwrap();
        assert!(line.contains(&serde_json::to_string(&gone).unwrap()));
        let insert = sqlx::query("INSERT INTO removals VALUES ($1)").bind(&line);
        server
            .runtime
            .block_on(insert.execute(&server.pool))
            .unwrap();
        if !logged {
            std::fs::write(&server.config.removal_log, "").unwrap();
        }
        server.new_generation();
        assert_eq!(log(&server), 1 + usize::from(logged));
        // Then somebody goes back to the older one.
        restore(&server);
        server.new_generation();
        assert!(!signs_in(&server, &devices[0].1));
    }
}

/// The other server made the log, logged a removal, and lost it, all while this
/// one started.
#[test]
fn a_slow_first_start_does_not_replace_a_lost_log() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    std::fs::remove_file(&server.config.removal_log).unwrap();
    let mut other = server.runtime.block_on(async {
        let new = sqlx::query("UPDATE server SET has_removal_log = false");
        new.execute(&server.pool).await.unwrap();
        let url = &server.config.database_url;
        let mut other = PgConnection::connect(url).await.unwrap();
        let made = "BEGIN; UPDATE server SET has_removal_log = true";
        sqlx::raw_sql(made).execute(&mut other).await.unwrap();
        other
    });
    let started = std::thread::scope(|scope| {
        let start = scope.spawn(|| server.runtime.block_on(server.store.open_removal_log()));
        server.runtime.block_on(async {
            let me = sqlx::query_scalar("SELECT pg_backend_pid()");
            let me: i32 = me.fetch_one(&mut other).await.unwrap();
            let waits = "SELECT EXISTS (SELECT FROM pg_stat_activity
                         WHERE $1 = ANY(pg_blocking_pids(pid)))";
            for _ in 0..500 {
                let waits = sqlx::query_scalar(waits).bind(me);
                if waits.fetch_one(&server.pool).await.unwrap() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            sqlx::raw_sql("COMMIT").execute(&mut other).await.unwrap();
            other.close().await.unwrap();
        });
        start.join().unwrap()
    });
    assert!(started.unwrap_err().to_string().contains("is gone"));
    assert!(!server.config.removal_log.exists());
}

/// A second program starts while the first one works, and each has its own
/// threads. Any of them could cut off a line that another one still writes, or
/// write into a log that `purge` has just replaced.
#[test]
fn nobody_cuts_a_line_that_another_one_writes() {
    let folder = tempfile::tempdir().unwrap();
    let log = folder.path().join("removals");
    let line = serde_json::to_string(&Removal::Account(AccountId([7; 16]))).unwrap() + "\n";
    std::fs::write(&log, "").unwrap();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..10 {
                    removals::append(&log, "").unwrap();
                    removals::append(&log, &line).unwrap();
                    removals::compact(&log).unwrap();
                }
            });
        }
    });
    assert_eq!(removals::read(&log).unwrap().len(), 80);
}

/// The number of a key without the device that it was made for would stop every
/// device after a restore.
#[test]
fn a_removal_that_broke_off_stops_no_other_device() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 3);
    back_up(&server);
    ask::<()>(&server, &devices[0].1, &removal(&devices, 1));
    let whole = std::fs::read(&server.config.removal_log).unwrap();
    for end in 0..=whole.len() {
        std::fs::write(&server.config.removal_log, &whole[..end]).unwrap();
        restore(&server);
        server.new_generation();
        let state: Answer<DeviceState> = ask(&server, &devices[0].1, &Call::DeviceState);
        let out = !signs_in(&server, &devices[2].1);
        assert!(out || state.key_epoch == 1, "{end} bytes");
    }
}

#[test]
fn the_log_loses_no_line_after_one_that_broke_off() {
    let folder = tempfile::tempdir().unwrap();
    let log = folder.path().join("removals");
    let removals: Vec<_> = (0..3)
        .map(|n| Removal::Account(AccountId([n; 16])))
        .collect();
    let lines: Vec<_> = removals
        .iter()
        .map(|one| serde_json::to_string(one).unwrap() + "\n")
        .collect();
    std::fs::write(&log, &lines[0]).unwrap();
    // The disk was full, or the power went.
    let broken = std::fs::read_to_string(&log).unwrap() + &lines[1][..20];
    std::fs::write(&log, broken).unwrap();
    assert_eq!(removals::read(&log).unwrap(), removals[..1]);
    removals::append(&log, &lines[1]).unwrap();
    assert_eq!(removals::read(&log).unwrap(), removals[..2]);
    // An editor can take the last end of a line away.
    let trimmed = std::fs::read_to_string(&log).unwrap().trim_end().to_owned();
    std::fs::write(&log, trimmed).unwrap();
    removals::append(&log, &lines[2]).unwrap();
    assert_eq!(removals::read(&log).unwrap(), removals);
    // But a broken line in the middle is no crash, and nobody may miss it.
    std::fs::write(&log, format!("{}broken\n{}", lines[0], lines[1])).unwrap();
    assert!(removals::read(&log).is_err());
}

#[test]
fn the_command_does_not_finish_a_restore_without_the_log() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (file, config) = config_file(&server);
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
    std::fs::remove_file(&server.config.removal_log).unwrap();
    let (done, said) = run(&["restored"]);
    assert!(!done && said.contains("must stay removed"), "{said}");
    assert_eq!(generation(), before);
    // The first start made the log. A new one would not have the accounts that
    // were deleted, also when none is left.
    let start = server.store.open_removal_log();
    assert!(server.runtime.block_on(start).is_err());
    let (served, said) = run(&["serve"]);
    assert!(!served && said.contains("is gone"), "{said}");
    assert!(!server.config.removal_log.exists());
    std::fs::write(&server.config.removal_log, "").unwrap();
    assert!(run(&["restored"]).0);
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
    let (_, others) = account(&server, 1);
    let open = |by: &(DeviceId, Token)| ask::<OpenedPairing>(&server, &by.1, &Call::OpenPairing);
    let purge = || {
        let purged = server.runtime.block_on(server.store.purge()).unwrap();
        (purged.rows, purged.files)
    };
    open(&devices[0]);
    server.invite();
    assert_eq!(purge(), (0, 0));
    server.execute("UPDATE pairings SET expires_at = now()");
    server.execute("UPDATE invites SET expires_at = now()");
    open(&others[0]);
    assert_eq!(purge(), (2, 0));
}

/// The first limit counts for a minute, and the second one for a day.
#[test]
fn a_busy_server_says_how_long_to_wait() {
    let Some(server) = Postgres::new(|config| {
        config.account_requests_per_minute = 20;
        config.account_changes_per_day = 1;
    }) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let (id, token) = &devices[0];
    let raise = |from| {
        Call::RaiseEpoch(RaiseEpoch {
            from,
            to: from + 1,
            add: None,
            remove: Vec::new(),
            bundles: vec![(*id, Bytes(vec![7; 9]))],
        })
    };
    let wait = |call: &Call| match server.send(Some(token), call) {
        Err(CallError::RateLimited(wait)) => Some(wait.unwrap().as_secs()),
        _ => None,
    };
    assert_eq!(wait(&raise(1)), None);
    assert!((1..=86_400).contains(&wait(&raise(2)).unwrap()));
    // More than twice as many as fit, or a new minute could begin in between.
    let waits: Vec<_> = (0..45).filter_map(|_| wait(&Call::DeviceState)).collect();
    assert!(!waits.is_empty() && waits.iter().all(|it| (1..=60).contains(it)));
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
            .filter(|answer| matches!(answer, Err(CallError::RateLimited(_))))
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

/// The status of a request without a token, with this header of the web server.
fn status(server: &Postgres, forwarded_for: Option<&str>) -> u16 {
    let agent = ureq::Agent::config_builder().http_status_as_error(false);
    let mut request =
        ureq::Agent::from(agent.build()).get(format!("{}/api/v1alpha1/device", server.url));
    if let Some(addresses) = forwarded_for {
        request = request.header("X-Forwarded-For", addresses);
    }
    request.call().unwrap().status().as_u16()
}

/// Else one computer could keep everybody from adding a device.
#[test]
fn one_address_does_not_use_up_the_requests_of_all_strangers() {
    let limits = |config: &mut Config| {
        config.address_requests_per_minute = 4;
        config.anonymous_requests_per_minute = 14;
    };
    let Some(server) = Postgres::new(|config| {
        limits(config);
        config.client_address = "X-Forwarded-For".into();
    }) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let passed = |addresses| {
        let answers = (0..12).map(|_| status(&server, addresses));
        answers.filter(|status| *status != 429).count()
    };
    // The request for the account had no address, like these.
    assert_eq!(passed(None), 3);
    assert_eq!(passed(Some("192.0.2.1")), 4);
    // Only the last one is from the web server. The client can send the others.
    assert_eq!(passed(Some("192.0.2.9, 192.0.2.1")), 0);
    assert_eq!(passed(Some("192.0.2.1, 2001:db8::1")), 4);
    assert_eq!(passed(Some("2001:db8:0:ff::2")), 0, "one home has them all");
    // Many addresses together still have a limit.
    assert_eq!(passed(Some("192.0.2.3")), 2);
    assert_eq!(passed(Some("192.0.2.4")), 0);
    assert!(signs_in(&server, &devices[0].1));

    // Without a web server in front, anybody can send the header.
    let Some(server) = Postgres::new(limits) else {
        return;
    };
    let answers = (0..12).map(|n| status(&server, Some(&format!("192.0.2.{n}"))));
    assert_eq!(answers.filter(|status| *status != 429).count(), 4);
}

/// The limits for the log are for accounts, so nobody else may add to it.
#[test]
fn a_stranger_makes_no_line_for_the_removal_log() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let length = || server.config.removal_log.metadata().unwrap().len();
    let (_, devices) = account(&server, 3);
    let token = &devices[0].1;
    let refusal = |unknown: Option<&Token>, call: &Call| match server.send(unknown, call) {
        Ok(_) => None,
        Err(CallError::Refused(refusal)) => Some(refusal),
        Err(error) => panic!("{error}"),
    };
    let pairing = ask::<OpenedPairing>(&server, token, &Call::OpenPairing)
        .value
        .id;
    let mut new = NewAccount {
        invite: "none".into(),
        account: AccountId([1; 16]),
        devices: vec![device(&Token::random())],
    };
    let without = Call::CreateAccount(new.clone());
    new.invite = server.invite();
    new.account = AccountId([2; 16]);
    let Call::RaiseEpoch(mut raise) = removal(&devices, 1) else {
        unreachable!()
    };
    let finish = FinishPairing {
        message: Bytes(vec![3; 9]),
        raise: RaiseEpoch {
            add: Some(device(&Token::random())),
            ..raise.clone()
        },
    };
    let out = Some(Refusal::Unauthorized);
    for unknown in [None, Some(&Token::random())] {
        let sent = |call: &Call| refusal(unknown, call);
        assert_eq!(sent(&without), Some(Refusal::BadInvite));
        assert_eq!(sent(&Call::CreateAccount(new.clone())), None);
        assert_eq!(sent(&Call::JoinPairing(pairing, Bytes(vec![1; 9]))), None);
        assert_eq!(sent(&Call::ReadPairing(pairing)), None);
        let answer = Call::AnswerPairing(pairing, Bytes(vec![2; 9]));
        assert_eq!(sent(&answer), out);
        ask::<()>(&server, token, &answer);
        assert_eq!(sent(&Call::FinishPairing(pairing, finish.clone())), out);
        assert_eq!(sent(&Call::RaiseEpoch(raise.clone())), out);
        assert_eq!(sent(&Call::DeleteAccount), out);
    }
    assert_eq!(length(), 0);

    for (_, keys) in &mut raise.bundles {
        keys.0 = vec![7; 900];
    }
    let request = serde_json::to_vec(&raise).unwrap().len() as u64;
    ask::<()>(&server, token, &Call::RaiseEpoch(raise));
    let line = length();
    assert!(line > 900 && line < request, "{line} of {request} bytes");
    // The removed device is a stranger now.
    assert_eq!(refusal(Some(&devices[2].1), &Call::DeleteAccount), out);
    assert_eq!(length(), line);
}

#[test]
fn a_page_ends_before_it_grows_too_large() {
    let Some(server) = Postgres::new(|config| {
        config.page_rows = 100;
        // Each row has 20 bytes, and counts with 320 more.
        config.page_bytes = 700;
    }) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let token = &devices[0].1;
    for record in 0..5 {
        let call = batch(&server, token, [record; 32]);
        ask::<Vec<WriteResult>>(&server, token, &call);
    }
    let page: Answer<Changes> = ask(
        &server,
        token,
        &Call::Changes {
            after: 0,
            bytes: u64::MAX,
        },
    );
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
    let answer = over_http(&server.url).send(Some(&devices[0].1), &call);
    assert!(matches!(answer, Err(CallError::Refused(Refusal::TooLarge))));
}

/// The server would close the connection with bytes that it has not read. Then a
/// device that still sends gets a broken pipe, and not the answer.
#[test]
fn a_device_sends_all_of_a_large_request_before_the_answer() {
    let Some(server) = Postgres::new(|config| config.refused_request_bytes = 200_000) else {
        return;
    };
    let open = |length: usize| {
        let mut device = TcpStream::connect(server.url.strip_prefix("http://").unwrap()).unwrap();
        write!(
            device,
            "POST /api/v1alpha1/records HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\
             Content-Length: {length}\r\n\r\n"
        )
        .unwrap();
        device.write_all(&[b'0'; 150_000]).unwrap();
        let wait = Duration::from_millis(300);
        device.set_read_timeout(Some(wait)).unwrap();
        let early = device.read(&mut [0; 1]);
        assert!(early.is_err(), "it answered before it had all");
        device.set_read_timeout(Some(10 * wait)).unwrap();
        device
    };
    let answer = |mut device: TcpStream| {
        device.write_all(&[b'0'; 50_000]).unwrap();
        let mut answer = String::new();
        device.read_to_string(&mut answer).unwrap();
        answer
    };
    let said = answer(open(200_000));
    assert!(
        said.contains(" 413 ") && said.contains("too_large"),
        "{said}"
    );

    // It does not read for ever. This one says that much more comes.
    assert!(answer(open(1_000_000_000)).contains(" 413 "));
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

#[test]
fn a_device_writes_its_day_once() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 2);
    let [(a, token), (_, words)] = &devices[..] else {
        panic!("not one device and the words");
    };
    let changes = |token| -> Answer<Changes> {
        ask(
            &server,
            token,
            &Call::Changes {
                after: 0,
                bytes: u64::MAX,
            },
        )
    };
    let days = |token| {
        let state: Answer<DeviceState> = ask(&server, token, &Call::DeviceState);
        state.value.last_synced
    };
    // Which transaction wrote the row last.
    let written = || {
        let rows = "SELECT xmin::text AS by FROM devices WHERE last_synced IS NOT NULL";
        let rows = server
            .runtime
            .block_on(sqlx::query(rows).fetch_all(&server.pool));
        rows.unwrap()[0].get::<String, _>("by")
    };
    // Every change of the devices asks for the state too, and so do the words.
    assert_eq!(days(token), [].into());
    changes(words);
    assert_eq!(days(words), [].into());
    changes(token);
    let first = days(token);
    assert_eq!(first.keys().collect::<Vec<_>>(), [a]);
    let since = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() / 86_400;
    assert!(since - u64::from(first[a]) <= 1, "{first:?}");
    let by = written();
    // Not twice on one day.
    changes(token);
    assert_eq!(days(token), first);
    assert_eq!(written(), by);

    server.execute("UPDATE devices SET last_synced = '2026-01-02'");
    assert_eq!(days(words), [(*a, 20_455)].into());
    changes(token);
    assert!(days(token)[a] >= first[a]);
}

/// No server takes a file yet, so the test puts one there.
#[test]
fn a_row_brings_its_file_along() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let (_, devices) = account(&server, 1);
    let token = &devices[0].1;
    write(&server, token, 1);
    server.execute("UPDATE records SET file_id = decode(repeat('07', 16), 'hex')");
    let row = || {
        let page: Answer<Changes> = ask(
            &server,
            token,
            &Call::Changes {
                after: 0,
                bytes: u64::MAX,
            },
        );
        page.value.rows.into_iter().next().unwrap()
    };
    let first = row();
    assert_eq!(first.file_id, Some(FileId([7; 16])));
    let Call::Write(mut next) = batch(&server, token, [1; 32]) else {
        panic!("not a write");
    };
    next.writes[0].base = Some(Version {
        seq: first.seq,
        write_id: first.write_id,
    });
    let results: Answer<Vec<WriteResult>> = ask(&server, token, &Call::Write(next));
    assert_eq!(results.value, [WriteResult::Accepted { seq: 2 }]);
    assert_eq!(row().file_id, None);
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
        "DROP TABLE server, devices, records, files, pairings, invites, removals, accounts,
                    _sqlx_migrations",
    );
    server.runtime.block_on(async {
        let schema = include_str!("../schema.sql");
        sqlx::raw_sql(schema).execute(&server.pool).await.unwrap();
    });
    assert_eq!(migrated, describe());
}

/// Each has its own invite. The second one waits for the first at the words.
#[test]
fn two_accounts_with_the_same_words_at_once_make_one() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    for _ in 0..20 {
        let words = Token::random();
        let calls = [(); 2].map(|()| {
            let devices = [(&Token::random(), false), (&words, true)];
            let devices = devices.map(|(token, recovery)| NewDevice {
                id: DeviceId::random(),
                token: token.hash(),
                recovery,
                bundle: Bytes(b"keys".to_vec()),
            });
            Call::CreateAccount(NewAccount {
                invite: server.invite(),
                account: AccountId::random(),
                devices: devices.into(),
            })
        });
        let start = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let threads = calls.each_ref().map(|call| {
                let (server, start) = (&server, &start);
                scope.spawn(move || {
                    start.wait();
                    server.send(None, call).err()
                })
            });
            threads.map(|thread| thread.join().unwrap())
        });
        let refused = results.iter().flatten().collect::<Vec<_>>();
        assert!(
            matches!(refused[..], [CallError::Refused(Refusal::WordsInUse)]),
            "{results:?}"
        );
    }
}
