//! An HTTP/1.1 client on hyper with connection pooling, and the combinators of Effect's
//! `HttpClient` that wrap one: `mapRequest`, `timeout`, `withRateLimiter` and `retryTransient`. Every request
//! carries a child of the current trace span, as Effect's client does.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::{HeaderMap, Request, Response, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

use rsfx::persistence::RateLimiter;
use rsfx::schedule::{Schedule, Step};
use rsfx::tracer::{self, Span};

use crate::http::http_trace_context;
use crate::http::{Body, BoxError};
use crate::persistence::rate_limiter::now_millis;

#[cfg(not(feature = "tls"))]
type Connector = HttpConnector;
#[cfg(feature = "tls")]
type Connector = hyper_rustls::HttpsConnector<HttpConnector>;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Execute =
    Arc<dyn Fn(Request<Body>) -> BoxFuture<Result<Response<Body>, BoxError>> + Send + Sync>;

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
                let span = tracer::current_span().map_or_else(Span::root, |parent| parent.child());
                http_trace_context::to_headers(&span, request.headers_mut());
                let response = inner.request(request).await?;
                Ok(response.map(Body::from))
            }
        })
    }

    /// `HttpClient.make`: a client that answers with `execute`, such as a test's fake server.
    pub fn make<F, Fut>(execute: F) -> Self
    where
        F: Fn(Request<Body>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response<Body>, BoxError>> + Send + 'static,
    {
        Self {
            execute: Arc::new(move |request| Box::pin(execute(request))),
        }
    }

    pub fn execute(
        &self,
        request: Request<Body>,
    ) -> impl Future<Output = Result<Response<Body>, BoxError>> + Send + 'static {
        (self.execute)(request)
    }

    /// `HttpClient.mapRequest`: changes every request before it is sent, such as to set a
    /// `user-agent`.
    pub fn map_request(
        self,
        f: impl Fn(Request<Body>) -> Request<Body> + Send + Sync + 'static,
    ) -> Self {
        Self::make(move |request| (self.execute)(f(request)))
    }

    /// `HttpClient.timeout`: fails a request with a transport error, a [`TimeoutError`], when
    /// its response headers take longer than `duration`. Applied before `retry_transient`, each
    /// attempt has its own budget, and the timed out attempt is retried as a transport error.
    ///
    /// [`TimeoutError`]: crate::clock::TimeoutError
    pub fn timeout(self, duration: Duration) -> Self {
        Self::make(move |request| {
            let response = (self.execute)(request);
            async move { crate::clock::timeout(duration, response).await? }
        })
    }

    /// `HttpClient.retryTransient`: sends a request again after a transient response (408, 429,
    /// 500, 502, 503 or 504) or a transport error, waiting as `schedule` says and at least as long
    /// as a `Retry-After` header asks. A request whose body is a stream is sent once.
    pub fn retry_transient(self, options: RetryTransient) -> Self {
        let options = Arc::new(options);
        Self::make(move |request| {
            let client = self.clone();
            let options = options.clone();
            async move { retry_transient(&client, &options, request).await }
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
            async move { limiter.execute(&client, request).await }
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
) -> Result<Response<Body>, BoxError> {
    let mut step = options.schedule.to_step();
    loop {
        let (sent, again) = replayable(request);
        let outcome = client.execute(sent).await;
        let headers = match &outcome {
            Ok(response) if is_transient_response(response.status()) => Some(response.headers()),
            Ok(_) => return outcome,
            Err(_) => None,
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
    ) -> Result<Response<Body>, BoxError> {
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
            let response = client.execute(sent_request).await?;
            let headers = response.headers();
            self.inspect(headers, sent);
            let can_retry = self.options.times.is_none_or(|times| retries < times);
            let Some(again) = again.filter(|_| response.status() == 429 && can_retry) else {
                return Ok(response);
            };
            if let Some(retry_after) = retry_after(headers) {
                let delay = rate_limit_window(headers).unwrap_or(retry_after);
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
    let delay = match value.parse::<u64>() {
        Ok(seconds) if value.bytes().all(|b| b.is_ascii_digit()) => Duration::from_secs(seconds),
        _ => {
            let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
            millis(date.timestamp_millis() as f64 - now_millis())
        }
    };
    Some(delay.max(Duration::from_millis(1)))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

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
        assert!(error.is::<crate::clock::TimeoutError>());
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
    }
}
