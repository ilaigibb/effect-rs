//! Runs the npm half, `@rsfx/codegen`, from a test.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// The `rsfx-codegen` bin installed in the nearest `node_modules` above `near`, else above the
/// crate under test, as the build script finds it for `import!`. `RSFX_CODEGEN` overrides it.
#[cfg(feature = "typescript")]
pub(crate) fn find_codegen(near: &Path) -> std::path::PathBuf {
    if let Some(cli) = std::env::var_os("RSFX_CODEGEN") {
        return cli.into();
    }
    let version = env!("CARGO_PKG_VERSION");
    let near = std::path::absolute(near).unwrap_or_else(|_| near.to_path_buf());
    // Cargo sets it for every test run.
    let crate_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(std::path::PathBuf::from);
    let directories = near
        .ancestors()
        .chain(crate_dir.iter().flat_map(|dir| dir.ancestors()));
    for directory in directories {
        let installed = directory.join("node_modules/@rsfx/codegen");
        let Ok(text) = std::fs::read_to_string(installed.join("package.json")) else {
            continue;
        };
        let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let found = json["version"].as_str().unwrap_or("unknown");
        assert!(
            found == version,
            "rsfx crate is {version} but the npm package @rsfx/codegen is {found}. Fix: install @rsfx/codegen@{version}"
        );
        let bin = json["bin"]["rsfx-codegen"]
            .as_str()
            .unwrap_or("bin/rsfx-codegen.js");
        return installed.join(bin.trim_start_matches("./"));
    }
    panic!(
        "cannot find the npm package @rsfx/codegen above {} or the crate. Fix: add @rsfx/codegen@{version} as a dev dependency of the JavaScript workspace",
        near.display()
    )
}

/// Runs `rsfx-codegen <args>` with `input` on stdin and returns its stdout.
pub(crate) fn run(codegen: &Path, args: &[&str], input: &str) -> Vec<u8> {
    let mut child = Command::new("node")
        .arg(codegen)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("cannot run node: {error}. Install Node 22.18 or newer"));
    let mut stdin = child.stdin.take().expect("piped");
    // Node reads all of it before it answers, so writing first cannot block on a full stdout.
    stdin
        .write_all(input.as_bytes())
        .expect("node takes the request");
    drop(stdin);
    let output = child.wait_with_output().expect("node runs");
    if !output.status.success() {
        panic!(
            "rsfx-codegen {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    output.stdout
}
