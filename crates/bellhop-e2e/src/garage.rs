//! The Docker container with the store for files of one run.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::process::{random, wait_until};

/// The Garage of `scripts/garage.sh` and `docker-compose.yml`.
const IMAGE: &str =
    "dxflrs/garage:v2.6.0@sha256:4b5a318fc9fe2fbec5d3af590eeafe05d83492e6411266fa0b9e215c20264013";
const KEY: &str = "GK000000000000000000000001";
const SECRET: &str = "0000000000000000000000000000000000000000000000000000000000000001";

pub struct Garage {
    container: String,
    run: Child,
    log: PathBuf,
    port: String,
}

impl Garage {
    pub fn start(log: &Path) -> Self {
        let container = format!("bellhop-e2e-garage-{:08x}", random());
        let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/garage.toml");
        let config = fs::canonicalize(config).unwrap();
        let out = File::create(log).unwrap();
        // It ends with this program, also after Ctrl-C. Its image has no shell
        // that could wait for the end of a pipe, so it stays after a `kill -9`.
        let run = Command::new("docker")
            .args(["run", "--rm", "--name", &container])
            .args(["--publish", "127.0.0.1::3900"])
            .arg("--volume")
            .arg(format!("{}:/etc/garage.toml:ro", config.display()))
            .args(["--env", "GARAGE_DEFAULT_BUCKET=bellhop"])
            .args(["--env", &format!("GARAGE_DEFAULT_ACCESS_KEY={KEY}")])
            .args(["--env", &format!("GARAGE_DEFAULT_SECRET_KEY={SECRET}")])
            .args([IMAGE, "/garage", "server"])
            .args(["--single-node", "--default-bucket"])
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .expect("cannot run docker");
        let mut garage = Self {
            container,
            run,
            log: log.to_owned(),
            port: String::new(),
        };
        wait_until("Garage answers", || {
            let ended = garage.run.try_wait().unwrap();
            assert!(ended.is_none(), "docker ended: see garage.log");
            garage.said().contains("S3 API server listening")
        });
        let port = Command::new("docker")
            .args(["port", &garage.container, "3900/tcp"])
            .output()
            .unwrap();
        let port = String::from_utf8(port.stdout).unwrap();
        garage.port = port.trim().rsplit(':').next().unwrap().to_owned();
        garage
    }

    pub fn said(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }

    /// The part of the server's config that turns files on.
    pub fn config(&self) -> String {
        let port = &self.port;
        format!(
            "[files]\nendpoint = \"http://127.0.0.1:{port}\"\nregion = \"garage\"\n\
             bucket = \"bellhop\"\naccess_key = \"{KEY}\"\nsecret_key = \"{SECRET}\"\n\
             timeout_seconds = 30\nfile_bytes = 4_000_000_000\n\
             account_file_bytes = 10_000_000_000\naccount_stored_bytes = 20_000_000_000\nupload_days = 7\n\
             upload_link_seconds = 86_400\ndownload_link_seconds = 3_600\n\
             file_keep_days = 30\n"
        )
    }
}

impl Drop for Garage {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", &self.container])
            .stdout(Stdio::null())
            .status();
        let _ = self.run.wait();
    }
}
