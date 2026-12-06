//! Serves RPC routes over HTTP and websockets on one listener, as `HttpRouter.serve` with
//! `RpcServer.layerProtocolHttp` and `layerProtocolWebsocket` in Effect.
//!
//! This is the least HTTP server RPC needs. It moves to `rsfx-http` once that crate has one.

use std::sync::Arc;

use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use super::http::{Body, full, serve_post};
use crate::{RpcServer, Serialization};

#[derive(Clone)]
enum Protocol {
    Http,
    #[cfg(feature = "websocket")]
    Websocket,
}

#[derive(Clone)]
struct Route {
    path: String,
    protocol: Protocol,
    server: RpcServer,
    serialization: Serialization,
}

/// The RPC routes of one HTTP server.
#[derive(Clone, Default)]
pub struct Routes {
    routes: Arc<Vec<Route>>,
}

impl Routes {
    pub fn new() -> Self {
        Self::default()
    }

    fn with(mut self, route: Route) -> Self {
        Arc::make_mut(&mut self.routes).push(route);
        self
    }

    /// Answers RPC POSTs at `path`.
    pub fn http(
        self,
        path: impl Into<String>,
        server: RpcServer,
        serialization: Serialization,
    ) -> Self {
        self.with(Route {
            path: path.into(),
            protocol: Protocol::Http,
            server,
            serialization,
        })
    }

    /// Upgrades GETs at `path` to RPC websockets.
    #[cfg(feature = "websocket")]
    pub fn websocket(
        self,
        path: impl Into<String>,
        server: RpcServer,
        serialization: Serialization,
    ) -> Self {
        self.with(Route {
            path: path.into(),
            protocol: Protocol::Websocket,
            server,
            serialization,
        })
    }
}

/// Serves `routes` on `listener` until the listener fails.
pub async fn serve(listener: TcpListener, routes: Routes) -> std::io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let routes = routes.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |request| {
                let routes = routes.clone();
                async move { Ok::<_, std::convert::Infallible>(route(&routes, request).await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

fn status(code: StatusCode) -> Response<Body> {
    Response::builder()
        .status(code)
        .body(full(""))
        .expect("valid response")
}

fn header_pairs(request: &Request<Incoming>) -> Vec<(String, String)> {
    request
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect()
}

async fn route(routes: &Routes, request: Request<Incoming>) -> Response<Body> {
    // Effect's router ignores a trailing slash, and its HTTP RPC client always sends one.
    let path = request.uri().path();
    let path = path
        .strip_suffix('/')
        .filter(|path| !path.is_empty())
        .unwrap_or(path);
    let Some(route) = routes.routes.iter().find(|route| route.path == path) else {
        return status(StatusCode::NOT_FOUND);
    };
    let headers = header_pairs(&request);
    match (&route.protocol, request.method()) {
        (Protocol::Http, &Method::POST) => {
            let Ok(body) = request.into_body().collect().await else {
                return status(StatusCode::BAD_REQUEST);
            };
            let body = String::from_utf8_lossy(&body.to_bytes()).into_owned();
            serve_post(route.server.clone(), route.serialization, headers, body).await
        }
        #[cfg(feature = "websocket")]
        (Protocol::Websocket, &Method::GET) => upgrade(route.clone(), headers, request),
        _ => status(StatusCode::METHOD_NOT_ALLOWED),
    }
}

#[cfg(feature = "websocket")]
fn upgrade(
    route: Route,
    headers: Vec<(String, String)>,
    mut request: Request<Incoming>,
) -> Response<Body> {
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
    use tokio_tungstenite::tungstenite::protocol::Role;

    let Some(key) = request
        .headers()
        .get("sec-websocket-key")
        .map(|key| derive_accept_key(key.as_bytes()))
    else {
        return status(StatusCode::BAD_REQUEST);
    };
    let upgraded = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        let Ok(upgraded) = upgraded.await else { return };
        let socket =
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
        super::socket::serve_socket(route.server, socket, route.serialization, headers).await;
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-accept", key)
        .body(full(""))
        .expect("valid response")
}
