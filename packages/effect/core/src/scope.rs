use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::fiber::uninterruptible;

type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A place to register async cleanup, closed once by its owner, as Effect's `Scope`.
///
/// Finalizers run last first. Unlike [`ensuring`](crate::ensuring), a scope is closed by whoever
/// owns it: the RPC server closes a request's scope after it has sent the request's `Exit`,
/// exactly as Effect does.
#[derive(Clone)]
pub struct Scope {
    finalizers: Arc<Mutex<Option<Vec<BoxFuture>>>>,
}

impl Default for Scope {
    fn default() -> Self {
        Self::new()
    }
}

impl Scope {
    pub fn new() -> Self {
        Self {
            finalizers: Arc::new(Mutex::new(Some(Vec::new()))),
        }
    }

    /// Registers a finalizer. On a closed scope it starts at once on the runtime, since the
    /// owner will not close it again.
    pub fn add_finalizer(&self, finalizer: impl Future<Output = ()> + Send + 'static) {
        let finalizer: BoxFuture = Box::pin(finalizer);
        let rejected = match self.finalizers.lock().unwrap().as_mut() {
            Some(finalizers) => {
                finalizers.push(finalizer);
                None
            }
            None => Some(finalizer),
        };
        if let Some(finalizer) = rejected {
            crate::tracer::spawn(&tokio::runtime::Handle::current(), finalizer);
        }
    }

    /// Runs every finalizer, last first, without interruption. Closing twice does nothing.
    pub async fn close(&self) {
        let Some(finalizers) = self.finalizers.lock().unwrap().take() else {
            return;
        };
        uninterruptible(async move {
            for finalizer in finalizers.into_iter().rev() {
                if let Err(payload) = futures_catch_unwind(finalizer).await {
                    tracing::error!(defect = %crate::Defect::from_panic(payload), "scope finalizer panicked");
                }
            }
        })
        .await;
    }

    pub fn is_closed(&self) -> bool {
        self.finalizers.lock().unwrap().is_none()
    }
}

/// Runs `work` with a new scope, closed however `work` ends, as `Effect.scoped`.
pub async fn scoped<F: Future>(work: impl FnOnce(Scope) -> F) -> F::Output {
    let scope = Scope::new();
    let closing = scope.clone();
    crate::ensuring(work(scope), async move { closing.close().await }).await
}

async fn futures_catch_unwind(mut future: BoxFuture) -> std::thread::Result<()> {
    std::future::poll_fn(move |cx| {
        match std::panic::catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(poll) => poll.map(Ok),
            Err(payload) => std::task::Poll::Ready(Err(payload)),
        }
    })
    .await
}
