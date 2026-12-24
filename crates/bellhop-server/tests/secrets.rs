//! The config holds the password of the database and the key of the store. No
//! message may show them, because more people read a log than the config.

use std::process::Command;

const SECRETS: [&str; 2] = ["the-password", "the-secret-key"];

const ADDRESS: &str = "database_url is not the address of a database";

/// The example config with files, and with both secrets.
fn config() -> String {
    let example = include_str!("../bellhop.example.toml");
    let (values, files) = example.split_once("# [files]").unwrap();
    let files = files
        .lines()
        .map(|line| line.trim_start_matches(['#', ' ']));
    let files: Vec<_> = files.filter(|line| line.contains(" = ")).collect();
    let config = format!("{values}[files]\n{}", files.join("\n"))
        .replace("bellhop:bellhop@", "bellhop:the-password@")
        .replace("secret_key = \"\"", "secret_key = \"the-secret-key\"");
    assert!(SECRETS.iter().all(|secret| config.contains(secret)));
    config
}

/// What the server prints about this config.
fn printed(config: &str) -> String {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("bellhop.toml");
    std::fs::write(&file, config).unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_bellhop-server"));
    let server = server.arg("--config").arg(&file).arg("validate-config");
    let done = server.output().unwrap();
    String::from_utf8([done.stdout, done.stderr].concat()).unwrap()
}

#[test]
fn a_wrong_config_is_not_quoted() {
    let good = config();
    assert_eq!(printed(&good), "the config is valid\n");
    let mut wrong = 0;
    for line in good.lines() {
        let Some((name, value)) = line.split_once(" = ") else {
            continue;
        };
        for other in [
            String::new(),
            format!("{name}x = {value}"),
            format!("{name} {value}"),
            format!("{name} = {}", value.trim_matches('"')),
            format!("{name} = {}", value.trim_end_matches('"')),
            format!("{name} = [{value}]"),
            format!("{line}\n{line}"),
            line.replace("the-password", "12?the-password"),
            line.replace("the-password", "12#the-password"),
            line.replace("the-password", "12/the-password"),
            line.replace("the-password", "12?sslmode=the-password"),
            line.replace("the-password", "12?=the-password"),
        ] {
            let text = printed(&good.replacen(line, &other, 1));
            for secret in SECRETS {
                assert!(!text.contains(secret), "{other} gives {text}");
            }
            wrong += usize::from(text.contains("Error"));
        }
    }
    assert!(wrong > 100, "only {wrong} were wrong");
}

#[test]
fn a_wrong_config_says_where() {
    let good = config();
    for (from, to, says) in [
        ("listen = ", "listn = ", "line 3: unknown field `listn`"),
        ("listen = \"127.0.0.1:2355\"", "", "missing field `listen`"),
        ("postgres://", "\" postgres://", "line 4 is not"),
        ("the-password", "a?b", ADDRESS),
        ("the-password", "a/b", ADDRESS),
        ("the-password", "a#b", ADDRESS),
        ("the-password", "12?b", ADDRESS),
        ("the-password", "12#b", ADDRESS),
        ("the-password", "12?=b", ADDRESS),
        ("the-password", "12?sslmode=b", ADDRESS),
        ("/bellhop\"", "/bellhop?sslmod=disable\"", ADDRESS),
        ("the-password", "a%3Fb", "the config is valid"),
        (
            "bellhop:the-password@localhost/",
            "localhost:5432/a@",
            "the config is valid",
        ),
        (
            "/bellhop\"",
            "/b?application_name=a@b\"",
            "the config is valid",
        ),
        ("bellhop:the-password@", "", "the config is valid"),
        (
            "bellhop:the-password@localhost/",
            "localhost:1/b?password=a@b&dbname=",
            "the config is valid",
        ),
    ] {
        assert!(good.contains(from), "{from}");
        let text = printed(&good.replacen(from, to, 1));
        assert!(text.contains(says), "{to} gives {text}");
    }
}
