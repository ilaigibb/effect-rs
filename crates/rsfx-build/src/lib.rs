//! The build-time half of `rsfx::import!`: generates the Rust copy of TypeScript contracts into a
//! readable cache under `target/rsfx/`, one `.rs` file per `.ts` file. The `rsfx-ts` cache crate's
//! build script calls [`build_script`]; the `rsfx` command calls the rest.

mod cache;
pub mod emit;
pub mod world;

use std::path::{Path, PathBuf};

pub use cache::{
    CONTRACTS, Config, Server, changed, find_codegen, fresh, run_node, store, write_if_changed,
};
pub use emit::{Generated, RustFile, Specifier};
pub use world::World;

/// A generation, written to the cache.
pub struct Build {
    pub world: World,
    pub generated: Generated,
    /// Whether Node ran: it does only when a TypeScript file changed.
    pub ran_node: bool,
}

/// Brings the cache up to date: asks Node only if a file it read changed, then writes every
/// generated Rust file whose content changed.
pub fn build(config: &Config) -> Result<Build, String> {
    let (world, ran_node) = match cache::fresh(config) {
        Some(world) => (world, false),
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
    let generated = emit::generate(world, &config.cache)?;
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

const NOT_CONFIGURED: &str = "no TypeScript packages are configured for `rsfx::import!`. Fix: run `rsfx init --contracts <dir of your contracts package>`, or add to .cargo/config.toml: [env] RSFX_CONTRACTS = { value = \"packages/contracts\", relative = true }";

/// The `rsfx-ts` build script. It never fails the build: a problem becomes a compile error at
/// each `import!`, where the user looks.
pub fn build_script() {
    println!("cargo:rerun-if-env-changed={CONTRACTS}");
    println!("cargo:rerun-if-env-changed=RSFX_CODEGEN");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let lib = match Config::from_env(target_dir(&out_dir).join("rsfx")) {
        None => emit::failed_lib(NOT_CONFIGURED),
        Some(config) => match build(&config) {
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
                println!("cargo:warning=rsfx: {}", message.replace(['\r', '\n'], " "));
                emit::failed_lib(&message)
            }
        },
    };
    write_if_changed(&out_dir.join("rsfx_ts.rs"), &lib).expect("cannot write to OUT_DIR");
}

/// The target directory around a build script's `OUT_DIR`: the one cargo marks with `CACHEDIR.TAG`.
pub fn target_dir(out_dir: &Path) -> PathBuf {
    out_dir
        .ancestors()
        .find(|directory| directory.join("CACHEDIR.TAG").is_file())
        .unwrap_or_else(|| out_dir.ancestors().nth(4).unwrap_or(out_dir))
        .to_path_buf()
}
