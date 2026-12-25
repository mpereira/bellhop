//! The config holds the password of the database and the key of the store. No
//! message may show them, because more people read a log than the config.

use std::path::Path;
use std::process::Command;

use bellhop_server::config::Config;

const SECRETS: [&str; 2] = ["the-password", "the-secret-key"];

const DATABASE: &str = "postgres://bellhop:the-password@localhost/bellhop";
const FILE: &str = "secrets_file = \"THERE\"";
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

/// The same, with the secrets in a file of their own.
fn two_files() -> (String, &'static str) {
    let config = config()
        .replace("# secrets_file = \"/etc/bellhop-secrets.toml\"", FILE)
        .replace(DATABASE, "${secret:database_url}")
        .replace("the-secret-key", "${secret:store}");
    assert!(config.contains(FILE) && !SECRETS.iter().any(|it| config.contains(it)));
    let secrets = "database_url = \"postgres://bellhop:the-password@localhost/bellhop\"\nstore = \"the-secret-key\"\n";
    (config, secrets)
}

/// Without the variables of whoever runs the test.
fn validate(file: &Path) -> Command {
    let mut server = Command::new(env!("CARGO_BIN_EXE_bellhop-server"));
    server.arg("--config").arg(file).arg("validate-config");
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("PG")) {
        server.env_remove(name);
    }
    server
}

/// What the server prints about this config.
fn printed(config: &str) -> String {
    printed_with(config, "")
}

fn printed_with(config: &str, secrets: &str) -> String {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("bellhop.toml");
    let beside = folder.path().join("secrets.toml");
    std::fs::write(&beside, secrets).unwrap();
    let there = format!("secrets_file = {beside:?}");
    std::fs::write(&file, config.replace(FILE, &there)).unwrap();
    let done = validate(&file).output().unwrap();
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
        ("listen = ", "listn = ", "line 10: unknown field `listn`"),
        ("listen = \"127.0.0.1:2355\"", "", "missing field `listen`"),
        ("postgres://bellhop", "\" postgres://", "line 11 is not"),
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

#[test]
fn the_secrets_can_be_in_a_file_of_their_own() {
    let (config, secrets) = two_files();
    assert_eq!(printed_with(&config, secrets), "the config is valid\n");
}

/// Each secret gets to its own place.
#[test]
fn every_text_can_come_from_the_secrets_file() {
    let (mut text, _) = two_files();
    let names = ["endpoint", "region", "bucket", "access_key", "secret_key"];
    let folder = tempfile::tempdir().unwrap();
    let beside = folder.path().join("secrets.toml");
    let mut secrets = format!("database_url = \"{DATABASE}\"\n");
    for name in names {
        let line = text
            .lines()
            .find(|it| it.starts_with(&format!("{name} = ")));
        let line = line.unwrap().to_string();
        text = text.replace(&line, &format!("{name} = \"${{secret:{name}}}\""));
        secrets.push_str(&format!("{name} = \"https://{name}\"\n"));
    }
    std::fs::write(&beside, secrets).unwrap();
    let file = folder.path().join("bellhop.toml");
    let there = format!("secrets_file = {beside:?}");
    std::fs::write(&file, text.replace(FILE, &there)).unwrap();
    let config = Config::read(&file).unwrap();
    let files = config.files.unwrap();
    assert_eq!(config.database_url, DATABASE);
    let read = [
        files.endpoint,
        files.region,
        files.bucket,
        files.access_key,
        files.secret_key,
    ];
    assert_eq!(read, names.map(|name| format!("https://{name}")));
}

/// `PGHOSTADDR` would send the server to another computer than the address says.
#[test]
fn a_variable_of_postgres_stops_the_server() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("bellhop.toml");
    std::fs::write(&file, config()).unwrap();
    for variable in [
        "PGHOSTADDR",
        "PGPASSWORD",
        "PGPASSFILE",
        "PGNEWINTHELIBRARY",
    ] {
        let done = validate(&file)
            .env(variable, "the-password")
            .output()
            .unwrap();
        let text = String::from_utf8(done.stderr).unwrap();
        assert!(text.contains(&format!("{variable} is set")), "{text}");
        assert!(!done.status.success() && !text.contains("the-password"));
    }
}

/// Nothing is taken as it stands there, and nothing is left over.
#[test]
fn a_secret_and_its_place_belong_together() {
    let (config, secrets) = two_files();
    let more = format!("{secrets}more = \"the-secret-key\"\n");
    for (config, secrets, says) in [
        (
            config.replace(FILE, ""),
            secrets,
            "database_url: there is no `secrets_file` with a line `database_url = ",
        ),
        (
            config.replace(":store}", ":other}"),
            secrets,
            "secret_key: there is no `secrets_file` with a line `other = ",
        ),
        (
            config.replace(
                "${secret:database_url}",
                "postgres://${secret:database_url}",
            ),
            secrets,
            "database_url: `${secret:…}` has to be the whole value",
        ),
        (
            config.replace(":store}", ":store}${secret:store}"),
            secrets,
            "secret_key: `${secret:…}` has to be the whole value",
        ),
        (
            config.clone(),
            &more,
            "nothing in the config uses `more` of the secrets file",
        ),
        (config.clone(), "database_url", "secrets.toml is not valid"),
        (config.clone(), "store = 5", "line 1 is not"),
        (config, &secrets.replace("the-password", "a?b"), ADDRESS),
    ] {
        let text = printed_with(&config, secrets);
        assert!(text.contains(says), "{says} is not in {text}");
    }
}

#[test]
fn a_wrong_secrets_file_is_not_quoted() {
    let (config, secrets) = two_files();
    let mut wrong = 0;
    for line in secrets.lines() {
        let (name, value) = line.split_once(" = ").unwrap();
        for other in [
            String::new(),
            value.into(),
            format!("{name}x = {value}"),
            format!("{name} {value}"),
            format!("{name} = {}", value.trim_matches('"')),
            format!("{name} = {}", value.trim_end_matches('"')),
            format!("{name} = [{value}]"),
            format!("[{name}]\nvalue = {value}"),
            format!("{line}\n{line}"),
            line.replace("the-password", "12?the-password"),
            line.replace("the-password", "12?sslmode=the-password"),
        ] {
            let text = printed_with(&config, &secrets.replacen(line, &other, 1));
            for secret in SECRETS {
                assert!(!text.contains(secret), "{other} gives {text}");
            }
            wrong += usize::from(text.contains("Error"));
        }
    }
    assert!(wrong > 18, "only {wrong} were wrong");
}
