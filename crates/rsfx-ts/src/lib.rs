//! The Rust copy of the TypeScript contracts a workspace imports. Every crate of the workspace
//! shares this one crate, so a `Todo` imported anywhere is the same Rust type.
//!
//! ```toml
//! # Cargo.toml of each crate that imports
//! [dependencies]
//! rsfx = "0.1"
//! rsfx-ts = "0.1"
//! ```
//!
//! ```ignore
//! use rsfx::import;
//!
//! import!({ Todo, TodoId } from "@acme/contracts/todos");
//! ```
//!
//! The package is found the way Node finds it from the importing crate: linked in a `node_modules`
//! folder above it, or a package of its JavaScript workspace. Nothing lists the packages: the build
//! script reads every `import!` in the cargo workspace.
//!
//! The build script runs Node only when a TypeScript file it read changed, and writes one readable
//! Rust file per TypeScript file under `target/rsfx/`, e.g. `target/rsfx/@acme/contracts/src/todos.rs`.
//! `rsfx show Todo` prints it; `rsfx check` checks every import without rustc.

include!(concat!(env!("OUT_DIR"), "/rsfx_ts.rs"));

#[doc(hidden)]
pub use rsfx::__import_request;
