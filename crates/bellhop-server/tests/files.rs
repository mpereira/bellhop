//! The calls about files, with Postgres and a store that speaks S3. See
//! `conformance.rs` for when the tests run.

mod common;

use std::io::{Read, Write as _};
use std::net::TcpListener;

use bellhop_protocol::file::{PART, Padded};
use bellhop_protocol::ids::{
    AccountId, BatchId, Bytes, CollectionId, DeviceId, FileId, PartHash, RecordId, Token, WriteId,
};
use bellhop_protocol::wire::{
    Answer, Call, Changes, DeviceState, FileCall, NewAccount, NewDevice, Refusal, Version, Write,
    WriteBatch, WriteResult,
};
use bellhop_server::config::Config;
use bellhop_sync::{CallError, Transport};
use common::{Postgres, Server, files, get, put};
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
        let page: Answer<Changes> = self.ask(&Call::Changes { after: 0 }).unwrap();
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
        let (status, mut headers, text) = ask("/v1/files", token);
        let (other_status, mut other, other_text) = ask("/v1/nothing", token);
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
    let without = with_files.replace("file_bytes = ", "# ");
    let error = format!("{:#}", read(&without).unwrap_err());
    assert!(error.contains("file_bytes"), "{error}");
    let long = with_files.replace("86_400", "604_801");
    let error = format!("{:#}", read(&long).unwrap_err());
    assert!(error.contains("604800 seconds"), "{error}");
}

/// A store that is gone stops no note.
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
