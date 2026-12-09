//! `rsfx init`: sets a crate up for `import!` once. The only command that edits a user's files.

use std::path::Path;

use crate::import::{Crate, config, workspace};

/// Adds what a crate needs and prints each change: the `rsfx` and `rsfx-ts` dependencies.
pub fn init(package: Option<&str>) -> Result<(), String> {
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

    let config = config(&workspace);
    if !config.packages.is_empty()
        && let Err(message) = rsfx_build::find_codegen(&config.packages)
    {
        println!("rsfx: {message}");
    }
    println!(
        "rsfx: {} is set up; write `use rsfx::import;`, then `import!({{ Name }} from \"<package>/<subpath>\")`",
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
