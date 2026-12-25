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
    let compose = std::fs::read_to_string(here.join("../../docker-compose.yml")).unwrap();
    for line in [
        format!("- \"127.0.0.1:{PORT}:{PORT}\""),
        format!("listen = \"0.0.0.0:{PORT}\""),
    ] {
        let there = compose.lines().any(|it| it.trim() == line);
        assert!(there, "docker-compose.yml has no {line}");
    }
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
