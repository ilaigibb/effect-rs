//! Eval helper: generates one Rust module per schema so a failure stays with its schema.
//!
//! `cargo run -p rsfx-cli --example eval_codegen -- <input.json> <out-dir>` where the input is
//! `[{ "id": 0, "export": { names, representations, references } }, ...]`. Writes `s<id>.rs` with
//! the schema's type named `Root`, and prints `[{ "id", "errors" }]` for the schemas that failed.

use rsfx::schema::MultiDocument;
use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, out_dir] = args.as_slice() else { panic!("usage: eval_codegen <input.json> <out-dir>") };
    let items: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(input).expect("input")).expect("JSON");
    std::fs::create_dir_all(out_dir).expect("out dir");
    let mut failures = Vec::new();
    for item in items {
        let id = item["id"].as_u64().expect("id");
        let document: Result<MultiDocument, _> = serde_json::from_value(item["export"].clone());
        let result = match document {
            Ok(document) => rsfx::codegen::generate(&document, &["Root".to_string()])
                .map_err(|errors| errors.iter().map(ToString::to_string).collect::<Vec<_>>()),
            Err(error) => Err(vec![format!("not a MultiDocument: {error}")]),
        };
        match result {
            Ok(source) => std::fs::write(format!("{out_dir}/s{id}.rs"), source).expect("write"),
            Err(errors) => failures.push(json!({ "id": id, "errors": errors })),
        }
    }
    println!("{}", Value::Array(failures));
}
