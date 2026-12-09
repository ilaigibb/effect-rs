//! rsfx counterpart of `effect/sql`, on sqlx. sqlx stays the engine; rsfx adds what Effect's
//! `SqlClient` gives a TypeScript service:
//!
//! - every statement is a span in the trace of the call that ran it ([`SqlClient`]),
//! - a transaction interrupted part way has rolled back before the interrupt completes
//!   ([`SqlClient::with_transaction`]),
//! - errors classified as Effect classifies them ([`SqlError`]),
//! - rows decoded through a contract's schema ([`sql_schema`]),
//! - migrations run and recorded as Effect's `Migrator` does ([`migrator`]).
//!
//! Each database is its own crate, as in Effect: `rsfx-sql-sqlite` for SQLite.

pub mod migrator;
mod sql_client;
mod sql_error;
pub mod sql_schema;
mod statement;

pub use sql_client::{SqlClient, Transaction};
pub use sql_error::{ReasonKind, SqlError, SqlErrorReason, classify_sqlite_error};
pub use statement::Dialect;
