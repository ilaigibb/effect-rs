//! An HTTP/1.1 server on hyper. Every request runs inside its caller's trace span, a panicking
//! handler answers an empty 500 (Effect's answer to a defect), and when a client disconnects
//! hyper drops the handler's future, which is how an in-flight handler is interrupted.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::task::{Context, Poll};

use http::{Request, Response, StatusCode};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rsfx::tracer::{self, Span};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, ToSocketAddrs};
use tokio::task::JoinSet;

use crate::http::Body;
use crate::http::http_trace_context;

/// Something that answers requests.
pub trait Handler: Clone + Send + Sync + 'static {
    fn call(&self, request: Request<Body>)
    -> impl Future<Output = Response<Body>> + Send + 'static;
}

impl<F, Fut> Handler for F
where
    F: Fn(Request<Body>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Response<Body>> + Send + 'static,
{
    fn call(
        &self,
        request: Request<Body>,
    ) -> impl Future<Output = Response<Body>> + Send + 'static {
        self(request)
    }
}

/// The peer of the connection a request came on, as `HttpServerRequest.remoteAddress`.
/// [`HttpServer::serve`] puts it in every request's extensions; a caller of
/// [`HttpServer::serve_connection`] can insert its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteAddress(pub SocketAddr);

pub struct HttpServer {
    listener: TcpListener,
}

impl HttpServer {
    /// Binds a listener. Use port 0 for an ephemeral port and read it from [`Self::local_addr`].
    pub async fn bind(addr: impl ToSocketAddrs) -> std::io::Result<Self> {
        Ok(Self {
            listener: TcpListener::bind(addr).await?,
        })
    }

    pub fn from_listener(listener: TcpListener) -> Self {
        Self { listener }
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until the returned future is dropped, which also closes every open connection.
    pub async fn serve(self, handler: impl Handler) -> std::io::Result<()> {
        rsfx::testing::listening(self.listener.local_addr()?);
        let mut connections = JoinSet::new();
        loop {
            let (stream, remote) = tokio::select! {
                accepted = self.listener.accept() => accepted?,
                Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            };
            let handler = WithRemoteAddress {
                handler: handler.clone(),
                remote: RemoteAddress(remote),
            };
            connections.spawn(Self::serve_connection(stream, handler));
        }
    }

    /// Serves one connection that is already open, such as a socket a proxy handed over, until
    /// it closes.
    pub async fn serve_connection<S>(io: S, handler: impl Handler)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let service = service_fn(move |request: Request<hyper::body::Incoming>| {
            let handler = handler.clone();
            async move { Ok::<_, Infallible>(respond(handler, request.map(Body::from)).await) }
        });
        let connection = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(io), service)
            .with_upgrades();
        if let Err(error) = connection.await {
            tracing::debug!(%error, "http connection closed with an error");
        }
    }
}

#[derive(Clone)]
struct WithRemoteAddress<H> {
    handler: H,
    remote: RemoteAddress,
}

impl<H: Handler> Handler for WithRemoteAddress<H> {
    fn call(
        &self,
        mut request: Request<Body>,
    ) -> impl Future<Output = Response<Body>> + Send + 'static {
        request.extensions_mut().insert(self.remote);
        self.handler.call(request)
    }
}

async fn respond(handler: impl Handler, request: Request<Body>) -> Response<Body> {
    let span = http_trace_context::from_headers(request.headers())
        .map_or_else(Span::root, |parent| parent.child());
    let response = CatchUnwind(Box::pin(handler.call(request)));
    match tracer::with_span(span, response).await {
        Ok(response) => response,
        Err(()) => empty_response(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// A response with `status` and no body, as `HttpServerResponse.empty`.
pub fn empty_response(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

/// Turns a panic while polling into `Err(())`; the panic hook has already reported it.
struct CatchUnwind<F>(Pin<Box<F>>);

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, ()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = self.0.as_mut();
        match std::panic::catch_unwind(AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(_) => Poll::Ready(Err(())),
        }
    }
}
