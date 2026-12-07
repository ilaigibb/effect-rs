//! `rsfx`: writes the other language's copy of a contract.
//!
//! ```text
//! rsfx rust --from src/contracts.ts [--names User,Error] --out src/contracts.rs
//! rsfx rust --doc export.json --out src/contracts.rs
//! rsfx ts --example contracts [--package my-crate] --out src/contracts.ts
//! rsfx ts --doc export.json --out src/contracts.ts
//! rsfx init [--contracts <dir>] set a crate up for `import!` (the only command that edits files)
//! rsfx check                    can every `import!` cross, and is the cache stale
//! rsfx show <specifier|file|name>
//! rsfx watch                    regenerate the `import!` cache on every save
//! ```
//!
//! A Rust crate exposes its contracts with a small example program that prints an
//! `rsfx::schema::Export`; `rsfx ts` runs it and hands the document to `@rsfx/codegen`, which
//! generates TypeScript with Effect's own `Codegen`. TypeScript contracts come the other way through
//! `@rsfx/codegen dump`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use rsfx::schema::MultiDocument;

mod import;
mod init;

const USAGE: &str = "usage:
  rsfx rust (--from <module.ts> [--names A,B] | --doc <export.json>) [--out <file.rs>]
  rsfx ts (--example <name> [--package <crate>] | --doc <export.json>) [--out <file.ts>]
  rsfx init [--package <crate>] [--contracts <dir>]   set a crate up for `import!`
  rsfx check                         can every `import!` cross; is the cache stale
  rsfx show <specifier|file|name>    print a generated file of the `import!` cache
  rsfx watch                         regenerate the `import!` cache on every save

options:
  --codegen <cli.ts>   path to @rsfx/codegen's cli.ts (default: found in node_modules or packages/codegen)";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("rsfx: {message}");
            ExitCode::FAILURE
        }
    }
}

struct Args {
    command: String,
    positional: Vec<String>,
    options: Vec<(String, String)>,
}

impl Args {
    fn parse(raw: Vec<String>) -> Result<Self, String> {
        let mut raw = raw.into_iter();
        let command = raw.next().ok_or(USAGE)?;
        let mut options = Vec::new();
        let mut positional = Vec::new();
        while let Some(flag) = raw.next() {
            let Some(name) = flag.strip_prefix("--") else {
                positional.push(flag);
                continue;
            };
            let value = raw
                .next()
                .ok_or_else(|| format!("`--{name}` needs a value"))?;
            options.push((name.to_string(), value));
        }
        Ok(Self {
            command,
            positional,
            options,
        })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn run(raw: Vec<String>) -> Result<(), String> {
    let args = Args::parse(raw)?;
    if let Some(argument) = args.positional.get(usize::from(args.command == "show")) {
        return Err(format!("unexpected argument `{argument}`\n\n{USAGE}"));
    }
    let output = match args.command.as_str() {
        "check" => return import::check(),
        "init" => return init::init(args.get("package"), args.get("contracts")),
        "watch" => return import::watch(),
        "show" => {
            let query = args
                .positional
                .first()
                .ok_or("usage: rsfx show <specifier|file|name>")?;
            return import::show(query);
        }
        "rust" => {
            let export = match (args.get("from"), args.get("doc")) {
                (Some(module), None) => {
                    let mut dump = vec!["dump".to_string(), module.to_string()];
                    dump.extend(
                        args.get("names")
                            .into_iter()
                            .flat_map(|names| names.split(',').map(str::to_string)),
                    );
                    node_codegen(&args, &dump, None)?
                }
                (None, Some(path)) => read(path)?,
                _ => return Err(USAGE.into()),
            };
            generate_rust(&export)?
        }
        "ts" => {
            let export = match (args.get("example"), args.get("doc")) {
                (Some(example), None) => run_example(example, args.get("package"))?,
                (None, Some(path)) => read(path)?,
                _ => return Err(USAGE.into()),
            };
            node_codegen(&args, &["ts".to_string()], Some(&export))?
        }
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        other => return Err(format!("unknown command `{other}`\n\n{USAGE}")),
    };
    match args.get("out") {
        Some(path) => {
            std::fs::write(path, output).map_err(|error| format!("cannot write {path}: {error}"))
        }
        None => {
            print!("{output}");
            Ok(())
        }
    }
}

fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("cannot read {path}: {error}"))
}

/// Rust source for an export: `{ names, representations, references }`.
fn generate_rust(export: &str) -> Result<String, String> {
    let json: serde_json::Value = serde_json::from_str(export)
        .map_err(|error| format!("the document is not JSON: {error}"))?;
    let names: Vec<String> = serde_json::from_value(json["names"].clone())
        .map_err(|_| "the document has no `names` list".to_string())?;
    let document: MultiDocument = serde_json::from_value(json)
        .map_err(|error| format!("the document is not an Effect MultiDocument: {error}"))?;
    rsfx::codegen::generate(&document, &names).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(|error| format!("  {error}")).collect();
        format!(
            "cannot generate Rust for every schema:\n{}",
            lines.join("\n")
        )
    })
}

fn run_example(example: &str, package: Option<&str>) -> Result<String, String> {
    let mut command = Command::new("cargo");
    command.args(["run", "--quiet", "--example", example]);
    if let Some(package) = package {
        command.args(["--package", package]);
    }
    let output = command
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    if !output.status.success() {
        return Err(format!("`cargo run --example {example}` failed"));
    }
    String::from_utf8(output.stdout).map_err(|_| "the example printed non-UTF-8 output".into())
}

fn node_codegen(args: &Args, arguments: &[String], stdin: Option<&str>) -> Result<String, String> {
    let cli = match args.get("codegen") {
        Some(path) => PathBuf::from(path),
        None => find_codegen()?,
    };
    let mut child = Command::new("node")
        .arg(&cli)
        .args(arguments)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| format!("cannot run node: {error}"))?;
    if let Some(input) = stdin {
        use std::io::Write;
        child
            .stdin
            .take()
            .expect("piped")
            .write_all(input.as_bytes())
            .map_err(|error| error.to_string())?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "`{} {}` failed",
            cli.display(),
            arguments.join(" ")
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| "@rsfx/codegen printed non-UTF-8 output".into())
}

/// `@rsfx/codegen`'s CLI, looked up from the current directory upward.
fn find_codegen() -> Result<PathBuf, String> {
    let start = std::env::current_dir().map_err(|error| error.to_string())?;
    let candidates = [
        Path::new("node_modules/@rsfx/codegen/src/cli.ts"),
        Path::new("packages/codegen/src/cli.ts"),
    ];
    for directory in start.ancestors() {
        for candidate in candidates {
            let path = directory.join(candidate);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    Err("cannot find @rsfx/codegen; install it or pass `--codegen <path to cli.ts>`".into())
}
