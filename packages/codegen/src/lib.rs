//! The build-time half of `rsfx::import!`: generates the Rust copy of TypeScript contracts into a
//! readable cache under `target/rsfx/`, one `.rs` file per `.ts` file. The `rsfx` crate's build
//! script calls [`build_script`].

mod cache;
pub mod emit;
mod resolve;
// rsfx-macros finds a file's first `import!` with the same scan. The package does not carry it.
#[path = "../../effect/macros/src/scan.rs"]
mod scan;
#[cfg(feature = "typescript")]
pub mod typescript;
pub mod world;

use std::path::{Path, PathBuf};

pub use cache::{Config, Crate, Import, find_codegen, fresh, run_node, store, write_if_changed};
pub use emit::{Generated, Hosted, RustFile, Specifier};
pub use resolve::{package_dir, package_name, requests_file};
pub use scan::{FoundImport, find_imports};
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
    let hosted = generated.hosted.iter().flat_map(|hosted| &hosted.files);
    let written = generated
        .files
        .iter()
        .map(|file| (&file.path, &file.content))
        .chain(hosted.map(|file| (&file.path, &file.content)));
    let mut keep: Vec<&Path> = Vec::new();
    for (path, content) in written {
        write_if_changed(path, content)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        keep.push(path);
    }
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

/// The `rsfx` crate's build script. It never fails the build: a problem becomes a compile error at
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
    watch(&requests);
    // Cargo tells a dependency's build script nothing about the workspace building it. The
    // target folder sits inside the workspace unless moved, at its root or deeper (a dev runner's
    // `target/dev`), and requests cover a folder outside it.
    let root = target
        .ancestors()
        .skip(1)
        .find(|root| root.join("Cargo.toml").is_file());
    let config = Config::discover(root, cache);
    for manifest in &config.manifests {
        watch(manifest);
    }
    // A missing package may appear on the next install.
    if !config.missing.is_empty() {
        for directory in root.into_iter().flat_map(Path::ancestors) {
            for name in INSTALL_FILES {
                let path = directory.join(name);
                if path.is_file() {
                    watch(&path);
                }
            }
        }
    }
    let lib = match build(&config) {
        Ok(build) => {
            for input in &build.world.inputs {
                watch(input);
            }
            build.generated.lib
        }
        Err(message) => {
            for package in &config.packages {
                watch(package);
            }
            // Installing Node, or the npm package, changes one of these.
            println!("cargo:rerun-if-env-changed=PATH");
            for directory in config
                .packages
                .iter()
                .flat_map(|package| package.ancestors())
            {
                for manifest in ["package.json", "node_modules/@rsfx/codegen/package.json"] {
                    let manifest = directory.join(manifest);
                    if manifest.is_file() {
                        watch(&manifest);
                    }
                }
            }
            println!("cargo:warning=rsfx: {}", message.replace(['\r', '\n'], " "));
            emit::failed_lib(&message)
        }
    };
    write_if_changed(&out_dir.join("imports.rs"), &lib).expect("cannot write to OUT_DIR");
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

/// Has cargo rerun the build script when `path` changes. The path is relative to the crate where it
/// can be, so a build folder copied into another checkout (as dev runners seed one) watches that
/// checkout's files, not the ones it was built from.
fn watch(path: &Path) {
    let shown = std::env::var_os("CARGO_MANIFEST_DIR")
        .and_then(|base| relative(path, Path::new(&base)))
        .unwrap_or_else(|| path.to_path_buf());
    println!("cargo:rerun-if-changed={}", shown.display());
}

/// `path` from `base`, through `..` where needed. `None` when they share no root, as on two drives.
fn relative(path: &Path, base: &Path) -> Option<PathBuf> {
    let path: Vec<_> = path.components().collect();
    let base: Vec<_> = base.components().collect();
    let shared = path.iter().zip(&base).take_while(|(a, b)| a == b).count();
    if shared == 0 {
        return None;
    }
    let mut relative: PathBuf = base[shared..].iter().map(|_| "..").collect();
    relative.extend(&path[shared..]);
    Some(relative)
}

/// The target directory around a build script's `OUT_DIR`: the one cargo marks with `CACHEDIR.TAG`.
pub fn target_dir(out_dir: &Path) -> PathBuf {
    out_dir
        .ancestors()
        .find(|directory| directory.join("CACHEDIR.TAG").is_file())
        .unwrap_or_else(|| out_dir.ancestors().nth(4).unwrap_or(out_dir))
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::relative;

    #[test]
    fn relative_climbs_out_of_the_crate() {
        let crate_dir = Path::new("/work/app/vendor/rsfx/packages/effect");
        assert_eq!(
            relative(
                Path::new("/work/app/packages/contracts/src/a.ts"),
                crate_dir
            ),
            Some(PathBuf::from("../../../../packages/contracts/src/a.ts")),
        );
        assert_eq!(
            relative(
                Path::new("/work/app/vendor/rsfx/packages/effect/x"),
                crate_dir
            ),
            Some(PathBuf::from("x")),
        );
        assert_eq!(relative(Path::new("other/a.ts"), crate_dir), None);
    }
}
