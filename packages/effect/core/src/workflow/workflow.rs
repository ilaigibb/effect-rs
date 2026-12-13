//! Effect's `Workflow`: the contract, its execution ids and its result.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::schema::SchemaError;
use crate::{Cause, Exit, Never};

/// One workflow, implemented by its payload type, as `Workflow.make` in Effect. `import!` of a
/// `Workflow.make` writes it.
///
/// Effect's `idempotencyKey` is a function, so it cannot cross: a Rust implementation passes its
/// own to [`WorkflowEngine::register`](crate::workflow::WorkflowEngine::register), and must give
/// the key the TypeScript one gives, or a TypeScript caller computing an execution id gets another.
pub trait Workflow: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The workflow's name, Effect's `_tag`.
    const TAG: &'static str;
    type Success: Serialize + DeserializeOwned + Send + 'static;
    type Error: Serialize + DeserializeOwned + Send + 'static;
    /// The workflow's annotations whose values are JSON: each key with its value as JSON text, as
    /// `Workflow.annotate` sets them. [`SUSPEND_ON_FAILURE`] is the one the engine reads.
    const ANNOTATIONS: &'static [(&'static str, &'static str)] = &[];

    /// A success as it is stored and crosses. Generated workflows check it against its schema.
    #[doc(hidden)]
    fn encode_success(value: &Self::Success) -> Result<serde_json::Value, SchemaError> {
        serde_json::to_value(value).map_err(|error| SchemaError::Serde(error.to_string()))
    }

    #[doc(hidden)]
    fn decode_success(json: serde_json::Value) -> Result<Self::Success, SchemaError> {
        serde_json::from_value(json).map_err(|error| SchemaError::Serde(error.to_string()))
    }

    #[doc(hidden)]
    fn encode_error(error: &Self::Error) -> Result<serde_json::Value, SchemaError> {
        serde_json::to_value(error).map_err(|error| SchemaError::Serde(error.to_string()))
    }

    #[doc(hidden)]
    fn decode_error(json: serde_json::Value) -> Result<Self::Error, SchemaError> {
        serde_json::from_value(json).map_err(|error| SchemaError::Serde(error.to_string()))
    }
}

/// `Workflow.SuspendOnFailure`: with `true`, a failure suspends the run instead of ending it, and
/// [`WorkflowEngine::resume`](crate::workflow::WorkflowEngine::resume) runs the failed step again.
pub const SUSPEND_ON_FAILURE: &str = "effect/workflow/Workflow/SuspendOnFailure";

/// `Workflow.CaptureDefects`. A Rust engine always stores a defect as the workflow's result, as
/// Effect does with its default of `true`.
pub const CAPTURE_DEFECTS: &str = "effect/workflow/Workflow/CaptureDefects";

/// `WorkflowAnnotations.SuspendOnCompensationFailure` from `@rsfx/effect`, an rsfx extension with
/// no Effect counterpart: with `true`, a compensation that dies leaves the run suspended as failed
/// instead of complete, and a resume or another interrupt runs every compensation again.
pub const SUSPEND_ON_COMPENSATION_FAILURE: &str = "rsfx/workflow/SuspendOnCompensationFailure";

pub(crate) fn annotation<W: Workflow>(key: &str) -> Option<serde_json::Value> {
    let (_, json) = W::ANNOTATIONS.iter().find(|(name, _)| *name == key)?;
    serde_json::from_str(json).ok()
}

/// The execution id of `W` for an idempotency key, as Effect's `Workflow.executionId` computes it,
/// so both languages name one execution the same.
pub fn execution_id<W: Workflow>(idempotency_key: &str) -> String {
    // JavaScript's `length` counts UTF-16 units.
    let length = W::TAG.encode_utf16().count();
    hash_digest(&format!("{length}:{}:{idempotency_key}", W::TAG))
}

/// Effect's workflow digest: the first 16 bytes of the text's SHA-256, as 32 hex characters.
pub fn hash_digest(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// How a run ended, as Effect's `Workflow.Result`: complete with its exit, or suspended until a
/// wake replays it. `failed` marks a suspension by [`SUSPEND_ON_FAILURE`], which only an explicit
/// [`resume`](crate::workflow::WorkflowEngine::resume) or interrupt replays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum WorkflowResult<A, E> {
    Complete {
        exit: Exit<A, E>,
    },
    Suspended {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<Cause<Never>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed: Option<bool>,
    },
}

impl<A, E> WorkflowResult<A, E> {
    pub fn is_complete(&self) -> bool {
        matches!(self, Self::Complete { .. })
    }

    pub(crate) fn is_failed(&self) -> bool {
        matches!(
            self,
            Self::Suspended {
                failed: Some(true),
                ..
            }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct EmailWorkflow;

    impl Workflow for EmailWorkflow {
        const TAG: &'static str = "EmailWorkflow";
        type Success = ();
        type Error = Never;
    }

    #[test]
    fn execution_ids_hash_the_tag_and_key_as_effect_does() {
        assert_eq!(
            execution_id::<EmailWorkflow>("123"),
            hash_digest("13:EmailWorkflow:123")
        );
        // SHA-256 of "abc", cut to 16 bytes.
        assert_eq!(hash_digest("abc"), "ba7816bf8f01cfea414140de5dae2223");
    }
}
