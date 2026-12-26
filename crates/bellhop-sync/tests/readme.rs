//! The readme shows the methods that an app implements, and the guide for apps the
//! settings. They are the real ones.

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
fn the_readme_shows_the_methods_of_both_traits() {
    let readme = include_str!("../../../README.md");
    let collection = include_str!("../src/collection.rs");
    let store = include_str!("../src/access.rs");
    for (source, name) in [(collection, "Collection"), (store, "SecretStore")] {
        let real = methods(source, &format!("pub trait {name}"));
        assert!(!real.is_empty());
        assert_eq!(methods(readme, &format!("impl {name} for ")), real);
    }
}

#[test]
fn the_guide_names_every_setting() {
    let guide = include_str!("../../../docs/app.md");
    let account = include_str!("../src/account.rs");
    let http = include_str!("../src/http.rs");
    let mut real = Vec::new();
    for (source, name) in [(http, "HttpConfig"), (account, "Config")] {
        let (_, body) = source.split_once(&format!("struct {name} {{")).unwrap();
        let (body, _) = body.split_once("\n}").unwrap();
        let fields = body
            .lines()
            .filter_map(|line| line.trim().strip_prefix("pub "));
        real.extend(fields.map(|line| format!("{name}::{}", line.split(':').next().unwrap())));
    }
    let rows = guide
        .lines()
        .filter_map(|line| line.strip_prefix("| `")?.split_once('`'));
    let named: Vec<_> = rows
        .map(|(setting, _)| setting)
        .filter(|setting| setting.contains("Config::"))
        .collect();
    assert_eq!(named, real);
}
