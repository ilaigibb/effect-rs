//! The build-time half of `rsfx::import!`: generates the Rust copy of TypeScript contracts into a
//! readable cache under `target/rsfx/`, one `.rs` file per `.ts` file. The `rsfx-ts` cache crate's
//! build script calls [`build_script`]; the `rsfx` command calls the rest.

mod cache;
pub mod emit;
mod resolve;
pub mod world;

use std::path::{Path, PathBuf};

pub use cache::{Config, Server, changed, find_codegen, fresh, run_node, store, write_if_changed};
pub use emit::{Generated, RustFile, Specifier};
pub use resolve::{FoundImport, find_imports, package_dir, package_name, requests_file};
pub use world::World;

/// A generation, written to the cache.
pub struct Build {
    pub world: World,
    pub generated: Generated,
    /// Whether Node ran: it does only when a TypeScript file changed.
    pub ran_node: bool,
}

/// Brings the cache up to date: asks Node only if a file it read changed, then writes every
/// generated Rust file whose content changed. Nothing imported needs no Node.
pub fn build(config: &Config) -> Result<Build, String> {
    let (world, ran_node) = match cache::fresh(config) {
        Some(world) => (world, false),
        None if config.packages.is_empty() => (World::default(), false),
        None => {
            let cli = find_codegen(&config.packages)?;
            let world = run_node(&cli, &config.packages)?;
            (store(config, world, &cli)?, true)
        }
    };
    let generated = write(config, &world)?;
    Ok(Build {
        world,
        generated,
        ran_node,
    })
}

/// Generates Rust for `world` and writes it to the cache, removing files no TypeScript file
/// produces any more.
pub fn write(config: &Config, world: &World) -> Result<Generated, String> {
    let generated = emit::generate(world, config)?;
    for file in &generated.files {
        write_if_changed(&file.path, &file.content)
            .map_err(|error| format!("cannot write {}: {error}", file.path.display()))?;
    }
    let keep: Vec<&Path> = generated
        .files
        .iter()
        .map(|file| file.path.as_path())
        .collect();
    remove_stale(&config.cache, &keep);
    Ok(generated)
}

fn remove_stale(directory: &Path, keep: &[&Path]) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            remove_stale(&path, keep);
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && !keep.contains(&path.as_path())
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The `rsfx-ts` build script. It never fails the build: a problem becomes a compile error at
/// each `import!`, where the user looks.
pub fn build_script() {
    println!("cargo:rerun-if-env-changed=RSFX_CODEGEN");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let target = target_dir(&out_dir);
    let cache = target.join("rsfx");
    // Cargo reruns a build script whose watched file is missing on every build, so the file
    // exists from the start, dated before any build.
    let requests = requests_file(&cache);
    if !requests.is_file() {
        let _ = std::fs::create_dir_all(&cache);
        if let Ok(file) = std::fs::File::create(&requests) {
            let _ = file.set_modified(std::time::SystemTime::UNIX_EPOCH);
        }
    }
    println!("cargo:rerun-if-changed={}", requests.display());
    // Cargo tells a dependency's build script nothing about the workspace building it; the
    // target folder sits in the workspace root unless moved, and requests cover the rest.
    let root = target
        .parent()
        .filter(|root| root.join("Cargo.toml").is_file());
    let config = Config::discover(root, cache);
    // A missing package may appear on the next install.
    if !config.missing.is_empty() {
        for directory in root.into_iter().flat_map(Path::ancestors) {
            for name in INSTALL_FILES {
                let path = directory.join(name);
                if path.is_file() {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
            }
        }
    }
    let lib = match build(&config) {
        Ok(build) => {
            for input in &build.world.inputs {
                println!("cargo:rerun-if-changed={}", input.display());
            }
            build.generated.lib
        }
        Err(message) => {
            for package in &config.packages {
                println!("cargo:rerun-if-changed={}", package.display());
            }
            // Installing Node, or the npm package, changes one of these.
            println!("cargo:rerun-if-env-changed=PATH");
            for directory in config
                .packages
                .iter()
                .flat_map(|package| package.ancestors())
            {
                for manifest in ["package.json", "node_modules/rsfx/package.json"] {
                    let manifest = directory.join(manifest);
                    if manifest.is_file() {
                        println!("cargo:rerun-if-changed={}", manifest.display());
                    }
                }
            }
            println!("cargo:warning=rsfx: {}", message.replace(['\r', '\n'], " "));
            emit::failed_lib(&message)
        }
    };
    write_if_changed(&out_dir.join("rsfx_ts.rs"), &lib).expect("cannot write to OUT_DIR");
}

/// Files a package install or a new workspace package changes.
const INSTALL_FILES: [&str; 6] = [
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "package-lock.json",
    "yarn.lock",
    "bun.lock",
    "package.json",
];

/// The target directory around a build script's `OUT_DIR`: the one cargo marks with `CACHEDIR.TAG`.
pub fn target_dir(out_dir: &Path) -> PathBuf {
    out_dir
        .ancestors()
        .find(|directory| directory.join("CACHEDIR.TAG").is_file())
        .unwrap_or_else(|| out_dir.ancestors().nth(4).unwrap_or(out_dir))
        .to_path_buf()
}
