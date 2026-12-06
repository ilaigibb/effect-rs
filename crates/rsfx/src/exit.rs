use serde::{Deserialize, Serialize};

use crate::Defect;

/// Effect's fiber id. Effect numbers fibers, so a Rust fiber is a number too.
pub type FiberId = u64;

/// One reason a computation failed, as `Cause.Reason` in Effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum Reason<E> {
    /// An expected, typed failure.
    Fail { error: E },
    /// An unexpected failure.
    Die { defect: Defect },
    /// The computation was interrupted, by `fiber_id` when known.
    Interrupt {
        #[serde(rename = "fiberId", default)]
        fiber_id: Option<FiberId>,
    },
}

/// Every reason a computation failed. Crosses the wire as the array of its reasons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cause<E> {
    pub reasons: Vec<Reason<E>>,
}

impl<E> Cause<E> {
    pub fn fail(error: E) -> Self {
        Self {
            reasons: vec![Reason::Fail { error }],
        }
    }

    pub fn die(defect: impl Into<Defect>) -> Self {
        Self {
            reasons: vec![Reason::Die {
                defect: defect.into(),
            }],
        }
    }

    pub fn interrupt(fiber_id: Option<FiberId>) -> Self {
        Self {
            reasons: vec![Reason::Interrupt { fiber_id }],
        }
    }

    pub fn has_fails(&self) -> bool {
        self.reasons
            .iter()
            .any(|reason| matches!(reason, Reason::Fail { .. }))
    }

    pub fn has_dies(&self) -> bool {
        self.reasons
            .iter()
            .any(|reason| matches!(reason, Reason::Die { .. }))
    }

    pub fn has_interrupts(&self) -> bool {
        self.reasons
            .iter()
            .any(|reason| matches!(reason, Reason::Interrupt { .. }))
    }

    /// True when the cause is only interruptions, as `Cause.hasInterruptsOnly`.
    pub fn is_interrupted_only(&self) -> bool {
        !self.reasons.is_empty()
            && self
                .reasons
                .iter()
                .all(|reason| matches!(reason, Reason::Interrupt { .. }))
    }

    pub fn map_error<F>(self, mut f: impl FnMut(E) -> F) -> Cause<F> {
        Cause {
            reasons: self
                .reasons
                .into_iter()
                .map(|reason| match reason {
                    Reason::Fail { error } => Reason::Fail { error: f(error) },
                    Reason::Die { defect } => Reason::Die { defect },
                    Reason::Interrupt { fiber_id } => Reason::Interrupt { fiber_id },
                })
                .collect(),
        }
    }

    /// Joins two causes, keeping every reason, as `Cause.combine`.
    pub fn combine(mut self, other: Cause<E>) -> Self {
        self.reasons.extend(other.reasons);
        self
    }

    /// The single most important reason, as `Cause.squash`: the first failure, else the first
    /// defect, else an interruption.
    pub fn squash(self) -> Reason<E> {
        let mut defect = None;
        let mut interrupt = None;
        for reason in self.reasons {
            match reason {
                Reason::Fail { .. } => return reason,
                Reason::Die { .. } if defect.is_none() => defect = Some(reason),
                Reason::Interrupt { .. } if interrupt.is_none() => interrupt = Some(reason),
                _ => {}
            }
        }
        defect
            .or(interrupt)
            .unwrap_or(Reason::Interrupt { fiber_id: None })
    }
}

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
