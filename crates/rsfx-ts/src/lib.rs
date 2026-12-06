//! The Rust copy of the TypeScript contracts a workspace imports. Every crate of the workspace
//! shares this one crate, so a `Todo` imported anywhere is the same Rust type.
//!
//! `rsfx init --contracts packages/contracts` in a crate's folder sets it up. By hand:
//!
//! ```toml
//! # Cargo.toml of each crate that imports
//! [dependencies]
//! rsfx = "0.1"
//! rsfx-ts = "0.1"
//!
//! # .cargo/config.toml: the TypeScript package to generate, relative to this file's folder
//! [env]
//! RSFX_CONTRACTS = { value = "packages/contracts", relative = true }
//! ```
//!
//! plus `@rsfx/codegen` as a dev dependency of the JavaScript workspace, which loads the contracts.
//!
//! ```ignore
//! #[macro_use]
//! extern crate rsfx; // once, at the crate root; or write `rsfx::import!`
//!
//! import!({ Todo, TodoId } from "@acme/contracts/todos");
//! ```
//!
//! The build script runs Node only when a TypeScript file it read changed, and writes one readable
//! Rust file per TypeScript file under `target/rsfx/`, e.g. `target/rsfx/@acme/contracts/src/todos.rs`.
//! `rsfx show Todo` prints it; `rsfx check` checks every import without rustc.

include!(concat!(env!("OUT_DIR"), "/rsfx_ts.rs"));
