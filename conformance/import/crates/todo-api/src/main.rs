//! Imports the same types through the package's barrel and a relative path, and hands them to
//! `todo-store`, which imported them from their own files: they must be the same Rust types.
//!
//! Run as a filter: each stdin line is `{"type": "Todo", "value": <encoded>}`; each stdout line is
//! `{"ok": <decoded and encoded again>}` or `{"error": "..."}`.

#[macro_use]
extern crate rsfx;

use std::io::BufRead;

use rsfx::schema;
use serde_json::{Value, json};

import!({ Todo, TodoId, TodoEvent, TodoNotFound, TodoLimits, TODO_TITLE_MAX } from "@acme/contracts");
import!({ TodoPriority as Priority } from "../../contracts/src/todos.ts");

fn round_trip<T: schema::Schema + serde::Serialize + serde::de::DeserializeOwned + 'static>(
    value: Value,
) -> Result<Value, String> {
    let decoded: T = schema::decode(value).map_err(|error| error.to_string())?;
    schema::encode(&decoded).map_err(|error| error.to_string())
}

fn main() {
    // Same types across crates: a barrel `Todo` goes into a store that imported `todos`'s `Todo`.
    let mut store = todo_store::Store::default();
    let id: TodoId = schema::decode(json!("0f8fad5b-d9cb-469f-a165-70867728950e")).unwrap();
    store.insert(Todo {
        id: id.clone(),
        title: "Ship rsfx".into(),
        completed: false,
        priority: Priority::High,
        assignee: None,
        notes: None,
        due_at: None,
        tags: Vec::new(),
    });
    assert_eq!(store.get(&id).unwrap().title, "Ship rsfx");
    let _: Result<&Todo, TodoNotFound> = store.get(&id);
    assert_eq!(TodoLimits.title_max, TODO_TITLE_MAX);
    assert_eq!(TodoLimits.priorities, ["low", "normal", "high"]);

    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        let value = request["value"].clone();
        let result = match request["type"].as_str().unwrap() {
            "Todo" => round_trip::<Todo>(value),
            "TodoId" => round_trip::<TodoId>(value),
            "TodoEvent" => round_trip::<TodoEvent>(value),
            "TodoNotFound" => round_trip::<TodoNotFound>(value),
            "TodoPriority" => round_trip::<Priority>(value),
            other => Err(format!("unknown type {other}")),
        };
        let answer = match result {
            Ok(value) => json!({ "ok": value }),
            Err(error) => json!({ "error": error }),
        };
        println!("{answer}");
    }
}
