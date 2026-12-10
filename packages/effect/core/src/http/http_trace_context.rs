//! Trace propagation as `effect/http/HttpTraceContext` does it: read W3C `traceparent`, then
//! single-header `b3`, then `x-b3-*`; write both `traceparent` and `b3`.
//!
//! The server runs each handler inside a child of the caller's span, and the client sends a
//! child of the [current](rsfx::tracer::current_span) span, so a call that crosses Rust and
//! TypeScript keeps one trace.

use http::{HeaderMap, HeaderValue};
use rsfx::tracer::Span;

/// Writes `span` as `b3` and `traceparent`.
pub fn to_headers(span: &Span, headers: &mut HeaderMap) {
    let flag = if span.sampled { "1" } else { "0" };
    let parent = span
        .parent_span_id
        .as_deref()
        .map(|id| format!("-{id}"))
        .unwrap_or_default();
    let b3 = format!("{}-{}-{flag}{parent}", span.trace_id, span.span_id);
    let traceparent = format!("00-{:0>32}-{}-0{flag}", span.trace_id, span.span_id);
    for (name, value) in [("b3", b3), ("traceparent", traceparent)] {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    }
}

/// The caller's span, if the headers carry one.
pub fn from_headers(headers: &HeaderMap) -> Option<Span> {
    w3c(headers)
        .or_else(|| b3(headers))
        .or_else(|| x_b3(headers))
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

fn external(trace_id: &str, span_id: &str, sampled: bool) -> Span {
    Span {
        trace_id: trace_id.to_owned(),
        span_id: span_id.to_owned(),
        sampled,
        parent_span_id: None,
    }
}

fn w3c(headers: &HeaderMap) -> Option<Span> {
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

fn b3(headers: &HeaderMap) -> Option<Span> {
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

fn x_b3(headers: &HeaderMap) -> Option<Span> {
    let trace_id = header(headers, "x-b3-traceid")?;
    let span_id = header(headers, "x-b3-spanid")?;
    if !is_hex(trace_id, &[16, 32]) || !is_hex(span_id, &[16]) {
        return None;
    }
    let sampled = header(headers, "x-b3-flags") == Some("1")
        || header(headers, "x-b3-sampled").is_none_or(|value| value == "1" || value == "true");
    Some(external(trace_id, span_id, sampled))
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
        let parsed = from_headers(&headers(&[(
            "traceparent",
            &format!("00-{trace}-{span}-01"),
        )]));
        assert_eq!(parsed, Some(external(trace, span, true)));
        let parsed = from_headers(&headers(&[("b3", &format!("{trace}-{span}-0"))]));
        assert_eq!(parsed, Some(external(trace, span, false)));
        let parsed = from_headers(&headers(&[("x-b3-traceid", trace), ("x-b3-spanid", span)]));
        assert_eq!(parsed, Some(external(trace, span, true)));
        let zero = "0".repeat(32);
        assert_eq!(
            from_headers(&headers(&[(
                "traceparent",
                &format!("00-{zero}-{span}-01")
            )])),
            None
        );
        assert_eq!(
            from_headers(&headers(&[(
                "traceparent",
                &format!("01-{trace}-{span}-01")
            )])),
            None
        );
    }

    #[test]
    fn writes_what_effect_writes() {
        let parent = external("dfbb6663bf0e9c9034e882a8f739a2f9", "2ba225d04bc62b2e", true);
        let child = parent.child();
        let mut map = HeaderMap::new();
        to_headers(&child, &mut map);
        assert_eq!(
            map["b3"],
            format!("{}-{}-1-{}", parent.trace_id, child.span_id, parent.span_id)
        );
        assert_eq!(
            map["traceparent"],
            format!("00-{}-{}-01", parent.trace_id, child.span_id)
        );
        assert_eq!(from_headers(&map).map(|s| s.span_id), Some(child.span_id));
    }
}
