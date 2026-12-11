//! `rsfx::testing::typescript`: the TypeScript copy of schemas whose home is Rust.

use std::path::Path;

use rsfx::schema::Export;

/// Writes the schemas in `export` to the TypeScript file at `path`, as Effect's own `Codegen`
/// writes them, so TypeScript imports each one as the schema Effect would have written for it.
/// `path` is relative to the crate. Call it from one test of the crate that holds the types:
///
/// ```ignore
/// #[test]
/// fn typescript() {
///     rsfx::testing::typescript(
///         "../contracts/src/presence.ts",
///         Export::new().schema::<UserStatus>("UserStatus"),
///     );
/// }
/// ```
///
/// Commit the file. When it was missing or no longer matches the Rust types, this writes the new
/// one and panics, so a stale copy fails the test run, and the next run passes. The file's header
/// says to update it with `--no-fail-fast`, since a test that reads the stale copy may fail first.
pub fn typescript(path: impl AsRef<Path>, export: Export) {
    let path = path.as_ref();
    let codegen = crate::node::find_codegen(path.parent().unwrap_or(Path::new(".")));
    // Cargo sets it for every test run; the header names the command that updates the file.
    let package = std::env::var("CARGO_PKG_NAME").ok();
    let mut args = vec!["typescript"];
    args.extend(package.as_deref());
    let source = crate::node::run(&codegen, &args, &export.to_json().to_string());
    let source = String::from_utf8(source).expect("rsfx-codegen prints UTF-8");
    // Git may check a committed file out with CRLF line endings.
    let current = std::fs::read_to_string(path)
        .ok()
        .map(|text| text.replace("\r\n", "\n"));
    if current.as_deref() == Some(&*source) {
        return;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", parent.display()));
    }
    std::fs::write(path, &source)
        .unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
    let was = if current.is_some() {
        "out of date"
    } else {
        "missing"
    };
    panic!(
        "{} was {was}, so rsfx wrote the TypeScript for these Rust types. Fix: commit it",
        path.display()
    );
}
