extern crate rsfx_core as rsfx;

use rsfx::http::http::{Request, Response};
use rsfx::http::{Body, HttpClient, HttpServer};
use rsfx::tracer::{self, Span};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

/// Sends on drop, so the test sees when the server drops the handler future.
struct DropSignal(Option<oneshot::Sender<()>>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        let _ = self.0.take().unwrap().send(());
    }
}

#[tokio::test]
async fn a_client_disconnect_drops_the_handler() {
    let server = HttpServer::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let (started_tx, mut started) = mpsc::unbounded_channel();
    let (dropped_tx, dropped) = oneshot::channel();
    let dropped_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(dropped_tx)));
    tokio::spawn(server.serve(move |_: Request<Body>| {
        let signal = DropSignal(dropped_tx.lock().unwrap().take());
        let started = started_tx.clone();
        async move {
            let _signal = signal;
            started.send(()).unwrap();
            std::future::pending::<Response<Body>>().await
        }
    }));

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    started.recv().await.unwrap();
    drop(stream);
    dropped.await.unwrap();
}

#[tokio::test]
async fn the_trace_context_crosses_the_wire() {
    let server = HttpServer::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.serve(|_: Request<Body>| async {
        Response::new(Body::from(tracer::current_span().unwrap().trace_id))
    }));

    let parent = Span {
        trace_id: "4bf92f3577b34da6a3ce929d0e0e4736".into(),
        span_id: "00f067aa0ba902b7".into(),
        sampled: true,
        parent_span_id: None,
    };
    let request = Request::get(format!("http://{addr}/"))
        .body(Body::empty())
        .unwrap();
    let response = tracer::with_span(parent.clone(), HttpClient::new().execute(request))
        .await
        .unwrap();
    let body = response.into_body().bytes().await.unwrap();
    assert_eq!(body, parent.trace_id.as_bytes());
}

/// Effect serves an upgraded socket inside the request that asked for it, so in its span.
#[cfg(feature = "websocket")]
#[tokio::test]
async fn an_upgraded_socket_runs_in_the_requests_span() {
    use rsfx::http::WebSocketUpgrade;
    use rsfx::socket::Socket;

    let server = HttpServer::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let (spans_tx, mut spans) = mpsc::unbounded_channel();
    tokio::spawn(server.serve(move |mut request: Request<Body>| {
        let spans = spans_tx.clone();
        async move {
            let upgrade = WebSocketUpgrade::from_request(&mut request).unwrap();
            spans.send(tracer::current_span()).unwrap();
            upgrade.accept(move |_socket| async move {
                spans.send(tracer::current_span()).unwrap();
            })
        }
    }));

    let _socket = Socket::connect_websocket(&format!("ws://{addr}/"), [])
        .await
        .unwrap();
    let request = spans.recv().await.unwrap();
    assert!(request.is_some());
    assert_eq!(spans.recv().await.unwrap(), request);
}
