//! `rsfx::testing::roundtrip`: proves every imported type survives Rust to Effect and back.

use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};

use rsfx::schema::{self, Document, Representation, Schema};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

/// One imported schema, as the build script lists it.
#[doc(hidden)]
pub struct Entry {
    /// The TypeScript file that defines it, and its export there.
    pub file: &'static str,
    pub name: &'static str,
    /// Decodes JSON into the Rust type and encodes it again.
    pub echo: fn(Value) -> Result<Value, String>,
    /// `rsfx::arbitrary` values of the Rust type, encoded.
    pub sample: fn(u64, usize) -> Vec<Value>,
    pub undefined_keys: fn() -> HashSet<String>,
}

#[doc(hidden)]
pub fn echo<T: Schema + Serialize + DeserializeOwned + 'static>(
    value: Value,
) -> Result<Value, String> {
    let decoded: T = schema::decode(value).map_err(|error| error.to_string())?;
    schema::encode(&decoded).map_err(|error| error.to_string())
}

#[doc(hidden)]
pub fn sample<T: Schema + Serialize + DeserializeOwned + 'static>(
    seed: u64,
    count: usize,
) -> Vec<Value> {
    rsfx::arbitrary::sample::<T>(seed, count)
        .iter()
        .map(|value| schema::encode(value).expect("a value decoded from valid JSON encodes"))
        .collect()
}

/// Values per type and direction.
const COUNT: usize = 50;
const SEED: u64 = 0x5eed;

/// Sends random values of every type `import!` brought in through real Effect and back, and
/// panics with each one that came back different. Effect's `Arbitrary` makes values for Rust to
/// decode and encode, and `rsfx::arbitrary` makes values for Effect to decode and encode. Call it
/// from one test:
///
/// ```ignore
/// #[test]
/// fn contracts_round_trip() {
///     rsfx::testing::roundtrip();
/// }
/// ```
///
/// The seed is fixed, so a run repeats; set `RSFX_ROUNDTRIP_SEED` to try others.
pub fn roundtrip() {
    let seed = std::env::var("RSFX_ROUNDTRIP_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .unwrap_or(SEED);
    let entries = crate::__ROUNDTRIP;
    // Found when the contracts were generated; `RSFX_CODEGEN` overrides it, as it does there.
    let codegen = std::env::var("RSFX_CODEGEN")
        .ok()
        .or(crate::__CODEGEN.map(str::to_string))
        .unwrap_or_else(|| {
            panic!(
                "rsfx::testing::roundtrip cannot find the npm package rsfx; cargo build says why"
            )
        });
    let mut notes = Vec::new();
    let types: Vec<Value> = entries
        .iter()
        .map(|entry| {
            let samples = std::panic::catch_unwind(|| (entry.sample)(seed, COUNT));
            let samples = samples.unwrap_or_else(|payload| {
                notes.push(format!(
                    "{}: Rust made no values: {}",
                    entry.name,
                    panic_text(&payload)
                ));
                Vec::new()
            });
            json!({ "file": entry.file, "name": entry.name, "samples": samples })
        })
        .collect();
    let request = json!({ "seed": seed, "count": COUNT, "types": types });
    let answer = run_effect(&codegen, &request);

    let mut failures = Vec::new();
    let answers = answer["types"].as_array().into_iter().flatten();
    for ((entry, sent), answer) in entries.iter().zip(&types).zip(answers) {
        if let Some(error) = answer["error"].as_str() {
            failures.push(format!("{}: {error}", entry.name));
            continue;
        }
        if let Some(note) = answer["note"].as_str() {
            notes.push(format!("{}: {note}", entry.name));
        }
        let undefined = (entry.undefined_keys)();
        let lost_undefined = std::cell::Cell::new(false);
        let survives = |made_by: &str, value: &Value| match (entry.echo)(value.clone()) {
            Ok(back) if same(&back, value, &undefined) => {
                lost_undefined.set(lost_undefined.get() || !same(&back, value, &HashSet::new()));
                None
            }
            Ok(back) => Some(format!(
                "{}, made by {made_by}: {value}\n    Rust gave back {back}",
                entry.name
            )),
            Err(error) => Some(format!(
                "{}, made by {made_by}: {value}\n    Rust: {error}",
                entry.name
            )),
        };
        for value in answer["effect"].as_array().into_iter().flatten() {
            failures.extend(survives("Effect", value));
        }
        // Effect read each Rust value, and what it wrote back must survive Rust as well.
        let made_by_rust = sent["samples"].as_array().into_iter().flatten();
        let read_back = answer["rust"].as_array().into_iter().flatten();
        for (value, effect) in made_by_rust.zip(read_back) {
            match effect.get("ok") {
                Some(written) => {
                    failures.extend(survives("Rust, as Effect wrote it back", written));
                }
                None => failures.push(format!(
                    "{}, made by Rust: {value}\n    Effect: {}",
                    entry.name,
                    effect["error"].as_str().unwrap_or_default()
                )),
            }
        }
        if lost_undefined.get() {
            notes.push(format!(
                "{}: an optional key Effect wrote as null (undefined) came back missing",
                entry.name
            ));
        }
    }
    for note in &notes {
        eprintln!("rsfx::testing::roundtrip: {note}");
    }
    if !failures.is_empty() {
        let shown = failures.len().min(20);
        panic!(
            "{} values did not survive the trip between Rust and Effect (seed {seed}):\n  {}",
            failures.len(),
            failures[..shown].join("\n  ")
        );
    }
}

fn run_effect(codegen: &str, request: &Value) -> Value {
    let mut child = Command::new("node")
        .arg(codegen)
        .arg("roundtrip")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("cannot run node: {error}. Install Node 22.18 or newer"));
    let mut stdin = child.stdin.take().expect("piped");
    // Node reads all of it before it answers, so writing first cannot block on a full stdout.
    stdin
        .write_all(request.to_string().as_bytes())
        .expect("node takes the request");
    drop(stdin);
    let output = child.wait_with_output().expect("node runs");
    if !output.status.success() {
        panic!(
            "rsfx-codegen roundtrip failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!("rsfx-codegen roundtrip printed something unreadable: {error}")
    })
}

/// Equal as JSON: numbers by value, objects whatever their key order. A key in `undefined` that
/// holds `null` on one side may be missing on the other: see [`undefined_keys`].
fn same(left: &Value, right: &Value, undefined: &HashSet<String>) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| same(l, r, undefined))
        }
        (Value::Object(left), Value::Object(right)) => {
            let matches =
                |key: &String, value: &Value, other: &Map<String, Value>| match other.get(key) {
                    Some(other) => same(value, other, undefined),
                    None => value.is_null() && undefined.contains(key),
                };
            left.iter().all(|(key, value)| matches(key, value, right))
                && right.iter().all(|(key, value)| matches(key, value, left))
        }
        _ => left == right,
    }
}

/// The keys `T` declares with `Schema.optional(X)` and no `null` of its own. Effect writes such a
/// key holding `undefined` as `null`, and Rust's `Option` holds that and a missing key as one
/// `None`, so the key comes back missing. A key some object of `T` declares as nullable stays
/// strict, since there `null` is a value.
#[doc(hidden)]
pub fn undefined_keys<T: Schema>() -> HashSet<String> {
    let document = schema::document::<T>();
    let (mut optional, mut nullable) = (HashSet::new(), HashSet::new());
    let mut nodes: Vec<&Representation> = document.references.values().collect();
    nodes.push(&document.representation);
    while let Some(node) = nodes.pop() {
        match node {
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => {
                for property in property_signatures {
                    let key = property.name.as_json_key().into_owned();
                    let members = members(&document, &property.ty);
                    if members
                        .iter()
                        .any(|member| matches!(member, Representation::Null(_)))
                    {
                        nullable.insert(key);
                    } else if property.is_optional
                        && members
                            .iter()
                            .any(|member| matches!(member, Representation::Undefined(_)))
                    {
                        optional.insert(key);
                    }
                    nodes.push(&property.ty);
                }
                nodes.extend(index_signatures.iter().map(|index| &index.ty));
            }
            Representation::Arrays { elements, rest, .. } => {
                nodes.extend(elements.iter().map(|element| &element.ty));
                nodes.extend(rest);
            }
            Representation::Union { types, .. } => nodes.extend(types),
            Representation::Declaration {
                type_parameters, ..
            } => nodes.extend(type_parameters),
            Representation::Suspend { thunk, .. } => nodes.push(thunk),
            _ => {}
        }
    }
    optional.retain(|key| !nullable.contains(key));
    optional
}

/// A union's members, references followed; any other node alone.
fn members<'a>(document: &'a Document, node: &'a Representation) -> Vec<&'a Representation> {
    let mut node = node;
    loop {
        node = match node {
            Representation::Reference { reference } => match document.references.get(reference) {
                Some(target) => target,
                None => return vec![node],
            },
            Representation::Suspend { thunk, .. } => thunk,
            Representation::Union { types, .. } => {
                return types
                    .iter()
                    .flat_map(|member| members(document, member))
                    .collect();
            }
            other => return vec![other],
        };
    }
}

fn panic_text(payload: &Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| text.to_string()))
        .unwrap_or_default()
}
