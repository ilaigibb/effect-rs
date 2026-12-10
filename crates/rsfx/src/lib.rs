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

#[doc(inline)]
pub use rsfx_core::*;
/// Imports TypeScript contracts: `use rsfx::import;`, then
/// `import!({ Todo } from "@acme/contracts/todos")`.
#[cfg(feature = "import")]
pub use rsfx_macros::import;

#[cfg(feature = "http")]
#[doc(inline)]
pub use rsfx_http as http;
#[cfg(feature = "http-api")]
#[doc(inline)]
pub use rsfx_http_api as http_api;
#[cfg(feature = "rpc")]
#[doc(inline)]
pub use rsfx_rpc as rpc;
#[cfg(feature = "socket")]
#[doc(inline)]
pub use rsfx_socket as socket;
#[cfg(feature = "sql")]
#[doc(inline)]
pub use rsfx_sql as sql;
#[cfg(feature = "sql-sqlite")]
#[doc(inline)]
pub use rsfx_sql_sqlite as sql_sqlite;

/// `effect/testing` for Rust: how a program behaves while a TypeScript test drives it, and
/// [`roundtrip`](testing::roundtrip) with the `roundtrip` feature.
pub mod testing {
    #[doc(inline)]
    pub use rsfx_core::testing::*;
    #[cfg(feature = "roundtrip")]
    pub use rsfx_ts::roundtrip;
}

/// What generated code names, so a crate that depends on `rsfx` alone compiles it.
#[doc(hidden)]
pub mod __private {
    #[cfg(feature = "import")]
    pub use rsfx_ts;
}
