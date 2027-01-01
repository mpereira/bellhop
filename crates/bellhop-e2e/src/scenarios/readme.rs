use std::fs;
use std::process::Command;

use bellhop_sync::RecoveryWords;

use crate::process::{Running, wait_until};
use crate::world::{World, program};

const FOLDER: &str = "cargo run -p bellhop-sync --example folder -- ";
/// What the readme shows in place of the values that differ each time.
const INVITE: &str = "EXAMPLE-INVITE";
const CODE: &str = "EXAMPLE-CODE";
const WORDS: &str = "river candle window … orbit";
const DIGITS: &str = "482913";
const PAPER: &str = "K7M";
const ASKED: [usize; 3] = [3, 12, 20];
/// These get the released server, or a copy of this repository. The nightly run
/// does that, and here the server is the one of this scenario.
const NOT_HERE: [&str; 5] = [
    "mkdir bellhop-try",
    "cd ",
    "curl -fLO ",
    "git clone ",
    "docker compose up ",
];

/// Runs each command under "Run a server" in docs/quickstart.md, and compares what
/// the programs print with the block below it. The config that it shows is the
/// file that a reader downloads.
pub fn its_commands_print_what_it_shows(world: &World) {
    world.migrate_and_start();
    let readme = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/quickstart.md");
    let readme = fs::read_to_string(readme).unwrap();
    let (_, section) = readme.split_once("\n## Run a server\n").unwrap();
    let (section, _) = section.split_once("\n## ").unwrap();
    let mut walk = Walk {
        world,
        real: Vec::new(),
    };
    let (mut said, mut shown, mut compared) = (String::new(), String::new(), 0);
    let mut check = |said: &mut String, shown: &mut String| {
        if !shown.is_empty() {
            assert!(
                matches(&lines(said), &lines(shown)),
                "the readme shows\n{shown}\nbut the programs print\n{said}"
            );
            compared += 1;
        }
        said.clear();
        shown.clear();
    };
    // Every second part is a block, which starts with its language.
    for block in section.split("\n```").skip(1).step_by(2) {
        let (language, text) = block.split_once('\n').unwrap();
        if language == "bash" {
            check(&mut said, &mut shown);
            for command in text.lines() {
                said += &walk.run(command);
            }
        } else if language == "toml" {
            let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/try/bellhop.toml");
            assert_eq!(format!("{text}\n"), fs::read_to_string(config).unwrap());
        } else {
            shown += text;
            shown.push('\n');
        }
    }
    check(&mut said, &mut shown);
    assert_eq!(compared, 5, "a step of the readme shows no output");
}

struct Walk<'a> {
    world: &'a World<'a>,
    /// Each real value, with what the readme shows in its place.
    real: Vec<(String, &'static str)>,
}

impl Walk<'_> {
    fn run(&mut self, command: &str) -> String {
        let said = if NOT_HERE.iter().any(|start| command.starts_with(start)) {
            String::new()
        } else if command == "docker compose logs server" {
            let log = self.world.server_log();
            let port = self.world.address().split_off("http://127.0.0.1:".len());
            let end = format!("  INFO listening on 127.0.0.1:{port}");
            assert!(log.trim_end().ends_with(&end), "the server says\n{log}");
            let (_, start) = log.rsplit_once("  INFO bellhop-server ").unwrap();
            // Only this setting is not the one of the reader.
            let start = start.lines().next().unwrap();
            let start = start.replace("log_clients=true", "log_clients=false");
            format!(
                "server-1  | 2026-12-25T12:14:48.907391Z  INFO bellhop-server {start}\n\
                 server-1  | 2026-12-25T12:14:48.907468Z  INFO listening on 0.0.0.0:2355\n"
            )
        } else if let Some(command) = command.strip_prefix("docker compose run --rm server ") {
            let said = self.world.server(&[command]).unwrap();
            self.real.push((said.trim().to_owned(), INVITE));
            said
        } else if command.starts_with(&format!("{FOLDER}pair ")) {
            self.pair(command)
        } else if command.starts_with(&format!("{FOLDER}create ")) {
            self.create(command)
        } else {
            self.start(command).finish().unwrap()
        };
        self.as_shown(said)
    }

    /// Types the three words that the program asks for.
    fn create(&mut self, command: &str) -> String {
        let mut program = self.start(command);
        let questions = |program: &Running| -> Vec<String> {
            let said = program.said();
            let asks = said.lines().filter(|line| line.starts_with("Type word "));
            // One that is complete.
            asks.filter(|line| line.ends_with(':'))
                .map(str::to_owned)
                .collect()
        };
        let mut code = String::new();
        for at in 0..3 {
            wait_until("a question comes", || questions(&program).len() > at);
            let (question, said) = (questions(&program).remove(at), program.said());
            let (_, after) = said.split_once("Write these words down:\n\n").unwrap();
            let words = after.lines().next().unwrap();
            let paper = RecoveryWords::parse(words).expect("these are not the 24 words");
            code = paper.short_id();
            let number = question
                .trim_start_matches("Type word ")
                .trim_end_matches(':');
            let word = words.split(' ').nth(number.parse::<usize>().unwrap() - 1);
            program.answer(word.unwrap());
            if at == 0 {
                self.real.push((words.to_owned(), WORDS));
            }
        }
        let asked = questions(&program);
        let mut said = program.finish().unwrap();
        // Only in these lines, because such short values can be a part of others too.
        for (question, number) in asked.iter().zip(ASKED) {
            said = said.replacen(question, &format!("Type word {number}:"), 1);
        }
        let (_, after) = said.split_once("This is paper ").unwrap();
        let (paper, _) = after.split_once('.').unwrap();
        assert_eq!(paper, code);
        said.replacen(
            &format!("This is paper {paper}."),
            &format!("This is paper {PAPER}."),
            1,
        )
    }

    /// The two terminals of the pairing, in the order in which a person reads them.
    fn pair(&mut self, command: &str) -> String {
        let mut first = self.start(command);
        let join = format!("{FOLDER}join two ");
        let code = first.wait_for(&join);
        let mut second = self.start(&format!("{join}{code}"));
        let digits = second.wait_for("Answer y on the other side if it shows ");
        assert!(digits.len() == 6 && digits.bytes().all(|it| it.is_ascii_digit()));
        let question = first.wait_for("\"two\" shows ");
        assert_eq!(question, format!("{digits}? [y/N]"));
        first.answer("y");
        let (first, second) = (first.finish().unwrap(), second.finish().unwrap());
        self.real.extend([(code, CODE), (digits, DIGITS)]);
        let (before, question) = first.split_once("\"two\"").unwrap();
        format!("{before}{second}\"two\"{question}")
    }

    fn start(&self, command: &str) -> Running {
        let mut real = command.replace("http://localhost:2355", &self.world.address());
        for (value, shown) in &self.real {
            real = real.replace(shown, value);
        }
        self.world.tell(&real);
        let mut program = if let Some(arguments) = real.strip_prefix(FOLDER) {
            let mut folder = Command::new(program("examples/folder"));
            folder.args(arguments.split(' '));
            folder
        } else {
            let mut shell = Command::new("sh");
            shell.args(["-c", &real]);
            shell
        };
        program.current_dir(&self.world.home);
        // The two programs of a pairing run at once, so each has its own log.
        let log = format!("readme-{:08x}.log", crate::process::random());
        Running::start(real, &mut program, &self.world.home.join(log))
    }

    fn as_shown(&self, mut said: String) -> String {
        for (value, shown) in &self.real {
            said = said.replace(value, shown);
        }
        said
    }
}

fn lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .collect()
}

/// A line of the readme with nothing but `…` stands for any lines, or none. They
/// must be indented, so that it does not reach from one report into the next.
fn matches(said: &[&str], shown: &[&str]) -> bool {
    match shown {
        [] => said.is_empty(),
        [first, rest @ ..] if first.trim() == "…" => {
            let inside = said.iter().take_while(|line| line.starts_with(' '));
            (0..=inside.count()).any(|skipped| matches(&said[skipped..], rest))
        }
        [first, rest @ ..] => said.first() == Some(first) && matches(&said[1..], rest),
    }
}
