//! Rust Effects (`rsfx`): the parts of Effect that Rust lacks, and a bridge that lets Rust and
//! TypeScript Effect call each other through one set of contracts.
//!
//! One crate, as `effect` is one package: the core sits at the root ([`Exit`], [`Cause`],
//! [`Scope`], [`schema`]), and each Effect subpath is a module behind a feature of the same name:
//! [`rpc`], `socket`, `http`, `http_api`, `sql` and `sql_sqlite`.
//!
//! ```ignore
//! use rsfx::import;
//!
//! import!({ TodoRpcs, Todo } from "@acme/contracts");
//! ```
//!
//! # Imported contracts
//!
//! This crate also holds the Rust copy of every TypeScript contract the workspace imports, so a
//! `Todo` imported in any crate is the same Rust type. The package is found the way Node finds it
//! from the importing crate: linked in a `node_modules` folder above it, or a package of its
//! JavaScript workspace. Nothing lists the packages: the build script reads every `import!` in the
//! cargo workspace.
//!
//! The build script runs Node only when a TypeScript file it read changed, and writes one readable
//! Rust file per TypeScript file under `target/rsfx/`, e.g. `target/rsfx/@acme/contracts/src/todos.rs`.
//! A problem is a compile error at the `import!` that caused it, so `cargo check` checks them all.

// Generated code names `::rsfx`, as a user's crate does.
extern crate self as rsfx;

#[doc(inline)]
pub use rsfx_core::*;
/// Imports TypeScript contracts: `use rsfx::import;`, then
/// `import!({ Todo } from "@acme/contracts/todos")`.
#[cfg(feature = "import")]
pub use rsfx_macros::import;

#[cfg(feature = "sql-sqlite")]
#[doc(inline)]
pub use rsfx_sql_sqlite as sql_sqlite;

/// `effect/testing` for Rust: how a program behaves while a TypeScript test drives it,
/// [`roundtrip`](testing::roundtrip) with the `roundtrip` feature, and
/// [`typescript`](testing::typescript) with the `typescript` feature.
pub mod testing {
    #[cfg(feature = "roundtrip")]
    pub use crate::roundtrip::roundtrip;
    #[cfg(feature = "typescript")]
    pub use crate::typescript::typescript;
    #[doc(inline)]
    pub use rsfx_core::testing::*;
}

#[cfg(feature = "import")]
include!(concat!(env!("OUT_DIR"), "/imports.rs"));

#[cfg(feature = "import")]
#[doc(hidden)]
pub use rsfx_macros::{__home_dependency, __import_request, __replan, __root_import};

// Public for the generated table, which names its helpers.
#[cfg(feature = "roundtrip")]
#[doc(hidden)]
pub mod roundtrip;

#[cfg(any(feature = "roundtrip", feature = "typescript"))]
mod node;
#[cfg(feature = "typescript")]
mod typescript;
