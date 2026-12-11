//! Runs the npm half, `@rsfx/codegen`, from a test.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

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
