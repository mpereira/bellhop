//! A server in memory and one on Postgres, behind the same trait.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bellhop_protocol::accept::Quota;
use bellhop_protocol::ids::{PartHash, Token};
use bellhop_protocol::wire::{Call, Limits};
use bellhop_server::config::Config;
use bellhop_server::files::FilesConfig;
use bellhop_server::http;
use bellhop_server::store::Store;
use bellhop_sync::internal::{CallError, Client};
use bellhop_sync::testing::{self, MemoryLimits, MemoryServer};
use rusty_s3::actions::{CreateBucket, DeleteObject, ListObjectsV2, PutObject, S3Action};
use rusty_s3::{Bucket, Credentials, UrlStyle};
use sqlx::{AssertSqlSafe, Executor, PgPool};
use tokio::net::TcpListener;
use tokio::runtime::Runtime;

/// Speaks the protocol by hand, one call at a time.
pub trait Caller: Send + Sync {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError>;
}

/// The way over the network to a server at this address.
pub struct Http {
    pub client: Arc<Client>,
    pub url: String,
    pub timeout: Duration,
}

impl Caller for Http {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        testing::call(self.client.clone(), &self.url, self.timeout, token, call)
    }
}

/// What the tests need beside the protocol.
pub trait Server: Caller {
    fn invite(&self) -> String;
    /// What `bellhop-server restored` does after a restore.
    fn new_generation(&self);
    fn expire_pairings(&self);
    /// Makes a backup now, and goes back to it later.
    fn back_up(&self) -> Box<dyn FnOnce() + '_>;
    /// What a device does with a link to the store.
    fn put(&self, link: &str, part: &[u8]) -> bool;
    fn get(&self, link: &str) -> Vec<u8>;
}

impl Caller for MemoryServer {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        testing::call(self.clone(), self.address(), Duration::MAX, token, call)
    }
}

impl Server for MemoryServer {
    fn invite(&self) -> String {
        self.invite()
    }

    fn new_generation(&self) {
        self.restore(self.backup());
    }

    fn expire_pairings(&self) {
        self.advance_clock(Duration::from_secs(1000));
    }

    fn back_up(&self) -> Box<dyn FnOnce() + '_> {
        let backup = self.backup();
        Box::new(|| self.restore(backup))
    }

    fn put(&self, link: &str, part: &[u8]) -> bool {
        self.put(link, part)
    }

    fn get(&self, link: &str) -> Vec<u8> {
        self.get(link).unwrap()
    }
}

/// In an order in which each can name rows of those before it.
const TABLES: [&str; 9] = [
    "server", "accounts", "devices", "records", "files", "pairings", "invites", "removals", "mark",
];

/// A real server on a local port, with a schema of its own in the database.
pub struct Postgres {
    pub config: Config,
    pub url: String,
    pub pool: PgPool,
    pub store: Store,
    pub runtime: Runtime,
    http: Http,
    _folder: tempfile::TempDir,
}

pub fn config(database_url: String, removal_log: PathBuf) -> Config {
    Config {
        secrets_file: None,
        listen: ([127, 0, 0, 1], 0).into(),
        database_url,
        database_connections: 8,
        removal_log,
        batch_writes: 10,
        batch_bytes: 5000,
        record_bytes: 1000,
        refused_request_bytes: 1_000_000,
        page_rows: 4,
        page_bytes: 5000,
        account_records: 12,
        account_bytes: 3000,
        account_devices: 5,
        account_requests_per_minute: 1_000_000,
        account_changes_per_day: 1_000_000,
        anonymous_requests_per_minute: 1_000_000,
        address_requests_per_minute: 1_000_000,
        client_address: "connection".into(),
        log_clients: false,
        pairing_seconds: 300,
        invite_days: 1,
        files: None,
    }
}

impl Postgres {
    /// Returns nothing on a computer without a test database.
    pub fn new(change: impl FnOnce(&mut Config)) -> Option<Self> {
        let Ok(base) = std::env::var("TEST_DATABASE_URL") else {
            assert!(
                std::env::var("CI").is_err(),
                "TEST_DATABASE_URL must be set in CI"
            );
            eprintln!("skipped: set TEST_DATABASE_URL to test the server on Postgres");
            return None;
        };
        let folder = tempfile::tempdir().unwrap();
        let schema = format!("test_{}", hex(&bellhop_protocol::ids::random::<8>()));
        let separator = if base.contains('?') { '&' } else { '?' };
        let url = format!("{base}{separator}options=-csearch_path%3D{schema},pg_catalog");
        let mut config = config(url, folder.path().join("removals"));
        change(&mut config);
        let runtime = Runtime::new().unwrap();
        let (pool, store, address) = runtime.block_on(async {
            let admin = PgPool::connect(&base).await.unwrap();
            admin
                .execute(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
                .await
                .unwrap();
            admin.close().await;
            set_clock(&PgPool::connect(&config.database_url).await.unwrap(), 0).await;
            let store = Store::connect(&config).await.unwrap();
            store.migrate().await.unwrap();
            store.open_removal_log().await.unwrap();
            let listener = TcpListener::bind(config.listen).await.unwrap();
            let address = listener.local_addr().unwrap();
            let serving = Store::connect(&config).await.unwrap();
            let router = http::router(serving.into(), &config).unwrap();
            tokio::spawn(async move { axum::serve(listener, router).await });
            let pool = PgPool::connect(&config.database_url).await.unwrap();
            (pool, store, address)
        });
        let url = format!("http://{address}");
        Some(Self {
            http: over_http(&url),
            config,
            url,
            pool,
            store,
            runtime,
            _folder: folder,
        })
    }

    /// Moves the database's clock, which decides when something expires.
    pub fn set_clock(&self, days: u32) {
        self.runtime.block_on(set_clock(&self.pool, days));
    }

    /// Copies all tables, as a backup does.
    pub fn back_up(&self) {
        for table in TABLES {
            let copy = format!(
                "DROP TABLE IF EXISTS backup_{table}; CREATE TABLE backup_{table} AS TABLE {table}"
            );
            let copy = self.pool.execute(AssertSqlSafe(copy));
            self.runtime.block_on(copy).unwrap();
        }
    }

    /// Puts the last backup in the place of the tables.
    pub fn put_back(&self) {
        let mut sql = format!("BEGIN; TRUNCATE {};", TABLES.join(", "));
        for table in TABLES {
            sql += &format!("INSERT INTO {table} TABLE backup_{table};");
        }
        let restore = self.pool.execute(AssertSqlSafe(sql + "COMMIT"));
        self.runtime.block_on(restore).unwrap();
    }

    pub fn notices_a_restore(&self) -> bool {
        let notices = self.store.notice_restore();
        self.runtime.block_on(notices).unwrap()
    }

    pub fn execute(&self, sql: &'static str) {
        self.runtime.block_on(self.pool.execute(sql)).unwrap();
    }
}

impl Drop for Postgres {
    fn drop(&mut self) {
        // Rows of a failed test stay, for a look at them.
        if !std::thread::panicking() {
            self.runtime.block_on(async {
                let schema: String = sqlx::query_scalar("SELECT current_schema()::text")
                    .fetch_one(&self.pool)
                    .await
                    .unwrap();
                let drop = format!("DROP SCHEMA {schema} CASCADE");
                self.pool.execute(AssertSqlSafe(drop)).await.unwrap();
            });
        }
    }
}

/// Puts clocks of the test before those of Postgres.
pub async fn set_clock(pool: &PgPool, days: u32) {
    for name in ["now", "clock_timestamp"] {
        let clock = format!(
            "CREATE OR REPLACE FUNCTION {name}() RETURNS timestamptz LANGUAGE sql STABLE
             AS 'SELECT pg_catalog.{name}() + make_interval(days => {days})'"
        );
        pool.execute(AssertSqlSafe(clock)).await.unwrap();
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn over_http(url: &str) -> Http {
    Http {
        client: Client::new().into(),
        url: url.into(),
        timeout: Duration::from_secs(30),
    }
}

impl Caller for Postgres {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        self.http.send(token, call)
    }
}

impl Server for Postgres {
    fn invite(&self) -> String {
        self.runtime.block_on(self.store.invite(1)).unwrap()
    }

    fn new_generation(&self) {
        let restored = self.store.restored(false);
        self.runtime.block_on(restored).unwrap();
    }

    fn expire_pairings(&self) {
        self.execute("UPDATE pairings SET expires_at = now() WHERE expires_at IS NOT NULL");
    }

    fn back_up(&self) -> Box<dyn FnOnce() + '_> {
        self.back_up();
        Box::new(|| {
            self.put_back();
            self.new_generation();
        })
    }

    fn put(&self, link: &str, part: &[u8]) -> bool {
        put(link, part, &PartHash::of(part)) == 200
    }

    fn get(&self, link: &str) -> Vec<u8> {
        get(link)
    }
}

/// Sends bytes as a device does, and returns the status of the store.
pub fn put(link: &str, part: &[u8], hash: &PartHash) -> u16 {
    let agent = ureq::Agent::config_builder().http_status_as_error(false);
    let mut request = ureq::Agent::from(agent.build()).put(link);
    for (name, value) in hash.headers(part.len()) {
        request = request.header(name, value);
    }
    request.send(part).unwrap().status().as_u16()
}

pub fn get(link: &str) -> Vec<u8> {
    let mut answer = ureq::get(link).call().unwrap();
    answer.body_mut().read_to_vec().unwrap()
}

/// Two servers without files.
pub fn each_server(test: impl Fn(&dyn Server)) {
    servers(None, |_| {}, test);
}

/// The same with other limits.
pub fn each_server_with(change: impl Fn(&mut Config), test: impl Fn(&dyn Server)) {
    servers(None, change, test);
}

/// The same with files, when there is a store for the test.
pub fn each_server_with_files(test: impl Fn(&dyn Server)) {
    if let Some(files) = files() {
        servers(Some(files), |_| {}, test);
    }
}

fn servers(files: Option<FilesConfig>, change: impl Fn(&mut Config), test: impl Fn(&dyn Server)) {
    let mut limits = config(String::new(), PathBuf::new());
    change(&mut limits);
    test(&MemoryServer::with_limits(MemoryLimits {
        request: Limits {
            batch_writes: limits.batch_writes,
            batch_bytes: limits.batch_bytes,
            record_bytes: limits.record_bytes,
        },
        quota: Quota {
            records: limits.account_records,
            bytes: limits.account_bytes,
        },
        page_rows: limits.page_rows,
        page_bytes: limits.page_bytes as u64,
        account_devices: 5,
        pairing_seconds: 300,
        file_bytes: files.as_ref().map(|files| files.file_bytes),
    }));
    if let Some(postgres) = Postgres::new(|config| {
        change(config);
        config.files = files;
    }) {
        test(&postgres);
    }
}

pub fn shared(postgres: Postgres) -> Arc<Postgres> {
    Arc::new(postgres)
}

/// The store of `scripts/garage.sh`, or nothing on a computer without one.
pub fn files() -> Option<FilesConfig> {
    let Ok(endpoint) = std::env::var("TEST_S3_URL") else {
        assert!(
            std::env::var("CI").is_err(),
            "TEST_S3_URL must be set in CI"
        );
        eprintln!("skipped: set TEST_S3_URL to test files with a real store");
        return None;
    };
    let config = FilesConfig {
        endpoint,
        region: "garage".into(),
        bucket: format!("test-{}", hex(&bellhop_protocol::ids::random::<8>())),
        access_key: "GK000000000000000000000001".into(),
        secret_key: "0000000000000000000000000000000000000000000000000000000000000001".into(),
        timeout_seconds: 10,
        file_bytes: 20_000_000,
        account_file_bytes: 200_000_000,
        account_stored_bytes: 400_000_000,
        upload_days: 7,
        upload_link_seconds: 600,
        download_link_seconds: 600,
        file_keep_days: 30,
    };
    // Its own, because a purge deletes what its database does not know.
    let (bucket, key) = bucket(&config);
    let link = CreateBucket::new(&bucket, &key).sign(Duration::from_mins(1));
    ureq::put(link.as_str()).send_empty().unwrap();
    Some(config)
}

fn bucket(config: &FilesConfig) -> (Bucket, Credentials) {
    let (name, region) = (config.bucket.clone(), config.region.clone());
    let endpoint = config.endpoint.parse().unwrap();
    let bucket = Bucket::new(endpoint, UrlStyle::Path, name, region).unwrap();
    (
        bucket,
        Credentials::new(&config.access_key, &config.secret_key),
    )
}

/// How many parts the store has.
pub fn stored(config: &FilesConfig) -> usize {
    stored_names(config).len()
}

/// The names of the parts in the store.
pub fn stored_names(config: &FilesConfig) -> Vec<String> {
    let (bucket, key) = bucket(config);
    let link = ListObjectsV2::new(&bucket, Some(&key)).sign(Duration::from_mins(1));
    let page = ureq::get(link.as_str())
        .call()
        .unwrap()
        .into_body()
        .read_to_string();
    let page = ListObjectsV2::parse_response(&page.unwrap()).unwrap();
    page.contents.into_iter().map(|part| part.key).collect()
}

/// Deletes one part from the store.
pub fn lose(config: &FilesConfig, name: &str) {
    let (bucket, key) = bucket(config);
    let link = DeleteObject::new(&bucket, Some(&key), name).sign(Duration::from_mins(1));
    ureq::delete(link.as_str()).call().unwrap();
}

/// Puts something else in the place of one part.
pub fn damage(config: &FilesConfig, name: &str) {
    let (bucket, key) = bucket(config);
    let link = PutObject::new(&bucket, Some(&key), name).sign(Duration::from_mins(1));
    ureq::put(link.as_str()).send(b"other").unwrap();
}
