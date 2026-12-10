//! Which TypeScript packages the workspace imports, found without rustc: every `import!` in its Rust
//! sources, plus each one `import!` asked for since (`target/rsfx/requests`), resolved from the
//! importing crate the way Node resolves a package: `node_modules` links, then workspace packages.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::Config;

impl Config {
    /// The packages imported by the Rust sources under `root` (when cargo's workspace is known) and
    /// by the `import!` calls recorded in `cache`'s requests file.
    pub fn discover(root: Option<&Path>, cache: PathBuf) -> Self {
        let mut wanted = requests(&cache);
        if let Some(root) = root {
            for file in workspace_rust_files(root) {
                let Ok(text) = std::fs::read_to_string(&file) else {
                    continue;
                };
                let Some(krate) = file
                    .ancestors()
                    .find(|directory| directory.join("Cargo.toml").is_file())
                else {
                    continue;
                };
                for import in find_imports(&text) {
                    wanted.insert((krate.to_path_buf(), import.specifier));
                }
            }
        }
        let mut packages = BTreeSet::new();
        let mut missing = BTreeSet::new();
        for (from, specifier) in wanted {
            match package_dir(&specifier, &from) {
                Some(directory) => {
                    packages.insert(directory);
                }
                // A relative path that leads nowhere is the macro's error, at its import line.
                None if !is_relative(&specifier) => {
                    missing.insert(package_name(&specifier).0);
                }
                None => {}
            }
        }
        Self {
            packages: packages.into_iter().collect(),
            missing: missing.into_iter().collect(),
            cache,
        }
    }
}

/// Where `import!` records a specifier whose package is not generated yet, one
/// `<crate dir>\t<specifier>` per line. The build script reruns when it changes.
pub fn requests_file(cache: &Path) -> PathBuf {
    cache.join("requests")
}

fn requests(cache: &Path) -> BTreeSet<(PathBuf, String)> {
    std::fs::read_to_string(requests_file(cache))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(from, specifier)| (PathBuf::from(from), specifier.to_string()))
        .filter(|(from, _)| from.is_dir())
        .collect()
}

fn is_relative(specifier: &str) -> bool {
    specifier.starts_with('.') || Path::new(specifier).is_absolute()
}

/// `@acme/contracts/todos` into `@acme/contracts` and `./todos`.
pub fn package_name(specifier: &str) -> (String, String) {
    let segments = if specifier.starts_with('@') { 2 } else { 1 };
    let mut parts = specifier.splitn(segments + 1, '/');
    let name: Vec<&str> = parts.by_ref().take(segments).collect();
    let subpath = parts.next().map_or(".".into(), |rest| format!("./{rest}"));
    (name.join("/"), subpath)
}

/// The real directory of the package a specifier names, seen from the crate at `from`.
pub fn package_dir(specifier: &str, from: &Path) -> Option<PathBuf> {
    if is_relative(specifier) {
        let directory = real(from.join(specifier).parent()?)?;
        return directory
            .ancestors()
            .find(|directory| directory.join("package.json").is_file())
            .map(Path::to_path_buf);
    }
    let (name, _) = package_name(specifier);
    let mut workspace = None;
    for directory in from.ancestors() {
        let linked = directory.join("node_modules").join(&name);
        if linked.join("package.json").is_file() {
            return real(&linked);
        }
        if workspace.is_none() {
            workspace = workspace_patterns(directory).map(|patterns| (directory, patterns));
        }
    }
    let (root, patterns) = workspace?;
    let mut candidates = Vec::new();
    for pattern in &patterns {
        let segments: Vec<&str> = pattern.trim_start_matches("./").split('/').collect();
        expand(root, &segments, &mut candidates);
    }
    candidates
        .into_iter()
        .find(|candidate| read_name(candidate).as_deref() == Some(name.as_str()))
        .and_then(|candidate| real(&candidate))
}

/// The package patterns of a JavaScript workspace rooted at `directory`: `pnpm-workspace.yaml`'s
/// `packages`, or package.json's `workspaces` (npm, yarn, bun).
fn workspace_patterns(directory: &Path) -> Option<Vec<String>> {
    if let Ok(text) = std::fs::read_to_string(directory.join("pnpm-workspace.yaml")) {
        return Some(pnpm_packages(&text));
    }
    let text = std::fs::read_to_string(directory.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let workspaces = &json["workspaces"];
    let list = workspaces
        .get("packages")
        .unwrap_or(workspaces)
        .as_array()?;
    Some(
        list.iter()
            .filter_map(|pattern| pattern.as_str())
            .filter(|pattern| !pattern.starts_with('!'))
            .map(str::to_string)
            .collect(),
    )
}

/// The `packages:` list of a pnpm-workspace.yaml, without exclusions.
fn pnpm_packages(text: &str) -> Vec<String> {
    let mut inside = false;
    let mut patterns = Vec::new();
    for line in text.lines() {
        if !line.starts_with([' ', '\t', '-']) && !line.trim().is_empty() {
            inside = line.trim_end() == "packages:";
            continue;
        }
        let Some(item) = line.trim().strip_prefix('-').filter(|_| inside) else {
            continue;
        };
        let item = item.split(" #").next().unwrap_or(item).trim();
        let item = item.trim_matches(['"', '\'']);
        if !item.is_empty() && !item.starts_with('!') {
            patterns.push(item.to_string());
        }
    }
    patterns
}

/// The package directories a workspace pattern such as `packages/*` or `apps/**` matches.
fn expand(directory: &Path, segments: &[&str], out: &mut Vec<PathBuf>) {
    match segments.split_first() {
        None => {
            if directory.join("package.json").is_file() {
                out.push(directory.to_path_buf());
            }
        }
        Some((&"**", rest)) => {
            expand(directory, rest, out);
            for child in subdirectories(directory) {
                expand(&child, segments, out);
            }
        }
        Some((segment, rest)) => match segment.split_once('*') {
            Some((prefix, suffix)) => {
                for child in subdirectories(directory) {
                    let name = child.file_name().unwrap_or_default().to_string_lossy();
                    if name.starts_with(prefix) && name.ends_with(suffix) {
                        expand(&child, rest, out);
                    }
                }
            }
            None => expand(&directory.join(segment), rest, out),
        },
    }
}

fn subdirectories(directory: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name != "node_modules" && !name.starts_with('.')
        })
        .map(|entry| entry.path())
}

fn read_name(directory: &Path) -> Option<String> {
    let text = std::fs::read_to_string(directory.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    json["name"].as_str().map(str::to_string)
}

/// A canonical path in the form Node and esbuild print, so package directories compare equal.
fn real(path: &Path) -> Option<PathBuf> {
    let path = std::fs::canonicalize(path).ok()?;
    // Windows canonical paths start with `\\?\`, which Node keeps and esbuild never prints.
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => Some(PathBuf::from(rest)),
        _ => Some(path),
    }
}

/// Every Rust file of the cargo workspace at `root`, skipping target folders, `node_modules`,
/// hidden folders and nested cargo workspaces.
fn workspace_rust_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let skip = name == "node_modules"
                    || name.starts_with('.')
                    || path.join("CACHEDIR.TAG").is_file()
                    || std::fs::read_to_string(path.join("Cargo.toml"))
                        .is_ok_and(|manifest| manifest.contains("[workspace]"));
                if !skip {
                    stack.push(path);
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files
}

pub struct FoundImport {
    pub line: usize,
    /// Written `import!` rather than `rsfx::import!`.
    pub bare: bool,
    pub names: Vec<String>,
    pub specifier: String,
}

/// `import!({ A, B as C } from "spec")` calls in Rust source, found by text.
pub fn find_imports(text: &str) -> Vec<FoundImport> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("import!") {
        let offset = text.len() - rest.len() + at;
        let bare = !text[..offset].ends_with("::");
        rest = &rest[at + "import!".len()..];
        let line_start = text[..offset].rfind('\n').map_or(0, |at| at + 1);
        if text[line_start..offset].trim_start().starts_with("//") {
            continue;
        }
        // `import!(` then `{`, with only whitespace between: anything else is prose or a string.
        let Some(open) = rest
            .trim_start()
            .strip_prefix('(')
            .and_then(|call| call.trim_start().strip_prefix('{'))
            .map(|names| rest.len() - names.len() - 1)
        else {
            continue;
        };
        let Some(close) = rest[open..].find('}').map(|at| open + at) else {
            break;
        };
        let after = rest[close + 1..].trim_start();
        let Some(after) = after.strip_prefix("from") else {
            continue;
        };
        let Some(start) = after.find('"') else {
            continue;
        };
        let Some(end) = after[start + 1..].find('"') else {
            continue;
        };
        let names = rest[open + 1..close]
            .split(',')
            .filter_map(|part| part.split_whitespace().next())
            .map(str::to_string)
            .collect();
        found.push(FoundImport {
            line: text[..offset].matches('\n').count() + 1,
            bare,
            names,
            specifier: after[start + 1..start + 1 + end].to_string(),
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_import_calls_in_source() {
        let text = "//! import!({ Doc } from \"x\");\nuse x;\n\nimport!({ Todo, TodoId as Id } from \"@acme/contracts\");\nrsfx::import!({ A }\n  from \"../a.ts\");\nfail(\"`import!` needs {braces}\");";
        let found = find_imports(text);
        assert_eq!(found.len(), 2);
        assert_eq!(
            (
                found[0].line,
                found[0].names.clone(),
                found[0].specifier.as_str()
            ),
            (
                4,
                vec!["Todo".to_string(), "TodoId".to_string()],
                "@acme/contracts"
            )
        );
        assert_eq!((found[1].line, found[1].specifier.as_str()), (5, "../a.ts"));
        assert!(found[0].bare && !found[1].bare);
    }

    #[test]
    fn splits_package_specifiers() {
        assert_eq!(
            package_name("@acme/contracts/todos/v2"),
            ("@acme/contracts".into(), "./todos/v2".into())
        );
        assert_eq!(package_name("contracts"), ("contracts".into(), ".".into()));
    }

    #[test]
    fn reads_pnpm_workspace_packages() {
        let yaml = "packages:\n  - conformance\n  - 'packages/*' # ours\n  - \"!**/test/**\"\ncatalog:\n  - nope\n";
        assert_eq!(pnpm_packages(yaml), ["conformance", "packages/*"]);
    }

    #[test]
    fn resolves_workspace_packages_and_links() {
        let root = std::env::temp_dir().join(format!("rsfx-resolve-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("pnpm-workspace.yaml", "packages:\n  - packages/**\n");
        write(
            "packages/deep/contracts/package.json",
            r#"{"name":"@acme/contracts"}"#,
        );
        write("node_modules/linked/package.json", r#"{"name":"linked"}"#);
        write("crates/api/Cargo.toml", "");
        let from = root.join("crates/api");
        let contracts = real(&root.join("packages/deep/contracts"));
        assert_eq!(package_dir("@acme/contracts/todos", &from), contracts);
        assert_eq!(
            package_dir("../../packages/deep/contracts/src/x.ts", &from),
            None,
            "the folder of a relative file must exist"
        );
        write("packages/deep/contracts/src/x.ts", "");
        assert_eq!(
            package_dir("../../packages/deep/contracts/src/x.ts", &from),
            contracts
        );
        assert_eq!(
            package_dir("linked", &from),
            real(&root.join("node_modules/linked"))
        );
        assert_eq!(package_dir("@acme/nope", &from), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
