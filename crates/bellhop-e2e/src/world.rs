//! What one scenario gets: a server of its own with its own database, and as
//! many devices as it makes.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::garage::Garage;
use crate::postgres::{Hold, Postgres};
use crate::process::{Running, random, wait_until};

/// How often a set of devices may sync in turn before all of them are quiet.
const ROUNDS: usize = 6;

/// The ports of all scenarios of this run.
static PORTS: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

pub struct World<'a> {
    postgres: &'a Postgres,
    pub garage: &'a Garage,
    /// Whether the server has a store for files.
    has_files: Cell<bool>,
    /// The logs, the devices and the config of this scenario.
    pub home: PathBuf,
    database: String,
    port: u16,
    settings: RefCell<BTreeMap<&'static str, u64>>,
    server: RefCell<Option<Running>>,
    started: Instant,
}

impl<'a> World<'a> {
    pub fn new(postgres: &'a Postgres, garage: &'a Garage, home: PathBuf) -> Self {
        fs::create_dir_all(home.join("devices")).unwrap();
        let database = format!("e2e_{:08x}", random());
        postgres.sql("postgres", &format!("CREATE DATABASE {database}"));
        // Below the numbers that a system gives to connections on its own, so
        // that the server finds it free again after each restart.
        // No other scenario gets it, not even while the server is stopped.
        let mut taken = PORTS.lock().unwrap();
        let port = (0..100)
            .map(|_| 20_000 + u16::try_from(random() % 10_000).unwrap())
            .find(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok() && taken.insert(*port));
        drop(taken);
        // The limits of `bellhop.example.toml`.
        let settings = [
            ("database_connections", 5),
            ("batch_writes", 100),
            ("batch_bytes", 4_000_000),
            ("record_bytes", 2_000_000),
            ("refused_request_bytes", 20_000_000),
            ("page_rows", 500),
            ("page_bytes", 8_000_000),
            ("account_records", 100_000),
            ("account_bytes", 1_000_000_000),
            ("account_devices", 20),
            ("account_requests_per_minute", 600),
            ("account_changes_per_day", 50),
            ("anonymous_requests_per_minute", 6_000),
            ("address_requests_per_minute", 600),
            ("pairing_seconds", 300),
            ("invite_days", 7),
        ];
        Self {
            postgres,
            garage,
            has_files: Cell::default(),
            home,
            database,
            port: port.expect("no free port"),
            settings: RefCell::new(settings.into()),
            server: RefCell::default(),
            started: Instant::now(),
        }
    }

    /// Writes a line into the story of this scenario, which a person can follow
    /// or repeat by hand.
    pub fn tell(&self, what: &str) {
        let story = self.home.join("story.txt");
        let mut story = OpenOptions::new()
            .create(true)
            .append(true)
            .open(story)
            .unwrap();
        let seconds = self.started.elapsed().as_secs_f64();
        writeln!(story, "{seconds:7.2} s  {}", what.trim_end()).unwrap();
    }

    // The server.

    fn server_command(&self, arguments: &[&str]) -> Running {
        let mut config = format!(
            "listen = \"127.0.0.1:{}\"\nclient_address = \"connection\"\nlog_clients = true\ndatabase_url = \"{}\"\nremoval_log = \"{}\"\n",
            self.port,
            self.postgres.url(&self.database),
            self.removal_log().display(),
        );
        for (name, value) in &*self.settings.borrow() {
            config += &format!("{name} = {value}\n");
        }
        if self.has_files.get() {
            config += &self.garage.config();
        }
        let file = self.home.join("bellhop.toml");
        fs::write(&file, config).unwrap();
        let name = format!("bellhop-server {}", arguments.join(" "));
        self.tell(&name);
        let mut command = Command::new(program("bellhop-server"));
        command.arg("--config").arg(&file).args(arguments);
        Running::start(name, &mut command, &self.home.join("server.log"))
    }

    /// Runs a command of the server to its end.
    pub fn server(&self, arguments: &[&str]) -> Result<String, String> {
        let result = self.server_command(arguments).finish();
        if let Err(said) = &result {
            self.tell(&format!("  failed: {said}"));
        }
        result
    }

    /// Changes a limit in the config file. The server reads it when it starts.
    pub fn set(&self, name: &'static str, value: u64) {
        let before = self.settings.borrow_mut().insert(name, value);
        assert!(before.is_some(), "the config has no {name}");
        self.tell(&format!("{name} = {value}"));
    }

    /// Gives the server the store for files. It reads this when it starts.
    pub fn with_files(&self) {
        self.has_files.set(true);
        self.tell("the config gets [files]");
    }

    pub fn removal_log(&self) -> PathBuf {
        self.home.join("removals")
    }

    /// What somebody does who runs a new server, or a new version.
    pub fn migrate_and_start(&self) {
        self.server(&["migrate"]).unwrap();
        self.start();
    }

    pub fn start(&self) {
        let mut server = self.server_command(&["serve"]);
        wait_until("the server is healthy", || {
            assert!(!server.has_ended(), "it ended: {}", server.said());
            // Its own word first: another program could answer on the port.
            server.said().contains("listening on") && self.health() == Some(200)
        });
        *self.server.borrow_mut() = Some(server);
    }

    /// Asks the server to stop, as a service manager does.
    pub fn ask_to_stop(&self) {
        self.tell("the server is asked to stop");
        self.server.borrow().as_ref().unwrap().signal("TERM");
    }

    /// Waits until the server has ended, which must be without an error.
    pub fn wait_for_stop(&self) {
        let server = self.server.borrow_mut().take().unwrap();
        server.finish().unwrap();
    }

    pub fn stop(&self) {
        self.ask_to_stop();
        self.wait_for_stop();
    }

    pub fn kill_server(&self) {
        self.tell("the server is killed");
        assert!(self.server.borrow_mut().take().unwrap().kill());
    }

    /// The status of `/health`, or nothing when nobody answers.
    pub fn health(&self) -> Option<u16> {
        let mut server = TcpStream::connect(("127.0.0.1", self.port)).ok()?;
        server
            .set_read_timeout(Some(Duration::from_secs(40)))
            .ok()?;
        let request = "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        server.write_all(request.as_bytes()).ok()?;
        let mut answer = String::new();
        server.read_to_string(&mut answer).ok()?;
        answer.split(' ').nth(1)?.parse().ok()
    }

    pub fn server_log(&self) -> String {
        fs::read_to_string(self.home.join("server.log")).unwrap()
    }

    // The database.

    pub fn sql(&self, statement: &str) -> String {
        self.postgres.sql(&self.database, statement)
    }

    pub fn number(&self, statement: &str) -> u64 {
        self.sql(statement).parse().unwrap()
    }

    /// Statements for the server's maintenance database, about this one.
    pub fn sql_from_outside(&self, statement: &str) {
        let statement = statement.replace("THIS", &self.database);
        self.postgres.sql("postgres", &statement);
    }

    /// A backup as `pg_dump` makes it.
    pub fn back_up(&self, name: &str) -> PathBuf {
        self.tell(&format!("the database is saved as {name}"));
        let file = self.home.join(name);
        fs::write(&file, self.postgres.dump(&self.database, &[])).unwrap();
        file
    }

    /// Puts an empty database in place of this one, and fills it.
    pub fn restore(&self, backup: &Path) {
        assert!(self.server.borrow().is_none(), "the server still runs");
        self.tell(&format!("the database goes back to {}", backup.display()));
        self.sql_from_outside("DROP DATABASE THIS");
        self.sql_from_outside("CREATE DATABASE THIS");
        self.postgres.load(&self.database, backup);
    }

    /// The tables without what is in them, and without those of `sqlx`.
    pub fn tables(&self) -> String {
        self.tables_of(&self.database)
    }

    /// The tables that a file of statements makes.
    pub fn tables_from(&self, file: &Path) -> String {
        let scratch = format!("{}_scratch", self.database);
        self.postgres
            .sql("postgres", &format!("CREATE DATABASE {scratch}"));
        self.postgres.load(&scratch, file);
        let tables = self.tables_of(&scratch);
        self.postgres
            .sql("postgres", &format!("DROP DATABASE {scratch}"));
        tables
    }

    fn tables_of(&self, database: &str) -> String {
        let options = ["--schema-only", "--exclude-table=_sqlx_migrations"];
        let dump = self.postgres.dump(database, &options);
        // pg_dump guards each dump with another random word.
        let mut lines: Vec<&str> = dump.lines().collect();
        lines.retain(|line| !line.starts_with("\\restrict") && !line.starts_with("\\unrestrict"));
        lines.join("\n")
    }

    /// Stops every write of a device right before the server commits it. All
    /// its rows are in the tables by then, and nobody else sees them.
    pub fn hold_writes(&self) -> Hold {
        self.tell("each write waits right before its commit");
        self.postgres
            .hold(&self.database, "SELECT id FROM devices FOR UPDATE")
    }

    pub fn wait_for_held_write(&self) {
        let waiting = "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'";
        wait_until("a write waits", || self.number(waiting) > 0);
        self.tell("a write waits");
    }

    /// Waits until no connection of a server that is gone does anything.
    pub fn wait_for_no_connection(&self) {
        let others = "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND pid <> pg_backend_pid()";
        wait_until("the connections end", || self.number(others) == 0);
    }

    // The devices.

    fn folder(&self, name: &str) -> Device<'_> {
        let device = Device {
            world: self,
            name: name.to_owned(),
            folder: self.home.join("devices").join(name),
        };
        fs::create_dir_all(&device.folder).unwrap();
        device
    }

    pub fn address(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Makes an account. Returns its first device and the recovery words.
    pub fn account(&self, name: &str) -> (Device<'_>, String) {
        let invite = self.server(&["invite"]).unwrap();
        let invite = invite.trim();
        let device = self.folder(name);
        let mut create = device.start(&["create", &self.address(), invite]);
        let words = create.wait_for("words: ");
        create.finish().unwrap();
        (device, words)
    }

    /// Adds a device as two people would: one program shows the code, another
    /// one reads it, and the digits are compared.
    pub fn pair(&self, old: &Device, name: &str) -> Device<'_> {
        let (new, joining) = self.start_to_pair(old, name);
        let (pairing, joining) = joining;
        pairing.finish().unwrap();
        joining.finish().unwrap();
        new
    }

    /// Goes on until the person has said yes.
    pub fn start_to_pair(&self, old: &Device, name: &str) -> (Device<'_>, (Running, Running)) {
        let new = self.folder(name);
        let mut pairing = old.start(&["pair"]);
        let code = pairing.wait_for("code: ");
        let mut joining = new.start(&["join", &code]);
        let digits = joining.wait_for("digits: ");
        assert_eq!(pairing.wait_for("asks: "), digits);
        pairing.answer("yes");
        (new, (pairing, joining))
    }

    /// Opens the account with nothing but its words. Only the devices in `keep`
    /// stay.
    pub fn recover(&self, name: &str, words: &str, keep: &[&str]) -> Result<Device<'_>, String> {
        let device = self.folder(name);
        let address = self.address();
        device.run(&[&["recover", &address, words], keep].concat())?;
        Ok(device)
    }

    /// Lets the devices sync in turn until none has anything left to do, and
    /// checks that all hold the same.
    pub fn settle(&self, devices: &[&Device]) {
        for _ in 0..ROUNDS {
            let mut quiet = true;
            for device in devices {
                let report = device.sync();
                assert_eq!(report["refused_versions"], 0, "{}: {report}", device.name);
                assert_eq!(report["failed"].to_string(), "[]", "{}", device.name);
                assert_eq!(report["paused"], 0, "{}: {report}", device.name);
                quiet &= report["uploaded"] == 0
                    && report["applied"] == 0
                    && report["no_file"] == serde_json::json!([])
                    && report["unfinished"] == false;
            }
            if quiet {
                for device in &devices[1..] {
                    assert_eq!(devices[0].files(), device.files());
                }
                self.tell("all devices are at rest and hold the same");
                return;
            }
        }
        panic!("the devices never come to rest");
    }

    // The end.

    /// Leaves everything that helps to understand a failure.
    pub fn keep_evidence(&self, why: &str) {
        self.tell(&format!("FAILED: {why}"));
        // One scenario closes the database, and may have failed right then.
        self.sql_from_outside("ALTER DATABASE THIS ALLOW_CONNECTIONS true");
        let sql = self.postgres.dump(&self.database, &[]);
        fs::write(self.home.join("database.sql"), sql).unwrap();
    }

    pub fn close(self) {
        drop(self.server.take());
        self.sql_from_outside("DROP DATABASE THIS WITH (FORCE)");
    }
}

/// A program that cargo put next to this one.
pub fn program(name: &str) -> PathBuf {
    let program = env::current_exe().unwrap().with_file_name(name);
    assert!(program.exists(), "{name} is not built: use scripts/e2e.sh");
    program
}

/// A device: a folder of files, and a new process for each thing that it does.
pub struct Device<'a> {
    world: &'a World<'a>,
    pub name: String,
    pub folder: PathBuf,
}

impl Device<'_> {
    pub fn start(&self, arguments: &[&str]) -> Running {
        let name = format!("{} {}", self.name, arguments.join(" "));
        self.world.tell(&name);
        let mut command = Command::new(program("device"));
        command.arg(&self.folder).args(arguments);
        let log = self.world.home.join(format!("{}.log", self.name));
        Running::start(name, &mut command, &log)
    }

    /// Runs a command to its end.
    pub fn run(&self, arguments: &[&str]) -> Result<String, String> {
        let result = self.start(arguments).finish();
        let (Ok(said) | Err(said)) = &result;
        for line in said.lines() {
            // Most of a report is empty, and hides the rest.
            let line = match line.strip_prefix("report: ").map(serde_json::from_str) {
                Some(Ok(Value::Object(mut report))) => {
                    report.retain(|_, value| {
                        !matches!(value.to_string().as_str(), "0" | "[]" | "false")
                    });
                    format!("report: {}", Value::Object(report))
                }
                _ => line.to_owned(),
            };
            self.world.tell(&format!("  {line}"));
        }
        result
    }

    /// Syncs and returns the report, or what the device said when it failed.
    pub fn try_sync(&self) -> Result<Value, String> {
        let said = self.run(&["sync"])?;
        let report = said.lines().find_map(|line| line.strip_prefix("report: "));
        Ok(serde_json::from_str(report.unwrap()).unwrap())
    }

    pub fn sync(&self) -> Value {
        let result = self.try_sync();
        result.unwrap_or_else(|said| panic!("{} cannot sync: {said}", self.name))
    }

    pub fn write(&self, file: &str, content: &str) {
        self.world.tell(&format!(
            "{} writes {file}: {}",
            self.name,
            start_of(content)
        ));
        fs::write(self.folder.join(file), content).unwrap();
    }

    pub fn delete(&self, file: &str) {
        self.world.tell(&format!("{} deletes {file}", self.name));
        fs::remove_file(self.folder.join(file)).unwrap();
    }

    /// Everything that the user of this device sees.
    pub fn files(&self) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(&self.folder).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if name.starts_with('.') {
                continue;
            }
            let mut content = String::new();
            let mut file = File::open(entry.path()).unwrap();
            file.read_to_string(&mut content).unwrap();
            files.insert(name, content);
        }
        files
    }

    /// Fails unless each of these texts is in some file.
    pub fn has_kept(&self, texts: &[&str]) {
        let files = self.files();
        for text in texts {
            let there = files.values().any(|content| content.contains(text));
            assert!(there, "{} lost {text:?}: {files:?}", self.name);
        }
    }

    /// The device is gone, with all that it knew.
    pub fn lose(self) {
        self.world.tell(&format!("{} is lost", self.name));
        fs::remove_dir_all(&self.folder).unwrap();
    }
}

fn start_of(content: &str) -> String {
    let start: String = content.chars().take(60).collect();
    if start.len() < content.len() {
        format!("{start}... ({} bytes)", content.len())
    } else {
        start
    }
}
