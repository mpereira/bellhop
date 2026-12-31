//! The settings of an app: the standard set, and values that cannot work.

use std::time::Duration;

use bellhop_sync::{Bellhop, Config, Error, MemorySecretStore};

fn standard() -> Config {
    Config::new("https://sync.example", "nowhere")
}

fn wrong(change: impl FnOnce(&mut Config)) -> Option<&'static str> {
    let mut config = standard();
    change(&mut config);
    match Bellhop::open(config, MemorySecretStore::default()) {
        Err(Error::Config(why)) => Some(why.split(' ').next().unwrap()),
        other => other.map(|_| None).unwrap(),
    }
}

/// Each one alone, next to the last value that fits. An app hears it at its start, and
/// not at the first large record or the first pairing.
#[test]
fn values_that_do_not_fit_together_are_refused() {
    assert_eq!(wrong(|_| {}), None);
    assert_eq!(wrong(|it| it.padding_bytes = 0), Some("padding_bytes"));
    assert_eq!(wrong(|it| it.padding_bytes = 1), None);

    // A record without a name or a content has 42 bytes and the name of the device, and
    // 41 bytes around it.
    for (padding, least) in [(1, 42 + 2 + 41), (32, 64 + 41)] {
        let small = |record| {
            wrong(move |it| {
                it.device_name = " Me ".into();
                (it.padding_bytes, it.max_record_bytes) = (padding, record);
            })
        };
        assert_eq!(small(least - 1), Some("max_record_bytes"));
        assert_eq!(small(least), None);
    }
    assert_eq!(
        wrong(|it| it.max_record_bytes = 296),
        Some("max_record_bytes")
    );
    assert_eq!(wrong(|it| it.max_record_bytes = 297), None);
    let huge = wrong(|it| it.padding_bytes = usize::MAX);
    assert_eq!(huge, Some("max_record_bytes"));

    // Two records and 1,500 bytes, in JSON.
    let answer = (2 * standard().max_record_bytes as u64 + 1500) / 3 * 4;
    assert_eq!(
        wrong(|it| it.max_answer_bytes = answer),
        Some("max_answer_bytes")
    );
    assert_eq!(wrong(|it| it.max_answer_bytes = answer + 4), None);
    let huge = wrong(|it| it.max_record_bytes = usize::MAX);
    assert_eq!(huge, Some("max_answer_bytes"));

    let percent = |percent| wrong(move |it| it.delete_pause_percent = percent);
    assert_eq!(percent(101), Some("delete_pause_percent"));
    assert_eq!(percent(100), None);
    for time in [
        |it: &mut Config| it.foreground_interval = Duration::ZERO,
        |it: &mut Config| it.background_interval = Duration::ZERO,
    ] {
        assert_eq!(wrong(time), Some("foreground_interval"));
    }
    assert_eq!(wrong(|it| it.edit_delay = Duration::ZERO), None);
    let name = wrong(|it| it.device_name = " \n".into());
    assert_eq!(name, Some("device_name"));
}

#[test]
fn an_app_sets_one_value_and_keeps_the_others() {
    let config = Config {
        device_name: "Kitchen tablet".into(),
        ..standard()
    };
    assert_eq!(config.server, "https://sync.example");
    assert_eq!(config.request_timeout, Duration::from_mins(1));
    // Without a name nobody could tell this device from the others.
    assert!(!standard().device_name.is_empty());
}

/// The largest answers of a server with the example config: see "Limits" in
/// `docs/server.md`. A page of changes is as large as the device wants.
#[test]
fn the_standard_set_fits_the_example_server() {
    let example = include_str!("../../bellhop-server/bellhop.example.toml");
    let value = |name: &str| -> u64 {
        let mut lines = example.lines().filter_map(|line| line.split_once(" = "));
        let (_, value) = lines.find(|(it, _)| *it == name).expect(name);
        let value = value.split('#').next().unwrap().trim();
        value.replace('_', "").parse().unwrap()
    };
    let ours = standard();
    let record = value("record_bytes");
    assert!(ours.max_record_bytes as u64 >= record);
    let state = record + 500 + 100 * value("batch_writes");
    for answer in [2 * record + 300, state] {
        assert!(answer.div_ceil(3) * 4 < ours.max_answer_bytes, "{answer}");
    }
}
