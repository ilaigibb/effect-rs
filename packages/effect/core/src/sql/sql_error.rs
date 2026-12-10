//! `effect/sql/SqlError`: why a database operation failed, classified as Effect's drivers classify
//! it, so code that branches on the reason behaves the same in both languages.

use std::error::Error as StdError;
use std::fmt;

/// A failed database operation. What went wrong is its [`reason`](Self::reason).
#[derive(Debug)]
pub struct SqlError {
    pub reason: SqlErrorReason,
}

/// Effect's `SqlErrorReason`: one of its tagged reasons, with what the driver was doing.
#[derive(Debug)]
pub struct SqlErrorReason {
    pub kind: ReasonKind,
    /// What rsfx was doing, such as `Failed to execute statement`.
    pub message: Option<String>,
    /// The driver operation, such as `execute` or `connect`.
    pub operation: Option<String>,
    /// What the driver reported: the [`sqlx::Error`] for anything that came from sqlx.
    pub cause: Option<Box<dyn StdError + Send + Sync>>,
}

/// The `_tag` of Effect's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReasonKind {
    ConnectionError,
    AuthenticationError,
    AuthorizationError,
    SqlSyntaxError,
    UniqueViolation {
        /// The violated constraint, or `unknown`.
        constraint: String,
    },
    ConstraintError,
    DeadlockError,
    SerializationError,
    LockTimeoutError,
    StatementTimeoutError,
    UnknownError,
}

impl ReasonKind {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::ConnectionError => "ConnectionError",
            Self::AuthenticationError => "AuthenticationError",
            Self::AuthorizationError => "AuthorizationError",
            Self::SqlSyntaxError => "SqlSyntaxError",
            Self::UniqueViolation { .. } => "UniqueViolation",
            Self::ConstraintError => "ConstraintError",
            Self::DeadlockError => "DeadlockError",
            Self::SerializationError => "SerializationError",
            Self::LockTimeoutError => "LockTimeoutError",
            Self::StatementTimeoutError => "StatementTimeoutError",
            Self::UnknownError => "UnknownError",
        }
    }

    /// Whether trying again may succeed, as Effect's `isRetryable`.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::ConnectionError
                | Self::DeadlockError
                | Self::SerializationError
                | Self::LockTimeoutError
                | Self::StatementTimeoutError
        )
    }
}

impl SqlError {
    pub fn new(kind: ReasonKind, message: impl Into<String>, operation: impl Into<String>) -> Self {
        Self {
            reason: SqlErrorReason {
                kind,
                message: Some(message.into()),
                operation: Some(operation.into()),
                cause: None,
            },
        }
    }

    /// Classifies a sqlx error, naming what rsfx was doing when it happened.
    pub fn from_sqlx(error: sqlx::Error, message: &str, operation: &str) -> Self {
        let kind = classify(&error);
        Self {
            reason: SqlErrorReason {
                kind,
                message: Some(message.to_owned()),
                operation: Some(operation.to_owned()),
                cause: Some(Box::new(error)),
            },
        }
    }

    pub fn is_retryable(&self) -> bool {
        self.reason.kind.is_retryable()
    }

    /// The database's own error, when the database reported one.
    pub fn database_error(&self) -> Option<&dyn sqlx::error::DatabaseError> {
        self.reason
            .cause
            .as_deref()?
            .downcast_ref::<sqlx::Error>()?
            .as_database_error()
    }
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            self.reason
                .message
                .as_deref()
                .unwrap_or(self.reason.kind.tag()),
        )
    }
}

impl StdError for SqlError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.reason.cause.as_deref()?)
    }
}

impl From<sqlx::Error> for SqlError {
    fn from(error: sqlx::Error) -> Self {
        Self::from_sqlx(error, "Failed to execute statement", "execute")
    }
}

fn classify(error: &sqlx::Error) -> ReasonKind {
    use sqlx::error::ErrorKind;
    match error {
        sqlx::Error::Database(database) => {
            #[cfg(feature = "sql-sqlite")]
            if database
                .try_downcast_ref::<sqlx_sqlite::SqliteError>()
                .is_some()
            {
                let code = database.code().and_then(|code| code.parse().ok());
                return classify_sqlite_error(code, database.message());
            }
            match database.kind() {
                ErrorKind::UniqueViolation => ReasonKind::UniqueViolation {
                    constraint: constraint_name(database.constraint()),
                },
                ErrorKind::ForeignKeyViolation
                | ErrorKind::NotNullViolation
                | ErrorKind::CheckViolation => ReasonKind::ConstraintError,
                _ => ReasonKind::UnknownError,
            }
        }
        sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::WorkerCrashed => ReasonKind::ConnectionError,
        _ => ReasonKind::UnknownError,
    }
}

const SQLITE_CONSTRAINT_UNIQUE: i64 = 2067;

/// Effect's `classifySqliteError` for an extended result code and SQLite's message.
pub fn classify_sqlite_error(code: Option<i64>, message: &str) -> ReasonKind {
    let Some(code) = code else {
        return ReasonKind::UnknownError;
    };
    if code == SQLITE_CONSTRAINT_UNIQUE {
        const PREFIX: &str = "UNIQUE constraint failed:";
        let constraint = message
            .find(PREFIX)
            .map(|index| &message[index + PREFIX.len()..]);
        return ReasonKind::UniqueViolation {
            constraint: constraint_name(constraint),
        };
    }
    match code & 0xff {
        23 => ReasonKind::AuthenticationError,
        3 => ReasonKind::AuthorizationError,
        19 => ReasonKind::ConstraintError,
        5 | 6 => ReasonKind::LockTimeoutError,
        14 => ReasonKind::ConnectionError,
        _ => ReasonKind::UnknownError,
    }
}

fn constraint_name(name: Option<&str>) -> String {
    match name.map(str::trim) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => "unknown".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_codes_classify_as_effect_does() {
        assert_eq!(
            classify_sqlite_error(Some(2067), "UNIQUE constraint failed: users.email"),
            ReasonKind::UniqueViolation {
                constraint: "users.email".into()
            }
        );
        assert_eq!(
            classify_sqlite_error(Some(2067), "no prefix"),
            ReasonKind::UniqueViolation {
                constraint: "unknown".into()
            }
        );
        // Effect counts only SQLITE_CONSTRAINT_UNIQUE as unique, not the primary key's code.
        assert_eq!(
            classify_sqlite_error(Some(1555), ""),
            ReasonKind::ConstraintError
        );
        assert_eq!(
            classify_sqlite_error(Some(517), ""),
            ReasonKind::LockTimeoutError
        );
        assert_eq!(
            classify_sqlite_error(Some(1), "syntax error"),
            ReasonKind::UnknownError
        );
        assert_eq!(classify_sqlite_error(None, ""), ReasonKind::UnknownError);
    }
}
