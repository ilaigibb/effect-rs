use serde::{Deserialize, Serialize};

use crate::{Defect, FiberId};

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

/// `Effect.failCause`: ends the caller as `cause` says, by its most important reason. A failure is
/// `Err`, a defect panics, and an interrupt interrupts the caller's fiber.
pub(crate) async fn fail_cause<A, E>(cause: Cause<E>) -> Result<A, E> {
    match cause.squash() {
        Reason::Fail { error } => Err(error),
        Reason::Die { defect } => crate::die(defect),
        Reason::Interrupt { fiber_id } => match crate::fiber::interrupt_as(fiber_id).await {},
    }
}
