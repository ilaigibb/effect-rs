//! The types TypeScript gets from a crate are the ones its public paths reach.

use std::collections::BTreeMap;
use std::path::Path;

use rsfx_build::typescript::scan;

fn names(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, key)| (name.to_string(), key.to_string()))
        .collect()
}

#[test]
fn exports_follow_public_paths() {
    let exports = scan(Path::new("tests/fixtures/exports/src/lib.rs")).unwrap();
    // A name two types share is told apart by each one's public path.
    assert_eq!(
        exports.types,
        names(&[
            ("Change", "Change"),
            ("ContentType", "ContentType"),
            ("Error", "Error"),
            ("IconConfig", "icons::IconConfig"),
            ("Inline", "Inline"),
            ("Root", "Root"),
            ("SharedError", "SharedError"),
        ])
    );
    assert_eq!(
        exports.modules,
        BTreeMap::from([
            (
                String::new(),
                names(&[
                    ("Change", "Change"),
                    ("ContentType", "ContentType"),
                    ("Error", "Error"),
                    ("Inline", "Inline"),
                    ("Root", "Root"),
                    ("SharedError", "SharedError"),
                ])
            ),
            (
                "diff".into(),
                names(&[("Change", "Change"), ("Error", "Error")])
            ),
            ("icons".into(), names(&[("IconConfig", "IconConfig")])),
        ])
    );
    assert_eq!(exports.skipped.len(), 1);
    assert!(exports.skipped[0].starts_with("`Generic` is generic"));
}
