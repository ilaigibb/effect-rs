//! `rsfx check`, `rsfx show` and `rsfx watch`: the cache behind `rsfx::import!`, without rustc.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rsfx_build::{Config, Generated, World};

/// The workspace as cargo sees it, from `cargo metadata` (which never runs rustc).
struct Workspace {
    target: PathBuf,
    /// Directory of each member crate.
    crates: Vec<PathBuf>,
}

fn workspace() -> Result<Workspace, String> {
    let output = std::process::Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let target = metadata["target_directory"]
        .as_str()
        .ok_or("cargo metadata has no target directory")?;
    let crates = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|package| package["manifest_path"].as_str())
        .filter_map(|manifest| Path::new(manifest).parent().map(Path::to_path_buf))
        .collect();
    Ok(Workspace {
        target: PathBuf::from(target),
        crates,
    })
}

fn config(workspace: &Workspace) -> Result<Config, String> {
    let here = std::env::current_dir().map_err(|error| error.to_string())?;
    Config::find(&here, workspace.target.join("rsfx")).ok_or_else(|| {
        format!(
            "no TypeScript packages are configured. Fix: add to .cargo/config.toml:\n  [env]\n  {} = {{ value = \"packages/contracts\", relative = true }}",
            rsfx_build::CONTRACTS
        )
    })
}

/// The world a build would generate from now, asking Node only if the cache is stale.
fn current_world(config: &Config) -> Result<World, String> {
    match rsfx_build::fresh(config) {
        Some(world) => Ok(world),
        None => rsfx_build::run_node(
            &rsfx_build::find_codegen(&config.packages)?,
            &config.packages,
        ),
    }
}

/// Every name each `import!` in the workspace asks for, checked against what generates.
pub fn check() -> Result<(), String> {
    let started = Instant::now();
    let workspace = workspace()?;
    let config = config(&workspace)?;
    let mut problems = Vec::new();
    match rsfx_build::changed(&config) {
        None => println!("cache: not generated yet; the next build generates it"),
        Some(changed) if changed.is_empty() => println!("cache: up to date"),
        Some(changed) => {
            println!("cache: stale; the next build regenerates it. Changed:");
            for path in changed {
                println!("  {}", path.display());
            }
        }
    }
    let world = current_world(&config)?;
    let generated = rsfx_build::emit::generate(&world, &config.cache)?;
    let mut imports = 0;
    for crate_dir in &workspace.crates {
        for file in rust_files(crate_dir) {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            for import in find_imports(&text) {
                imports += import.names.len();
                for name in &import.names {
                    let at = format!("{}:{}", file.display(), import.line);
                    match lookup(&generated, &import.specifier, crate_dir, name) {
                        Ok(_) => {}
                        Err(message) => problems.push(format!("{at}: {message}")),
                    }
                }
            }
        }
    }
    for problem in &problems {
        println!("{problem}");
    }
    println!(
        "{imports} imported names, {} problems, in {} ms",
        problems.len(),
        started.elapsed().as_millis()
    );
    match problems.is_empty() {
        true => Ok(()),
        false => Err(format!("{} imports cannot cross", problems.len())),
    }
}

/// Prints the generated Rust for a specifier, a TypeScript file, or an exported name.
pub fn show(query: &str) -> Result<(), String> {
    let workspace = workspace()?;
    let config = config(&workspace)?;
    let world = current_world(&config)?;
    let generated = rsfx_build::emit::generate(&world, &config.cache)?;
    let here = std::env::current_dir().map_err(|error| error.to_string())?;
    let canonical = std::fs::canonicalize(here.join(query)).ok();
    let by_file = generated.files.iter().position(|file| {
        file.key == query
            || canonical.is_some() && std::fs::canonicalize(&file.source).ok() == canonical
    });
    let by_specifier = generated
        .specifiers
        .iter()
        .find(|specifier| specifier.text() == query)
        .map(|specifier| specifier.file);
    let index = match by_file.or(by_specifier) {
        Some(index) => index,
        None => {
            // A name: the file that defines it, or why it does not cross.
            let mut home = None;
            for (index, file) in generated.files.iter().enumerate() {
                for (name, result) in &file.exports {
                    if name != query {
                        continue;
                    }
                    match result {
                        Err(message) => return Err(message.clone()),
                        Ok(_) if file.defines.iter().any(|defined| defined == query) => {
                            home = Some(index)
                        }
                        Ok(_) => home = home.or(Some(index)),
                    }
                }
            }
            home.ok_or_else(|| {
                format!("no specifier, TypeScript file or export is named `{query}`")
            })?
        }
    };
    let file = &generated.files[index];
    let on_disk = std::fs::read_to_string(&file.path).ok();
    println!("// {}", file.path.display());
    if on_disk.as_deref() != Some(file.content.as_str()) {
        println!("// (the cache on disk is older; the next build or `rsfx watch` writes this)");
    }
    print!("{}", file.content);
    Ok(())
}

/// Regenerates the cache whenever a file it was read from changes, with Node kept warm, so a
/// build finds it up to date and never waits for Node.
pub fn watch() -> Result<(), String> {
    let workspace = workspace()?;
    let config = config(&workspace)?;
    let cli = rsfx_build::find_codegen(&config.packages)?;
    let mut server = rsfx_build::Server::start(&cli, &config.packages[0])?;
    println!(
        "rsfx: watching {}",
        config
            .packages
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    loop {
        let stale = match rsfx_build::changed(&config) {
            None => true,
            Some(changed) => !changed.is_empty(),
        };
        if stale {
            let started = Instant::now();
            match server
                .request(&config.packages)
                .and_then(|world| rsfx_build::store(&config, world, &cli))
                .and_then(|world| rsfx_build::write(&config, &world))
            {
                Ok(generated) => println!(
                    "rsfx: regenerated {} files in {} ms",
                    generated.files.len(),
                    started.elapsed().as_millis()
                ),
                Err(message) => {
                    eprintln!("rsfx: {message}");
                    // Wait for the next change instead of retrying the same failure.
                    wait_for_change(&config);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// After a failed load nothing is stored, so watch the package folders' modification times.
fn wait_for_change(config: &Config) {
    let stamp = || {
        config
            .packages
            .iter()
            .flat_map(|package| newest(package))
            .max()
    };
    let before = stamp();
    while stamp() == before {
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn newest(directory: &Path) -> Option<std::time::SystemTime> {
    let mut newest = None;
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let time = if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "node_modules") {
                continue;
            }
            self::newest(&path)
        } else {
            entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
        };
        newest = newest.max(time);
    }
    newest
}

fn lookup(
    generated: &Generated,
    specifier: &str,
    crate_dir: &Path,
    name: &str,
) -> Result<String, String> {
    let file = if specifier.starts_with('.') {
        let candidates = [
            crate_dir.join(specifier),
            crate_dir.join(format!("{specifier}.ts")),
            crate_dir.join(specifier.replace(".js", ".ts")),
        ];
        let target = candidates
            .iter()
            .find_map(|candidate| std::fs::canonicalize(candidate).ok())
            .ok_or_else(|| format!("cannot find `{specifier}` from {}", crate_dir.display()))?;
        generated
            .files
            .iter()
            .find(|file| std::fs::canonicalize(&file.source).ok().as_ref() == Some(&target))
            .ok_or_else(|| {
                format!("`{specifier}` is not generated: no configured package's exports reach it")
            })?
    } else {
        let index = generated
            .specifiers
            .iter()
            .find(|candidate| candidate.text() == specifier)
            .map(|candidate| candidate.file)
            .ok_or_else(|| format!("`{specifier}` is not an export of a configured package"))?;
        &generated.files[index]
    };
    file.exports
        .iter()
        .find(|(export, _)| export == name)
        .map(|(_, result)| result.clone())
        .unwrap_or_else(|| Err(format!("`{name}` is not exported by `{specifier}`")))
}

struct FoundImport {
    line: usize,
    names: Vec<String>,
    specifier: String,
}

/// `import!({ A, B as C } from "spec")` calls in Rust source, found by text.
fn find_imports(text: &str) -> Vec<FoundImport> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("import!") {
        let offset = text.len() - rest.len() + at;
        rest = &rest[at + "import!".len()..];
        let Some(open) = rest.find('{') else { break };
        let Some(close) = rest.find('}') else { break };
        let Some(from) = rest[close..].find("from") else {
            continue;
        };
        let after = &rest[close + from + 4..];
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
            line: text[..offset].lines().count().max(1),
            names,
            specifier: after[start + 1..start + 1 + end].to_string(),
        });
    }
    found
}

fn rust_files(crate_dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack: Vec<PathBuf> = ["src", "tests", "examples", "benches"]
        .iter()
        .map(|folder| crate_dir.join(folder))
        .collect();
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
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
    fn finds_import_calls_in_source() {
        let text = "use x;\n\nimport!({ Todo, TodoId as Id } from \"@acme/contracts\");\nrsfx::import!({ A }\n  from \"../a.ts\");";
        let found = find_imports(text);
        assert_eq!(found.len(), 2);
        assert_eq!(
            (
                found[0].line,
                found[0].names.clone(),
                found[0].specifier.as_str()
            ),
            (
                3,
                vec!["Todo".to_string(), "TodoId".to_string()],
                "@acme/contracts"
            )
        );
        assert_eq!((found[1].line, found[1].specifier.as_str()), (4, "../a.ts"));
    }
}
