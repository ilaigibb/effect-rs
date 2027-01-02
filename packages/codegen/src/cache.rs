//! The cache under `target/rsfx/`: what Node last reported about the imported packages, keyed by
//! a hash of every file it read. Node runs only when that hash changes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::world::World;

#[derive(Clone, Debug)]
pub struct Config {
    /// Real directories of the imported TypeScript packages, sorted.
    pub packages: Vec<PathBuf>,
    /// Imported package names that resolve to no package.
    pub missing: Vec<String>,
    /// `target/rsfx`.
    pub cache: PathBuf,
    /// Cargo's workspace root, which may sit above the folder found around the target folder.
    pub root: Option<PathBuf>,
    /// The cargo workspace's crates, or why cargo could not list them.
    pub crates: Result<Vec<Crate>, String>,
    /// Every `import!` in the workspace's Rust sources.
    pub imports: Vec<Import>,
    /// The workspace's Cargo.toml files: a new dependency can move where generated code lives.
    pub manifests: Vec<PathBuf>,
}

impl Config {
    /// `path` for a macro to open: `<root>\t<path from it>` under the workspace root, so a
    /// build folder copied into another checkout opens that checkout's files (`rsfx_macros`
    /// resolves it). Any other path in full.
    pub fn macro_path(&self, path: &Path) -> String {
        let root = self.root.as_deref();
        match root.and_then(|root| Some((root, path.strip_prefix(root).ok()?))) {
            Some((root, relative)) => format!("{}\t{}", root.display(), relative.display()),
            None => path.display().to_string(),
        }
    }
}

/// One crate of the cargo workspace: a target of one of its packages.
#[derive(Clone, Debug)]
pub struct Crate {
    pub name: String,
    /// Its package's name, which with `root` tells it from every other crate of the workspace.
    pub package: String,
    /// The package's directory.
    pub dir: PathBuf,
    /// The root file, from `dir`, as `src/lib.rs`.
    pub root: String,
    /// A library, which other crates can depend on.
    pub lib: bool,
    /// The crates its code can name: its dependencies, and its package's library.
    pub names: BTreeSet<String>,
    /// Dependencies it renames, by their own crate name: generated code names neither.
    pub renamed: BTreeMap<String, String>,
    /// Dependencies it has only under a target or a feature, with the `cfg` predicate they need.
    pub conditional: BTreeMap<String, String>,
    /// Whether its root file holds an `import!`.
    pub root_import: bool,
}

impl Crate {
    /// The root file's path.
    pub fn root_file(&self) -> PathBuf {
        self.root
            .split('/')
            .fold(self.dir.clone(), |path, segment| path.join(segment))
    }
}

/// One `import!` call.
#[derive(Clone, Debug)]
pub struct Import {
    /// The importing crate, in [`Config::crates`].
    pub krate: usize,
    /// Its package's directory, which a specifier resolves from.
    pub from: PathBuf,
    pub specifier: String,
    pub names: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: String,
    packages: Vec<PathBuf>,
    /// Each file the world was read from, with a hash of its bytes.
    hashes: Vec<(PathBuf, String)>,
    world: World,
}

fn read_stored(config: &Config) -> Option<Stored> {
    let text = std::fs::read_to_string(config.cache.join("import.json")).ok()?;
    let stored: Stored = serde_json::from_str(&text).ok()?;
    (stored.version == env!("CARGO_PKG_VERSION") && stored.packages == config.packages)
        .then_some(stored)
}

/// The stored world, if every file it read is unchanged.
pub fn fresh(config: &Config) -> Option<World> {
    let stored = read_stored(config)?;
    stored
        .hashes
        .iter()
        .all(|(path, hash)| file_hash(path) == *hash)
        .then_some(stored.world)
}

/// Stores what Node reported, with a hash of each file it read and of the generator itself.
pub fn store(config: &Config, mut world: World, codegen: &Path) -> Result<World, String> {
    world.inputs.extend(codegen_files(codegen));
    world.inputs.sort();
    world.inputs.dedup();
    let stored = Stored {
        version: env!("CARGO_PKG_VERSION").into(),
        packages: config.packages.clone(),
        hashes: world
            .inputs
            .iter()
            .map(|path| (path.clone(), file_hash(path)))
            .collect(),
        world,
    };
    let text = serde_json::to_string(&stored).map_err(|error| error.to_string())?;
    write_if_changed(&config.cache.join("import.json"), &text)
        .map_err(|error| format!("cannot write the rsfx cache: {error}"))?;
    Ok(stored.world)
}

/// FNV-1a of a file's bytes, or of a directory's sorted entry names, so a file added to it
/// changes the hash; a missing file hashes as empty text that no file has.
fn file_hash(path: &Path) -> String {
    let bytes = match std::fs::read_dir(path) {
        Ok(entries) => {
            let mut names: Vec<String> = entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names.join("\n").into_bytes()
        }
        Err(_) => match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(_) => return "missing".into(),
        },
    };
    let mut state: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        state ^= u64::from(byte);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{state:016x}")
}

/// The `rsfx-codegen` bin of the npm package `@rsfx/codegen`, which loads TypeScript contracts: the copy
/// installed in the nearest `node_modules` above a package. It must be the crate's version.
pub fn find_codegen(packages: &[PathBuf]) -> Result<PathBuf, String> {
    if let Some(cli) = std::env::var_os("RSFX_CODEGEN") {
        return Ok(PathBuf::from(cli));
    }
    let version = env!("CARGO_PKG_VERSION");
    for package in packages {
        for directory in package.ancestors() {
            let installed = directory.join("node_modules/@rsfx/codegen");
            let Ok(text) = std::fs::read_to_string(installed.join("package.json")) else {
                continue;
            };
            let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            let found = json["version"].as_str().unwrap_or("unknown");
            if found != version {
                return Err(format!(
                    "the crate rs-effx is {version} but the npm package @rsfx/codegen is {found}. Fix: {} @rsfx/codegen@{version}",
                    add_command(directory)
                ));
            }
            let bin = json["bin"]["rsfx-codegen"]
                .as_str()
                .ok_or_else(|| format!("{} has no `rsfx-codegen` bin", installed.display()))?;
            return Ok(installed.join(bin.trim_start_matches("./")));
        }
    }
    let at = packages.first().map_or(Path::new("."), PathBuf::as_path);
    Err(format!(
        "cannot find the npm package @rsfx/codegen, which loads TypeScript contracts. Fix: {} @rsfx/codegen@{version}",
        add_command(at)
    ))
}

/// How the JavaScript workspace around `directory` adds a dev dependency, from its lockfile.
fn add_command(directory: &Path) -> &'static str {
    for directory in directory.ancestors() {
        for (lockfile, command) in [
            ("pnpm-lock.yaml", "pnpm add -D"),
            ("package-lock.json", "npm install -D"),
            ("yarn.lock", "yarn add -D"),
            ("bun.lock", "bun add -d"),
            ("bun.lockb", "bun add -d"),
        ] {
            if directory.join(lockfile).is_file() {
                return command;
            }
        }
    }
    "pnpm add -D"
}

/// The generator's own files, built or not: a new version may describe the same files differently.
fn codegen_files(cli: &Path) -> Vec<PathBuf> {
    let Some(package) = cli
        .ancestors()
        .skip(1)
        .find(|directory| directory.join("package.json").is_file())
    else {
        return Vec::new();
    };
    let mut files = vec![package.join("package.json")];
    for folder in ["src", "dist"] {
        files.extend(
            std::fs::read_dir(package.join(folder))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "ts" || extension == "js")
                }),
        );
    }
    files
}

/// Runs `rsfx-codegen import` once.
pub fn run_node(cli: &Path, packages: &[PathBuf]) -> Result<World, String> {
    let output = Command::new("node")
        .arg(cli)
        .arg("import")
        .args(packages)
        .current_dir(&packages[0])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run node: {error}. Fix: install Node 22.18 or newer"))?;
    if !output.status.success() {
        return Err(format!(
            "loading the TypeScript contracts failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("rsfx-codegen printed something rsfx cannot read: {error}"))
}

/// Writes `contents` unless the file already holds them, so unchanged files keep their mtime
/// and cargo does not rebuild what reads them.
pub fn write_if_changed(path: &Path, contents: &str) -> std::io::Result<bool> {
    if std::fs::read(path).is_ok_and(|old| old == contents.as_bytes()) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Another build may read the file at the same time: replace it whole.
    let temporary = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&temporary, contents)?;
    if std::fs::rename(&temporary, path).is_err() {
        let _ = std::fs::remove_file(&temporary);
        std::fs::write(path, contents)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_added_to_a_watched_directory_makes_the_cache_stale() {
        let directory = std::env::temp_dir().join(format!("rsfx-watched-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("todos.ts"), "").unwrap();
        let before = file_hash(&directory);
        std::fs::write(directory.join("users.ts"), "").unwrap();
        let after = file_hash(&directory);
        let _ = std::fs::remove_dir_all(&directory);
        assert_ne!(before, after);
    }

    #[test]
    fn the_npm_package_must_be_the_crate_version() {
        let root = std::env::temp_dir().join(format!("rsfx-codegen-{}", std::process::id()));
        let installed = root.join("node_modules/@rsfx/codegen");
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        let manifest = |version: &str| {
            let json = format!(
                r#"{{ "name": "@rsfx/codegen", "version": "{version}", "bin": {{ "rsfx-codegen": "./bin/rsfx-codegen.js" }} }}"#
            );
            std::fs::write(installed.join("package.json"), json).unwrap();
        };
        let contracts = root.join("packages/contracts");
        manifest("999.0.0");
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            find_codegen(std::slice::from_ref(&contracts)),
            Err(format!(
                "the crate rs-effx is {version} but the npm package @rsfx/codegen is 999.0.0. Fix: pnpm add -D @rsfx/codegen@{version}"
            ))
        );
        manifest(version);
        assert_eq!(
            find_codegen(std::slice::from_ref(&contracts)),
            Ok(installed.join("bin/rsfx-codegen.js"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
