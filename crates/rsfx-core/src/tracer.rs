//! Spans as Effect's `Tracer` sees them when they cross a process boundary: ids shaped like its
//! native tracer makes them, and the span the current task runs in.

use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// A span's identity: Effect's `Tracer.Span` as far as the wire carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// 32 lowercase hex characters (16 for some b3 senders).
    pub trace_id: String,
    /// 16 lowercase hex characters.
    pub span_id: String,
    pub sampled: bool,
    /// The parent's span id, when the parent is known.
    pub parent_span_id: Option<String>,
}

impl Span {
    /// The first span of a new trace.
    pub fn root() -> Self {
        Self {
            trace_id: random_hex(32),
            span_id: random_hex(16),
            sampled: true,
            parent_span_id: None,
        }
    }

    /// A new span in the same trace, with this one as its parent.
    pub fn child(&self) -> Self {
        Self {
            trace_id: self.trace_id.clone(),
            span_id: random_hex(16),
            sampled: self.sampled,
            parent_span_id: Some(self.span_id.clone()),
        }
    }
}

tokio::task_local! {
    static CURRENT: Span;
}

/// The span the current task runs in, if any.
pub fn current_span() -> Option<Span> {
    CURRENT.try_with(Clone::clone).ok()
}

/// Runs `future` inside `span`.
pub fn with_span<F: Future>(span: Span, future: F) -> impl Future<Output = F::Output> {
    CURRENT.scope(span, future)
}

/// Spawns `future` on `runtime` in the caller's span, as an Effect fork inherits its parent's.
pub(crate) fn spawn<F>(
    runtime: &tokio::runtime::Handle,
    future: F,
) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match current_span() {
        Some(span) => runtime.spawn(with_span(span, future)),
        None => runtime.spawn(future),
    }
}

/// Random lowercase hex. Ids only need to be unlikely to collide, so std's hasher seeding is enough.
fn random_hex(len: usize) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut out = String::with_capacity(len);
    while out.len() < len {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        out.push_str(&format!("{:016x}", hasher.finish()));
    }
    out.truncate(len);
    out
}
