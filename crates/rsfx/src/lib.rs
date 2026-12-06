//! Rust Effects (`rsfx`): idiomatic Effect patterns for Rust built on Tokio.

extern crate self as rsfx;

#[cfg(feature = "codegen")]
pub mod codegen;
pub mod schema;

use std::fmt;

use serde::{Deserialize, Serialize};

/// A secret value that hides itself in `Debug` and `Display` output while still serializing cleanly
/// across wire boundaries (matching `effect/Schema`'s `Schema.Redacted`).
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Redacted<T>(T);

impl<T> Redacted<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn value(&self) -> &T {
        &self.0
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> fmt::Debug for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl<T> fmt::Display for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Flat failure reasons matching `effect@4`'s `Cause` model (`Fail`, `Die`, `Interrupt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum Reason<E> {
    Fail { error: E },
    Die { defect: String },
    Interrupt,
}

/// The full failure cause of a boundary operation (RPC, fiber join, or scope close).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cause<E> {
    pub reasons: Vec<Reason<E>>,
}

impl<E> Cause<E> {
    pub fn fail(error: E) -> Self {
        Self {
            reasons: vec![Reason::Fail { error }],
        }
    }

    pub fn die(defect: impl Into<String>) -> Self {
        Self {
            reasons: vec![Reason::Die {
                defect: defect.into(),
            }],
        }
    }

    pub fn interrupt() -> Self {
        Self {
            reasons: vec![Reason::Interrupt],
        }
    }

    pub fn is_interrupted(&self) -> bool {
        self.reasons
            .iter()
            .any(|reason| matches!(reason, Reason::Interrupt))
    }

    pub fn is_die(&self) -> bool {
        self.reasons
            .iter()
            .any(|reason| matches!(reason, Reason::Die { .. }))
    }
}

/// Outcome of an effectful boundary operation (`Success` or `Failure(Cause<E>)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum Exit<A, E> {
    Success { value: A },
    Failure { cause: Cause<E> },
}

impl<A, E> Exit<A, E> {
    pub fn succeed(value: A) -> Self {
        Self::Success { value }
    }

    pub fn fail(error: E) -> Self {
        Self::Failure {
            cause: Cause::fail(error),
        }
    }

    pub fn die(defect: impl Into<String>) -> Self {
        Self::Failure {
            cause: Cause::die(defect),
        }
    }

    pub fn interrupt() -> Self {
        Self::Failure {
            cause: Cause::interrupt(),
        }
    }
}

impl<A, E> From<Result<A, E>> for Exit<A, E> {
    fn from(result: Result<A, E>) -> Self {
        match result {
            Ok(value) => Self::succeed(value),
            Err(error) => Self::fail(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_hides_secret_in_debug_and_display() {
        let token = Redacted::new("super-secret-token".to_string());
        assert_eq!(format!("{token:?}"), "<redacted>");
        assert_eq!(format!("{token}"), "<redacted>");
        assert_eq!(token.value(), "super-secret-token");
    }

    #[test]
    fn exit_distinguishes_fail_die_and_interrupt() {
        let fail: Exit<(), &str> = Exit::fail("wrong_code");
        let die: Exit<(), &str> = Exit::die("invariant broken");
        let interrupted: Exit<(), &str> = Exit::interrupt();

        assert!(
            matches!(fail, Exit::Failure { cause } if !cause.is_die() && !cause.is_interrupted())
        );
        assert!(matches!(die, Exit::Failure { cause } if cause.is_die()));
        assert!(matches!(interrupted, Exit::Failure { cause } if cause.is_interrupted()));
    }
}
