//! `rsfx init`: sets a crate up for `import!` once. The only command that edits a user's files.

use std::path::Path;

use rsfx_build::Config;

use crate::import::{Crate, has_macro_use, workspace};

/// Adds what a crate needs and prints each change: the `rsfx` and `rsfx-ts` dependencies,
/// `#[macro_use] extern crate rsfx;` in each library and binary root, and, given `contracts`, the
/// workspace's `RSFX_CONTRACTS` line.
pub fn init(package: Option<&str>, contracts: Option<&str>) -> Result<(), String> {
    let workspace = workspace()?;
    let here = std::env::current_dir().map_err(|error| error.to_string())?;
    let krate = pick(&workspace.crates, package, &here)?;

    let manifest = krate.dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).map_err(|error| error.to_string())?;
    // Inherit from the workspace when it declares the dependency, as `cargo add` would.
    let root_manifest =
        std::fs::read_to_string(workspace.root.join("Cargo.toml")).unwrap_or_default();
    let mut edited = text.clone();
    // Each line goes to the top of the table, so the last one added reads first.
    for dependency in ["rsfx-ts", "rsfx"] {
        if has_dependency(&text, dependency) {
            continue;
        }
        let line = match has_dependency(&workspace_dependencies(&root_manifest), dependency) {
            true => format!("{dependency}.workspace = true"),
            false => format!("{dependency} = \"0.1\""),
        };
        edited = with_line_in_table(&edited, "[dependencies]", &line);
        println!("rsfx: added `{line}` to {}", manifest.display());
    }
    if edited != text {
        std::fs::write(&manifest, edited).map_err(|error| error.to_string())?;
    }

    for root in &krate.roots {
        if has_macro_use(root) {
            continue;
        }
        let source = std::fs::read_to_string(root).map_err(|error| error.to_string())?;
        std::fs::write(root, with_macro_use(&source)).map_err(|error| error.to_string())?;
        println!(
            "rsfx: added `#[macro_use] extern crate rsfx;` to {}",
            root.display()
        );
    }

    let cache = workspace.target.join("rsfx");
    let config = match (Config::find(&here, cache.clone()), contracts) {
        (Some(config), _) => config,
        (None, Some(contracts)) => {
            let directory = std::fs::canonicalize(here.join(contracts))
                .map_err(|_| format!("cannot find the TypeScript package `{contracts}`"))?;
            let root = std::fs::canonicalize(&workspace.root).map_err(|error| error.to_string())?;
            let relative = directory.strip_prefix(&root).map_err(|_| {
                format!("`{contracts}` is outside the workspace {}", root.display())
            })?;
            let value = relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let path = workspace.root.join(".cargo/config.toml");
            let old = std::fs::read_to_string(&path).unwrap_or_default();
            let line = format!(
                "{} = {{ value = \"{value}\", relative = true }}",
                rsfx_build::CONTRACTS
            );
            std::fs::create_dir_all(workspace.root.join(".cargo"))
                .map_err(|error| error.to_string())?;
            std::fs::write(&path, with_line_in_table(&old, "[env]", &line))
                .map_err(|error| error.to_string())?;
            println!("rsfx: added `{line}` to {}", path.display());
            Config {
                packages: vec![directory],
                cache,
            }
        }
        (None, None) => {
            return Err(format!(
                "no TypeScript packages are configured. Fix: run `rsfx init --contracts <dir of your contracts package>`, or add to .cargo/config.toml:\n  [env]\n  {} = {{ value = \"packages/contracts\", relative = true }}",
                rsfx_build::CONTRACTS
            ));
        }
    };
    if let Err(message) = rsfx_build::find_codegen(&config.packages) {
        println!("rsfx: {message}");
    }
    println!(
        "rsfx: {} is set up; write `import!({{ Name }} from \"<package>/<subpath>\")`",
        krate.name
    );
    Ok(())
}

fn pick<'a>(crates: &'a [Crate], package: Option<&str>, here: &Path) -> Result<&'a Crate, String> {
    if let Some(name) = package {
        return crates
            .iter()
            .find(|krate| krate.name == name)
            .ok_or_else(|| format!("the workspace has no crate `{name}`"));
    }
    let here = std::fs::canonicalize(here).unwrap_or_else(|_| here.to_path_buf());
    crates
        .iter()
        .filter(|krate| std::fs::canonicalize(&krate.dir).is_ok_and(|dir| here.starts_with(dir)))
        .max_by_key(|krate| krate.dir.components().count())
        .ok_or_else(|| {
            "run `rsfx init` in a crate's folder, or pass `--package <name>`".to_string()
        })
}

/// A dependency line `name = ...` or `name.workspace = true`, in any dependencies table.
fn has_dependency(manifest: &str, name: &str) -> bool {
    manifest.lines().any(|line| {
        let line = line.trim_start();
        line.strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with(['=', '.']))
            || line == format!("[dependencies.{name}]")
    })
}

/// `source` with `#[macro_use] extern crate rsfx;` after its inner doc comments and attributes,
/// which must stay first.
fn with_macro_use(source: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut at = 0;
    let mut depth = 0i32;
    while at < lines.len() {
        let line = lines[at].trim_start();
        if depth > 0 {
            depth += brackets(line);
        } else if line.starts_with("//!") || line.is_empty() {
        } else if line.starts_with("#![") {
            depth = brackets(line);
        } else {
            break;
        }
        at += 1;
    }
    // Keep the blank lines that followed the header after the new lines.
    while at > 0 && lines[at - 1].trim().is_empty() {
        at -= 1;
    }
    let mut out: Vec<String> = lines[..at].iter().map(|line| line.to_string()).collect();
    if at > 0 {
        out.push(String::new());
    }
    out.push("#[macro_use]".into());
    out.push("extern crate rsfx;".into());
    if lines.get(at).is_some_and(|line| !line.trim().is_empty()) {
        out.push(String::new());
    }
    out.extend(lines[at..].iter().map(|line| line.to_string()));
    let mut text = out.join("\n");
    text.push('\n');
    text
}

fn brackets(line: &str) -> i32 {
    line.chars()
        .map(|c| match c {
            '[' => 1,
            ']' => -1,
            _ => 0,
        })
        .sum()
}

/// A TOML file with `line` at the top of `table`, which is created if missing.
fn with_line_in_table(text: &str, table: &str, line: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    match lines.iter().position(|existing| existing.trim() == table) {
        Some(at) => lines.insert(at + 1, line.to_string()),
        None => {
            if lines.last().is_some_and(|last| !last.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(table.into());
            lines.push(line.into());
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// The `[workspace.dependencies]` table of a workspace manifest, as text.
fn workspace_dependencies(manifest: &str) -> String {
    let mut inside = false;
    let mut out = String::new();
    for line in manifest.lines() {
        if line.trim_start().starts_with('[') {
            inside = line.trim() == "[workspace.dependencies]";
            continue;
        }
        if inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_use_goes_after_the_crate_header() {
        assert_eq!(
            with_macro_use("//! Docs.\n#![allow(\n    dead_code,\n)]\n\nuse std::fs;\n"),
            "//! Docs.\n#![allow(\n    dead_code,\n)]\n\n#[macro_use]\nextern crate rsfx;\n\nuse std::fs;\n"
        );
        assert_eq!(
            with_macro_use("fn main() {}\n"),
            "#[macro_use]\nextern crate rsfx;\n\nfn main() {}\n"
        );
    }

    #[test]
    fn lines_join_an_existing_table() {
        assert_eq!(
            with_line_in_table("[env]\nA = \"1\"\n", "[env]", "B = \"2\""),
            "[env]\nB = \"2\"\nA = \"1\"\n"
        );
        assert_eq!(
            with_line_in_table("[build]\njobs = 2\n", "[env]", "B = \"2\""),
            "[build]\njobs = 2\n\n[env]\nB = \"2\"\n"
        );
    }

    #[test]
    fn finds_dependency_lines() {
        assert!(has_dependency(
            "[dependencies]\nrsfx-ts.workspace = true\n",
            "rsfx-ts"
        ));
        assert!(has_dependency("[dependencies]\nrsfx = \"0.1\"\n", "rsfx"));
        assert!(!has_dependency(
            "[dependencies]\nrsfx-ts = \"0.1\"\n",
            "rsfx"
        ));
        let root =
            "[workspace.dependencies]\nrsfx = { path = \"x\" }\n[profile.dev]\nrsfx-ts = 1\n";
        assert!(has_dependency(&workspace_dependencies(root), "rsfx"));
        assert!(!has_dependency(&workspace_dependencies(root), "rsfx-ts"));
    }
}
