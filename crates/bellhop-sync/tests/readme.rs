//! The readme shows the methods that an app implements. They are the real ones.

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
    code.split("fn ").skip(1).map(method).collect()
}

#[test]
fn the_readme_shows_the_methods_of_both_traits() {
    let readme = include_str!("../../../README.md");
    let collection = include_str!("../src/collection.rs");
    let store = include_str!("../src/account.rs");
    for (source, name) in [(collection, "Collection"), (store, "SecretStore")] {
        let real = methods(source, &format!("pub trait {name}"));
        assert!(!real.is_empty());
        assert_eq!(methods(readme, &format!("impl {name} for ")), real);
    }
}
