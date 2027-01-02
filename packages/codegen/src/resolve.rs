//! Which TypeScript packages the workspace imports, found without rustc: every `import!` in its Rust
//! sources, plus each one `import!` asked for since (`target/rsfx/requests`), resolved from the
//! importing crate the way Node resolves a package: `node_modules` links, then workspace packages.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::{Config, Crate, Import, find_imports};

impl Config {
    /// The packages imported by the Rust sources under `root` (when cargo's workspace is known) and
    /// by the `import!` calls recorded in `cache`'s requests file, with the crates that import them.
    pub fn discover(root: Option<&Path>, cache: PathBuf) -> Self {
        let mut wanted = requests(&cache);
        let (mut crates, workspace) = match root.map(workspace_crates) {
            Some(Ok((crates, workspace))) => (Ok(crates), Some(workspace)),
            Some(Err(error)) => (Err(error), None),
            None => (
                Err("the build has no cargo workspace around its target folder".into()),
                None,
            ),
        };
        let mut imports = Vec::new();
        if let (Some(root), Ok(crates)) = (root, &mut crates) {
            for file in workspace_rust_files(root) {
                let Ok(text) = std::fs::read_to_string(&file) else {
                    continue;
                };
                let Some(dir) = file
                    .ancestors()
                    .find(|directory| directory.join("Cargo.toml").is_file())
                else {
                    continue;
                };
                let found: Vec<_> = find_imports(&text).collect();
                for import in &found {
                    wanted.insert((dir.to_path_buf(), import.specifier.clone()));
                }
                let Some((krate, is_root)) = crate_of(crates, dir, &file) else {
                    continue;
                };
                crates[krate].root_import |= is_root && !found.is_empty();
                imports.extend(found.into_iter().map(|import| Import {
                    krate,
                    from: dir.to_path_buf(),
                    specifier: import.specifier,
                    names: import.names,
                }));
            }
        }
        let mut packages = BTreeSet::new();
        let mut missing = BTreeSet::new();
        for (from, specifier) in wanted {
            // A relative path counts only while it leads to a file: a request outlives its typo.
            match import_target(&specifier, &from) {
                Some((directory, _)) => {
                    packages.insert(directory);
                }
                // A relative path that leads nowhere is the macro's error, at its import line.
                None if !is_relative(&specifier) => {
                    missing.insert(package_name(&specifier).0);
                }
                None => {}
            }
        }
        let manifests = match &crates {
            Ok(crates) => {
                let dirs: BTreeSet<&Path> =
                    crates.iter().map(|krate| krate.dir.as_path()).collect();
                dirs.into_iter()
                    .map(|dir| dir.join("Cargo.toml"))
                    .chain(root.map(|root| root.join("Cargo.toml")))
                    .collect()
            }
            Err(_) => Vec::new(),
        };
        Self {
            packages: packages.into_iter().collect(),
            missing: missing.into_iter().collect(),
            cache,
            root: workspace,
            crates,
            imports,
            manifests,
        }
    }
}

/// Every crate of the cargo workspace at `root`, and its real root, from `cargo metadata`.
fn workspace_crates(root: &Path) -> Result<(Vec<Crate>, PathBuf), String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = std::process::Command::new(cargo)
        .args([
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--offline",
        ])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .output()
        .map_err(|error| format!("cannot run cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("cargo metadata printed what rsfx cannot read: {error}"))?;
    let workspace = metadata["workspace_root"]
        .as_str()
        .map(PathBuf::from)
        .ok_or("cargo metadata named no workspace root")?;
    Ok((crates_of(&metadata), workspace))
}

/// The package an app adds for the library `rsfx`.
const PACKAGE: &str = "rs-effx";

/// The package to depend on for the crate `krate`, when it is not one of the workspace's.
pub fn package_of(krate: &str) -> &str {
    if krate == "rsfx" { PACKAGE } else { krate }
}

/// The crates of `cargo metadata`'s output, one per target that builds code.
fn crates_of(metadata: &serde_json::Value) -> Vec<Crate> {
    let packages = metadata["packages"].as_array().cloned().unwrap_or_default();
    let crate_name = |name: &str| name.replace('-', "_");
    // A workspace package's library can have a name of its own. So does rsfx's, which an app's
    // metadata does not list.
    let libraries: std::collections::HashMap<String, String> = packages
        .iter()
        .filter_map(|package| {
            let lib = package["targets"].as_array()?.iter().find(|target| {
                target["kind"].as_array().is_some_and(|kinds| {
                    kinds
                        .iter()
                        .any(|kind| kind == "lib" || kind == "rlib" || kind == "proc-macro")
                })
            })?;
            Some((
                package["name"].as_str()?.to_string(),
                crate_name(lib["name"].as_str()?),
            ))
        })
        .chain([(PACKAGE.to_string(), "rsfx".to_string())])
        .collect();
    let mut crates = Vec::new();
    for package in &packages {
        let Some(dir) = package["manifest_path"]
            .as_str()
            .and_then(|path| Path::new(path).parent())
        else {
            continue;
        };
        let dir = real(dir).unwrap_or_else(|| dir.to_path_buf());
        // The features that turn each optional dependency on, directly or through another one.
        let features = package["features"].as_object().cloned().unwrap_or_default();
        let enabling = |key: &str| -> Vec<String> {
            let turns_on = |value: &str| {
                value == key
                    || value.strip_prefix("dep:") == Some(key)
                    || value
                        .strip_prefix(key)
                        .is_some_and(|rest| rest.starts_with('/'))
            };
            let mut found = BTreeSet::new();
            loop {
                let before = found.len();
                for (feature, values) in &features {
                    let mut values = values
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(serde_json::Value::as_str);
                    if values.any(|value| turns_on(value) || found.contains(value)) {
                        found.insert(feature.clone());
                    }
                }
                if found.len() == before {
                    return found.into_iter().collect();
                }
            }
        };
        // Each dependency as its code names it, its own crate name, and the `cfg` it is under. A
        // target given as a triple counts as always on.
        let dependencies = |dev: bool| -> Vec<(String, String, Option<String>)> {
            let list = package["dependencies"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            list.iter()
                .filter(|dependency| match dependency["kind"].as_str() {
                    None => true,
                    Some("dev") => dev,
                    Some(_) => false,
                })
                .filter_map(|dependency| {
                    let name = dependency["name"].as_str()?;
                    let own = libraries
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| crate_name(name));
                    let named = dependency["rename"]
                        .as_str()
                        .map_or_else(|| own.clone(), crate_name);
                    let target = dependency["target"]
                        .as_str()
                        .and_then(|target| target.strip_prefix("cfg(")?.strip_suffix(')'));
                    let feature = dependency["optional"].as_bool().unwrap_or(false).then(|| {
                        let key = dependency["rename"].as_str().unwrap_or(name);
                        let features: Vec<String> = enabling(key)
                            .iter()
                            .map(|feature| format!("feature = {feature:?}"))
                            .collect();
                        any_of(&features)
                    });
                    let condition = match (target, feature) {
                        (None, feature) => feature,
                        (Some(target), None) => Some(target.to_string()),
                        (Some(target), Some(feature)) => Some(format!("all({target}, {feature})")),
                    };
                    Some((named, own, condition))
                })
                .collect()
        };
        let Some(package_name) = package["name"].as_str() else {
            continue;
        };
        let library = package["name"]
            .as_str()
            .and_then(|name| libraries.get(name));
        for target in package["targets"].as_array().into_iter().flatten() {
            let kinds: Vec<&str> = target["kind"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect();
            if kinds.contains(&"custom-build") {
                continue;
            }
            let lib = kinds.iter().any(|kind| {
                matches!(
                    *kind,
                    "lib" | "rlib" | "proc-macro" | "dylib" | "cdylib" | "staticlib"
                )
            });
            let (Some(name), Some(root)) = (target["name"].as_str(), target["src_path"].as_str())
            else {
                continue;
            };
            let root = real(Path::new(root)).unwrap_or_else(|| PathBuf::from(root));
            let Ok(root) = root.strip_prefix(&dir) else {
                continue;
            };
            let root: Vec<String> = root
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect();
            let dev = kinds
                .iter()
                .any(|kind| matches!(*kind, "test" | "bench" | "example"));
            let dependencies = dependencies(dev);
            let mut names: BTreeSet<String> = dependencies
                .iter()
                .map(|(named, ..)| named.clone())
                .collect();
            let mut conditions: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
            for (named, _, condition) in &dependencies {
                let entry = conditions
                    .entry(named.clone())
                    .or_insert_with(|| Some(Vec::new()));
                match (entry.as_mut(), condition) {
                    (Some(list), Some(condition)) => list.push(condition.clone()),
                    _ => *entry = None,
                }
            }
            if let (false, Some(library)) = (lib, library) {
                names.insert(library.clone());
            }
            crates.push(Crate {
                name: crate_name(name),
                package: package_name.to_string(),
                dir: dir.clone(),
                root: root.join("/"),
                lib,
                names,
                renamed: dependencies
                    .into_iter()
                    .filter(|(named, own, _)| named != own)
                    .map(|(named, own, _)| (own, named))
                    .collect(),
                conditional: conditions
                    .into_iter()
                    .filter_map(|(named, list)| Some((named, any_of(&list?))))
                    .collect(),
                root_import: false,
            });
        }
    }
    crates
}

/// A `cfg` predicate that holds when any of `predicates` does.
fn any_of(predicates: &[String]) -> String {
    match predicates {
        [one] => one.clone(),
        _ => format!("any({})", predicates.join(", ")),
    }
}

/// The crate a source file of the package at `dir` belongs to, and whether it is that crate's root:
/// the one whose root it is, else the one whose root's folder holds it most closely, a library
/// first.
fn crate_of(crates: &[Crate], dir: &Path, file: &Path) -> Option<(usize, bool)> {
    let dir = real(dir)?;
    let file = real(file)?;
    let relative: Vec<String> = file
        .strip_prefix(&dir)
        .ok()?
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let relative = relative.join("/");
    let mut best: Option<(usize, (usize, bool))> = None;
    for (index, krate) in crates.iter().enumerate() {
        if krate.dir != dir {
            continue;
        }
        if krate.root == relative {
            return Some((index, true));
        }
        let folder = krate.root.rsplit_once('/').map_or("", |(folder, _)| folder);
        let rank = (folder.len(), krate.lib);
        if (folder.is_empty() || relative.starts_with(&format!("{folder}/")))
            && best.is_none_or(|(_, best)| rank > best)
        {
            best = Some((index, rank));
        }
    }
    best.map(|(index, _)| (index, false))
}

/// Where `import!` records what the build script did not plan for, one
/// `<crate dir>\t<specifier>\t<crate>[\t...]` per line. The build script reruns when it changes.
pub fn requests_file(cache: &Path) -> PathBuf {
    cache.join("requests")
}

fn requests(cache: &Path) -> BTreeSet<(PathBuf, String)> {
    std::fs::read_to_string(requests_file(cache))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            Some((PathBuf::from(fields.next()?), fields.next()?.to_string()))
        })
        // `#` starts no specifier: such a line only reruns the build script.
        .filter(|(from, specifier)| from.is_dir() && !specifier.starts_with('#'))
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

/// What an `import!` specifier names in the package it resolves to.
pub enum ImportTarget {
    /// An export of the package: `.` or `./todos`.
    Subpath(String),
    /// A file reached by a relative path, as its path in the package.
    File(String),
}

/// The real directory of the package an `import!` from the crate at `from` names, and what it
/// names there, resolving a relative file as the macro does.
pub fn import_target(specifier: &str, from: &Path) -> Option<(PathBuf, ImportTarget)> {
    if !is_relative(specifier) {
        let directory = package_dir(specifier, from)?;
        return Some((directory, ImportTarget::Subpath(package_name(specifier).1)));
    }
    let mut candidates = vec![specifier.to_string()];
    if let Some(stem) = specifier.strip_suffix(".js") {
        candidates.extend([format!("{stem}.ts"), format!("{stem}.tsx")]);
    }
    candidates.extend(["ts", "tsx", "mts"].map(|extension| format!("{specifier}.{extension}")));
    candidates.push(format!("{specifier}/index.ts"));
    let file = candidates
        .iter()
        .map(|candidate| from.join(candidate))
        .find(|candidate| candidate.is_file())
        .and_then(|file| real(&file))?;
    let directory = file
        .ancestors()
        .skip(1)
        .find(|directory| directory.join("package.json").is_file())?
        .to_path_buf();
    let path: Vec<String> = file
        .strip_prefix(&directory)
        .ok()?
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some((directory, ImportTarget::File(path.join("/"))))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dependency_under_a_target_or_a_feature_keeps_its_cfg() {
        let metadata = serde_json::json!({ "packages": [
            { "name": "app", "manifest_path": "/w/app/Cargo.toml",
              "targets": [{ "name": "app", "kind": ["lib"], "src_path": "/w/app/src/lib.rs" }],
              "features": {
                "full": ["extra"], "extra": ["dep:store"], "weak": ["store?/sync"], "gpu": ["dep:gpu"],
              },
              "dependencies": [
                { "name": "store", "optional": true, "target": null },
                { "name": "presence", "target": "cfg(unix)" },
                { "name": "presence", "target": "cfg(windows)" },
                { "name": "catalog", "target": "cfg(unix)" },
                { "name": "catalog", "target": null },
                { "name": "gpu", "optional": true, "target": "cfg(unix)" },
              ] },
        ] });
        let crates = crates_of(&metadata);
        let conditional: Vec<(&str, &str)> = crates[0]
            .conditional
            .iter()
            .map(|(name, condition)| (name.as_str(), condition.as_str()))
            .collect();
        assert_eq!(
            conditional,
            [
                ("gpu", "all(unix, feature = \"gpu\")"),
                ("presence", "any(unix, windows)"),
                ("store", "any(feature = \"extra\", feature = \"full\")"),
            ]
        );
    }

    #[test]
    fn each_target_names_its_dependencies_and_its_library() {
        let metadata = serde_json::json!({ "packages": [
            { "name": "theseus-engine", "manifest_path": "/w/engine/Cargo.toml",
              "targets": [
                { "name": "theseus_engine", "kind": ["lib"], "src_path": "/w/engine/src/lib.rs" },
                { "name": "build-script-build", "kind": ["custom-build"], "src_path": "/w/engine/build.rs" },
                { "name": "flows", "kind": ["test"], "src_path": "/w/engine/tests/flows.rs" },
              ],
              "dependencies": [
                { "name": "modrinth-content", "rename": null, "kind": null },
                { "name": "rs-effx", "rename": null, "kind": null },
                { "name": "meta", "rename": "manifest", "kind": null },
                { "name": "serde_json", "rename": null, "kind": "dev" },
                { "name": "cc", "rename": null, "kind": "build" },
              ] },
            { "name": "app", "manifest_path": "/w/app/Cargo.toml",
              "targets": [{ "name": "app", "kind": ["bin"], "src_path": "/w/app/src/main.rs" }],
              "dependencies": [{ "name": "theseus-engine", "rename": null, "kind": null }] },
        ] });
        let crates = crates_of(&metadata);
        let summary: Vec<(&str, &str, bool, Vec<&str>)> = crates
            .iter()
            .map(|krate| {
                let names = krate.names.iter().map(String::as_str).collect();
                (krate.name.as_str(), krate.root.as_str(), krate.lib, names)
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "theseus_engine",
                    "src/lib.rs",
                    true,
                    vec!["manifest", "modrinth_content", "rsfx"]
                ),
                (
                    "flows",
                    "tests/flows.rs",
                    false,
                    vec![
                        "manifest",
                        "modrinth_content",
                        "rsfx",
                        "serde_json",
                        "theseus_engine"
                    ]
                ),
                ("app", "src/main.rs", false, vec!["theseus_engine"]),
            ]
        );
        // A rename is kept by its own crate name, which generated code would name.
        assert_eq!(
            crates[1].renamed.get("meta").map(String::as_str),
            Some("manifest")
        );
        assert_eq!(
            (crates[1].package.as_str(), crates[2].package.as_str()),
            ("theseus-engine", "app")
        );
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
