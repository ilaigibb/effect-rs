//! An HTTP/1.1 client on hyper with connection pooling, and the combinators of Effect's
//! `HttpClient` that wrap one: `mapRequest`, `filterStatus`, `followRedirects`, `timeout`,
//! `withRateLimiter` and `retryTransient`. Every request carries a child of the current trace
//! span, as Effect's client does.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::BytesMut;
use http::header::{
    AUTHORIZATION, CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LENGTH, CONTENT_LOCATION,
    CONTENT_TYPE, COOKIE, HOST, HeaderName, LOCATION, PROXY_AUTHORIZATION,
};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

use rsfx::persistence::RateLimiter;
use rsfx::schedule::{Schedule, Step};
use rsfx::tracer::{self, Span};

use crate::http::headers::parse_http_date;
use crate::http::http_client_response::{self, Requested};
use crate::http::{
    Body, BoxError, HttpClientError, HttpClientErrorReason, http_trace_context, url,
};
use crate::persistence::rate_limiter::now_millis;

#[cfg(not(feature = "tls"))]
type Connector = HttpConnector;
#[cfg(feature = "tls")]
type Connector = hyper_rustls::HttpsConnector<HttpConnector>;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Execute =
    Arc<dyn Fn(Request<Body>) -> BoxFuture<Result<Response<Body>, HttpClientError>> + Send + Sync>;

// ring builds fast but lacks post-quantum key exchange: install an aws-lc-rs default for it.
#[cfg(feature = "tls")]
#[allow(deprecated)]
fn tls_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::CryptoProvider::get_default()
        .map(|provider| (**provider).clone())
        .unwrap_or_else(rustls::crypto::ring::default_provider)
}

/// Connections as Node's (undici's) are made: a connect gives up after 10 seconds, and an idle
/// one sends TCP keepalives after 60, so a peer that vanished fails the request instead of
/// hanging it.
fn tcp_connector() -> HttpConnector {
    let mut connector = HttpConnector::new();
    connector.set_connect_timeout(Some(Duration::from_secs(10)));
    connector.set_keepalive(Some(Duration::from_secs(60)));
    // hyper-rustls takes `https://` itself; without it, refuse rather than send it in the clear.
    connector.enforce_http(!cfg!(feature = "tls"));
    connector
}

/// With the `tls` feature it also speaks `https://`, trusting the Mozilla roots. Clones share the
/// connection pool and the state of every combinator.
#[derive(Clone)]
pub struct HttpClient {
    execute: Execute,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient {
    pub fn new() -> Self {
        #[cfg(not(feature = "tls"))]
        let connector = tcp_connector();
        #[cfg(feature = "tls")]
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(tls_provider())
            .expect("the provider supports the default TLS versions")
            .https_or_http()
            .enable_http1()
            .wrap_connector(tcp_connector());
        Self::with_connector(connector)
    }

    /// A client whose `https://` trusts what `config` trusts, such as a private certificate
    /// authority.
    #[cfg(feature = "tls")]
    pub fn with_tls(config: std::sync::Arc<rustls::ClientConfig>) -> Self {
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(std::sync::Arc::unwrap_or_clone(config))
            .https_or_http()
            .enable_http1()
            .wrap_connector(tcp_connector());
        Self::with_connector(connector)
    }

    fn with_connector(connector: Connector) -> Self {
        let inner: Client<Connector, Body> = Client::builder(TokioExecutor::new()).build(connector);
        Self::make(move |mut request: Request<Body>| {
            let inner = inner.clone();
            async move {
                if let Err(problem) = url::check(request.uri()) {
                    return Err(BoxError::from(HttpClientError {
                        method: request.method().clone(),
                        url: request.uri().to_string(),
                        reason: HttpClientErrorReason::InvalidUrl(problem),
                    }));
                }
                let span = tracer::current_span().map_or_else(Span::root, |parent| parent.child());
                http_trace_context::to_headers(&span, request.headers_mut());
                let response = inner.request(request).await?;
                Ok(response.map(Body::from))
            }
        })
    }

    /// `HttpClient.make`: a client that answers with `execute`, such as a test's fake server. An
    /// error that is not an [`HttpClientError`] already becomes a `Transport` one.
    pub fn make<F, Fut>(execute: F) -> Self
    where
        F: Fn(Request<Body>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response<Body>, BoxError>> + Send + 'static,
    {
        Self {
            execute: Arc::new(move |request| {
                let requested = Requested {
                    method: request.method().clone(),
                    url: request.uri().clone(),
                };
                let response = execute(request);
                Box::pin(async move {
                    match response.await {
                        Ok(mut response) => {
                            // The innermost client names the request that was really sent.
                            if http_client_response::url(&response).is_none() {
                                response.extensions_mut().insert(requested);
                            }
                            Ok(response)
                        }
                        Err(error) => Err(match error.downcast::<HttpClientError>() {
                            Ok(error) => *error,
                            Err(cause) => HttpClientError {
                                method: requested.method,
                                url: requested.url.to_string(),
                                reason: HttpClientErrorReason::Transport(cause),
                            },
                        }),
                    }
                })
            }),
        }
    }

    pub fn execute(
        &self,
        request: Request<Body>,
    ) -> impl Future<Output = Result<Response<Body>, HttpClientError>> + Send + use<> {
        (self.execute)(request)
    }

    /// `HttpClient.mapRequest`: changes every request before it is sent, such as to set a
    /// `user-agent`.
    pub fn map_request(
        self,
        f: impl Fn(Request<Body>) -> Request<Body> + Send + Sync + 'static,
    ) -> Self {
        Self::make(move |request| {
            let response = self.execute(f(request));
            async move { Ok(response.await?) }
        })
    }

    /// `HttpClient.filterStatus`: fails with `StatusCode` unless `accepts` takes the status.
    pub fn filter_status(
        self,
        accepts: impl Fn(StatusCode) -> bool + Send + Sync + 'static,
    ) -> Self {
        let accepts = Arc::new(accepts);
        Self::make(move |request| {
            let response = self.execute(request);
            let accepts = accepts.clone();
            async move {
                let response = response.await?;
                Ok(http_client_response::filter_status(response, |status| {
                    accepts(status)
                })?)
            }
        })
    }

    /// `HttpClient.filterStatusOk`: fails with `StatusCode` unless the status is a 2xx.
    pub fn filter_status_ok(self) -> Self {
        self.filter_status(|status| status.is_success())
    }

    /// `HttpClient.followRedirects`: follows up to `max_redirects` redirects (Effect's default is
    /// 10), then answers with the last redirect itself. So does a `Location` that is not an `http`
    /// or `https` URL, and a 307 or 308 to a request whose body is a stream, which is gone.
    ///
    /// A redirect to another origin loses the request's `authorization`, `proxy-authorization`,
    /// `cookie`, `baggage` and `host` headers. A [`map_request`](Self::map_request) applied before
    /// this runs again for every redirect, so one that adds a secret belongs after it.
    /// So does one that adds a base URL, or the first redirect counts as one to another origin.
    pub fn follow_redirects(self, max_redirects: u32) -> Self {
        Self::make(move |request| {
            let client = self.clone();
            async move { Ok(follow_redirects(&client, max_redirects, request).await?) }
        })
    }

    /// `HttpClient.timeout`: fails a request with a `Transport` error, a [`TimeoutError`], when
    /// its response headers take longer than `duration`. Applied before `retry_transient`, each
    /// attempt has its own budget, and the timed out attempt is retried as a transport error.
    ///
    /// [`TimeoutError`]: crate::clock::TimeoutError
    pub fn timeout(self, duration: Duration) -> Self {
        Self::make(move |request| {
            let response = self.execute(request);
            async move { Ok(crate::clock::timeout(duration, response).await??) }
        })
    }

    /// Reads the whole body before it answers, so an answer that breaks off is a `Transport` error
    /// of the request, and so is one that sends nothing for `idle`, a [`TimeoutError`]. Applied
    /// before `retry_transient`, both are retried. In Effect this is a `tap` that reads
    /// `arrayBuffer`, which its response keeps.
    ///
    /// [`TimeoutError`]: crate::clock::TimeoutError
    pub fn read_body(self, idle: Duration) -> Self {
        Self::make(move |request| {
            let response = self.execute(request);
            async move {
                let (parts, mut body) = response.await?.into_parts();
                let mut read = BytesMut::new();
                loop {
                    let cause = match crate::clock::timeout(idle, body.chunk()).await {
                        Ok(Some(Ok(chunk))) => {
                            read.extend_from_slice(&chunk);
                            continue;
                        }
                        Ok(None) => return Ok(Response::from_parts(parts, Body::full(read))),
                        Ok(Some(Err(cause))) => cause,
                        Err(silent) => silent.into(),
                    };
                    return Err(http_client_response::cut_off(parts, cause).into());
                }
            }
        })
    }

    /// `HttpClient.retryTransient`: sends a request again after a transient response (408, 429,
    /// 500, 502, 503 or 504) or a [transient error](is_transient_error), waiting as `schedule`
    /// says and at least as long as a `Retry-After` header asks. A request whose body is a stream
    /// is sent once.
    pub fn retry_transient(self, options: RetryTransient) -> Self {
        let options = Arc::new(options);
        Self::make(move |request| {
            let client = self.clone();
            let options = options.clone();
            async move { Ok(retry_transient(&client, &options, request).await?) }
        })
    }

    /// `HttpClient.withRateLimiter`: takes a token from `limiter` before each request and waits
    /// while the window is full. Rate limit headers on a response (`x-ratelimit-limit`,
    /// `-remaining`, `-reset`, and the `ratelimit-` forms) set the limit and window, and a `429`
    /// waits for its `Retry-After` and goes again through the limiter.
    pub fn with_rate_limiter(self, options: WithRateLimiter) -> Self {
        let limiter = Arc::new(Limited {
            options,
            state: Mutex::new(None),
            budget: Mutex::new(Budget::default()),
        });
        Self::make(move |request| {
            let client = self.clone();
            let limiter = limiter.clone();
            async move { Ok(limiter.execute(&client, request).await?) }
        })
    }
}

/// The options of [`HttpClient::retry_transient`].
#[derive(Clone, Debug)]
pub struct RetryTransient {
    /// Retries at most this many times; `None` retries without end.
    pub times: Option<u32>,
    pub schedule: Schedule,
}

impl Default for RetryTransient {
    fn default() -> Self {
        Self {
            times: None,
            schedule: Schedule::forever(),
        }
    }
}

/// The options of [`HttpClient::with_rate_limiter`]. One token per request, by the fixed-window
/// algorithm.
#[derive(Clone, Debug)]
pub struct WithRateLimiter {
    pub limiter: RateLimiter,
    /// Requests with the same key share one limit.
    pub key: String,
    /// The limit until a response's headers give one.
    pub limit: u32,
    /// The window until a response's headers give one.
    pub window: Duration,
    /// Goes again after at most this many `429`s; `None` without end.
    pub times: Option<u32>,
}

/// `HttpClient.isTransientResponse`.
pub fn is_transient_response(status: StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
}

/// `HttpClient.isTransientError`: a transport error, or a transient status that `filter_status`
/// refused.
pub fn is_transient_error(error: &HttpClientError) -> bool {
    match &error.reason {
        HttpClientErrorReason::Transport(_) => true,
        HttpClientErrorReason::StatusCode(response) => is_transient_response(response.status()),
        _ => false,
    }
}

const BAGGAGE: HeaderName = HeaderName::from_static("baggage");

async fn follow_redirects(
    client: &HttpClient,
    max_redirects: u32,
    request: Request<Body>,
) -> Result<Response<Body>, HttpClientError> {
    let mut request = request;
    let mut redirects = 0;
    loop {
        let requested = request.uri().clone();
        let (sent, again) = replayable(request);
        let (method, headers) = (sent.method().clone(), sent.headers().clone());
        let response = client.execute(sent).await?;
        let status = response.status();
        if !status.is_redirection() || redirects >= max_redirects {
            return Ok(response);
        }
        // A client below that follows redirects too may have moved on, and lost the method, the body
        // and the secrets that `again` still has.
        let (from, answered) = match response.extensions().get::<Requested>() {
            Some(answered) => (&answered.url, &answered.method),
            None => (&requested, &method),
        };
        let location = response.headers().get(LOCATION);
        let to = location
            .filter(|location| !location.is_empty())
            .and_then(|to| {
                url::from_string(&String::from_utf8_lossy(to.as_bytes()), Some(from)).ok()
            });
        let Some(to) = to else {
            return Ok(response);
        };
        let next_is_get = match status.as_u16() {
            301 | 302 => answered == Method::POST,
            303 => answered != Method::HEAD,
            _ => false,
        };
        let becomes_get = method != Method::GET && (next_is_get || answered == Method::GET);
        let mut next = match again {
            _ if becomes_get => {
                let mut next = Request::new(Body::empty());
                *next.headers_mut() = headers;
                for name in [
                    CONTENT_TYPE,
                    CONTENT_LENGTH,
                    CONTENT_ENCODING,
                    CONTENT_LANGUAGE,
                    CONTENT_LOCATION,
                ] {
                    next.headers_mut().remove(name);
                }
                next
            }
            Some(again) => again,
            None => return Ok(response),
        };
        if !url::same_origin(from, &to) || !url::same_origin(&requested, &to) {
            // A `host` the caller set names the old server.
            for name in [AUTHORIZATION, PROXY_AUTHORIZATION, COOKIE, BAGGAGE, HOST] {
                next.headers_mut().remove(name);
            }
        }
        *next.uri_mut() = to;
        request = next;
        redirects += 1;
    }
}

/// A copy of `request` to send again, if its body can be replayed.
fn replayable(request: Request<Body>) -> (Request<Body>, Option<Request<Body>>) {
    let (parts, body) = request.into_parts();
    match body.try_clone() {
        Some(copy) => {
            let mut again = Request::new(copy);
            *again.method_mut() = parts.method.clone();
            *again.uri_mut() = parts.uri.clone();
            *again.version_mut() = parts.version;
            *again.headers_mut() = parts.headers.clone();
            (Request::from_parts(parts, body), Some(again))
        }
        None => (Request::from_parts(parts, body), None),
    }
}

/// One loop over both outcomes, as Effect's, so responses and errors share `times` and the schedule.
async fn retry_transient(
    client: &HttpClient,
    options: &RetryTransient,
    mut request: Request<Body>,
) -> Result<Response<Body>, HttpClientError> {
    let mut step = options.schedule.to_step();
    loop {
        let (sent, again) = replayable(request);
        let outcome = client.execute(sent).await;
        let headers = match &outcome {
            Ok(response) if is_transient_response(response.status()) => Some(response.headers()),
            Err(error) if is_transient_error(error) => error.response().map(Response::headers),
            _ => return outcome,
        };
        let Some(again) = again else { return outcome };
        let Some(delay) = next_delay(options, &mut step, headers) else {
            return outcome;
        };
        // Gives the connection back before the wait.
        drop(outcome);
        crate::clock::sleep(delay).await;
        request = again;
    }
}

fn next_delay(
    options: &RetryTransient,
    step: &mut Step,
    headers: Option<&HeaderMap>,
) -> Option<Duration> {
    let meta = step.next()?;
    if options.times.is_some_and(|times| meta.attempt > times) {
        return None;
    }
    let asked = headers.and_then(retry_after).unwrap_or_default();
    Some(meta.duration.max(asked))
}

struct Limited {
    options: WithRateLimiter,
    /// The limit and window the headers set, once a response gave them.
    state: Mutex<Option<(u32, Duration)>>,
    budget: Mutex<Budget>,
}

/// What the server said is left of its budget.
#[derive(Default)]
struct Budget {
    /// Tokens admitted.
    sent: u64,
    /// The `sent` count of the request whose remaining count was last applied.
    observed: u64,
    remaining: u64,
    /// Epoch milliseconds.
    reset_at: f64,
}

impl Limited {
    async fn execute(
        &self,
        client: &HttpClient,
        request: Request<Body>,
    ) -> Result<Response<Body>, HttpClientError> {
        let mut request = request;
        let mut retries = 0;
        loop {
            // Requests admitted after the observed one are not in its count. The check and the
            // admission share a lock, so two requests cannot take the last token.
            let admitted = {
                let mut budget = self.budget.lock().unwrap_or_else(|e| e.into_inner());
                let now = now_millis();
                let left = budget.remaining as i64 - (budget.sent - budget.observed) as i64;
                match budget.reset_at > now && left < 1 {
                    true => Err(millis(budget.reset_at - now)),
                    false => {
                        budget.sent += 1;
                        Ok(budget.sent)
                    }
                }
            };
            let sent = match admitted {
                Ok(sent) => sent,
                Err(wait) => {
                    crate::clock::sleep(wait).await;
                    continue;
                }
            };
            let (limit, window) = self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unwrap_or((self.options.limit, self.options.window));
            let delay = self
                .options
                .limiter
                .consume(&self.options.key, limit, window, 1);
            if !delay.is_zero() {
                crate::clock::sleep(delay).await;
            }
            let (sent_request, again) = replayable(request);
            let result = client.execute(sent_request).await;
            // A `429` that `filter_status` refused is still the server's answer.
            let response = match &result {
                Ok(response) => Some(response),
                Err(error) => error.response(),
            };
            let Some(response) = response else {
                return result;
            };
            let headers = response.headers();
            self.inspect(headers, sent);
            let can_retry = self.options.times.is_none_or(|times| retries < times);
            let Some(again) = again.filter(|_| response.status() == 429 && can_retry) else {
                return result;
            };
            let delay = retry_after(headers)
                .map(|retry_after| rate_limit_window(headers).unwrap_or(retry_after));
            // Gives the connection back before the wait.
            drop(result);
            if let Some(delay) = delay {
                crate::clock::sleep(delay).await;
            }
            retries += 1;
            request = again;
        }
    }

    fn inspect(&self, headers: &HeaderMap, sent: u64) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (limit, window) = state.unwrap_or((self.options.limit, self.options.window));
            let new_limit = match number(header(headers, LIMIT)).filter(|limit| *limit > 0.0) {
                Some(limit) => Some(limit as u32),
                None => remaining(headers).map(|remaining| {
                    let inferred = u32::try_from(remaining)
                        .unwrap_or(u32::MAX)
                        .saturating_add(1);
                    match state.is_none() {
                        true => inferred,
                        false => inferred.max(limit),
                    }
                }),
            };
            let new_limit = new_limit.unwrap_or(limit);
            let new_window = rate_limit_window(headers).unwrap_or(window);
            if new_limit != limit || new_window != window {
                *state = Some((new_limit, new_window));
            }
        }
        let Some(remaining) = remaining(headers) else {
            return;
        };
        let mut budget = self.budget.lock().unwrap_or_else(|e| e.into_inner());
        // A response to an earlier request carries a stale count.
        if sent <= budget.observed {
            return;
        }
        budget.observed = sent;
        budget.remaining = remaining;
        if let Some(reset) = rate_limit_window(headers) {
            budget.reset_at = now_millis() + reset.as_secs_f64() * 1000.0;
        }
    }
}

const LIMIT: [&str; 2] = ["ratelimit-limit", "x-ratelimit-limit"];
const REMAINING: [&str; 2] = ["ratelimit-remaining", "x-ratelimit-remaining"];
const RESET: [&str; 2] = ["ratelimit-reset", "x-ratelimit-reset"];
const RESET_AFTER: [&str; 2] = ["ratelimit-reset-after", "x-ratelimit-reset-after"];

fn header<'a>(headers: &'a HeaderMap, names: [&str; 2]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|name| headers.get(*name)?.to_str().ok())
}

/// The first number in a header, as Effect reads one.
fn number(value: Option<&str>) -> Option<f64> {
    let value = value?;
    let start = value.find(|c: char| c.is_ascii_digit() || c == '-')?;
    let rest = &value[start..];
    let sign = usize::from(rest.starts_with('-'));
    let digits = rest[sign..]
        .find(|c: char| !c.is_ascii_digit())
        .map_or(rest.len(), |end| end + sign);
    let mut end = digits;
    if rest[end..].starts_with('.') {
        let fraction = rest[end + 1..]
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len() - end - 1);
        if fraction > 0 {
            end += 1 + fraction;
        }
    }
    rest[..end].parse::<f64>().ok().filter(|n| n.is_finite())
}

fn remaining(headers: &HeaderMap) -> Option<u64> {
    number(header(headers, REMAINING))
        .filter(|remaining| *remaining >= 0.0)
        .map(|remaining| remaining as u64)
}

/// A wait of `value` milliseconds; a header's value too large for a `Duration` waits the longest.
fn millis(value: f64) -> Duration {
    seconds(value / 1000.0).unwrap_or(Duration::MAX)
}

/// `value` seconds, or `None` when a `Duration` cannot hold it.
fn seconds(value: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(value.max(0.0)).ok()
}

/// When the window resets: `reset-after` in seconds, else `reset` as seconds, epoch seconds or
/// epoch milliseconds.
fn rate_limit_window(headers: &HeaderMap) -> Option<Duration> {
    let floor = Duration::from_millis(1);
    if let Some(after) = number(header(headers, RESET_AFTER)).filter(|n| *n > 0.0) {
        return Some(seconds(after)?.max(floor));
    }
    let reset = number(header(headers, RESET)).filter(|n| *n > 0.0)?;
    let now = now_millis();
    let reset = match reset {
        epoch if epoch > 1e12 => seconds((epoch - now) / 1000.0)?,
        epoch if epoch > 1e9 => seconds(epoch - now / 1000.0)?,
        after => seconds(after)?,
    };
    Some(reset.max(floor))
}

/// `Retry-After` as whole seconds or an HTTP date, at least a millisecond.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?.trim();
    let is_seconds = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    let delay = if is_seconds {
        // Digits that do not fit ask for the longest wait.
        value.parse().map_or(Duration::MAX, Duration::from_secs)
    } else {
        let date = parse_http_date(value)?;
        millis(date.timestamp_millis() as f64 - now_millis())
    };
    Some(delay.max(Duration::from_millis(1)))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use bytes::Bytes;
    use futures_util::StreamExt;
    use http::HeaderValue;

    use super::*;
    use crate::http::HttpServer;

    fn answering(
        statuses: Vec<u16>,
        headers: Vec<(&'static str, &'static str)>,
    ) -> (HttpClient, Arc<AtomicU32>) {
        let calls = Arc::new(AtomicU32::new(0));
        let client = HttpClient::make({
            let calls = calls.clone();
            move |request: Request<Body>| {
                let at = calls.fetch_add(1, Ordering::SeqCst) as usize;
                let status = statuses[at.min(statuses.len() - 1)];
                let mut response = Response::new(Body::empty());
                *response.status_mut() = StatusCode::from_u16(status).unwrap();
                for (name, value) in &headers {
                    response.headers_mut().insert(*name, value.parse().unwrap());
                }
                assert_eq!(request.headers()["user-agent"], "rsfx-test");
                async move { Ok(response) }
            }
        });
        (client, calls)
    }

    fn get() -> Request<Body> {
        Request::get("http://example.test/")
            .body(Body::empty())
            .unwrap()
    }

    fn user_agent(mut request: Request<Body>) -> Request<Body> {
        request
            .headers_mut()
            .insert("user-agent", "rsfx-test".parse().unwrap());
        request
    }

    #[tokio::test]
    async fn retries_transient_responses_up_to_times() {
        let (inner, calls) = answering(vec![503, 503, 503, 503, 200], Vec::new());
        let client = inner.retry_transient(RetryTransient {
            times: Some(3),
            schedule: Schedule::spaced(Duration::from_millis(1)),
        });
        let response = client.map_request(user_agent).execute(get()).await.unwrap();
        assert_eq!(response.status(), 503);
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn responses_and_errors_share_times() {
        for (times, errs, requests) in [
            (1, [false, true, false, true], 2),
            (3, [false, true, false, true], 4),
            (3, [false, false, false, true], 4),
        ] {
            let calls = Arc::new(AtomicU32::new(0));
            let inner = HttpClient::make({
                let calls = calls.clone();
                move |_: Request<Body>| {
                    let at = calls.fetch_add(1, Ordering::SeqCst) as usize;
                    std::future::ready(if errs[at % errs.len()] {
                        Err("the connection broke".into())
                    } else {
                        let mut response = Response::new(Body::empty());
                        *response.status_mut() = http::StatusCode::SERVICE_UNAVAILABLE;
                        Ok(response)
                    })
                }
            });
            let client = inner.retry_transient(RetryTransient {
                times: Some(times),
                schedule: Schedule::forever(),
            });
            let outcome = client.execute(get()).await;
            assert_eq!(calls.load(Ordering::SeqCst), requests);
            assert_eq!(outcome.is_err(), errs[requests as usize - 1]);
        }
    }

    /// Forever by default, so an error that cannot pass must end it.
    #[tokio::test]
    async fn an_error_that_cannot_pass_is_not_retried() {
        let calls = Arc::new(AtomicU32::new(0));
        let client = HttpClient::new()
            .map_request({
                let calls = calls.clone();
                move |request| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    request
                }
            })
            .retry_transient(RetryTransient::default());
        for url in ["/no-host", "ftp://example.test/", "example.test:80"] {
            let request = Request::get(url).body(Body::empty()).unwrap();
            let error = client.execute(request).await.unwrap_err();
            let reason = &error.reason;
            assert!(
                matches!(reason, HttpClientErrorReason::InvalidUrl(_)),
                "{error}"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_after_too_large_to_count_waits() {
        let (inner, calls) = answering(vec![503], vec![("retry-after", "99999999999999999999")]);
        let client = inner
            .retry_transient(RetryTransient::default())
            .map_request(user_agent);
        let year = Duration::from_secs(365 * 24 * 60 * 60);
        let waited = tokio::time::timeout(year, client.execute(get())).await;
        assert!(waited.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_timed_out_attempt_is_retried() {
        let calls = Arc::new(AtomicU32::new(0));
        let inner = HttpClient::make({
            let calls = calls.clone();
            move |_: Request<Body>| {
                let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if first {
                        std::future::pending::<()>().await;
                    }
                    Ok(Response::new(Body::empty()))
                }
            }
        });
        let client = inner
            .timeout(Duration::from_millis(20))
            .retry_transient(RetryTransient {
                times: Some(1),
                schedule: Schedule::spaced(Duration::from_millis(1)),
            });
        let response = client.execute(get()).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_breaks_off_or_goes_silent_is_retried() {
        let calls = Arc::new(AtomicU32::new(0));
        let inner = HttpClient::make({
            let calls = calls.clone();
            move |_| {
                let call = calls.fetch_add(1, Ordering::SeqCst);
                let body = futures_util::stream::iter(["a", "b"]).then(move |part| async move {
                    match (call, part) {
                        (0, "b") => return Err(BoxError::from("the connection broke")),
                        (1, "b") => std::future::pending().await,
                        // Slow, but never silent for as long as `idle`.
                        _ => crate::clock::sleep(Duration::from_secs(20)).await,
                    }
                    Ok(Bytes::from(part))
                });
                std::future::ready(Ok(Response::new(Body::stream(body))))
            }
        });
        let client = inner
            .clone()
            .read_body(Duration::from_secs(30))
            .retry_transient(RetryTransient {
                times: Some(2),
                schedule: Schedule::spaced(Duration::from_millis(1)),
            });
        let response = client.execute(get()).await.unwrap();
        assert_eq!(response.into_body().bytes().await.unwrap(), "ab");
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        calls.store(0, Ordering::SeqCst);
        let client = inner
            .map_request(|mut request| {
                *request.uri_mut() = "http://sent.test/".parse().unwrap();
                request
            })
            .read_body(Duration::from_secs(30));
        let error = client.execute(get()).await.unwrap_err();
        assert_eq!(error.to_string(), "Transport error (GET http://sent.test/)");
    }

    #[tokio::test]
    async fn a_request_that_never_answers_times_out() {
        let silent = HttpClient::make(|_: Request<Body>| async {
            std::future::pending::<Result<Response<Body>, BoxError>>().await
        });
        let error = silent
            .timeout(Duration::from_millis(20))
            .execute(get())
            .await
            .unwrap_err();
        let HttpClientErrorReason::Transport(cause) = &error.reason else {
            panic!("{error}");
        };
        assert!(cause.is::<crate::clock::TimeoutError>());
    }

    #[tokio::test]
    async fn retries_until_success() {
        let (inner, calls) = answering(vec![500, 429, 200], vec![("retry-after", "0")]);
        let client = inner
            .retry_transient(RetryTransient::default())
            .map_request(user_agent);
        let response = client.execute(get()).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn the_rate_limiter_retries_429_and_learns_the_limit() {
        let (inner, calls) = answering(
            vec![429, 200],
            vec![("retry-after", "0"), ("x-ratelimit-limit", "300")],
        );
        let limiter = Arc::new(Limited {
            options: WithRateLimiter {
                limiter: RateLimiter::memory(),
                key: "test".into(),
                limit: 100,
                window: Duration::from_secs(60),
                times: None,
            },
            state: Mutex::new(None),
            budget: Mutex::new(Budget::default()),
        });
        let response = limiter.execute(&inner, user_agent(get())).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            *limiter.state.lock().unwrap(),
            Some((300, Duration::from_secs(60)))
        );
    }

    /// Effect's `makeRedirectClient`, following 10 redirects of one `status`.
    fn redirecting(
        status: u16,
        locations: &[&'static str],
    ) -> (HttpClient, Arc<Mutex<Vec<Request<Body>>>>) {
        let redirects = locations.iter().map(|location| (status, *location));
        let (client, requests) = sending(redirects.collect());
        (client.follow_redirects(10), requests)
    }

    /// Answers each redirect in turn, then 200, and keeps the requests it got.
    fn sending(
        redirects: Vec<(u16, &'static str)>,
    ) -> (HttpClient, Arc<Mutex<Vec<Request<Body>>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let client = HttpClient::make({
            let requests = requests.clone();
            move |request| {
                let mut requests = requests.lock().unwrap();
                let mut response = Response::new(Body::empty());
                if let Some((status, location)) = redirects.get(requests.len()) {
                    *response.status_mut() = StatusCode::from_u16(*status).unwrap();
                    let location = HeaderValue::from_bytes(location.as_bytes()).unwrap();
                    response.headers_mut().insert(LOCATION, location);
                }
                requests.push(request);
                async move { Ok(response) }
            }
        });
        (client, requests)
    }

    fn with_secrets(url: &str) -> Request<Body> {
        Request::get(url)
            .header("authorization", "Bearer secret")
            .header("baggage", "tenant=acme")
            .header("cookie", "session=secret")
            .header("proxy-authorization", "Basic secret")
            .header("host", "origin.test")
            .header("x-test", "retained")
            .body(Body::empty())
            .unwrap()
    }

    const SECRETS: [&str; 5] = [
        "authorization",
        "baggage",
        "cookie",
        "proxy-authorization",
        "host",
    ];

    #[tokio::test]
    async fn a_redirect_keeps_secrets_only_on_its_origin() {
        for (location, kept) in [
            ("https://origin.test/destination", true),
            ("https://ORIGIN.test:443/destination", true),
            ("/destination", true),
            ("https://redirect.test/destination", false),
            ("https://sub.origin.test/destination", false),
            ("https://origin.test:8443/destination", false),
            ("http://origin.test/destination", false),
            ("//redirect.test/destination", false),
            ("\\\\redirect.test/destination", false),
            ("/\\redirect.test/destination", false),
            ("https://origin.test@redirect.test/destination", false),
            ("https://redirect.test\\@origin.test/destination", false),
        ] {
            let (client, requests) = redirecting(302, vec![location].leak());
            client
                .execute(with_secrets("https://origin.test/start"))
                .await
                .unwrap();
            let requests = requests.lock().unwrap();
            let headers = requests[1].headers();
            for name in SECRETS {
                assert_eq!(headers.contains_key(name), kept, "{name} to {location}");
            }
            assert_eq!(headers["x-test"], "retained");
        }
    }

    #[tokio::test]
    async fn secrets_do_not_come_back_with_the_origin() {
        let (client, requests) =
            redirecting(307, &["https://other.test/", "https://origin.test/back"]);
        client
            .execute(with_secrets("https://origin.test/start"))
            .await
            .unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(requests[2].uri(), "https://origin.test/back");
        assert!(
            SECRETS
                .iter()
                .all(|name| !requests[2].headers().contains_key(*name))
        );
    }

    #[tokio::test]
    async fn locations_resolve_against_the_current_hop() {
        let (client, requests) = redirecting(302, &["../next/step", "destination"]);
        let response = client
            .execute(with_secrets("https://origin.test/path/start"))
            .await
            .unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(requests[2].uri(), "https://origin.test/next/destination");
        assert_eq!(requests[2].headers()["authorization"], "Bearer secret");
        assert_eq!(
            http_client_response::url(&response).unwrap(),
            "https://origin.test/next/destination"
        );
    }

    #[tokio::test]
    async fn a_location_is_followed_as_sent() {
        let (client, requests) = redirecting(
            302,
            &["https://origin.test/dest?q=caf%E9&sig=a%20b&flag#new", "/é"],
        );
        client
            .execute(with_secrets("https://origin.test/start?old=1"))
            .await
            .unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(
            requests[1].uri(),
            "https://origin.test/dest?q=caf%E9&sig=a%20b&flag"
        );
        assert_eq!(requests[2].uri(), "https://origin.test/%C3%A9");
    }

    /// The outer client starts where the inner one stopped, not from its own first request.
    #[tokio::test]
    async fn a_client_that_follows_redirects_twice_keeps_what_the_first_dropped() {
        for (status, method) in [(307, "POST"), (302, "POST"), (302, "PUT"), (301, "DELETE")] {
            let redirects = vec![(303, "https://other.test/step"), (status, "/end")];
            let (client, requests) = sending(redirects);
            let client = client.follow_redirects(1).follow_redirects(10);
            let mut request = with_secrets("https://origin.test/");
            *request.method_mut() = method.parse().unwrap();
            *request.body_mut() = Body::full("payload");
            client.execute(request).await.unwrap();
            let sent = requests.lock().unwrap().remove(2);
            assert_eq!(sent.uri(), "https://other.test/end");
            assert_eq!(sent.method(), Method::GET, "{status} {method}");
            for name in SECRETS {
                assert!(!sent.headers().contains_key(name), "{name}");
            }
            assert_eq!(sent.into_body().bytes().await.unwrap(), "");
        }

        // Back at the first origin, whose secrets the inner client dropped on the way.
        let (client, requests) = sending(vec![
            (302, "https://other.test/step"),
            (302, "https://origin.test/end"),
        ]);
        let client = client.follow_redirects(1).follow_redirects(10);
        let request = with_secrets("https://origin.test/");
        client.execute(request).await.unwrap();
        assert!(!requests.lock().unwrap()[2].headers().contains_key("cookie"));
    }

    #[tokio::test]
    async fn a_redirect_that_cannot_be_followed_is_the_answer() {
        for location in [
            "http://exa mple.com/",
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            let (client, requests) = redirecting(302, vec![location].leak());
            let response = client
                .execute(with_secrets("https://origin.test/"))
                .await
                .unwrap();
            assert_eq!(response.status(), 302, "{location}");
            assert_eq!(response.headers()["location"], location);
            assert_eq!(requests.lock().unwrap().len(), 1);
        }
        // A status without a `Location`.
        let answer = HttpClient::make(|_| async {
            Ok(Response::builder().status(304).body(Body::empty())?)
        });
        let response = answer.follow_redirects(10).execute(get()).await.unwrap();
        assert_eq!(response.status(), 304);
    }

    #[tokio::test]
    async fn redirects_stop_at_the_limit() {
        for (limit, sent) in [(0, 1), (1, 2), (10, 11)] {
            let calls = Arc::new(AtomicU32::new(0));
            let client = HttpClient::make({
                let calls = calls.clone();
                move |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async {
                        Ok(Response::builder()
                            .status(302)
                            .header("location", "/")
                            .body(Body::empty())?)
                    }
                }
            });
            let response = client.follow_redirects(limit).execute(get()).await.unwrap();
            assert_eq!(response.status(), 302);
            assert_eq!(calls.load(Ordering::SeqCst), sent);
        }
    }

    #[tokio::test]
    async fn redirects_change_the_method_as_fetch_does() {
        for (status, method, expected) in [
            (301, "POST", "GET"),
            (302, "POST", "GET"),
            (303, "POST", "GET"),
            (307, "POST", "POST"),
            (308, "POST", "POST"),
            (301, "PUT", "PUT"),
            (302, "PUT", "PUT"),
            (303, "PUT", "GET"),
            (303, "DELETE", "GET"),
            (303, "HEAD", "HEAD"),
            (301, "HEAD", "HEAD"),
            (303, "GET", "GET"),
        ] {
            let (client, requests) = redirecting(status, &["/destination"]);
            let request = Request::builder()
                .method(method)
                .uri("https://origin.test/start")
                .header("content-type", "text/plain")
                .header("content-length", "7")
                .header("content-encoding", "identity")
                .header("content-language", "en")
                .header("content-location", "/original")
                .header("x-test", "retained")
                .body(Body::full("payload"))
                .unwrap();
            client.execute(request).await.unwrap();
            let redirected = requests.lock().unwrap().remove(1);
            assert_eq!(redirected.method(), expected, "{status} {method}");
            assert_eq!(redirected.headers()["x-test"], "retained");
            let changed = method != expected;
            let content = redirected
                .headers()
                .keys()
                .filter(|name| name.as_str().starts_with("content-"));
            assert_eq!(
                content.count(),
                if changed { 0 } else { 5 },
                "{status} {method}"
            );
            let body = redirected.into_body().bytes().await.unwrap();
            assert_eq!(body, if changed { "" } else { "payload" });
        }
    }

    #[tokio::test]
    async fn a_streamed_body_follows_only_a_redirect_that_drops_it() {
        let upload = || {
            let chunks = futures_util::stream::iter([Ok::<_, BoxError>("payload".into())]);
            Request::post("https://origin.test/")
                .body(Body::stream(chunks))
                .unwrap()
        };
        let (client, requests) = redirecting(307, &["/destination"]);
        assert_eq!(client.execute(upload()).await.unwrap().status(), 307);
        assert_eq!(requests.lock().unwrap().len(), 1);
        let (client, requests) = redirecting(303, &["/destination"]);
        assert_eq!(client.execute(upload()).await.unwrap().status(), 200);
        assert_eq!(requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn filter_status_fails_with_the_response() {
        let (inner, _) = answering(vec![404], vec![("x-reason", "gone")]);
        let client = inner.map_request(user_agent).filter_status_ok();
        let error = client.execute(get()).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "StatusCode error (404 GET http://example.test/)"
        );
        assert_eq!(error.status(), Some(StatusCode::NOT_FOUND));
        assert_eq!(error.into_response().unwrap().headers()["x-reason"], "gone");

        let (inner, _) = answering(vec![404, 200], Vec::new());
        let client = inner
            .map_request(user_agent)
            .filter_status(|status| status == 404);
        assert_eq!(client.execute(get()).await.unwrap().status(), 404);
        assert_eq!(
            client.execute(get()).await.unwrap_err().status(),
            Some(StatusCode::OK)
        );
    }

    #[tokio::test]
    async fn an_error_names_the_request_that_was_sent() {
        let refusing = HttpClient::make(|_| async { Err("no route".into()) });
        let client = refusing.map_request(|mut request| {
            *request.uri_mut() = "https://u:p@real.test/?sig=s".parse().unwrap();
            request
        });
        let error = client.execute(get()).await.unwrap_err();
        assert_eq!(error.url, "https://u:p@real.test/?sig=s");
        let shown = "GET https://REDACTED:REDACTED@real.test/?sig=REDACTED";
        assert_eq!(error.to_string(), format!("Transport error ({shown})"));
        assert!(!format!("{error:?}").contains("u:p"));
        assert_eq!(
            std::error::Error::source(&error).unwrap().to_string(),
            "no route"
        );
    }

    #[tokio::test]
    async fn retries_a_transient_status_that_was_refused() {
        let retry = || RetryTransient {
            times: Some(3),
            schedule: Schedule::spaced(Duration::from_millis(1)),
        };
        let (inner, calls) = answering(vec![503, 429, 200], Vec::new());
        let client = inner
            .map_request(user_agent)
            .filter_status_ok()
            .retry_transient(retry());
        assert_eq!(client.execute(get()).await.unwrap().status(), 200);
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        let (inner, calls) = answering(vec![404], Vec::new());
        let client = inner
            .map_request(user_agent)
            .filter_status_ok()
            .retry_transient(retry());
        assert_eq!(
            client.execute(get()).await.unwrap_err().status(),
            Some(StatusCode::NOT_FOUND)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_status_still_asks_for_its_retry_after() {
        let (inner, _) = answering(vec![503, 200], vec![("retry-after", "7")]);
        let client = inner
            .map_request(user_agent)
            .filter_status_ok()
            .retry_transient(RetryTransient::default());
        let started = tokio::time::Instant::now();
        client.execute(get()).await.unwrap();
        assert!(started.elapsed() >= Duration::from_secs(7));
    }

    /// Its body, and so its connection, is gone before the wait is over.
    #[tokio::test(start_paused = true)]
    async fn the_rate_limiter_lets_go_of_a_429_while_it_waits() {
        let held = Arc::new(());
        let inner = HttpClient::make({
            let held = held.clone();
            move |_| {
                let held = held.clone();
                let body = futures_util::stream::poll_fn(move |_| {
                    let _ = &held;
                    std::task::Poll::<Option<Result<_, BoxError>>>::Pending
                });
                let response = Response::builder().status(429).header("retry-after", "60");
                std::future::ready(Ok(response.body(Body::stream(body)).unwrap()))
            }
        });
        let client = inner.with_rate_limiter(WithRateLimiter {
            limiter: RateLimiter::memory(),
            key: "test".into(),
            limit: 100,
            window: Duration::from_secs(60),
            times: None,
        });
        let mut waiting = Box::pin(client.execute(get()));
        let soon = tokio::time::timeout(Duration::from_secs(1), &mut waiting).await;
        assert!(soon.is_err());
        // This one and the server's.
        assert_eq!(Arc::strong_count(&held), 2);
    }

    #[tokio::test]
    async fn the_rate_limiter_retries_a_429_that_was_refused() {
        let (inner, calls) = answering(vec![429, 429, 200], vec![("retry-after", "0")]);
        let limiter = |times| WithRateLimiter {
            limiter: RateLimiter::memory(),
            key: "test".into(),
            limit: 100,
            window: Duration::from_secs(60),
            times,
        };
        let client = inner.map_request(user_agent).filter_status_ok();
        let error = client
            .clone()
            .with_rate_limiter(limiter(Some(1)))
            .execute(get())
            .await;
        assert_eq!(
            error.unwrap_err().status(),
            Some(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let response = client.with_rate_limiter(limiter(None)).execute(get()).await;
        assert_eq!(response.unwrap().status(), 200);
    }

    #[test]
    fn classifies_transient_errors() {
        let error = |reason| HttpClientError {
            method: Method::GET,
            url: "http://test/".into(),
            reason,
        };
        let refused = |status: u16| {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::from_u16(status).unwrap();
            error(HttpClientErrorReason::StatusCode(Box::new(response)))
        };
        let transient = [200, 404, 408, 429, 500, 501, 502, 503, 504]
            .map(|status| is_transient_error(&refused(status)));
        assert_eq!(
            transient,
            [false, false, true, true, true, false, true, true, true]
        );
        assert!(is_transient_error(&error(
            HttpClientErrorReason::Transport("boom".into())
        )));
        assert!(!is_transient_error(&error(HttpClientErrorReason::Encode(
            "boom".into()
        ))));
    }

    /// Over real sockets: the final server gets the request as the first one's redirect left it.
    #[tokio::test]
    async fn follows_a_redirect_between_two_servers() {
        let echo = HttpServer::bind("127.0.0.1:0").await.unwrap();
        let to = echo.local_addr().unwrap();
        tokio::spawn(echo.serve(|request: Request<Body>| async move {
            let seen = |name: &str| request.headers().contains_key(name);
            let host = request.headers()["host"].to_str().unwrap().to_owned();
            let line = format!(
                "{} {} {host} {}",
                request.method(),
                request.uri(),
                seen("cookie")
            );
            let body = request.into_body().bytes().await.unwrap();
            Response::new(Body::from(format!(
                "{line} {}",
                String::from_utf8_lossy(&body)
            )))
        }));
        let from = HttpServer::bind("127.0.0.1:0").await.unwrap();
        let start = format!("http://{}/start", from.local_addr().unwrap());
        tokio::spawn(from.serve(move |_: Request<Body>| async move {
            Response::builder()
                .status(308)
                .header("location", format!("//{to}/end?a=1"))
                .body(Body::full("an unread body"))
                .unwrap()
        }));
        let request = Request::post(start)
            .header("cookie", "a=b")
            .body(Body::full("sent"))
            .unwrap();
        let response = HttpClient::new()
            .follow_redirects(1)
            .execute(request)
            .await
            .unwrap();
        let text = http_client_response::text(response).await.unwrap();
        assert_eq!(text, format!("POST /end?a=1 {to} false sent"));
    }

    #[test]
    fn reads_numbers_and_resets_as_effect_does() {
        assert_eq!(number(Some("300")), Some(300.0));
        assert_eq!(number(Some("limit=1.5;w=60")), Some(1.5));
        assert_eq!(number(Some("none")), None);
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-reset", "60".parse().unwrap());
        assert_eq!(rate_limit_window(&headers), Some(Duration::from_secs(60)));
        headers.insert("retry-after", "2".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(2)));
        for (value, wait) in [
            ("18446744073709551615", Some(Duration::from_secs(u64::MAX))),
            ("18446744073709551616", Some(Duration::MAX)),
            ("+5", None),
            ("", None),
        ] {
            headers.insert("retry-after", value.parse().unwrap());
            assert_eq!(retry_after(&headers), wait, "{value}");
        }
        let hour = Duration::from_secs(3600);
        let later = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now() + hour);
        for form in [
            "%a, %d %b %Y %H:%M:%S GMT",
            "%A, %d-%b-%y %H:%M:%S GMT",
            "%a %b %e %H:%M:%S %Y",
        ] {
            let value = later.format(form).to_string();
            headers.insert("retry-after", value.parse().unwrap());
            let wait = retry_after(&headers).unwrap_or_default();
            assert!(wait > hour / 2 && wait <= hour, "{value}: {wait:?}");
        }
    }
}
