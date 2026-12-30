//! The calls about files, with Postgres and a store that speaks S3. See
//! `conformance.rs` for when the tests run.

mod common;

use std::collections::BTreeSet;
use std::io::{Read, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::MetadataExt as _;

use bellhop_protocol::file::{PART, Padded};
use bellhop_protocol::ids::{
    AccountId, BatchId, Bytes, CollectionId, DeviceId, FileId, PartHash, RecordId, Token, WriteId,
};
use bellhop_protocol::wire::{
    Answer, Call, Changes, DeviceState, FileCall, NewAccount, NewDevice, Refusal, Version, Write,
    WriteBatch, WriteResult,
};
use bellhop_server::config::Config;
use bellhop_server::store::{Failure, Store};
use bellhop_sync::internal::CallError;
use common::{
    Caller, Postgres, Server, damage, files, get, lose, put, set_clock, stored, stored_names,
};
use serde::de::DeserializeOwned;
use sqlx::AssertSqlSafe;

fn server() -> Option<Postgres> {
    let files = files()?;
    Postgres::new(|config| config.files = Some(files))
}

/// A device with an account of its own.
struct Client<'a> {
    server: &'a Postgres,
    token: Token,
}

impl<'a> Client<'a> {
    fn new(server: &'a Postgres) -> Self {
        Self::with(server, AccountId::random()).unwrap()
    }

    fn with(server: &'a Postgres, account: AccountId) -> Result<Self, CallError> {
        let token = Token::random();
        let create = NewAccount {
            invite: server.invite(),
            account,
            devices: vec![NewDevice {
                id: DeviceId::random(),
                token: token.hash(),
                recovery: false,
                bundle: Bytes(b"keys".to_vec()),
            }],
        };
        server.send(None, &Call::CreateAccount(create))?;
        Ok(Self { server, token })
    }

    fn ask<T: DeserializeOwned>(&self, call: &Call) -> Result<Answer<T>, Refusal> {
        match self.server.send(Some(&self.token), call) {
            Ok(answer) => Ok(serde_json::from_slice(&answer).unwrap()),
            Err(CallError::Refused(refusal)) => Err(refusal),
            Err(error) => panic!("{error}"),
        }
    }

    fn file<T: DeserializeOwned>(&self, call: FileCall) -> Result<T, Refusal> {
        self.ask(&Call::File(call)).map(|answer| answer.value)
    }

    fn reserve(&self, file: FileId, size: Padded) -> Result<Vec<u32>, Refusal> {
        self.file(FileCall::Reserve { file, size })
    }

    fn upload_link(&self, file: FileId, index: u32, part: &[u8]) -> Result<String, Refusal> {
        let parts = vec![(index, PartHash::of(part))];
        let links: Vec<String> = self.file(FileCall::Upload { file, parts })?;
        Ok(links.into_iter().next().unwrap())
    }

    fn upload(&self, file: FileId, index: u32, part: &[u8]) {
        let link = self.upload_link(file, index, part).unwrap();
        assert_eq!(put(&link, part, &PartHash::of(part)), 200);
    }

    fn finish(&self, file: FileId) -> Result<(), Refusal> {
        self.file(FileCall::Finish { file })
    }

    fn download_link(&self, file: FileId, index: u32) -> Result<String, Refusal> {
        let parts = vec![index];
        let links: Vec<String> = self.file(FileCall::Download { file, parts })?;
        Ok(links.into_iter().next().unwrap())
    }

    /// A small file that is finished.
    fn small(&self) -> FileId {
        let file = FileId::random();
        assert_eq!(self.reserve(file, SMALL), Ok(vec![0]));
        self.upload(file, 0, &[7; 4112]);
        assert_eq!(self.finish(file), Ok(()));
        file
    }

    /// Writes a record that names a file, or names none any more.
    fn hold(&self, record: u8, file: Option<FileId>) -> WriteResult {
        let page: Answer<Changes> = self
            .ask(&Call::Changes {
                after: 0,
                bytes: u64::MAX,
            })
            .unwrap();
        let mut rows = page.value.rows.iter();
        let base = rows.find(|row| row.record == RecordId([record; 32]));
        let base = base.map(|row| Version {
            seq: row.seq,
            write_id: row.write_id,
        });
        self.write(record, base, file)
    }

    fn write(&self, record: u8, base: Option<Version>, file: Option<FileId>) -> WriteResult {
        let state: Answer<DeviceState> = self.ask(&Call::DeviceState).unwrap();
        let batch = WriteBatch {
            id: BatchId::random(),
            previous: state.value.last_batch.map(|last| last.id),
            generation: state.generation,
            writes: vec![Write {
                collection: CollectionId([1; 32]),
                record: RecordId([record; 32]),
                base,
                write_id: WriteId::random(),
                key_epoch: state.key_epoch,
                deleted: false,
                file_id: file,
                ciphertext: Bytes(vec![7; 20]),
            }],
        };
        let results: Answer<Vec<WriteResult>> = self.ask(&Call::Write(batch)).unwrap();
        results.value[0]
    }
}

const SMALL: Padded = Padded(4096);

#[test]
fn a_file_goes_up_in_parts_and_comes_down() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = FileId::random();
    let size = Padded::of(PART as u64 + 1);
    let parts = [vec![1; PART + 16], vec![2; size.sealed(1).unwrap()]];
    assert_eq!(a.hold(1, Some(file)), WriteResult::NoFile);
    assert_eq!(a.reserve(file, size), Ok(vec![0, 1]));
    a.upload(file, 1, &parts[1]);
    // After a crash, only what is missing.
    assert_eq!(a.reserve(file, size), Ok(vec![0]));
    assert_eq!(a.finish(file), Err(Refusal::Unfinished));
    assert_eq!(a.hold(1, Some(file)), WriteResult::NoFile);
    assert_eq!(a.download_link(file, 1), Err(Refusal::NoFile));
    a.upload(file, 0, &parts[0]);
    // The answer to the first one was lost.
    assert_eq!(a.finish(file), Ok(()));
    assert_eq!(a.finish(file), Ok(()));
    assert_eq!(a.reserve(file, size), Ok(vec![]));
    assert_eq!(a.hold(1, Some(file)), WriteResult::Accepted { seq: 1 });
    for (index, part) in (0..).zip(&parts) {
        assert!(get(&a.download_link(file, index).unwrap()) == *part);
    }
    assert_eq!(a.download_link(file, 2), Err(Refusal::BadRequest));
    // Nothing is written over a file that somebody may read.
    let again = vec![(0, PartHash::of(b"other"))];
    let links = a.file(FileCall::Upload { file, parts: again });
    assert_eq!(links, Ok(Vec::<String>::new()));
}

/// Else an account could take more room than the server has counted for it.
#[test]
fn a_link_takes_only_the_bytes_that_it_is_for() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = FileId::random();
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    let part = [1; 4112];
    let hash = PartHash::of(&part);
    let link = a.upload_link(file, 0, &part).unwrap();
    // The device has the last word on the hash, and never on the length.
    let long = [1; 5000];
    let long_link = a.upload_link(file, 0, &long).unwrap();
    assert_eq!(put(&long_link, &long, &PartHash::of(&long)), 403);
    assert_eq!(put(&link, &[2; 4112], &hash), 400);
    assert_eq!(put(&link, &[2; 4112], &PartHash::of(&[2; 4112])), 403);
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    assert_eq!(put(&link, &part, &hash), 200);
    assert_eq!(a.reserve(file, SMALL), Ok(vec![]));
}

/// Garage takes a second upload, which `docs/server.md` says. When this fails,
/// it does so no more, and the documents can promise more.
#[test]
fn a_link_from_before_can_change_a_file_at_some_stores() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = FileId::random();
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    let other = [8; 4112];
    let link = a.upload_link(file, 0, &other).unwrap();
    a.upload(file, 0, &[7; 4112]);
    assert_eq!(a.finish(file), Ok(()));
    assert_eq!(put(&link, &other, &PartHash::of(&other)), 200);
    assert_eq!(get(&a.download_link(file, 0).unwrap()), other);
}

#[test]
fn a_user_never_reaches_another_users_files() {
    let Some(server) = server() else { return };
    let (a, b) = (Client::new(&server), Client::new(&server));
    let file = a.small();
    assert_eq!(b.download_link(file, 0), Err(Refusal::NoFile));
    assert_eq!(b.upload_link(file, 0, b"x"), Err(Refusal::NoFile));
    assert_eq!(b.finish(file), Err(Refusal::NoFile));
    assert_eq!(b.hold(1, Some(file)), WriteResult::NoFile);
    // The same id is another file there, and its parts are in another place.
    assert_eq!(b.reserve(file, SMALL), Ok(vec![0]));
    assert_eq!(b.finish(file), Err(Refusal::Unfinished));
    b.upload(file, 0, &[8; 4112]);
    assert_eq!(b.finish(file), Ok(()));
    assert_eq!(get(&a.download_link(file, 0).unwrap()), [7; 4112]);
}

/// A removed device knows the id. With the account it would get the old files.
#[test]
fn nobody_gets_the_id_of_a_deleted_account() {
    let Some(server) = server() else { return };
    let account = AccountId::random();
    let a = Client::with(&server, account).unwrap();
    a.small();
    a.ask::<()>(&Call::DeleteAccount).unwrap();
    let refused = |error| matches!(error, CallError::Refused(Refusal::BadInvite));
    assert!(Client::with(&server, account).is_err_and(refused));
    // Also in the moment before the removal log has the line.
    let log = std::fs::read_to_string(&server.config.removal_log).unwrap();
    std::fs::write(&server.config.removal_log, "").unwrap();
    let waits = sqlx::query("INSERT INTO removals VALUES ($1)").bind(log);
    (server.runtime.block_on(waits.execute(&server.pool))).unwrap();
    assert!(Client::with(&server, account).is_err_and(refused));
}

#[test]
fn a_file_has_one_size_and_not_too_much_of_it() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = FileId::random();
    let large = Padded::of(20_000_001);
    assert_eq!(a.reserve(file, large), Err(Refusal::TooLarge));
    // More parts than anybody could count.
    let endless = Padded::of(u64::MAX / 4);
    assert_eq!(a.reserve(file, endless), Err(Refusal::TooLarge));
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    assert_eq!(a.reserve(file, Padded(8192)), Err(Refusal::BadRequest));
    assert_eq!(a.upload_link(file, 1, b"x"), Err(Refusal::BadRequest));
}

#[test]
fn a_file_that_is_too_large_comes_back_only_when_it_is_all_there() {
    let Some(mut files) = files() else { return };
    files.file_bytes = 4096;
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let a = Client::new(&server);
    let (file, large) = (FileId::random(), Padded(8192));
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    a.upload(file, 0, &[7; 4112]);
    // After a restore, the store can have what the database does not know.
    server.execute("DELETE FROM files");
    assert_eq!(a.reserve(file, large), Err(Refusal::TooLarge));
    assert_eq!(a.reserve(file, SMALL), Ok(vec![]));
    // This one is from a time when the limit was higher.
    let file = FileId::random();
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    server.execute("UPDATE files SET size = 8192");
    a.upload(file, 0, &[7; 8208]);
    server.execute("DELETE FROM files");
    assert_eq!(a.reserve(file, large), Ok(vec![]));
    assert_eq!(a.finish(file), Ok(()));
    // The server has taken it before, so it can come again, whoever misses it first.
    a.hold(1, Some(file));
    let store = server.config.files.as_ref().unwrap();
    let names = stored_names(store);
    let name = names.iter().find(|it| it.contains(&file.to_text()));
    lose(store, name.unwrap());
    for _ in 0..2 {
        assert_eq!(a.reserve(file, large), Ok(vec![0]));
    }
    a.upload(file, 0, &[7; 8208]);
    assert_eq!(a.finish(file), Ok(()));
}

/// A part can arrive until then, so its file must stay until then.
#[test]
fn the_server_knows_how_long_its_links_work() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = FileId::random();
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    let mut other = server.runtime.block_on(server.pool.begin()).unwrap();
    let lock = sqlx::query("SELECT FROM accounts FOR UPDATE").execute(&mut *other);
    server.runtime.block_on(lock).unwrap();
    let waited = std::thread::scope(|scope| {
        let request = scope.spawn(|| a.upload_link(file, 0, b"x").unwrap());
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let now = sqlx::query_scalar("SELECT clock_timestamp()::text").fetch_one(&mut *other);
        let now: String = server.runtime.block_on(now).unwrap();
        server.runtime.block_on(other.rollback()).unwrap();
        request.join().unwrap();
        now
    });
    let sql = "SELECT links_until >= $1::timestamptz + make_interval(secs => $2) FROM files";
    let seconds = server.config.files.as_ref().unwrap().upload_link_seconds;
    let right = sqlx::query_scalar::<_, bool>(sql)
        .bind(waited)
        .bind(f64::from(seconds));
    assert!(
        server
            .runtime
            .block_on(right.fetch_one(&server.pool))
            .unwrap()
    );
}

#[test]
fn an_unfinished_file_gets_no_links_after_some_days() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let (file, whole) = (FileId::random(), FileId::random());
    let (empty, two) = (FileId::random(), Padded::of(PART as u64 + 1));
    assert_eq!(a.reserve(empty, SMALL), Ok(vec![0]));
    assert_eq!(a.reserve(file, two), Ok(vec![0, 1]));
    a.upload(file, 0, &[7; PART + 16]);
    assert_eq!(a.reserve(whole, SMALL), Ok(vec![0]));
    a.upload(whole, 0, &[7; 4112]);
    server.execute("UPDATE files SET created_at = now() - interval '8 days'");
    for file in [file, empty] {
        assert_eq!(a.upload_link(file, 0, b"x"), Err(Refusal::NoFile));
    }
    assert_eq!(a.reserve(file, two), Err(Refusal::NoFile));
    // One without any part begins anew, also before its days are over.
    assert_eq!(a.reserve(empty, SMALL), Ok(vec![0]));
    server.execute("UPDATE files SET created_at = now() - interval '6 days'");
    assert_eq!(a.reserve(empty, SMALL), Ok(vec![0]));
    let young = "SELECT count(*) FROM files WHERE created_at > now() - interval '1 day'";
    let young = sqlx::query_scalar::<_, i64>(young).fetch_one(&server.pool);
    assert_eq!(server.runtime.block_on(young).unwrap(), 1);
    a.upload(empty, 0, &[7; 4112]);
    assert_eq!(a.finish(empty), Ok(()));
    // The one that is all there needs no link.
    assert_eq!(a.reserve(whole, SMALL), Ok(vec![]));
    assert_eq!(a.finish(whole), Ok(()));
}

/// The deletion of files rests on this.
#[test]
fn the_server_knows_which_files_no_record_holds() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = a.small();
    let other = a.small();
    let is = |file: FileId, what: &str| -> bool {
        let sql = format!("SELECT {what} FROM files WHERE id = $1");
        let row = sqlx::query_scalar(AssertSqlSafe(sql)).bind(file.0.to_vec());
        (server.runtime.block_on(row.fetch_one(&server.pool))).unwrap()
    };
    let free = |file| is(file, "free_since IS NOT NULL");
    assert!(free(file) && free(other));
    a.hold(1, Some(file));
    a.hold(2, Some(file));
    assert!(!free(file));
    // One record goes on without it, and the other still has it.
    a.hold(1, None);
    assert!(!free(file));
    a.hold(2, Some(other));
    assert!(free(file) && !free(other));
    // A write that names a file again brings it back.
    a.hold(2, Some(file));
    assert!(!free(file) && free(other));
    // Its days count from when it became free, and not from the next write.
    server.execute("UPDATE files SET free_since = free_since - interval '3 days'");
    let stale = a.write(2, None, Some(other));
    assert!(matches!(stale, WriteResult::Stale { current: Some(_) }));
    assert!(is(other, "free_since < now() - interval '2 days'"));
}

#[test]
fn a_server_without_files_answers_as_to_a_call_that_it_does_not_know() {
    let Some(server) = Postgres::new(|_| {}) else {
        return;
    };
    let a = Client::new(&server);
    let known = Call::File(FileCall::Reserve {
        file: FileId::random(),
        size: SMALL,
    });
    let body = known.body().unwrap().unwrap();
    let ask = |path: &str, token: Option<&Token>| {
        let agent = ureq::Agent::config_builder().http_status_as_error(false);
        let mut request = ureq::Agent::from(agent.build()).post(format!("{}{path}", server.url));
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {}", token.to_text()));
        }
        let mut answer = request.send(&body).unwrap();
        let text = answer.body_mut().read_to_string().unwrap();
        (answer.status(), answer.headers().clone(), text)
    };
    for token in [None, Some(&a.token)] {
        let (status, mut headers, text) = ask("/api/v1alpha1/files", token);
        let (other_status, mut other, other_text) = ask("/api/v1alpha1/nothing", token);
        headers.remove("date");
        other.remove("date");
        assert_eq!((status, headers, text), (other_status, other, other_text));
    }
    assert_eq!(a.hold(1, Some(FileId::random())), WriteResult::NoFile);
    assert_eq!(a.hold(1, None), WriteResult::Accepted { seq: 1 });
}

#[test]
fn the_example_config_works_with_and_without_files() {
    let example = include_str!("../bellhop.example.toml");
    let (before, files) = example.split_once("# [files]").unwrap();
    // As somebody does who takes out the marks and the explanations.
    let values = files.lines().filter_map(|line| {
        let line = line.strip_prefix("# ")?;
        line.contains(" = ").then_some(line)
    });
    let with_files = format!(
        "{before}\n[files]\n{}",
        values.collect::<Vec<_>>().join("\n")
    );
    let folder = tempfile::tempdir().unwrap();
    let read = |text: &str| {
        let path = folder.path().join("bellhop.toml");
        std::fs::write(&path, text).unwrap();
        Config::read(&path)
    };
    assert!(read(example).unwrap().files.is_none());
    assert!(read(&with_files).unwrap().files.is_some());
    // A value that is missing or too large for S3 has a name in the error.
    let without = with_files.replace("\nfile_bytes = ", "\n# ");
    let error = format!("{:#}", read(&without).err().unwrap());
    assert!(error.contains("file_bytes"), "{error}");
    let long = with_files.replace("86_400", "604_801");
    let error = format!("{:#}", read(&long).err().unwrap());
    assert!(error.contains("604800 seconds"), "{error}");
}

/// A store that is gone stops no note, and no purge of the removal log.
#[test]
fn records_sync_while_the_store_is_down() {
    let Some(mut config) = files() else { return };
    // Nobody listens there.
    config.endpoint = "http://127.0.0.1:1".into();
    let Some(server) = Postgres::new(|it| it.files = Some(config)) else {
        return;
    };
    let a = Client::new(&server);
    let reserved = a.reserve(FileId::random(), SMALL);
    assert_eq!(reserved, Err(Refusal::Unavailable));
    assert_eq!(a.hold(1, None), WriteResult::Accepted { seq: 1 });
    let log = || server.config.removal_log.metadata().unwrap().ino();
    let before = log();
    assert!(server.runtime.block_on(server.store.purge()).is_err());
    assert_ne!(log(), before);
}

/// S3 lists 1,000 names at a time, and a file of 4 GB has more parts.
#[test]
fn a_long_list_of_parts_is_read_to_its_end() {
    let Some(mut config) = files() else { return };
    let store = TcpListener::bind("127.0.0.1:0").unwrap();
    config.endpoint = format!("http://{}", store.local_addr().unwrap());
    let Some(server) = Postgres::new(|it| it.files = Some(config)) else {
        return;
    };
    let a = Client::new(&server);
    let size = Padded::of(3 * PART as u64);
    let pages = std::thread::spawn(move || {
        // The first page has part 0, and the second one has part 2.
        for (part, next) in [(0, Some("more")), (2, None)] {
            let (mut stream, _) = store.accept().unwrap();
            let mut asked = Vec::new();
            while !asked.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                asked.extend(byte);
            }
            let asked = String::from_utf8(asked).unwrap();
            assert_eq!(asked.contains("continuation-token=more"), part == 2);
            let (_, rest) = asked.split_once("prefix=").unwrap();
            let folder = rest.split(['&', ' ']).next().unwrap().replace("%2F", "/");
            let bytes = PART + 16;
            let next = next.map_or(String::new(), |next| {
                format!("<IsTruncated>true</IsTruncated><NextContinuationToken>{next}</NextContinuationToken>")
            });
            let body = format!(
                r#"<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Contents><Key>{folder}{part}</Key><Size>{bytes}</Size></Contents>{next}</ListBucketResult>"#
            );
            let length = body.len();
            let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close");
            write!(stream, "{head}\r\n\r\n{body}").unwrap();
        }
    });
    assert_eq!(a.reserve(FileId::random(), size), Ok(vec![1]));
    pages.join().unwrap();
}

/// Runs `purge` some days after the start of the test. Returns how many files it
/// deleted, and how many parts the store still has.
fn purge(server: &Postgres, days: u32) -> (u64, usize) {
    server.set_clock(days);
    let purged = server.runtime.block_on(server.store.purge()).unwrap();
    (purged.files, stored(server.config.files.as_ref().unwrap()))
}

/// Waits until the query returns yes.
async fn until(server: &Postgres, sql: &'static str, pid: i32) {
    for _ in 0..500 {
        let answer = sqlx::query_scalar(sql).bind(pid).fetch_one(&server.pool);
        if answer.await.unwrap() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nobody waits for the account");
}

/// Somebody waits for what this connection has locked.
const WAITS: &str =
    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))";
const LOCK: &str = "SELECT pg_backend_pid() FROM accounts FOR UPDATE";

/// Else the slower one deletes a file that came back after the faster one.
#[test]
fn a_purge_or_a_restore_waits_for_the_purge_that_runs() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    a.small();
    server.set_clock(31);
    server.runtime.block_on(async {
        let mut tx = server.pool.begin().await.unwrap();
        let pid = sqlx::query_scalar(LOCK).fetch_one(&mut *tx).await.unwrap();
        let others = async {
            until(&server, WAITS, pid).await;
            let busy = "purge or restored is still running. Try again when it is done";
            // One that runs too waits for the account, and this test ends that
            // wait only later.
            let soon = std::time::Duration::from_secs(10);
            let second = tokio::time::timeout(soon, server.store.purge()).await;
            assert_eq!(second.unwrap().unwrap_err().to_string(), busy);
            let restored = tokio::time::timeout(soon, server.store.restored(false)).await;
            assert_eq!(restored.unwrap().unwrap_err().to_string(), busy);
            tx.commit().await.unwrap();
        };
        let (first, ()) = tokio::join!(server.store.purge(), others);
        assert_eq!(first.unwrap().files, 1);
    });

    // The database closes the connection that has the lock.
    let file = a.small();
    server.runtime.block_on(async {
        set_clock(&server.pool, 62).await;
        let mut tx = server.pool.begin().await.unwrap();
        let pid = sqlx::query_scalar(LOCK).fetch_one(&mut *tx).await.unwrap();
        let others = async {
            until(&server, WAITS, pid).await;
            let end = "SELECT pg_terminate_backend(pid) FROM pg_locks
                 WHERE locktype = 'advisory' AND objid = 'files'::regclass::oid";
            sqlx::query(end).execute(&server.pool).await.unwrap();
            tx.commit().await.unwrap();
        };
        let (first, ()) = tokio::join!(server.store.purge(), others);
        let failure = first.unwrap_err().downcast().unwrap();
        assert!(matches!(failure, Failure::Database(_)));
    });
    // It marked nothing after that.
    assert!(matches!(
        a.hold(1, Some(file)),
        WriteResult::Accepted { .. }
    ));
}

/// The store had all parts when it was asked. Then a purge deleted them, and a
/// device reserved the file again.
#[test]
fn a_late_answer_of_the_store_finishes_no_new_upload() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = FileId::random();
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    let part = [7; 4112];
    let link = a.upload_link(file, 0, &part).unwrap();
    assert_eq!(put(&link, &part, &PartHash::of(&part)), 200);
    std::thread::scope(|scope| {
        let mut tx = server.runtime.block_on(server.pool.begin()).unwrap();
        let pid = sqlx::query_scalar(LOCK).fetch_one(&mut *tx);
        let pid = server.runtime.block_on(pid).unwrap();
        let finish = scope.spawn(|| a.finish(file));
        server.runtime.block_on(async {
            until(&server, WAITS, pid).await;
            for sql in [
                "CREATE TEMP TABLE old AS SELECT * FROM files",
                "DELETE FROM files",
                "INSERT INTO files (account_id, id, size, created_at)
                 SELECT account_id, id, size, clock_timestamp() FROM old",
            ] {
                sqlx::query(sql).execute(&mut *tx).await.unwrap();
            }
            tx.commit().await.unwrap();
        });
        assert_eq!(finish.join().unwrap(), Err(Refusal::Unfinished));
    });
    assert_eq!(a.finish(file), Ok(()));
}

/// The backup says that the file is whole. It is from the last day before a purge
/// deleted it.
#[test]
fn a_restore_does_not_bring_back_a_file_without_its_parts() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = a.small();
    server.execute("CREATE TABLE backup AS SELECT * FROM files");
    assert_eq!(purge(&server, 31), (1, 0));
    server.execute("INSERT INTO files SELECT * FROM backup");
    server.new_generation();
    assert_eq!(a.hold(1, Some(file)), WriteResult::NoFile);
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
}

#[test]
fn a_file_leaves_some_days_after_the_last_record_let_go_of_it() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let (held, free, back) = (a.small(), a.small(), a.small());
    for (record, file) in [(1, held), (2, free), (3, back)] {
        assert!(matches!(
            a.hold(record, Some(file)),
            WriteResult::Accepted { .. }
        ));
    }
    a.hold(2, None);
    a.hold(3, None);
    assert_eq!(purge(&server, 29), (0, 3));
    // It is held again for a moment, and its days start anew.
    a.hold(3, Some(back));
    a.hold(3, None);
    assert_eq!(purge(&server, 31), (1, 2));
    assert_eq!(a.hold(2, Some(free)), WriteResult::NoFile);
    assert_eq!(purge(&server, 58), (0, 2));
    assert_eq!(purge(&server, 60), (1, 1));
    assert_eq!(purge(&server, 1000), (0, 1));
    assert_eq!(get(&a.download_link(held, 0).unwrap()), [7; 4112]);
}

/// A device that checks another file for long still needs its own. It takes its room
/// all the time, as before.
#[test]
fn a_device_can_ask_for_more_days_for_a_file_that_no_record_has_named() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let (asked, other, free) = (a.small(), a.small(), a.small());
    a.hold(1, Some(free));
    a.hold(1, None);
    let is_used = "SELECT count(*) FILTER (WHERE free_since = finished_at) FROM files";
    let used = || -> i64 {
        server
            .runtime
            .block_on(sqlx::query_scalar(is_used).fetch_one(&server.pool))
            .unwrap()
    };
    assert_eq!(used(), 2);
    server.set_clock(20);
    for file in [asked, free] {
        assert_eq!(a.finish(file), Ok(()));
    }
    assert_eq!(used(), 2);
    assert_eq!(purge(&server, 31), (2, 1));
    assert_eq!(a.finish(other), Err(Refusal::NoFile));
    let held = a.hold(1, Some(asked));
    assert!(matches!(held, WriteResult::Accepted { .. }));
    assert_eq!(purge(&server, 60), (0, 1));
}

#[test]
fn an_upload_that_nobody_ends_leaves_after_its_last_link() {
    let Some(mut files) = files() else { return };
    files.upload_link_seconds = 13 * 43_200;
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let a = Client::new(&server);
    let part = [7; 4112];
    let [never, late, whole] = std::array::from_fn(|_| FileId::random());
    let two = Padded(8 << 20);
    assert_eq!(a.reserve(never, two), Ok(vec![0, 1]));
    a.upload(never, 0, &vec![7; PART + 16]);
    for file in [late, whole] {
        assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    }
    a.upload(whole, 0, &part);
    server.set_clock(5);
    let link = a.upload_link(late, 0, &part).unwrap();
    // This one never gets a link, and has its days all the same.
    assert_eq!(a.reserve(FileId::random(), SMALL), Ok(vec![0]));
    // The links of the others ended half a day ago.
    assert_eq!(purge(&server, 7), (0, 2));
    assert_eq!(purge(&server, 8), (1, 1));
    // The last link works until the middle of the next day.
    server.set_clock(11);
    assert_eq!(put(&link, &part, &PartHash::of(&part)), 200);
    assert_eq!(purge(&server, 12), (1, 2));
    // Both are whole, although no device said so. A record can still name them.
    assert_eq!(purge(&server, 13), (0, 2));
    let held = a.hold(1, Some(late));
    assert!(matches!(held, WriteResult::Accepted { .. }));
    assert_eq!(purge(&server, 37), (0, 2));
    assert_eq!(purge(&server, 39), (1, 1));
}

/// A device cannot tell a file that is half gone from a whole one.
#[test]
fn nobody_holds_a_file_that_is_being_deleted() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = a.small();
    // A run of `purge` ended here. For all that we know, it can still delete a
    // part, so nobody may bring the file back.
    server.execute("UPDATE files SET deleting_since = now() - interval '50 minutes'");
    assert_eq!(purge(&server, 0), (0, 1));
    assert_eq!(a.hold(1, Some(file)), WriteResult::NoFile);
    assert_eq!(a.reserve(file, SMALL), Err(Refusal::NoFile));
    assert_eq!(a.finish(file), Err(Refusal::NoFile));
    assert_eq!(a.download_link(file, 0), Err(Refusal::NoFile));
    server.execute("UPDATE files SET deleting_since = now() - interval '61 minutes'");
    assert_eq!(purge(&server, 0), (1, 0));
    // The bytes can come again.
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
}

/// The backup ended during a purge. The purge went on, and the file came back.
#[test]
fn a_mark_from_before_a_restore_deletes_nothing() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = a.small();
    server.execute("UPDATE files SET deleting_since = now() - interval '50 minutes'");
    server.new_generation();
    // The purge of before can still run, so the mark stays for now.
    assert_eq!(purge(&server, 0), (0, 1));
    assert_eq!(a.reserve(file, SMALL), Err(Refusal::NoFile));
    server.execute("UPDATE files SET deleting_since = now() - interval '61 minutes'");
    assert_eq!(purge(&server, 0), (0, 1));
    assert_eq!(a.reserve(file, SMALL), Ok(vec![]));
    assert_eq!(a.finish(file), Ok(()));
}

#[test]
fn nor_does_one_that_gets_too_old_during_a_purge() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    a.small();
    // The purge stops at this one for a while.
    server.execute("DELETE FROM files");
    a.small();
    server.execute("UPDATE files SET deleting_since = now()");
    server.new_generation();
    server.runtime.block_on(async {
        let mut tx = server.pool.begin().await.unwrap();
        let pid = sqlx::query_scalar(LOCK).fetch_one(&mut *tx).await.unwrap();
        let others = async {
            until(&server, WAITS, pid).await;
            set_clock(&server.pool, 1).await;
            tx.commit().await.unwrap();
        };
        let (purge, ()) = tokio::join!(server.store.purge(), others);
        assert_eq!(purge.unwrap().files, 0);
    });
}

#[test]
fn after_a_restore_each_device_has_time_to_hold_its_files() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let (unknown, late, unfinished) = (a.small(), a.small(), a.small());
    let marked = a.small();
    a.hold(1, Some(late));
    a.hold(1, None);
    // The backup knows two of the files, and one of them as unfinished.
    let sql = "DELETE FROM files WHERE id = $1";
    let delete = sqlx::query(sql).bind(&unknown.0[..]).execute(&server.pool);
    server.runtime.block_on(delete).unwrap();
    let sql = "UPDATE files SET finished_at = NULL, free_since = NULL WHERE id = $1";
    let update = sqlx::query(sql)
        .bind(&unfinished.0[..])
        .execute(&server.pool);
    server.runtime.block_on(update).unwrap();
    // It ended in the middle of a purge, and the file came back since.
    let sql = "UPDATE files SET deleting_since = now() WHERE id = $1";
    let update = sqlx::query(sql).bind(&marked.0[..]).execute(&server.pool);
    server.runtime.block_on(update).unwrap();
    server.set_clock(28);
    server.new_generation();
    assert_eq!(purge(&server, 57), (0, 4));
    // Without the bytes, a device can still say that they are there.
    for (record, file) in [(1, unknown), (2, unfinished), (3, marked)] {
        assert_eq!(a.reserve(file, SMALL), Ok(vec![]));
        assert_eq!(a.finish(file), Ok(()));
        assert!(matches!(
            a.hold(record, Some(file)),
            WriteResult::Accepted { .. }
        ));
    }
    assert_eq!(purge(&server, 59), (1, 3));
    assert_eq!(purge(&server, 1000), (0, 3));
}

#[test]
fn parts_that_the_database_does_not_know_leave_after_the_same_time() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    a.small();
    server.execute("DELETE FROM files");
    assert_eq!(purge(&server, 29), (0, 1));
    assert_eq!(purge(&server, 31), (1, 0));
}

#[test]
fn the_files_of_a_deleted_account_leave_at_once() {
    let Some(server) = server() else { return };
    let (a, b) = (Client::new(&server), Client::new(&server));
    let lost = Client::new(&server);
    a.small();
    b.small();
    lost.small();
    let file = FileId::random();
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    let part = [7; 4112];
    let link = a.upload_link(file, 0, &part).unwrap();
    a.ask::<()>(&Call::DeleteAccount).unwrap();
    // A backup from before this account, and nobody deleted it.
    let account = server.runtime.block_on(server.store.account(&lost.token));
    let sql = "DELETE FROM accounts WHERE id = $1";
    let account = account.unwrap().unwrap();
    let delete = sqlx::query(sql).bind(&account.0[..]).execute(&server.pool);
    server.runtime.block_on(delete).unwrap();
    // Also right after a restore.
    server.new_generation();
    assert_eq!(purge(&server, 0), (1, 2));
    // A link from before still works for some hours.
    assert_eq!(put(&link, &part, &PartHash::of(&part)), 200);
    assert_eq!(purge(&server, 1), (1, 2));
    assert_eq!(purge(&server, 29), (0, 2));
    // The one of the lost account, and the one that no record ever held.
    assert_eq!(purge(&server, 31), (2, 0));
}

/// The gap that is accepted: see G9 in THREAT_MODEL.md. The server cannot know
/// that its database is older than the store.
#[test]
fn a_restore_that_nobody_notices_can_lose_a_file() {
    // Whether somebody runs `restored`, whether the server left a mark after the
    // backup, and whether a device syncs before the next purge. Then how many parts
    // the store still has.
    let hold = |a: &Client, file| {
        let result = a.hold(1, file);
        assert!(matches!(result, WriteResult::Accepted { .. }), "{result:?}");
    };
    for (command, marks, syncs, left) in [
        (false, false, false, 0),
        (true, false, false, 1),
        (false, true, false, 1),
        (false, false, true, 1),
    ] {
        let Some(server) = server() else { return };
        let a = Client::new(&server);
        let file = a.small();
        hold(&a, Some(file));
        hold(&a, None);
        server.set_clock(10);
        server.back_up();
        hold(&a, Some(file));
        if marks {
            assert!(!server.notices_a_restore());
        }
        server.put_back();
        if command {
            server.new_generation();
        }
        if syncs {
            hold(&a, Some(file));
        }
        assert_eq!(purge(&server, 31).1, left);
        let missing = if left == 0 { vec![0] } else { vec![] };
        assert_eq!(a.reserve(file, SMALL), Ok(missing));
    }

    // The purge came before the restore, and the server believes the backup until it
    // looks into the log.
    for looks in [false, true] {
        let Some(server) = server() else { return };
        let a = Client::new(&server);
        let file = a.small();
        server.set_clock(30);
        server.back_up();
        assert_eq!(purge(&server, 31), (1, 0));
        server.put_back();
        if looks {
            assert!(server.notices_a_restore());
        }
        let held = matches!(a.hold(1, Some(file)), WriteResult::Accepted { .. });
        assert_eq!(held, !looks);
        // A record holds it now, so no purge corrects the list. The first device that misses the
        // file does.
        purge(&server, 100);
        assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
        assert_eq!(a.hold(2, Some(file)), WriteResult::NoFile);
    }
}

/// A device without the bytes asks for it at each sync.
#[test]
fn a_file_that_nobody_can_send_takes_no_room() {
    let Some(mut files) = files() else { return };
    files.account_file_bytes = 4096;
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let a = Client::new(&server);
    let lost = FileId::random();
    let new = || a.reserve(FileId::random(), SMALL);
    assert_eq!(a.reserve(lost, SMALL), Ok(vec![0]));
    a.upload_link(lost, 0, &[7; 4112]).unwrap();
    assert_eq!(new(), Err(Refusal::AccountFull));
    // A part can still arrive.
    server.set_clock(1);
    assert_eq!(a.reserve(lost, SMALL), Ok(vec![0]));
    assert_eq!(new(), Err(Refusal::AccountFull));
    server.set_clock(2);
    assert_eq!(a.reserve(lost, SMALL), Ok(vec![0]));
    assert_eq!(new(), Ok(vec![0]));
}

/// Also about a file from before a restore, and about one that nobody ever sends.
#[test]
fn a_question_about_a_file_writes_nothing() {
    let Some(server) = server() else { return };
    let (a, b) = (Client::new(&server), Client::new(&server));
    let is_whole = |client: &Client, file, size| -> Result<bool, Refusal> {
        client.file(FileCall::IsWhole { file, size })
    };
    let two = Padded::of(PART as u64 + 1);
    let file = FileId::random();
    assert_eq!(is_whole(&a, file, SMALL), Ok(false));
    assert_eq!(a.upload_link(file, 0, b"x"), Err(Refusal::NoFile));
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    assert_eq!(is_whole(&a, file, SMALL), Ok(false));
    a.upload(file, 0, &[7; 4112]);
    // Not finished yet, then finished, and then forgotten.
    assert_eq!(is_whole(&a, file, SMALL), Ok(true));
    a.finish(file).unwrap();
    assert_eq!(is_whole(&a, file, SMALL), Ok(true));
    server.execute("DELETE FROM files");
    assert_eq!(is_whole(&a, file, SMALL), Ok(true));
    // Whole before, and a part is lost.
    a.reserve(file, SMALL).unwrap();
    a.finish(file).unwrap();
    let other = FileId::random();
    a.reserve(other, SMALL).unwrap();
    a.upload(other, 0, &[7; 4112]);
    a.finish(other).unwrap();
    let files = server.config.files.as_ref().unwrap();
    let names = stored_names(files);
    let name = names.iter().find(|name| name.contains(&other.to_text()));
    lose(files, name.unwrap());
    assert_eq!(is_whole(&a, other, SMALL), Ok(false));
    assert_eq!(is_whole(&a, file, two), Ok(false));
    assert_eq!(is_whole(&a, file, Padded::of(1 << 60)), Ok(false));
    assert_eq!(is_whole(&b, file, SMALL), Ok(false));
}

/// The store is asked before the account is locked. The part arrives in between.
#[test]
fn a_part_that_arrives_during_a_reservation_takes_room() {
    let Some(mut files) = files() else { return };
    files.account_file_bytes = 4096;
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let a = Client::new(&server);
    let (file, part) = (FileId::random(), [7; 4112]);
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    let link = a.upload_link(file, 0, &part).unwrap();
    std::thread::scope(|scope| {
        let mut tx = server.runtime.block_on(server.pool.begin()).unwrap();
        let pid = sqlx::query_scalar(LOCK).fetch_one(&mut *tx);
        let pid = server.runtime.block_on(pid).unwrap();
        let again = scope.spawn(|| a.reserve(file, SMALL));
        server.runtime.block_on(until(&server, WAITS, pid));
        assert_eq!(put(&link, &part, &PartHash::of(&part)), 200);
        server.set_clock(2);
        server.runtime.block_on(tx.commit()).unwrap();
        assert_eq!(again.join().unwrap(), Ok(vec![0]));
    });
    let new = a.reserve(FileId::random(), SMALL);
    assert_eq!(new, Err(Refusal::AccountFull));
}

#[test]
fn an_account_has_room_for_so_many_files() {
    let Some(mut files) = files() else { return };
    (files.account_file_bytes, files.account_stored_bytes) = (3 * 4096, 5 * 4096);
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let account = AccountId::random();
    let a = Client::with(&server, account).unwrap();
    let b = Client::new(&server);
    let new = || a.reserve(FileId::random(), SMALL);
    let held = [1, 2].map(|record| {
        let file = a.small();
        a.hold(record, Some(file));
        file
    });
    // One on its way takes room too, and a record that names it too early does not
    // change that.
    let third = FileId::random();
    assert_eq!(a.reserve(third, SMALL), Ok(vec![0]));
    a.upload_link(third, 0, &[7; 4112]).unwrap();
    assert_eq!(new(), Err(Refusal::AccountFull));
    assert_eq!(a.hold(3, Some(third)), WriteResult::NoFile);
    assert_eq!(new(), Err(Refusal::AccountFull));
    // So does one that no record names yet.
    a.upload(third, 0, &[7; 4112]);
    assert_eq!(a.finish(third), Ok(()));
    assert_eq!(new(), Err(Refusal::AccountFull));
    // It can go on, and others have room of their own.
    a.hold(3, Some(third));
    b.small();
    // A deleted file makes room at once, until too many of them wait.
    a.hold(1, None);
    a.hold(1, Some(a.small()));
    assert_eq!(new(), Err(Refusal::AccountFull));
    a.hold(2, None);
    a.hold(2, Some(a.small()));
    a.hold(3, None);
    assert_eq!(new(), Err(Refusal::AccountFull));
    // An old one still comes back, also when that is too much for the account.
    a.hold(3, Some(third));
    for (record, file) in [(4, held[0]), (5, held[1])] {
        assert!(matches!(
            a.hold(record, Some(file)),
            WriteResult::Accepted { .. }
        ));
    }
    // So does one that a restore took from the database, without its bytes.
    let sql = "DELETE FROM files WHERE id = $1";
    let delete = sqlx::query(sql).bind(&third.0[..]).execute(&server.pool);
    server.runtime.block_on(delete).unwrap();
    assert_eq!(new(), Err(Refusal::AccountFull));
    assert_eq!(a.reserve(third, SMALL), Ok(vec![]));
    // But when a purge took the bytes meanwhile, there is no room for new ones.
    let part = |file| format!("{}/{}/0", account.to_text(), FileId::to_text(&file));
    lose(server.config.files.as_ref().unwrap(), &part(third));
    let link = a.upload_link(third, 0, &[7; 4112]);
    assert_eq!(link, Err(Refusal::AccountFull));
    // Whoever runs the server hears of an account that has too much.
    let purged = |stored| {
        let mut config = server.config.clone();
        config.files.as_mut().unwrap().account_stored_bytes = stored;
        let purge = async { Store::connect(&config).await?.purge().await };
        server.runtime.block_on(purge).unwrap().above_limit
    };
    assert_eq!(purged(4 * 4096), []);
    assert_eq!(purged(3 * 4096), [account]);
}

/// A device says that it missed a part, and the server looks for itself. A record that names the
/// file stays as it is.
#[test]
fn only_a_part_that_is_really_gone_makes_a_file_unfinished() {
    let Some(server) = server() else { return };
    let store = server.config.files.as_ref().unwrap();
    let a = Client::new(&server);
    let lost = || {
        let state: Answer<DeviceState> = a.ask(&Call::DeviceState).unwrap();
        state.value.lost_files
    };
    let (file, free) = (a.small(), a.small());
    assert!(matches!(
        a.hold(1, Some(file)),
        WriteResult::Accepted { .. }
    ));
    // A false claim costs one look.
    assert_eq!(a.reserve(file, SMALL), Ok(vec![]));
    assert!(lost().is_empty() && a.download_link(file, 0).is_ok());
    let names = stored_names(store);
    let name = |file: FileId| {
        names
            .iter()
            .find(|it| it.contains(&file.to_text()))
            .unwrap()
    };
    lose(store, name(free));
    assert_eq!(a.reserve(free, SMALL), Ok(vec![0]));
    // Nobody needs that one.
    assert_eq!(lost(), []);
    for is_gone in [true, false] {
        match is_gone {
            true => lose(store, name(file)),
            false => damage(store, name(file)),
        }
        assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
        assert_eq!(lost(), [file]);
        assert_eq!(a.finish(file), Err(Refusal::Unfinished));
        lose(store, name(file));
        a.upload(file, 0, &[7; 4112]);
        assert_eq!(a.finish(file), Ok(()));
        assert!(lost().is_empty() && a.download_link(file, 0).is_ok());
    }
    // A restore forgets what is not finished, and the records still name it.
    lose(store, name(file));
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    server.new_generation();
    assert_eq!(lost(), [file]);
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    a.upload(file, 0, &[7; 4112]);
    assert_eq!(a.finish(file), Ok(()));
    // It is held as before, so it has no last day.
    assert_eq!(purge(&server, 60), (0, 1));
}

/// The store has lost everything. An answer names a hundred, and later ones the others.
#[test]
fn a_device_hears_of_so_many_lost_files_at_once() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    assert!(matches!(
        a.hold(1, Some(a.small())),
        WriteResult::Accepted { .. }
    ));
    server.execute(
        "INSERT INTO records SELECT account_id, collection_id, sha256(n::text::bytea), seq + n,
             write_id, key_epoch, deleted, ciphertext, generation, written_at,
             substr(sha256(n::text::bytea), 1, 16)
         FROM records, generate_series(1, 150) n",
    );
    let mut all = BTreeSet::new();
    for _ in 0..50 {
        let state: Answer<DeviceState> = a.ask(&Call::DeviceState).unwrap();
        assert_eq!(state.value.lost_files.len(), 100);
        all.extend(state.value.lost_files);
    }
    assert_eq!(all.len(), 150);
}

/// The bytes came back after the server had missed them, and no device has the file.
#[test]
fn a_purge_deletes_no_part_of_a_lost_file_and_finds_it_again() {
    let Some(server) = server() else { return };
    let store = server.config.files.as_ref().unwrap();
    let a = Client::new(&server);
    let (file, size) = (FileId::random(), Padded(8 << 20));
    let parts = [vec![7; PART + 16], vec![8; PART + 16]];
    assert_eq!(a.reserve(file, size), Ok(vec![0, 1]));
    let send = |index: u32| a.upload(file, index, &parts[index as usize]);
    [0, 1].into_iter().for_each(send);
    a.finish(file).unwrap();
    assert!(matches!(
        a.hold(1, Some(file)),
        WriteResult::Accepted { .. }
    ));
    let names = stored_names(store);
    let last = names.iter().find(|it| it.ends_with("/1")).unwrap();
    lose(store, last);
    assert_eq!(a.reserve(file, size), Ok(vec![1]));
    let link = a.upload_link(file, 1, &parts[1]).unwrap();
    assert_eq!(purge(&server, 60), (0, 1));
    assert_eq!(a.download_link(file, 0), Err(Refusal::NoFile));
    assert_eq!(put(&link, &parts[1], &PartHash::of(&parts[1])), 200);
    assert_eq!(purge(&server, 61), (0, 2));
    assert!(a.download_link(file, 1).is_ok());
    assert_eq!(purge(&server, 120), (0, 2));
}

/// Its other part is still there, and it needs its room again.
#[test]
fn a_file_that_lost_a_part_keeps_its_room_and_the_part_that_is_left() {
    let Some(mut files) = files() else { return };
    let size = Padded(8 << 20);
    (files.account_file_bytes, files.account_stored_bytes) = (size.0 + 4095, size.0 + 4095);
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let store = server.config.files.as_ref().unwrap();
    let a = Client::new(&server);
    let file = FileId::random();
    let parts = [vec![7; PART + 16], vec![8; PART + 16]];
    assert_eq!(a.reserve(file, size), Ok(vec![0, 1]));
    let send = |index: u32| a.upload(file, index, &parts[index as usize]);
    [0, 1].into_iter().for_each(send);
    a.finish(file).unwrap();
    assert!(matches!(
        a.hold(1, Some(file)),
        WriteResult::Accepted { .. }
    ));
    // The last link ended long ago.
    server.execute("UPDATE files SET links_until = now() - interval '9 days'");
    let is_held = || {
        let free = "SELECT bool_and(free_since IS NULL) FROM files";
        let free = sqlx::query_scalar::<_, bool>(free).fetch_one(&server.pool);
        server.runtime.block_on(free).unwrap()
    };
    let is_full = || a.reserve(FileId::random(), SMALL) == Err(Refusal::AccountFull);
    let names = stored_names(store);
    let last = names.iter().find(|it| it.ends_with("/1")).unwrap();
    lose(store, last);
    assert_eq!(a.reserve(file, size), Ok(vec![1]));
    assert!(is_full());
    server.new_generation();
    assert!(is_full());
    // A device sends it again.
    send(1);
    assert_eq!(a.finish(file), Ok(()));
    assert!(is_held());
    // Now nobody has it, but the store finds the part again after a restore.
    lose(store, last);
    assert_eq!(a.reserve(file, size), Ok(vec![1]));
    let link = a.upload_link(file, 1, &parts[1]).unwrap();
    server.new_generation();
    assert_eq!(purge(&server, 60), (0, 1));
    assert_eq!(put(&link, &parts[1], &PartHash::of(&parts[1])), 200);
    assert_eq!(purge(&server, 61), (0, 2));
    assert!(a.download_link(file, 1).is_ok() && is_held());
    // It gets its days when the last record lets go of it, and takes room until then.
    a.hold(1, None);
    assert_eq!(purge(&server, 62), (0, 2));
    assert!(is_full());
}

/// Its last record lets go of it before anybody has sent the part.
#[test]
fn the_parts_of_a_lost_file_take_room_until_they_are_gone() {
    let Some(mut files) = files() else { return };
    files.account_stored_bytes = (8 << 20) + 4095;
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let a = Client::new(&server);
    let (file, size) = (FileId::random(), Padded(8 << 20));
    assert_eq!(a.reserve(file, size), Ok(vec![0, 1]));
    for index in [0, 1] {
        a.upload(file, index, &vec![7; PART + 16]);
    }
    a.finish(file).unwrap();
    a.hold(1, Some(file));
    server.execute("UPDATE files SET links_until = now() - interval '9 days'");
    let store = server.config.files.as_ref().unwrap();
    lose(store, &stored_names(store)[0]);
    assert_eq!(a.reserve(file, size), Ok(vec![0]));
    a.hold(1, None);
    let new = || a.reserve(FileId::random(), SMALL);
    assert_eq!(new(), Err(Refusal::AccountFull));
    // It has the days of any other file, also when its upload took too long.
    assert_eq!(purge(&server, 8), (0, 1));
    assert_eq!(purge(&server, 60), (1, 0));
    assert_eq!(new(), Ok(vec![0]));
}

/// It loses one part, and then the other one. A part can still arrive for four more days.
#[test]
fn a_long_link_takes_room_also_after_a_loss() {
    let Some(mut files) = files() else { return };
    files.account_file_bytes = (8 << 20) + 4095;
    files.upload_link_seconds = 7 * 86_400;
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let store = server.config.files.as_ref().unwrap();
    let a = Client::new(&server);
    let (file, size) = (FileId::random(), Padded(8 << 20));
    assert_eq!(a.reserve(file, size), Ok(vec![0, 1]));
    for index in [0, 1] {
        a.upload(file, index, &vec![7; PART + 16]);
    }
    a.finish(file).unwrap();
    a.hold(1, Some(file));
    for (day, missing) in [(0, 1), (3, 2)] {
        server.set_clock(day);
        lose(store, &stored_names(store)[0]);
        assert_eq!(a.reserve(file, size).unwrap().len(), missing);
    }
    let new = a.reserve(FileId::random(), SMALL);
    assert_eq!(new, Err(Refusal::AccountFull));
}

/// Nobody can have it any more, and the store has none of it.
#[test]
fn a_file_that_lost_every_part_takes_room_only_while_a_link_works() {
    let Some(mut files) = files() else { return };
    files.account_file_bytes = 4096;
    files.upload_link_seconds = 7 * 86_400;
    let Some(server) = Postgres::new(|config| config.files = Some(files)) else {
        return;
    };
    let store = server.config.files.as_ref().unwrap();
    let a = Client::new(&server);
    let file = a.small();
    a.hold(1, Some(file));
    let new = || a.reserve(FileId::random(), SMALL);
    lose(store, &stored_names(store)[0]);
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    server.set_clock(3);
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    assert_eq!(new(), Err(Refusal::AccountFull));
    // Now the loss comes long after the last link.
    a.upload(file, 0, &[7; 4112]);
    assert_eq!(a.finish(file), Ok(()));
    server.execute("UPDATE files SET links_until = now() - interval '9 days'");
    lose(store, &stored_names(store)[0]);
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    assert_eq!(new(), Ok(vec![0]));
}

/// An outage must not make each device send all of its files again.
#[test]
fn a_store_that_gives_no_clear_answer_loses_no_file() {
    let Some(mut config) = files() else { return };
    let store = TcpListener::bind("127.0.0.1:0").unwrap();
    config.endpoint = format!("http://{}", store.local_addr().unwrap());
    config.timeout_seconds = 1;
    let Some(server) = Postgres::new(|it| it.files = Some(config)) else {
        return;
    };
    let a = Client::new(&server);
    let file = FileId::random();
    let empty =
        r#"<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"></ListBucketResult>"#;
    let error = "<Error><Code>No</Code></Error>";
    let answers = [
        ("200 OK", empty),
        ("500 Internal Server Error", empty),
        ("503 Service Unavailable", error),
        ("403 Forbidden", error),
        ("404 Not Found", error),
        ("302 Found", empty),
        ("200 OK", "<html>The store is being repaired</html>"),
        ("200 OK", ""),
        (
            "200 OK",
            "<ListBucketResult><Contents><Key>a</Key></Contents></ListBucketResult>",
        ),
        ("no answer", ""),
        ("200 OK", empty),
    ];
    let serves = std::thread::spawn(move || {
        for (status, body) in answers {
            let (mut stream, _) = store.accept().unwrap();
            let mut asked = Vec::new();
            while !asked.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                asked.extend(byte);
            }
            if status == "no answer" {
                // Until the server gives up.
                let _ = stream.read(&mut [0]);
                continue;
            }
            let length = body.len();
            let head =
                format!("HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close");
            write!(stream, "{head}\r\n\r\n{body}").unwrap();
        }
    });
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    server.execute("UPDATE files SET finished_at = now(), free_since = now()");
    assert!(matches!(
        a.hold(1, Some(file)),
        WriteResult::Accepted { .. }
    ));
    for (status, body) in &answers[1..10] {
        let answer = a.reserve(file, SMALL);
        assert_eq!(answer, Err(Refusal::Unavailable), "{status} {body}");
        assert!(a.download_link(file, 0).is_ok(), "{status} {body}");
    }
    // This one is clear.
    assert_eq!(a.reserve(file, SMALL), Ok(vec![0]));
    assert_eq!(a.download_link(file, 0), Err(Refusal::NoFile));
    serves.join().unwrap();
}

/// The last part arrives between the look into the store and the answer.
#[test]
fn a_late_answer_of_the_store_loses_no_file() {
    let Some(server) = server() else { return };
    let a = Client::new(&server);
    let file = a.small();
    let store = server.config.files.as_ref().unwrap();
    let names = stored_names(store);
    lose(store, &names[0]);
    std::thread::scope(|scope| {
        let mut tx = server.runtime.block_on(server.pool.begin()).unwrap();
        let pid = sqlx::query_scalar(LOCK).fetch_one(&mut *tx);
        let pid = server.runtime.block_on(pid).unwrap();
        let reserve = scope.spawn(|| a.reserve(file, SMALL));
        server.runtime.block_on(async {
            until(&server, WAITS, pid).await;
            let finish = sqlx::query("UPDATE files SET finished_at = clock_timestamp()");
            finish.execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        });
        assert_eq!(reserve.join().unwrap(), Ok(vec![]));
    });
    assert!(a.download_link(file, 0).is_ok());
}
