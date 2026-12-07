//! The cache under `target/rsfx/`: what Node last reported about the configured packages, keyed by
//! a hash of every file it read. Node runs only when that hash changes.

use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::world::World;

/// The environment variable naming the TypeScript packages to generate.
pub const CONTRACTS: &str = "RSFX_CONTRACTS";

#[derive(Clone, Debug)]
pub struct Config {
    /// Directories of the configured TypeScript packages.
    pub packages: Vec<PathBuf>,
    /// `target/rsfx`.
    pub cache: PathBuf,
}

impl Config {
    /// From `RSFX_CONTRACTS`, as cargo passes `.cargo/config.toml`'s `[env]` to a build script.
    pub fn from_env(cache: PathBuf) -> Option<Self> {
        let value = std::env::var_os(CONTRACTS).filter(|value| !value.is_empty())?;
        Some(Self {
            packages: std::env::split_paths(&value).collect(),
            cache,
        })
    }

    /// For the `rsfx` command, which cargo does not start: the environment, or the
    /// `RSFX_CONTRACTS` line of the first `.cargo/config.toml` above `dir`.
    pub fn find(dir: &Path, cache: PathBuf) -> Option<Self> {
        if let Some(config) = Self::from_env(cache.clone()) {
            return Some(config);
        }
        for ancestor in dir.ancestors() {
            let Ok(text) = std::fs::read_to_string(ancestor.join(".cargo/config.toml")) else {
                continue;
            };
            if let Some((value, relative)) = env_line(&text, CONTRACTS) {
                let packages = std::env::split_paths(&value)
                    .map(|path| match relative {
                        true => ancestor.join(path),
                        false => path,
                    })
                    .collect();
                return Some(Self { packages, cache });
            }
        }
        None
    }
}

/// `NAME = "value"` or `NAME = { value = "value", relative = true }` in a cargo config.
fn env_line(text: &str, name: &str) -> Option<(String, bool)> {
    let line = text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix(name)?;
        rest.trim_start().strip_prefix('=').map(str::trim)
    })?;
    let quoted = |text: &str| -> Option<String> {
        let start = text.find('"')? + 1;
        let end = start + text[start..].find('"')?;
        Some(text[start..end].to_string())
    };
    match line.strip_prefix('{') {
        Some(table) => {
            let value = quoted(&table[table.find("value")?..])?;
            let relative = table
                .split(',')
                .any(|part| part.replace(' ', "").contains("relative=true"));
            Some((value, relative))
        }
        None => Some((quoted(line)?, false)),
    }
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

/// What changed since the stored world was generated: `None` if nothing was ever generated
/// for this configuration, else the files whose bytes differ.
pub fn changed(config: &Config) -> Option<Vec<PathBuf>> {
    let stored = read_stored(config)?;
    Some(
        stored
            .hashes
            .into_iter()
            .filter(|(path, hash)| file_hash(path) != *hash)
            .map(|(path, _)| path)
            .collect(),
    )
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

/// FNV-1a of a file's bytes; a missing file hashes as empty text that no file has.
fn file_hash(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return "missing".into();
    };
    let mut state: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        state ^= u64::from(byte);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{state:016x}")
}

/// `@rsfx/codegen`'s CLI: installed in `node_modules` above a package, or this repo's own copy.
pub fn find_codegen(packages: &[PathBuf]) -> Result<PathBuf, String> {
    if let Some(cli) = std::env::var_os("RSFX_CODEGEN") {
        return Ok(PathBuf::from(cli));
    }
    for package in packages {
        for directory in package.ancestors() {
            let installed = directory.join("node_modules/@rsfx/codegen/src/cli.ts");
            if installed.is_file() {
                return Ok(installed);
            }
            let local = directory.join("packages/codegen");
            let is_codegen = std::fs::read_to_string(local.join("package.json"))
                .is_ok_and(|text| text.contains("\"@rsfx/codegen\""));
            // Only an installed copy can run: it needs its own `effect` and `esbuild`.
            if is_codegen
                && local.join("node_modules").is_dir()
                && local.join("src/cli.ts").is_file()
            {
                return Ok(local.join("src/cli.ts"));
            }
        }
    }
    Err("cannot find @rsfx/codegen, which loads TypeScript contracts. Fix: add it to your JavaScript workspace (`pnpm add -D @rsfx/codegen`)".into())
}

/// The generator's own sources: a new version of it may describe the same files differently.
fn codegen_files(cli: &Path) -> Vec<PathBuf> {
    let Some(src) = cli.parent() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(src)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "ts"))
        .collect();
    if let Some(package) = src.parent() {
        files.push(package.join("package.json"));
    }
    files
}

/// Runs `@rsfx/codegen import` once.
pub fn run_node(cli: &Path, packages: &[PathBuf]) -> Result<World, String> {
    let output = Command::new("node")
        .arg(cli)
        .arg("import")
        .args(packages)
        .current_dir(&packages[0])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run node: {error}. Fix: install Node 22 or newer"))?;
    if !output.status.success() {
        return Err(format!(
            "loading the TypeScript contracts failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("@rsfx/codegen printed something rsfx cannot read: {error}"))
}

/// A warm `@rsfx/codegen serve` process, for `rsfx watch`.
pub struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Server {
    pub fn start(cli: &Path, cwd: &Path) -> Result<Self, String> {
        let mut child = Command::new("node")
            .arg(cli)
            .arg("serve")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("cannot run node: {error}"))?;
        let stdin = child.stdin.take().ok_or("node has no stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("node has no stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    pub fn request(&mut self, packages: &[PathBuf]) -> Result<World, String> {
        let request = serde_json::to_string(packages).map_err(|error| error.to_string())?;
        writeln!(self.stdin, "{request}").map_err(|error| error.to_string())?;
        let mut line = String::new();
        self.stdout
            .read_line(&mut line)
            .map_err(|error| error.to_string())?;
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Answer {
            Ok(World),
            Error(String),
        }
        match serde_json::from_str::<Answer>(&line) {
            Ok(Answer::Ok(world)) => Ok(world),
            Ok(Answer::Error(message)) => Err(format!(
                "loading the TypeScript contracts failed: {message}"
            )),
            Err(error) => Err(format!(
                "@rsfx/codegen serve answered `{}`: {error}",
                line.trim()
            )),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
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
    fn reads_the_env_line_of_a_cargo_config() {
        let config =
            "[env]\nRSFX_CONTRACTS = { value = \"packages/contracts\", relative = true }\n";
        assert_eq!(
            env_line(config, CONTRACTS),
            Some(("packages/contracts".into(), true))
        );
        assert_eq!(
            env_line("RSFX_CONTRACTS = \"/abs/contracts\"", CONTRACTS),
            Some(("/abs/contracts".into(), false))
        );
        assert_eq!(env_line("OTHER = \"x\"", CONTRACTS), None);
    }
}
