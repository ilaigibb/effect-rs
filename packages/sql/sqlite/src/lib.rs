//! rsfx counterpart of `@effect/sql-sqlite-node`: [`rsfx::sql`] on sqlx's SQLite driver, opened
//! with Effect's defaults.

pub mod sqlite_client;
pub mod sqlite_migrator;

pub use sqlite_client::{SqliteClient, SqliteClientConfig};
