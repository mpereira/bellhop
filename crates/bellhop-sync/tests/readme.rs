//! The readme shows the methods that an app implements, and the guide for apps the
//! settings. They are the real ones.

use std::collections::BTreeSet;

use bellhop_sync::Config;

/// The methods between `start` and the brace that ends it, each with the names
/// of its parameters.
fn methods(text: &str, start: &str) -> Vec<String> {
    let (_, body) = text.split_once(start).expect(start);
    let (body, _) = body.split_once("\n}").unwrap();
    let code = body.lines().map(|line| line.split("//").next().unwrap());
    let code: String = code.collect();
    let method = |text: &str| {
        let (name, rest) = text.split_once('(').unwrap();
        let (parameters, _) = rest.split_once(')').unwrap();
        assert!(!parameters.contains('('), "this cannot read a type with (");
        let parameters = parameters.split(',').map(|one| {
            let (name, _) = one.split_once(':').unwrap_or((one, ""));
            // The default of a method can leave one unused.
            name.trim().trim_start_matches('_')
        });
        let parameters: Vec<_> = parameters.filter(|name| !name.is_empty()).collect();
        format!("{name}({})", parameters.join(", "))
    };
    // An app sees no hidden method.
    let parts: Vec<_> = code.split("fn ").collect();
    let shown = parts
        .windows(2)
        .filter(|it| !it[0].contains("#[doc(hidden)]"));
    shown.map(|it| method(it[1])).collect()
}

#[test]
fn the_readme_shows_the_methods_of_the_traits() {
    let readme = include_str!("../../../README.md");
    let guide = include_str!("../../../docs/app.md");
    for (text, source, name) in [
        (readme, include_str!("../src/store.rs"), "RecordStore"),
        (readme, include_str!("../src/access.rs"), "SecretStore"),
        (guide, include_str!("../src/folder.rs"), "FolderStore"),
        (guide, include_str!("../src/transport.rs"), "Transport"),
    ] {
        let real = methods(source, &format!("pub trait {name}"));
        assert!(!real.is_empty());
        assert_eq!(methods(text, &format!("impl {name} for ")), real);
    }
}

/// The code that the compiler has seen, in `examples.rs` and in the readme's example. Etebase's
/// code in the readme has the mark `rs`, because nothing here compiles it. `docs/comparison.md`
/// says with which version it ran.
#[test]
fn every_example_is_real_code() {
    let packed = |text: &str| text.split_whitespace().collect::<String>();
    let real = [include_str!("examples.rs"), include_str!("start.rs")].map(packed);
    let texts = [
        include_str!("../../../README.md"),
        include_str!("../../../docs/app.md"),
    ];
    // A checkout on Windows can have other ends of lines.
    let texts = texts.map(|it| it.replace('\r', ""));
    for text in &texts {
        let marks = text.lines().filter(|it| {
            let it = it.trim_start().to_lowercase();
            (it.starts_with("```") || it.starts_with("~~~")) && it.contains("rust")
        });
        let marks: Vec<_> = marks.collect();
        assert!(!marks.is_empty());
        // The code below finds no other one, such as `rust,ignore` or one after a space.
        assert!(marks.iter().all(|it| *it == "```rust"), "{marks:?}");
    }
    let blocks = texts.iter().flat_map(|it| it.split("```rust\n").skip(1));
    let blocks = blocks.map(|it| it.split("```").next().unwrap());
    // The methods of a trait are compared above.
    for block in blocks.filter(|it| !it.starts_with("impl ")) {
        let block_packed = packed(block);
        assert!(real.iter().any(|it| it.contains(&block_packed)), "{block}");
    }
}

/// The readme is the source, and the first page of the reference repeats its first lines.
#[test]
fn the_reference_opens_as_the_readme_does() {
    let readme = include_str!("../../../README.md").replace('\r', "");
    let (_, code) = readme.split_once("```rust\n").unwrap();
    let (code, _) = code.split_once("```").unwrap();
    let source = include_str!("../src/lib.rs").lines();
    let page: Vec<_> = source.filter_map(|it| it.strip_prefix("//! ")).collect();
    assert!(page.join("\n").contains(code), "{code}");
}

/// The rows of the settings in the guide: a name, and what the standard set has.
fn settings() -> Vec<(&'static str, String)> {
    let guide = include_str!("../../../docs/app.md");
    let rows = guide
        .lines()
        .filter_map(|it| it.strip_prefix("| `Config::"));
    rows.map(|row| {
        let (name, rest) = row.split_once("` | ").unwrap();
        (
            name,
            rest.split(" | ").next().unwrap().replace(['`', '_'], ""),
        )
    })
    .collect()
}

#[test]
fn the_guide_names_every_setting() {
    let source = include_str!("../src/config.rs");
    let (_, body) = source.split_once("pub struct Config {").unwrap();
    let (body, _) = body.split_once("\n}").unwrap();
    let fields = body.lines().filter_map(|it| it.trim().strip_prefix("pub "));
    let real: Vec<_> = fields.map(|it| it.split(':').next().unwrap()).collect();
    let named: Vec<_> = settings().into_iter().map(|(name, _)| name).collect();
    assert_eq!(named, real);
}

#[test]
fn the_guide_names_every_action() {
    let source = include_str!("../src/error.rs");
    let guide = include_str!("../../../docs/app.md");
    for name in ["ErrorAction", "PromptReason"] {
        let (_, body) = source.split_once(&format!("pub enum {name} {{")).unwrap();
        let (body, _) = body.split_once("\n}").unwrap();
        let real = body
            .lines()
            .map(str::trim)
            .filter(|it| !it.is_empty() && !it.starts_with("//"));
        let real: Vec<_> = real
            .map(|it| it.split([',', '(']).next().unwrap())
            .collect();
        assert!(!real.is_empty());
        let (_, table) = guide.split_once(&format!("| `{name}` | ")).unwrap();
        let rows = table.lines().skip(2).map_while(|it| it.strip_prefix("| `"));
        let named: Vec<_> = rows
            .map(|it| it.split(['`', '(']).next().unwrap())
            .collect();
        assert_eq!(named, real);
    }
}

#[test]
fn the_diagram_has_every_state() {
    let guide = include_str!("../../../docs/app.md").replace('\r', "");
    let (_, body) = guide.split_once("stateDiagram-v2\n").unwrap();
    let arrows = body.lines().map_while(|it| it.split_once(" --> "));
    let ends = arrows.flat_map(|(from, to)| [from, to.split(':').next().unwrap()]);
    let shown: BTreeSet<_> = ends.map(str::trim).filter(|it| *it != "[*]").collect();
    let source = include_str!("../src/status.rs");
    let (_, body) = source.split_once("pub enum SyncState {").unwrap();
    let (body, _) = body.split_once("\n}").unwrap();
    let names = body.lines().map(str::trim);
    let names = names.filter(|it| it.starts_with(char::is_uppercase));
    let real = names.map(|it| it.split([',', '(']).next().unwrap());
    assert_eq!(shown, real.collect());
}

/// The guide lists the values, because the library has them in one place only.
#[test]
fn the_standard_set_is_the_one_in_the_guide() {
    let real = Config::new("yours");
    let seconds = |it: std::time::Duration| format!("{} seconds", it.as_secs());
    let values = [
        real.data_dir.display().to_string(),
        format!("{:?}", real.device_name),
        seconds(real.request_timeout),
        real.max_answer_bytes.to_string(),
        real.padding_bytes.to_string(),
        real.max_record_bytes.to_string(),
        real.delete_pause_count.to_string(),
        real.delete_pause_percent.to_string(),
        seconds(real.edit_delay),
        seconds(real.foreground_interval),
        seconds(real.background_interval),
        seconds(real.file_time),
        real.min_free_bytes.to_string(),
    ];
    let guide: Vec<_> = settings().into_iter().map(|(_, value)| value).collect();
    assert_eq!(guide, values);
}
