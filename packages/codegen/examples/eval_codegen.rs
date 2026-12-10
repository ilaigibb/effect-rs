//! Eval helper: generates one Rust module per unit (the schemas of one TypeScript module).
//!
//! `cargo run -p rsfx-build --example eval_codegen -- <input.json> <out-dir>` where the input is
//! `[{ "unit": "m0", "export": { names, representations, references } }, ...]`. A root that fails
//! to generate is left out, so the rest of its unit still shares one module. Writes `<unit>.rs` and
//! prints `[{ "unit", "failed": [{ "index", "errors" }] }]` for units with failed roots.

use rsfx::schema::MultiDocument;
use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, out_dir] = args.as_slice() else {
        panic!("usage: eval_codegen <input.json> <out-dir>")
    };
    let items: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(input).expect("input")).expect("JSON");
    std::fs::create_dir_all(out_dir).expect("out dir");
    let mut report = Vec::new();
    for item in items {
        let unit = item["unit"].as_str().expect("unit");
        let names: Vec<String> =
            serde_json::from_value(item["export"]["names"].clone()).expect("names");
        let document: MultiDocument = match serde_json::from_value(item["export"].clone()) {
            Ok(document) => document,
            Err(error) => {
                let failed: Vec<Value> = (0..names.len())
                    .map(|index| json!({ "index": index, "errors": [format!("not a MultiDocument: {error}")] }))
                    .collect();
                report.push(json!({ "unit": unit, "failed": failed }));
                continue;
            }
        };
        let mut failed = Vec::new();
        let mut keep = Vec::new();
        if rsfx::codegen::generate(&document, &names).is_err() {
            for (index, name) in names.iter().enumerate() {
                let single = MultiDocument {
                    representations: vec![document.representations[index].clone()],
                    references: document.references.clone(),
                };
                match rsfx::codegen::generate(&single, std::slice::from_ref(name)) {
                    Ok(_) => keep.push(index),
                    Err(errors) => {
                        let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                        failed.push(json!({ "index": index, "errors": errors }));
                    }
                }
            }
        } else {
            keep = (0..names.len()).collect();
        }
        if !keep.is_empty() {
            let kept = MultiDocument {
                representations: keep
                    .iter()
                    .map(|&index| document.representations[index].clone())
                    .collect(),
                references: document.references.clone(),
            };
            let kept_names: Vec<String> = keep.iter().map(|&index| names[index].clone()).collect();
            match rsfx::codegen::generate(&kept, &kept_names) {
                Ok(source) => {
                    // An unchanged file keeps its timestamp, so cargo does not rebuild it.
                    let path = format!("{out_dir}/{unit}.rs");
                    if std::fs::read_to_string(&path).ok().as_deref() != Some(source.as_str()) {
                        std::fs::write(path, source).expect("write");
                    }
                }
                Err(errors) => {
                    // Roots that generate alone but not together: report them all with the shared error.
                    let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
                    failed.extend(
                        keep.iter()
                            .map(|index| json!({ "index": index, "errors": errors })),
                    );
                }
            }
        }
        if !failed.is_empty() {
            report.push(json!({ "unit": unit, "failed": failed }));
        }
    }
    println!("{}", Value::Array(report));
}
