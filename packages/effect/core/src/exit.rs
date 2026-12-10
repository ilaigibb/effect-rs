use serde::{Deserialize, Serialize};

use crate::{Cause, Defect, FiberId};

/// The outcome of a computation, as Effect's `Exit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

    pub fn die(defect: impl Into<Defect>) -> Self {
        Self::Failure {
            cause: Cause::die(defect),
        }
    }

    pub fn interrupt(fiber_id: Option<FiberId>) -> Self {
        Self::Failure {
            cause: Cause::interrupt(fiber_id),
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success { .. })
    }

    pub fn into_result(self) -> Result<A, Cause<E>> {
        match self {
            Self::Success { value } => Ok(value),
            Self::Failure { cause } => Err(cause),
        }
    }

    pub fn map<B>(self, f: impl FnOnce(A) -> B) -> Exit<B, E> {
        match self {
            Self::Success { value } => Exit::Success { value: f(value) },
            Self::Failure { cause } => Exit::Failure { cause },
        }
    }

    pub fn map_error<F>(self, f: impl FnMut(E) -> F) -> Exit<A, F> {
        match self {
            Self::Success { value } => Exit::Success { value },
            Self::Failure { cause } => Exit::Failure {
                cause: cause.map_error(f),
            },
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

/// A type with no values, for contracts that cannot fail: Effect's `Schema.Never`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Never {}

impl std::fmt::Display for Never {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {}
    }
}

impl std::error::Error for Never {}
