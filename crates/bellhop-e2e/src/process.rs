//! Programs that a scenario starts, stops and kills.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Nothing here takes this long, so whatever does is stuck.
const PATIENCE: Duration = Duration::from_secs(60);

pub fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < PATIENCE, "waited in vain: {what}");
        sleep(Duration::from_millis(10));
    }
}

pub fn random() -> u32 {
    let mut bytes = [0; 4];
    getrandom::fill(&mut bytes).unwrap();
    u32::from_ne_bytes(bytes)
}

/// A program that runs, with its output at the end of a log.
pub struct Running {
    name: String,
    child: Child,
    log: PathBuf,
    /// Where its output starts in the log.
    from: usize,
}

impl Running {
    /// `name` is for people, and stands above the output in the log.
    pub fn start(name: String, command: &mut Command, log: &Path) -> Self {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .unwrap();
        writeln!(file, "$ {name}").unwrap();
        let from = usize::try_from(file.metadata().unwrap().len()).unwrap();
        let child = command
            .stdin(Stdio::piped())
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .spawn();
        Self {
            child: child.unwrap_or_else(|error| panic!("cannot start {name}: {error}")),
            name,
            log: log.to_owned(),
            from,
        }
    }

    pub fn said(&self) -> String {
        let log = fs::read(&self.log).unwrap();
        String::from_utf8_lossy(&log[self.from..]).into_owned()
    }

    pub fn has_ended(&mut self) -> bool {
        self.child.try_wait().unwrap().is_some()
    }

    /// Waits for a line that starts with `what`, and returns the rest of it.
    pub fn wait_for(&mut self, what: &str) -> String {
        let mut found = None;
        wait_until(&format!("{} says {what:?}", self.name), || {
            let ended = self.has_ended();
            let said = self.said();
            // A line that is not complete yet does not count.
            let mut lines = said.split_inclusive('\n').filter(|l| l.ends_with('\n'));
            found = lines.find_map(|line| Some(line.strip_prefix(what)?.trim().to_owned()));
            assert!(found.is_some() || !ended, "{} ended: {said}", self.name);
            found.is_some()
        });
        found.unwrap()
    }

    pub fn answer(&mut self, line: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    /// Waits for the end. Returns the output, as an error when it failed.
    pub fn finish(mut self) -> Result<String, String> {
        wait_until(&format!("{} ends", self.name), || self.has_ended());
        if self.child.wait().unwrap().success() {
            Ok(self.said())
        } else {
            Err(self.said())
        }
    }

    /// Sends a signal by its name, such as `STOP`.
    pub fn signal(&self, name: &str) {
        let id = self.child.id().to_string();
        let sent = Command::new("kill")
            .args([&format!("-{name}"), &id])
            .status();
        assert!(sent.unwrap().success(), "no {name} for {}", self.name);
    }

    /// Ends it as a crash or a lost battery would: at once, with no goodbye.
    /// Returns false when it had ended by itself, which must be without an error.
    pub fn kill(mut self) -> bool {
        self.child.kill().unwrap();
        let status = self.child.wait().unwrap();
        let killed = status.signal() == Some(9);
        assert!(
            killed || status.success(),
            "{} failed: {}",
            self.name,
            self.said()
        );
        self.note(if killed { "(killed)" } else { "(had ended)" });
        killed
    }

    fn note(&self, text: &str) {
        let log = OpenOptions::new().append(true).open(&self.log);
        let _ = log.and_then(|mut log: File| writeln!(log, "{text}"));
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // A scenario that failed leaves nothing behind.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
