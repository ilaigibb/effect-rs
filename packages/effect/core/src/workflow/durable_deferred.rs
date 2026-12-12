//! Effect's `DurableDeferred`: a named point a workflow waits at until something completes it.

use std::fmt;
use std::marker::PhantomData;

use crate::Never;

/// A value a workflow awaits with [`WorkflowInstance::await_deferred`], suspending until
/// [`WorkflowEngine::deferred_done`] stores its exit. The first exit stored wins.
///
/// [`WorkflowInstance::await_deferred`]: crate::workflow::WorkflowInstance::await_deferred
/// [`WorkflowEngine::deferred_done`]: crate::workflow::WorkflowEngine::deferred_done
pub struct DurableDeferred<A, E = Never> {
    pub(crate) name: String,
    types: PhantomData<fn() -> (A, E)>,
}

impl<A, E> DurableDeferred<A, E> {
    /// `DurableDeferred.make(name)`. The name must be unique within the workflow.
    pub fn make(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            types: PhantomData,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl<A, E> Clone for DurableDeferred<A, E> {
    fn clone(&self) -> Self {
        Self::make(self.name.clone())
    }
}

impl<A, E> fmt::Debug for DurableDeferred<A, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DurableDeferred").field(&self.name).finish()
    }
}
