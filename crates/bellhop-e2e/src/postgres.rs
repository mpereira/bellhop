//! The Docker container with the database of one run. Each scenario has a
//! database of its own in it.
//!
//! The container runs while its input, a pipe from this program, is open. So it
//! is gone after a panic, after Ctrl-C and when this program is killed.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

use crate::process::{random, wait_until};

/// The Postgres of `ci.yml` and `docker-compose.yml`.
pub const IMAGE: &str =
    "postgres:18-alpine@sha256:8b91ad9fee480dd9c050dd82285299bd6922db2a7cf19afb00fdb936ec561ce5";

pub struct Postgres {
    container: String,
    run: Child,
    port: String,
}

impl Postgres {
    pub fn start(log: &Path) -> Self {
        let container = format!("bellhop-e2e-{:08x}", random());
        let log = File::create(log).unwrap();
        let run = Command::new("docker")
            .args(["run", "--rm", "--interactive", "--name", &container])
            .args(["--env", "POSTGRES_PASSWORD=bellhop"])
            // The data is in memory, and the port is for this computer only.
            .args(["--tmpfs", "/var/lib/postgresql"])
            .args(["--publish", "127.0.0.1::5432"])
            .args(["--entrypoint", "sh", IMAGE, "-c"])
            .arg("docker-entrypoint.sh postgres & cat")
            .stdin(Stdio::piped())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("cannot run docker");
        let mut postgres = Self {
            container,
            run,
            port: String::new(),
        };
        // While it sets itself up, Postgres listens on its socket only.
        let ready = ["pg_isready", "--host", "127.0.0.1"];
        wait_until("Postgres answers", || {
            let ended = postgres.run.try_wait().unwrap();
            assert!(ended.is_none(), "docker ended: see postgres.log");
            postgres.exec(&ready).output().unwrap().status.success()
        });
        let port = docker(Command::new("docker").args(["port", &postgres.container, "5432/tcp"]));
        postgres.port = port.trim().rsplit(':').next().unwrap().to_owned();
        postgres
    }

    fn exec(&self, command: &[&str]) -> Command {
        let mut docker = Command::new("docker");
        docker
            .args(["exec", "--interactive", "--user", "postgres"])
            .arg(&self.container)
            .args(command)
            .stdin(Stdio::null());
        docker
    }

    /// Runs a statement and returns its rows as plain text.
    pub fn sql(&self, database: &str, statement: &str) -> String {
        let psql = ["psql", "-v", "ON_ERROR_STOP=1", "-At", "-d", database, "-c"];
        let rows = docker(self.exec(&psql).arg(statement));
        rows.trim_end().to_owned()
    }

    pub fn version(&self) -> String {
        self.sql("postgres", "SHOW server_version")
    }

    pub fn url(&self, database: &str) -> String {
        format!(
            "postgres://postgres:bellhop@127.0.0.1:{}/{database}",
            self.port
        )
    }

    pub fn dump(&self, database: &str, options: &[&str]) -> String {
        docker(self.exec(&["pg_dump", "-d", database]).args(options))
    }

    /// Runs a file of statements, such as a dump.
    pub fn load(&self, database: &str, file: &Path) {
        let psql = ["psql", "-v", "ON_ERROR_STOP=1", "-q", "-d", database];
        docker(self.exec(&psql).stdin(File::open(file).unwrap()));
    }

    /// Opens a transaction with a statement that takes a lock, and keeps it.
    pub fn hold(&self, database: &str, statement: &str) -> Hold {
        let mut psql = self
            .exec(&["psql", "-v", "ON_ERROR_STOP=1", "-qAt", "-d", database])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = psql.stdin.take().unwrap();
        writeln!(input, "BEGIN;\n{statement};\n\\echo held").unwrap();
        let said = BufReader::new(psql.stdout.take().unwrap());
        let held = said.lines().any(|line| line.unwrap() == "held");
        assert!(held, "the lock was not taken");
        Hold { psql, input }
    }
}

impl Drop for Postgres {
    fn drop(&mut self) {
        // Closes the pipe first, which ends the container.
        let _ = self.run.wait();
    }
}

/// Lets go of its lock when it is dropped, because the transaction ends.
pub struct Hold {
    psql: Child,
    input: ChildStdin,
}

impl Drop for Hold {
    fn drop(&mut self) {
        // The end of the input would do, but it closes after this.
        let _ = writeln!(self.input, "ROLLBACK;\n\\q");
        let _ = self.psql.wait();
    }
}

fn docker(command: &mut Command) -> String {
    let output = command.stderr(Stdio::piped()).output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{command:?} failed: {errors}");
    String::from_utf8(output.stdout).unwrap()
}
