//! The server, mirroring `effect/http-api/HttpApiBuilder`: register a handler per endpoint and an
//! implementation per middleware, then [`HttpApiBuilder::build`] checks the API is complete and
//! returns an [`HttpApp`] to serve.
//!
//! A request answers as Effect's does: no route is an empty 404; then middleware (last added
//! first); then params, headers, query and payload decode in that order, and a failure is an
//! empty 400 (an unsupported content type is a 415 with a text body); then the handler. A typed
//! error answers with its own response, and a panic or an encoding failure with an empty 500.
//! A streamed payload past its limit is an empty 413, by `content-length` or when the handler
//! reads past it before answering, and so is a buffered payload past [`MaxBodySize`]. A response that reads the payload itself, already sent, fails
//! mid-stream instead, as in Effect.

use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::http::find_my_way::{self, Router};
use crate::http::{Body, Bytes, Handler, empty_response};
use http::header::{CONNECTION, CONTENT_LENGTH, CONTENT_TYPE};
use http::request::Parts;
use http::{HeaderValue, Method, Request, Response, StatusCode};

use crate::http_api::http_api::{HttpApi, MiddlewareDecl};
use crate::http_api::http_api_endpoint::{HttpApiEndpoint, RawRequest, ServerRequest};
use crate::http_api::http_api_error::EndpointError;
use crate::http_api::http_api_middleware::{HttpApiMiddleware, MiddlewareRequest};
use crate::http_api::http_api_schema::{
    FORM_URLENCODED, Payload, PayloadSource, Success, TEXT_PLAIN, limit_bytes, response,
};
use crate::http_api::string_tree;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Pairs = Vec<(String, String)>;
type EndpointFn = Arc<dyn Fn(Parts, Body, Pairs, Pairs) -> BoxFuture<Response<Body>> + Send + Sync>;
type Provide = Box<dyn FnOnce(&mut http::Extensions) + Send>;
type MiddlewareFn =
    Arc<dyn Fn(MiddlewareRequest) -> BoxFuture<Result<Provide, Response<Body>>> + Send + Sync>;

pub struct HttpApiBuilder {
    api: HttpApi,
    handlers: HashMap<TypeId, EndpointFn>,
    middleware: HashMap<TypeId, MiddlewareFn>,
    max_body_size: Option<MaxBodySize>,
}

/// Effect's `HttpIncomingMessage.MaxBodySize`: the most bytes a buffered payload may carry, read
/// from the request's extensions. Unset by default, as in Effect. A streamed payload has its own
/// `maxBytes` instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxBodySize(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildError(pub String);

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BuildError {}

impl HttpApiBuilder {
    pub fn new(api: HttpApi) -> Self {
        Self {
            api,
            handlers: HashMap::new(),
            middleware: HashMap::new(),
            max_body_size: None,
        }
    }

    /// Sets [`MaxBodySize`] for every request, as providing it to Effect's server does.
    pub fn max_body_size(mut self, bytes: u64) -> Self {
        self.max_body_size = Some(MaxBodySize(bytes));
        self
    }

    /// Implements `endpoint`: the handler gets the decoded request and returns its success or
    /// its typed error.
    pub fn handle<E, F, Fut>(mut self, _endpoint: E, handler: F) -> Self
    where
        E: HttpApiEndpoint,
        F: Fn(ServerRequest<E>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<E::Success, E::Error>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let run: EndpointFn = Arc::new(move |parts, body, raw_params, raw_query| {
            let handler = handler.clone();
            Box::pin(async move {
                let (params, headers, query) =
                    match decode_parts::<E>(&parts, &raw_params, &raw_query) {
                        Ok(decoded) => decoded,
                        Err(response) => return response,
                    };
                let (payload, tripped) =
                    match decode_payload::<E::Payload>(&parts, body, &raw_query).await {
                        Ok(decoded) => decoded,
                        Err(response) => return response,
                    };
                let result = handler(ServerRequest {
                    params,
                    query,
                    headers,
                    payload,
                    parts,
                })
                .await;
                // Effect answers this 413 from the failure the handler returns, without closing
                // the connection; only a `content-length` past the limit closes it.
                if tripped.is_some_and(|tripped| tripped.load(Ordering::Relaxed)) {
                    return empty_response(StatusCode::PAYLOAD_TOO_LARGE);
                }
                match result {
                    Ok(success) => match success.into_response() {
                        Ok(mut response) => {
                            if let Some(content_type) = E::SUCCESS_CONTENT_TYPE {
                                response
                                    .headers_mut()
                                    .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
                            }
                            response
                        }
                        Err(error) => {
                            tracing::error!(endpoint = E::NAME, %error, "failed to encode the success response");
                            empty_response(StatusCode::INTERNAL_SERVER_ERROR)
                        }
                    },
                    Err(error) => E::error_response(error),
                }
            })
        });
        self.handlers.insert(TypeId::of::<E>(), run);
        self
    }

    /// Implements `endpoint` without decoding its payload (`handleRaw`): the handler reads the
    /// body itself and builds the response.
    pub fn handle_raw<E, F, Fut>(mut self, _endpoint: E, handler: F) -> Self
    where
        E: HttpApiEndpoint,
        F: Fn(RawRequest<E>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response<Body>, E::Error>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        let run: EndpointFn = Arc::new(move |parts, body, raw_params, raw_query| {
            let handler = handler.clone();
            Box::pin(async move {
                let (params, headers, query) =
                    match decode_parts::<E>(&parts, &raw_params, &raw_query) {
                        Ok(decoded) => decoded,
                        Err(response) => return response,
                    };
                match handler(RawRequest {
                    params,
                    query,
                    headers,
                    parts,
                    body,
                })
                .await
                {
                    Ok(response) => response,
                    Err(error) => E::error_response(error),
                }
            })
        });
        self.handlers.insert(TypeId::of::<E>(), run);
        self
    }

    /// Implements middleware `M`. A security middleware's implementation is called once per
    /// scheme (with that scheme's credential) until one succeeds.
    pub fn middleware<M, F, Fut>(mut self, _middleware: M, implementation: F) -> Self
    where
        M: HttpApiMiddleware,
        F: Fn(MiddlewareRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<M::Provides, M::Error>> + Send + 'static,
    {
        let implementation = Arc::new(implementation);
        let run: MiddlewareFn = Arc::new(move |request| {
            let future = implementation(request);
            Box::pin(async move {
                match future.await {
                    Ok(provides) => Ok(Box::new(move |extensions: &mut http::Extensions| {
                        extensions.insert(provides);
                    }) as Provide),
                    Err(error) => Err(error.into_response()),
                }
            })
        });
        self.middleware.insert(TypeId::of::<M>(), run);
        self
    }

    /// Checks every endpoint has a handler and every middleware an implementation, and that no
    /// two endpoints share a method and path.
    pub fn build(mut self) -> Result<HttpApp, BuildError> {
        let mut router = Router::new();
        let mut owners: HashMap<(Method, String), String> = HashMap::new();
        for (group, endpoint) in self.api.endpoints() {
            let owner = format!("{}.{}", group.name, endpoint.name);
            let handler = self.handlers.remove(&endpoint.type_id).ok_or_else(|| {
                BuildError(format!("HttpApiEndpoint \"{owner}\" has no handler. Did you forget to call `handle` for it?"))
            })?;
            let key = (endpoint.method.clone(), endpoint.path.to_lowercase());
            if let Some(existing) = owners.insert(key, owner.clone()) {
                return Err(BuildError(format!(
                    "HttpApiEndpoint \"{owner}\" ({} {}) has the same method and path as \"{existing}\"",
                    endpoint.method, endpoint.path
                )));
            }
            let mut middleware = Vec::new();
            for decl in endpoint.middleware.iter().rev() {
                let run = self.middleware.get(&decl.type_id).cloned().ok_or_else(|| {
                    BuildError(format!(
                        "middleware {} (used by \"{owner}\") has no implementation",
                        decl.name
                    ))
                })?;
                middleware.push((decl.clone(), run));
            }
            let route = Arc::new(Route {
                handler,
                middleware,
            });
            router
                .add(endpoint.method.clone(), endpoint.path, route)
                .map_err(|error| BuildError(format!("HttpApiEndpoint \"{owner}\": {error}")))?;
        }
        if !self.handlers.is_empty() {
            return Err(BuildError(format!(
                "{} handler(s) for endpoints that are not in the API",
                self.handlers.len()
            )));
        }
        Ok(HttpApp {
            router: Arc::new(router),
            max_body_size: self.max_body_size,
        })
    }
}

struct Route {
    handler: EndpointFn,
    middleware: Vec<(MiddlewareDecl, MiddlewareFn)>,
}

/// A built API, ready for `rsfx::http::HttpServer::serve`.
#[derive(Clone)]
pub struct HttpApp {
    router: Arc<Router<Arc<Route>>>,
    max_body_size: Option<MaxBodySize>,
}

impl Handler for HttpApp {
    fn call(
        &self,
        request: Request<Body>,
    ) -> impl Future<Output = Response<Body>> + Send + 'static {
        let router = self.router.clone();
        let max_body_size = self.max_body_size;
        async move {
            let (mut parts, body) = request.into_parts();
            if let Some(max_body_size) = max_body_size {
                parts.extensions.insert(max_body_size);
            }
            let target = parts
                .uri
                .path_and_query()
                .map_or("/", |target| target.as_str())
                .to_owned();
            let Some(found) = router.find(&parts.method, &target) else {
                return empty_response(StatusCode::NOT_FOUND);
            };
            let route = found.value.clone();
            let (params, query) = (found.params, find_my_way::parse_query(&found.query));
            for (decl, run) in &route.middleware {
                match run_middleware(decl, run, &parts).await {
                    Ok(provide) => provide(&mut parts.extensions),
                    Err(response) => return response,
                }
            }
            (route.handler)(parts, body, params, query).await
        }
    }
}

async fn run_middleware(
    decl: &MiddlewareDecl,
    run: &MiddlewareFn,
    parts: &Parts,
) -> Result<Provide, Response<Body>> {
    if decl.security.is_empty() {
        return run(MiddlewareRequest::new(parts, None)).await;
    }
    let mut last = None;
    for security in &decl.security {
        let credential = security.decode(parts);
        match run(MiddlewareRequest::new(
            parts,
            Some((security.clone(), credential)),
        ))
        .await
        {
            Ok(provide) => return Ok(provide),
            Err(response) => last = Some(response),
        }
    }
    Err(last.unwrap_or_else(|| empty_response(StatusCode::INTERNAL_SERVER_ERROR)))
}

type Decoded<E> = (
    <E as HttpApiEndpoint>::Params,
    <E as HttpApiEndpoint>::Headers,
    <E as HttpApiEndpoint>::Query,
);

fn decode_parts<E: HttpApiEndpoint>(
    parts: &Parts,
    params: &Pairs,
    query: &Pairs,
) -> Result<Decoded<E>, Response<Body>> {
    let bad_request = |_| empty_response(StatusCode::BAD_REQUEST);
    let params = string_tree::decode(params).map_err(bad_request)?;
    let headers =
        string_tree::decode(&string_tree::header_pairs(&parts.headers)).map_err(bad_request)?;
    let query = string_tree::decode(query).map_err(bad_request)?;
    Ok((params, headers, query))
}

fn has_body(method: &Method) -> bool {
    !matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

/// `MediaType.normalize`: lowercase, without parameters.
fn normalize_media_type(content_type: &str) -> String {
    let lower = content_type.trim().to_lowercase();
    lower.split(';').next().unwrap_or("").trim().to_owned()
}

/// The payload, and for a limited stream the flag [`limit_bytes`] sets when the body runs past it.
async fn decode_payload<P: Payload>(
    parts: &Parts,
    body: Body,
    query: &Pairs,
) -> Result<(P, Option<Arc<AtomicBool>>), Response<Body>> {
    let accepted = P::content_types();
    if accepted.is_empty() {
        return P::decode("", PayloadSource::Query(&[]))
            .map(|payload| (payload, None))
            .map_err(|_| empty_response(StatusCode::BAD_REQUEST));
    }
    let with_body = has_body(&parts.method);
    let content_type = if with_body {
        let header = parts
            .headers
            .get(CONTENT_TYPE)
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
        normalize_media_type(
            header
                .as_deref()
                .unwrap_or(crate::http_api::http_api_schema::APPLICATION_JSON),
        )
    } else {
        FORM_URLENCODED.to_owned()
    };
    if !accepted.contains(&content_type.as_str()) {
        return Err(response(
            415,
            Some(TEXT_PLAIN),
            format!("Unsupported content-type: {content_type}"),
        ));
    }
    let source = if let (true, Some(max_bytes)) = (with_body, P::streams()) {
        if content_length(parts).is_some_and(|length| length > max_bytes) {
            return Err(payload_too_large());
        }
        if max_bytes != u64::MAX {
            let (body, tripped) = limit_bytes(body, max_bytes);
            return P::decode(&content_type, PayloadSource::Stream(body))
                .map(|payload| (payload, Some(tripped)))
                .map_err(|_| empty_response(StatusCode::BAD_REQUEST));
        }
        PayloadSource::Stream(body)
    } else if with_body {
        PayloadSource::Body(read_body(parts, body).await?)
    } else {
        PayloadSource::Query(query)
    };
    P::decode(&content_type, source)
        .map(|payload| (payload, None))
        .map_err(|_| empty_response(StatusCode::BAD_REQUEST))
}

fn content_length(parts: &Parts) -> Option<u64> {
    parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
}

/// The whole body, or an empty 413 past [`MaxBodySize`] by `content-length` or as it arrives.
async fn read_body(parts: &Parts, mut body: Body) -> Result<Bytes, Response<Body>> {
    let failed = |_| empty_response(StatusCode::INTERNAL_SERVER_ERROR);
    let Some(&MaxBodySize(max)) = parts.extensions.get::<MaxBodySize>() else {
        return body.bytes().await.map_err(failed);
    };
    let too_large = || empty_response(StatusCode::PAYLOAD_TOO_LARGE);
    if content_length(parts).is_some_and(|length| length > max) {
        return Err(too_large());
    }
    let mut read = Vec::new();
    while let Some(chunk) = body.chunk().await {
        let chunk = chunk.map_err(failed)?;
        if (read.len() + chunk.len()) as u64 > max {
            return Err(too_large());
        }
        read.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(read))
}

/// Effect's answer to a `content-length` past a streamed payload's `maxBytes`.
fn payload_too_large() -> Response<Body> {
    let mut response = empty_response(StatusCode::PAYLOAD_TOO_LARGE);
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    response
}
