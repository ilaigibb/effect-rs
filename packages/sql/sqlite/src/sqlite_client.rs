//! `SqliteClient`: an [`SqlClient`] on SQLite, opened as `@effect/sql-sqlite-node` opens one.

use std::path::PathBuf;
use std::time::Duration;

use rsfx::sql::{SqlClient, SqlError};
use sqlx::Sqlite;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

pub type SqliteClient = SqlClient<Sqlite>;

/// Effect's `SqliteClientConfig`, for the options sqlx doesn't already default the same way.
#[derive(Debug, Clone, Default)]
pub struct SqliteClientConfig {
    /// The database file, or `:memory:`. Created when missing unless `readonly`.
    pub filename: PathBuf,
    pub readonly: bool,
    /// Keeps SQLite's own journal mode instead of switching to WAL.
    pub disable_wal: bool,
    /// How long a statement waits on a locked database. Defaults to five seconds.
    pub busy_timeout: Option<Duration>,
}

/// Opens a pool on `config.filename` with Effect's defaults: one connection, WAL unless disabled,
/// a five second busy timeout, and `BEGIN IMMEDIATE` transactions on a writable database.
pub async fn make(config: SqliteClientConfig) -> Result<SqliteClient, SqlError> {
    let mut options = SqliteConnectOptions::new()
        .filename(&config.filename)
        .read_only(config.readonly)
        .create_if_missing(!config.readonly)
        .busy_timeout(config.busy_timeout.unwrap_or(Duration::from_secs(5)));
    if !config.disable_wal && !config.readonly {
        options = options.journal_mode(SqliteJournalMode::Wal);
    }
    // One connection, as Effect's client: SQLite has one writer, and its busy wait is unfair, so
    // writers on a pool of several can starve past the busy timeout. Every connection to
    // `:memory:` is also a database of its own, so the client keeps the one for life.
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(options)
        .await
        .map_err(|error| SqlError::from_sqlx(error, "Failed to open database", "connect"))?;
    let client = SqlClient::new(pool);
    Ok(match config.readonly {
        true => client,
        false => client.begin_transaction("BEGIN IMMEDIATE"),
    })
}

/// A client on a pool the app opened itself. Open it with `max_connections(1)`, as [`make`] does:
/// writers on a pool of several can starve past the busy timeout. Its transactions start with
/// `BEGIN IMMEDIATE`, as Effect's do on a writable database, so a transaction that reads and then
/// writes cannot fail to upgrade its lock. On a read-only pool, follow with
/// `.begin_transaction("BEGIN")`.
pub fn from_pool(pool: SqlitePool) -> SqliteClient {
    SqlClient::new(pool).begin_transaction("BEGIN IMMEDIATE")
}
