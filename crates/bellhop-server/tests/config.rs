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

/// Or a device with much to send could never sync.
#[test]
fn nginx_lets_the_largest_batch_through_and_names_the_client() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let example = Config::read(&here.join("bellhop.example.toml")).unwrap();
    let nginx = std::fs::read_to_string(here.join("../../deploy/linux/nginx.conf")).unwrap();
    let (_, after) = nginx.split_once("client_max_body_size ").unwrap();
    let (megabytes, _) = after.split_once("m;").unwrap();
    assert!(example.body_bytes() <= megabytes.parse::<usize>().unwrap() << 20);
    // Else a client could make up its own address.
    let header = format!("proxy_set_header {} $remote_addr;", example.client_address);
    assert!(nginx.contains(&header));
}

/// `docker-compose.yml` builds this version, so a new value must be there too.
#[test]
fn the_config_in_the_compose_file_has_every_value() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let compose = std::fs::read_to_string(here.join("../../docker-compose.yml")).unwrap();
    let (_, config) = compose.split_once("    content: |\n").unwrap();
    let (config, _) = config.split_once("\nvolumes:\n").unwrap();
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(&file, config).unwrap();
    Config::read(file.path()).unwrap();
}
