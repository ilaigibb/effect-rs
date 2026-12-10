//! @title Importing a contract into Rust
//!
//! `import!` names the package export as a TypeScript import would. The types it brings are plain
//! Rust, and they hold values to Effect's rules, not serde's.
use rsfx::rpc::RpcGroup;
use rsfx::{import, schema};
use serde_json::json;

import!({ Todo, TodoRpcs } from "@acme/contracts/todos");

// A group brings a module named after it, with one payload type per RPC.
use todo_rpcs::{AddTodo, GetTodo};

fn main() {
    // `Todo` is a struct with the schema's fields, in Rust's case. When the TypeScript `Todo`
    // changes, this literal stops compiling: the type checker is the drift check.
    let todo = Todo {
        id: "1".into(),
        title: "Ship it".into(),
        done: false,
    };

    // An RPC is its payload type.
    let _get = GetTodo {
        id: todo.id.clone(),
    };
    let _add = AddTodo {
        title: todo.title.clone(),
    };

    // `schema::decode` runs the contract's checks, so an empty title fails with the text
    // Effect would print.
    let error = schema::decode::<Todo>(json!({ "id": "2", "title": "", "done": false }))
        .expect_err("the title is too short");
    println!("{error}");

    // The group lists its RPCs by tag, as Effect's `RpcGroup` does.
    for rpc in TodoRpcs::RPCS {
        println!("{}", rpc.tag);
    }
}
