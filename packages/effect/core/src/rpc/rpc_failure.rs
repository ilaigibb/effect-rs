//! How an RPC handler fails: with the RPC's typed error, or with a defect.

use crate::Defect;

/// Why a handler failed, as `Effect.fail` or `Effect.die`. `?` on the RPC's error gives `Fail`;
/// return `Err(error.into())` for one built in place.
///
/// `Die` is how a handler reports a failure its RPC has no typed error for without panicking,
/// which matters where `panic = "abort"` would end the whole server. The caller's Effect gets a
/// defect, not one of the RPC's errors.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure<E> {
    /// The RPC's typed error.
    Fail(E),
    /// An unexpected failure, as `Effect.die`.
    Die(Defect),
}

impl<E> Failure<E> {
    /// A defect, as `Effect.die(defect)`.
    pub fn die(defect: impl Into<Defect>) -> Self {
        Self::Die(defect.into())
    }

    /// The same failure with its typed error converted, such as into a union that holds it.
    /// A `Die` stays a `Die`.
    pub fn widen<F: From<E>>(self) -> Failure<F> {
        match self {
            Self::Fail(error) => Failure::Fail(error.into()),
            Self::Die(defect) => Failure::Die(defect),
        }
    }
}

/// `?` on the RPC's own error gives `Fail`.
impl<E> From<E> for Failure<E> {
    fn from(error: E) -> Self {
        Self::Fail(error)
    }
}
