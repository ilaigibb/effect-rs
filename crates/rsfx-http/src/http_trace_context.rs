//! Trace propagation as `effect/http/HttpTraceContext` does it: read W3C `traceparent`, then
//! single-header `b3`, then `x-b3-*`; write both `traceparent` and `b3`.
//!
//! The server runs each handler inside the caller's span ([`scope`]), and the client sends a
//! child of the [`current`] span, so a call that crosses Rust and TypeScript keeps one trace.

use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use http::{HeaderMap, HeaderValue};

/// A span as it crosses the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanContext {
    /// 32 lowercase hex characters (16 for some b3 senders).
    pub trace_id: String,
    /// 16 lowercase hex characters.
    pub span_id: String,
    pub sampled: bool,
    /// The parent's span id, sent in `b3` as Effect does.
    pub parent_span_id: Option<String>,
}

tokio::task_local! {
    static CURRENT: SpanContext;
}

/// The span the current task runs in, if any.
pub fn current() -> Option<SpanContext> {
    CURRENT.try_with(Clone::clone).ok()
}

/// Runs `future` inside `span`.
pub fn scope<F: Future>(span: SpanContext, future: F) -> impl Future<Output = F::Output> {
    CURRENT.scope(span, future)
}

impl SpanContext {
    /// A new span: a child of `parent`, or the root of a new trace.
    pub fn child_of(parent: Option<&SpanContext>) -> Self {
        match parent {
            Some(parent) => Self {
                trace_id: parent.trace_id.clone(),
                span_id: random_hex(1),
                sampled: parent.sampled,
                parent_span_id: Some(parent.span_id.clone()),
            },
            None => Self {
                trace_id: random_hex(2),
                span_id: random_hex(1),
                sampled: true,
                parent_span_id: None,
            },
        }
    }

    pub fn to_headers(&self, headers: &mut HeaderMap) {
        let flag = if self.sampled { "1" } else { "0" };
        let parent = self
            .parent_span_id
            .as_deref()
            .map(|id| format!("-{id}"))
            .unwrap_or_default();
        let b3 = format!("{}-{}-{flag}{parent}", self.trace_id, self.span_id);
        let traceparent = format!("00-{:0>32}-{}-0{flag}", self.trace_id, self.span_id);
        for (name, value) in [("b3", b3), ("traceparent", traceparent)] {
            if let Ok(value) = HeaderValue::from_str(&value) {
                headers.insert(name, value);
            }
        }
    }

    pub fn from_headers(headers: &HeaderMap) -> Option<Self> {
        w3c(headers)
            .or_else(|| b3(headers))
            .or_else(|| x_b3(headers))
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
}

fn is_hex(text: &str, lengths: &[usize]) -> bool {
    lengths.contains(&text.len()) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn external(trace_id: &str, span_id: &str, sampled: bool) -> SpanContext {
    SpanContext {
        trace_id: trace_id.to_owned(),
        span_id: span_id.to_owned(),
        sampled,
        parent_span_id: None,
    }
}

fn w3c(headers: &HeaderMap) -> Option<SpanContext> {
    let parts: Vec<&str> = header(headers, "traceparent")?.split('-').collect();
    let [version, trace_id, span_id, flags] = parts[..] else {
        return None;
    };
    let valid = version == "00"
        && is_hex(trace_id, &[32])
        && is_hex(span_id, &[16])
        && is_hex(flags, &[2])
        && trace_id.bytes().any(|b| b != b'0')
        && span_id.bytes().any(|b| b != b'0');
    let flags = u8::from_str_radix(flags, 16).ok()?;
    valid.then(|| external(trace_id, span_id, flags & 1 == 1))
}

fn b3(headers: &HeaderMap) -> Option<SpanContext> {
    let parts: Vec<&str> = headers.get("b3")?.to_str().ok()?.split('-').collect();
    let (trace_id, span_id) = (*parts.first()?, *parts.get(1)?);
    if !is_hex(trace_id, &[16, 32]) || !is_hex(span_id, &[16]) {
        return None;
    }
    let sampled = parts
        .get(2)
        .filter(|flag| !flag.is_empty())
        .is_none_or(|flag| *flag == "1" || *flag == "d");
    Some(external(trace_id, span_id, sampled))
}

fn x_b3(headers: &HeaderMap) -> Option<SpanContext> {
    let trace_id = header(headers, "x-b3-traceid")?;
    let span_id = header(headers, "x-b3-spanid")?;
    if !is_hex(trace_id, &[16, 32]) || !is_hex(span_id, &[16]) {
        return None;
    }
    let sampled = header(headers, "x-b3-flags") == Some("1")
        || header(headers, "x-b3-sampled").is_none_or(|value| value == "1" || value == "true");
    Some(external(trace_id, span_id, sampled))
}

fn random_hex(words: usize) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    (0..words)
        .map(|_| {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| {
                (
                    http::HeaderName::from_static(k),
                    HeaderValue::from_str(v).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn reads_what_effect_reads() {
        let trace = "dfbb6663bf0e9c9034e882a8f739a2f9";
        let span = "2ba225d04bc62b2e";
        let parsed = SpanContext::from_headers(&headers(&[(
            "traceparent",
            &format!("00-{trace}-{span}-01"),
        )]));
        assert_eq!(parsed, Some(external(trace, span, true)));
        let parsed = SpanContext::from_headers(&headers(&[("b3", &format!("{trace}-{span}-0"))]));
        assert_eq!(parsed, Some(external(trace, span, false)));
        let parsed =
            SpanContext::from_headers(&headers(&[("x-b3-traceid", trace), ("x-b3-spanid", span)]));
        assert_eq!(parsed, Some(external(trace, span, true)));
        let zero = "0".repeat(32);
        assert_eq!(
            SpanContext::from_headers(&headers(&[(
                "traceparent",
                &format!("00-{zero}-{span}-01")
            )])),
            None
        );
        assert_eq!(
            SpanContext::from_headers(&headers(&[(
                "traceparent",
                &format!("01-{trace}-{span}-01")
            )])),
            None
        );
    }

    #[test]
    fn writes_what_effect_writes() {
        let parent = external("dfbb6663bf0e9c9034e882a8f739a2f9", "2ba225d04bc62b2e", true);
        let child = SpanContext::child_of(Some(&parent));
        let mut map = HeaderMap::new();
        child.to_headers(&mut map);
        assert_eq!(
            map["b3"],
            format!("{}-{}-1-{}", parent.trace_id, child.span_id, parent.span_id)
        );
        assert_eq!(
            map["traceparent"],
            format!("00-{}-{}-01", parent.trace_id, child.span_id)
        );
        assert_eq!(
            SpanContext::from_headers(&map).map(|s| s.span_id),
            Some(child.span_id)
        );
    }
}
