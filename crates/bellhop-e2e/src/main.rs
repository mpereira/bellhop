//! Runs Bellhop end to end: the real server, a real Postgres and Garage in
//! Docker, and each device as a process of its own. `scripts/e2e.sh` builds and starts it,
//! and `docs/testing.md` says what belongs here.

mod garage;
mod postgres;
mod process;
mod report;
mod scenarios;
mod world;

use std::any::Any;
use std::env;
use std::fs::{self, File};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

use garage::Garage;
use postgres::Postgres;
use report::Outcome;
use scenarios::Scenario;
use world::World;

/// They mostly wait for each other's disk, so more at once is not faster.
const AT_ONCE: usize = 4;

fn main() -> ExitCode {
    let filter = env::args().nth(1).unwrap_or_default();
    let chosen: Vec<_> = scenarios::ALL
        .iter()
        .filter(|scenario| scenario.name.starts_with(&filter))
        .collect();
    if chosen.is_empty() {
        eprintln!("No scenario starts with {filter:?}. There are:");
        for scenario in scenarios::ALL {
            eprintln!("  {}", scenario.name);
        }
        return ExitCode::from(2);
    }
    let program = env::current_exe().unwrap();
    let target = program.ancestors().nth(2).unwrap();
    // Cargo marks its folder with this file. Elsewhere, `e2e` could be anything.
    assert!(target.join("CACHEDIR.TAG").exists(), "use scripts/e2e.sh");
    // Held until the end, because another run would delete these files.
    let lock = File::create(target.join("e2e.lock")).unwrap();
    assert!(
        lock.try_lock().is_ok(),
        "another run uses {}",
        target.display()
    );
    let home = target.join("e2e");
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();

    let start = Instant::now();
    let postgres = Postgres::start(&home.join("postgres.log"));
    let garage = Garage::start(&home.join("garage.log"));
    let next = AtomicUsize::new(0);
    let outcomes = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..AT_ONCE {
            scope.spawn(|| {
                while let Some(scenario) = chosen.get(next.fetch_add(1, Ordering::Relaxed)) {
                    // Its name is in the message of a panic.
                    let named = thread::Builder::new().name(scenario.name.to_owned());
                    let run = || {
                        let start = Instant::now();
                        let folder = home.join(scenario.name.replace("::", "/"));
                        let world = World::new(&postgres, &garage, folder);
                        let failure = try_out(scenario, world);
                        let result = if failure.is_some() {
                            "FAILED"
                        } else {
                            "passed"
                        };
                        println!("{result} {}", scenario.name);
                        outcomes.lock().unwrap().push(Outcome {
                            scenario,
                            failure,
                            time: start.elapsed(),
                        });
                    };
                    thread::scope(|scope| drop(named.spawn_scoped(scope, run).unwrap()));
                }
            });
        }
    });
    let mut outcomes = outcomes.into_inner().unwrap();
    let place = |outcome: &Outcome| {
        chosen
            .iter()
            .position(|it| it.name == outcome.scenario.name)
    };
    outcomes.sort_by_key(place);
    let text = report::write(&outcomes, &postgres.version(), start.elapsed());
    fs::write(home.join("report.md"), &text).unwrap();
    println!(
        "\n{text}\nThe report and the logs are in {}.",
        home.display()
    );
    if outcomes.iter().all(|outcome| outcome.failure.is_none()) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Returns what went wrong, if anything did.
fn try_out(scenario: &Scenario, world: World) -> Option<String> {
    let result = catch_unwind(AssertUnwindSafe(|| (scenario.run)(&world)));
    let mut failure = result.err().map(|panic| message(&*panic));
    // A trouble with the evidence must not cost the report.
    let end = catch_unwind(AssertUnwindSafe(|| {
        if let Some(why) = &failure {
            world.keep_evidence(why);
        }
        world.close();
    }));
    if let Err(panic) = end {
        let why = failure.get_or_insert_default();
        *why += &format!("\nthe end of the scenario failed too: {}", message(&*panic));
    }
    failure
}

fn message(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().cloned();
    let text = text.or_else(|| panic.downcast_ref::<&str>().map(|&text| text.to_owned()));
    text.unwrap_or_else(|| "a panic without a message".to_owned())
}
