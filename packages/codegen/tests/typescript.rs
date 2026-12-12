//! The types TypeScript gets from a crate are the ones its public paths reach.

use std::collections::{BTreeMap, HashSet};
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
    let exports = scan(
        Path::new("tests/fixtures/exports/src/lib.rs"),
        HashSet::new(),
    )
    .unwrap();
    // A name two types share is told apart by each one's public path, and no two keys collide.
    assert_eq!(
        exports.types,
        names(&[
            ("Caf", "Café"),
            ("Caf_2", "Caf"),
            ("Change", "Change"),
            ("ContentType", "ContentType"),
            ("Custom", "Custom"),
            ("Error", "Error"),
            ("Hidden", "left::Hidden"),
            ("IconConfig", "icons::IconConfig"),
            ("Inline", "Inline"),
            ("Root", "Root"),
            ("SharedError", "SharedError"),
            ("left_Twin", "left::Twin"),
            ("left_Twin_2", "left_Twin"),
            ("right_Twin", "right::Twin"),
        ])
    );
    let root = names(&[
        ("Caf", "Caf_2"),
        ("Café", "Caf"),
        ("Change", "Change"),
        ("ContentType", "ContentType"),
        ("Custom", "Custom"),
        ("Error", "Error"),
        ("Inline", "Inline"),
        ("Root", "Root"),
        ("SharedError", "SharedError"),
        ("left_Twin", "left_Twin_2"),
    ]);
    let icons = names(&[("IconConfig", "IconConfig")]);
    assert_eq!(
        exports.modules,
        BTreeMap::from([
            (String::new(), root),
            (
                "diff".into(),
                names(&[("Change", "Change"), ("Error", "Error")])
            ),
            ("icons".into(), icons.clone()),
            ("pictures".into(), icons),
            (
                "left".into(),
                names(&[("Hidden", "Hidden"), ("Twin", "left_Twin")])
            ),
            ("right".into(), names(&[("Twin", "right_Twin")])),
        ])
    );
    assert_eq!(exports.skipped.len(), 1);
    assert!(exports.skipped[0].starts_with("`Generic` is generic"));
}

#[test]
fn features_turn_modules_on() {
    let error = scan(
        Path::new("tests/fixtures/exports/src/lib.rs"),
        HashSet::from(["extra".to_string()]),
    )
    .unwrap_err();
    assert!(error.contains("extra"), "{error}");
}
