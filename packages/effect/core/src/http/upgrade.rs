//! Websocket upgrades, as `HttpServerRequest.upgrade` in Effect.

use std::future::Future;

use crate::socket::Socket;
use http::{Request, Response, StatusCode};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;

use crate::http::Body;

/// A request asking to switch its connection to a websocket.
pub struct WebSocketUpgrade {
    accept_key: String,
    on_upgrade: OnUpgrade,
}

impl WebSocketUpgrade {
    /// Takes the upgrade out of `request`. `None` when it has no `sec-websocket-key`.
    pub fn from_request(request: &mut Request<Body>) -> Option<Self> {
        let key = request.headers().get("sec-websocket-key")?;
        Some(Self {
            accept_key: crate::socket::websocket_accept_key(key.as_bytes()),
            on_upgrade: hyper::upgrade::on(request),
        })
    }

    /// Answers `101 Switching Protocols` and, once the client has switched, runs `serve` with
    /// the socket, in the request's span as Effect serves it inside the request.
    pub fn accept<F, Fut>(self, serve: F) -> Response<Body>
    where
        F: FnOnce(Socket) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let on_upgrade = self.on_upgrade;
        let run = async move {
            let Ok(upgraded) = on_upgrade.await else {
                return;
            };
            serve(Socket::accept_websocket(TokioIo::new(upgraded)).await).await;
        };
        match rsfx::tracer::current_span() {
            Some(span) => tokio::spawn(rsfx::tracer::with_span(span, run)),
            None => tokio::spawn(run),
        };
        Response::builder()
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-accept", self.accept_key)
            .body(Body::empty())
            .expect("valid response")
    }
}
