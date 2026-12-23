//! What a run writes down for people.

use std::process::Command;
use std::time::Duration;

use crate::postgres::IMAGE;
use crate::scenarios::{Scenario, WAITING};

pub struct Outcome<'a> {
    pub scenario: &'a Scenario,
    /// What went wrong, if anything did.
    pub failure: Option<String>,
    pub time: Duration,
}

pub fn write(outcomes: &[Outcome], postgres: &str, time: Duration) -> String {
    let failed: Vec<_> = outcomes.iter().filter(|it| it.failure.is_some()).collect();
    let passed = outcomes.len() - failed.len();
    let mut text = format!(
        "## End-to-end tests\n\n\
         **{passed} of {} passed** in {:.0} s, at commit `{}`, with Postgres {postgres} (`{}`).\n\n\
         | Scenario | What it proves | Result | Time |\n\
         | --- | --- | --- | ---: |\n",
        outcomes.len(),
        time.as_secs_f64(),
        commit(),
        IMAGE.split('@').next().unwrap_or(IMAGE),
    );
    for outcome in outcomes {
        let Scenario { name, proves, .. } = outcome.scenario;
        let result = match outcome.failure {
            None => "passed",
            Some(_) => "**failed**",
        };
        let seconds = outcome.time.as_secs_f64();
        text += &format!("| `{name}` | {proves} | {result} | {seconds:.1} s |\n");
    }
    for outcome in failed {
        let name = outcome.scenario.name;
        let why = outcome.failure.as_deref().unwrap_or_default();
        text += &format!(
            "\n### `{name}`\n\n```text\n{}\n```\n\n\
             Run it again with `scripts/e2e.sh {name}`. Its folder has `story.txt` with each \
             step, the log of the server and of each device, the devices' files, and the \
             database as `database.sql`.\n",
            why.trim_end(),
        );
    }
    text += "\n### Not tested yet\n\n| What | Waits for |\n| --- | --- |\n";
    for (what, waits_for) in WAITING {
        text += &format!("| {what} | {waits_for} |\n");
    }
    text
}

/// The commit, and whether the files are different from it.
fn commit() -> String {
    let git = |arguments: &[&str]| {
        let output = Command::new("git").args(arguments).output().ok()?;
        Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let commit = git(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_default();
    match git(&["status", "--porcelain"]) {
        Some(changes) if changes.is_empty() => commit,
        _ => commit + " with changes",
    }
}
