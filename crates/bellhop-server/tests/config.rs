use std::path::Path;

use bellhop_server::config::Config;

const PORT: u16 = 2355;

/// The config has no hidden default, so Bellhop's port is the one of the example
/// file and of `docker-compose.yml`.
#[test]
fn the_port_is_2355_where_nobody_chose_another() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let example = Config::read(&here.join("bellhop.example.toml")).unwrap();
    assert_eq!(example.listen.port(), PORT);
    let published = format!("- \"127.0.0.1:{PORT}:{PORT}\"");
    let listen = format!("listen = \"0.0.0.0:{PORT}\"");
    for (file, line) in [
        ("docker-compose.yml", &published),
        ("docker-compose.yml", &listen),
        ("deploy/try/docker-compose.yml", &published),
        ("deploy/try/bellhop.toml", &listen),
    ] {
        let text = std::fs::read_to_string(here.join("../..").join(file)).unwrap();
        let there = text.lines().any(|it| it.trim() == line);
        assert!(there, "{file} has no {line}");
    }
}

/// The readme shows it whole and calls it the smallest one, so it has the values
/// of the example and nothing else.
#[test]
fn the_config_for_a_first_look_has_the_values_of_the_example() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |file| std::fs::read_to_string(here.join(file)).unwrap();
    let values = |text: &str| -> Vec<String> {
        let lines = text
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        lines
            .map(|line| {
                line.replace("127.0.0.1", "0.0.0.0")
                    .replace("@localhost/", "@database/")
            })
            .collect()
    };
    Config::read(&here.join("../../deploy/try/bellhop.toml")).unwrap();
    assert_eq!(
        values(&read("../../deploy/try/bellhop.toml")),
        values(&read("bellhop.example.toml"))
    );
}

/// Or a device with much to send could never sync.
#[test]
fn nginx_lets_the_largest_batch_through() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let example = Config::read(&here.join("bellhop.example.toml")).unwrap();
    let nginx = std::fs::read_to_string(here.join("../../deploy/linux/nginx.conf")).unwrap();
    let (_, after) = nginx.split_once("client_max_body_size ").unwrap();
    let (megabytes, _) = after.split_once("m;").unwrap();
    assert!(example.body_bytes() <= megabytes.parse::<usize>().unwrap() << 20);
}
