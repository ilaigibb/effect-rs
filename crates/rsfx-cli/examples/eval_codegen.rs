//! Eval helper: generates one Rust module per unit (a TypeScript module, or one schema of it).
//!
//! `cargo run -p rsfx-cli --example eval_codegen -- <input.json> <out-dir>` where the input is
//! `[{ "unit": "m0", "export": { names, representations, references } }, ...]`. Writes `<unit>.rs`
//! with each root named by `names`, and prints `[{ "unit", "errors" }]` for the units that failed.

use rsfx::schema::MultiDocument;
use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, out_dir] = args.as_slice() else { panic!("usage: eval_codegen <input.json> <out-dir>") };
    let items: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(input).expect("input")).expect("JSON");
    std::fs::create_dir_all(out_dir).expect("out dir");
    let mut failures = Vec::new();
    for item in items {
        let unit = item["unit"].as_str().expect("unit");
        let names: Vec<String> = serde_json::from_value(item["export"]["names"].clone()).expect("names");
        let document: Result<MultiDocument, _> = serde_json::from_value(item["export"].clone());
        let result = match document {
            Ok(document) => rsfx::codegen::generate(&document, &names)
                .map_err(|errors| errors.iter().map(ToString::to_string).collect::<Vec<_>>()),
            Err(error) => Err(vec![format!("not a MultiDocument: {error}")]),
        };
        match result {
            Ok(source) => std::fs::write(format!("{out_dir}/{unit}.rs"), source).expect("write"),
            Err(errors) => failures.push(json!({ "unit": unit, "errors": errors })),
        }
    }
    println!("{}", Value::Array(failures));
}
