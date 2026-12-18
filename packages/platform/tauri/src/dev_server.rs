//! Debug builds only: the same RPC on a localhost websocket, so the dev URL works in a browser
//! tab as in the window. `/app` and `/platform` are the two servers, `/socket?name=` a
//! `TauriSocket` as binary messages, and `/files/<secret>/<path>` stands in for the custom
//! protocol.
//!
//! Browsers apply no CORS to websockets, and these services read files, so a connection needs
//! a dev page's origin and a secret made fresh each run. The secret reaches the tab through the
//! dev server that serves the page: this writes it to [`handoff_file`], and
//! `@rsfx/platform-tauri/vite` puts it in the pages served on the dev URL's host.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::StreamExt;
use rsfx::http::http::{HeaderValue, Request, Response, StatusCode, header};
use rsfx::http::{Body, Handler, HttpServer, WebSocketUpgrade, empty_response};
use rsfx::rpc::{RpcSerialization, RpcServer};
use rsfx::socket::{CloseEvent, Frame, Socket};
use tauri::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::services::file_server;
use crate::tauri_rpc_server::annotations;
use crate::tauri_socket::{Opened, Openers};

/// Where the secret for the dev pages on `host` and `page_port` waits for the Vite plugin, which
/// reads the same path: `rsfx-dev/<page port>/<host>.json` in a folder only this user can read,
/// the runtime folder on Linux, else the temp folder (per user on Windows and macOS). Keyed by
/// host, so apps with their own dev hosts (`alice.localhost`, `bob.localhost`) share a dev server.
pub fn handoff_file(host: &str, page_port: u16) -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| cfg!(unix) && !dir.is_empty());
    // As the Vite plugin spells it: an IPv6 host's colons cannot be in a Windows file name.
    let host: String = host
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '.' | '-' => c,
            _ => '_',
        })
        .collect();
    runtime
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("rsfx-dev")
        .join(page_port.to_string())
        .join(format!("{host}.json"))
}

/// Writes the handoff readable by this user alone.
fn write_handoff(file: &std::path::Path, handoff: &str) -> std::io::Result<()> {
    let mut folder = std::fs::DirBuilder::new();
    folder.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        folder.mode(0o700);
        options.mode(0o600);
    }
    if let Some(parent) = file.parent() {
        folder.create(parent)?;
    }
    std::io::Write::write_all(&mut options.open(file)?, handoff.as_bytes())
}

#[derive(Clone)]
pub(crate) struct DevServer {
    port: u16,
    dev_url: Url,
    secret: String,
}

impl DevServer {
    fn new(port: u16, dev_url: &Url) -> Self {
        let mut bytes = [0u8; 24];
        getrandom::fill(&mut bytes).expect("the OS gives random bytes");
        Self {
            port,
            dev_url: dev_url.clone(),
            secret: bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
        }
    }

    /// Listens on `127.0.0.1:port`, `0` for any free port.
    pub fn bind(port: u16, dev_url: &Url) -> std::io::Result<(Self, std::net::TcpListener)> {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        Ok((Self::new(port, dev_url), listener))
    }

    /// What `FileUrls` puts before a path in a browser tab.
    pub fn file_base(&self) -> String {
        format!("http://127.0.0.1:{}/files/{}/", self.port, self.secret)
    }

    /// Serves until the app exits, after handing the secret to the dev page.
    pub fn start(
        self,
        listener: std::net::TcpListener,
        dev_url: &Url,
        (app, platform): (RpcServer, RpcServer),
        openers: Arc<Openers>,
    ) {
        if let (Some(host), Some(page_port)) = (dev_url.host_str(), dev_url.port_or_known_default())
        {
            let file = handoff_file(host, page_port);
            let handoff = serde_json::json!({ "port": self.port, "secret": self.secret });
            if let Err(error) = write_handoff(&file, &handoff.to_string()) {
                eprintln!(
                    "rsfx: cannot hand the dev secret to {}: {error}",
                    file.display()
                );
            }
        }
        let handler = self.handler(app, platform, openers);
        tauri::async_runtime::spawn(async move {
            let served = match tokio::net::TcpListener::from_std(listener) {
                Ok(listener) => HttpServer::from_listener(listener).serve(handler).await,
                Err(error) => Err(error),
            };
            if let Err(error) = served {
                eprintln!("rsfx: the dev server stopped: {error}");
            }
        });
    }

    fn handler(self, app: RpcServer, platform: RpcServer, openers: Arc<Openers>) -> impl Handler {
        let app = app.websocket_handler(RpcSerialization::Json);
        let platform = platform.websocket_handler(RpcSerialization::Json);
        move |mut request: Request<Body>| {
            let (app, platform) = (app.clone(), platform.clone());
            let openers = Arc::clone(&openers);
            let files = format!("/files/{}/", self.secret);
            let allowed = self.allowed(&request);
            let reader = self.dev_origin(&request).cloned();
            async move {
                let path = request.uri().path().to_owned();
                if let Some(file) = path.strip_prefix(&files) {
                    return match file_server::path_of(file) {
                        Some(file) => serve_file(file, request, reader).await,
                        None => empty_response(StatusCode::NOT_FOUND),
                    };
                }
                if !allowed {
                    return empty_response(StatusCode::FORBIDDEN);
                }
                match path.as_str() {
                    "/app" => app.call(request).await,
                    "/platform" => {
                        request.extensions_mut().extend(annotations(None));
                        platform.call(request).await
                    }
                    "/socket" => open_socket(&openers, request).await,
                    _ => empty_response(StatusCode::NOT_FOUND),
                }
            }
        }
    }

    /// A websocket from a dev page: its `Origin`, and the run's secret in `?secret=`.
    fn allowed(&self, request: &Request<Body>) -> bool {
        let origin = self.dev_origin(request).is_some();
        let secret = request.uri().query().is_some_and(|query| {
            query
                .split('&')
                .any(|pair| pair.strip_prefix("secret=") == Some(self.secret.as_str()))
        });
        origin && secret
    }

    /// The request's `Origin`, when a dev page sent it.
    fn dev_origin<'a>(&self, request: &'a Request<Body>) -> Option<&'a HeaderValue> {
        request.headers().get(header::ORIGIN).filter(|origin| {
            origin
                .to_str()
                .ok()
                .and_then(|origin| Url::parse(origin).ok())
                .is_some_and(|origin| self.is_dev_page(&origin))
        })
    }

    /// The dev URL's origin, or another `*.localhost` on its port: browsers resolve those to this
    /// machine, so the page came from the same dev server, under the name a tab chose.
    fn is_dev_page(&self, origin: &Url) -> bool {
        let dev = &self.dev_url;
        origin.origin() == dev.origin()
            || (origin.scheme() == dev.scheme()
                && origin.port_or_known_default() == dev.port_or_known_default()
                && origin
                    .host_str()
                    .is_some_and(|host| host.ends_with(".localhost")))
    }
}

/// A `TauriSocket` in a tab. The opener runs before the upgrade, so its failure fails the open;
/// a browser hides why, so the app's terminal shows it.
async fn open_socket(openers: &Openers, mut request: Request<Body>) -> Response<Body> {
    let Some(upgrade) = WebSocketUpgrade::from_request(&mut request) else {
        return empty_response(StatusCode::BAD_REQUEST);
    };
    let query = Url::parse(&format!("http://127.0.0.1{}", request.uri())).ok();
    let name = query.and_then(|url| {
        url.query_pairs()
            .find_map(|(key, value)| (key == "name").then(|| value.into_owned()))
    });
    match openers.open(&name.unwrap_or_default(), None).await {
        Ok(stream) => upgrade.accept(move |socket| relay(socket, stream)),
        Err(error) => {
            eprintln!("{error}");
            empty_response(StatusCode::NOT_FOUND)
        }
    }
}

/// Copies bytes both ways until either side ends, then drops both.
async fn relay(socket: Socket, stream: Opened) {
    let (mut frames, mut writer) = socket.split();
    let (mut read, mut write) = tokio::io::split(stream);
    let up = async {
        while let Some(Ok(frame)) = frames.next().await {
            let bytes = match &frame {
                Frame::Binary(bytes) => &bytes[..],
                Frame::Text(text) => text.as_bytes(),
            };
            // An opener may hand back a buffered stream, which holds a small write until flushed.
            if write.write_all(bytes).await.is_err() || write.flush().await.is_err() {
                return;
            }
        }
    };
    let down = async {
        let mut buffer = vec![0; 64 << 10];
        let close = loop {
            let length = match read.read(&mut buffer).await {
                Ok(0) => break CloseEvent::default(),
                Ok(length) => length,
                // 1011, an error rather than an end. A close reason holds 123 bytes, so the
                // terminal gets the message.
                Err(error) => {
                    eprintln!("rsfx: a socket's stream failed: {error}");
                    break CloseEvent::new(1011, "the stream failed");
                }
            };
            let frame = Frame::Binary(buffer[..length].to_vec().into());
            if writer.write(frame).await.is_err() {
                return;
            }
        };
        let _ = writer.close(close).await;
    };
    futures_util::future::select(std::pin::pin!(up), std::pin::pin!(down)).await;
}

async fn serve_file(
    path: String,
    request: Request<Body>,
    reader: Option<HeaderValue>,
) -> Response<Body> {
    let headers = request.headers().clone();
    let response = tokio::task::spawn_blocking(move || {
        file_server::serve(std::path::Path::new(&path), &headers, reader.as_ref())
    })
    .await;
    match response {
        Ok(response) => response.map(Body::from),
        Err(_) => empty_response(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsfx::rpc::{rpc, rpc_group};
    use serde::{Deserialize, Serialize};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[rpc]
    #[derive(Serialize, Deserialize)]
    struct Ping;

    rpc_group!(struct Pings { Ping });

    /// The status line the dev server answers a websocket upgrade with.
    async fn upgrade(port: u16, path: &str, origin: Option<&str>) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let origin = origin.map_or(String::new(), |origin| format!("Origin: {origin}\r\n"));
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{origin}\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = vec![0; 64];
        let read = stream.read(&mut response).await.unwrap();
        let response = String::from_utf8_lossy(&response[..read]).into_owned();
        response.lines().next().unwrap_or_default().to_owned()
    }

    #[tokio::test]
    async fn refuses_a_connection_without_the_secret_or_from_another_origin() {
        let dev = DevServer::new(0, &Url::parse("http://localhost:1420").unwrap());
        let secret = dev.secret.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = RpcServer::builder::<Pings>()
            .handle(|_: Ping, _| async { Ok(()) })
            .build()
            .unwrap();
        let handler = dev.handler(server.clone(), server, Arc::default());
        tokio::spawn(HttpServer::from_listener(listener).serve(handler));
        let page = Some("http://localhost:1420");
        let good = format!("/platform?secret={secret}");

        assert!(upgrade(port, &good, page).await.contains("101"));
        let named = Some("http://alice.localhost:1420");
        assert!(upgrade(port, &good, named).await.contains("101"));
        assert!(upgrade(port, "/platform", page).await.contains("403"));
        assert!(
            upgrade(port, "/platform?secret=wrong", page)
                .await
                .contains("403")
        );
        assert!(
            upgrade(port, &good, Some("http://evil.example"))
                .await
                .contains("403")
        );
        assert!(
            upgrade(port, &good, Some("http://localhost:1421"))
                .await
                .contains("403")
        );
        for origin in [
            "http://alice.localhost:1421",
            "https://alice.localhost:1420",
            "http://alice.localhost.evil.example:1420",
            "http://localhost.evil.example:1420",
        ] {
            assert!(upgrade(port, &good, Some(origin)).await.contains("403"));
        }
        assert!(upgrade(port, &good, None).await.contains("403"));
    }

    #[tokio::test]
    async fn lets_only_a_dev_page_read_a_file() {
        let dev = DevServer::new(0, &Url::parse("http://localhost:1420").unwrap());
        let file = std::env::temp_dir().join(format!("rsfx-dev-file-{}.png", dev.secret));
        std::fs::write(&file, b"png").unwrap();
        let encoded: String = file
            .to_string_lossy()
            .bytes()
            .map(|byte| format!("%{byte:02X}"))
            .collect();
        let path = format!("/files/{}/{encoded}", dev.secret);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = RpcServer::builder::<Pings>()
            .handle(|_: Ping, _| async { Ok(()) })
            .build()
            .unwrap();
        let handler = dev.handler(server.clone(), server, Arc::default());
        tokio::spawn(HttpServer::from_listener(listener).serve(handler));
        let get = |origin: &'static str| {
            let path = path.clone();
            async move {
                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                let request = format!(
                    "GET {path} HTTP/1.1
Host: 127.0.0.1
Origin: {origin}
Connection: close

"
                );
                stream.write_all(request.as_bytes()).await.unwrap();
                let mut response = String::new();
                stream.read_to_string(&mut response).await.unwrap();
                response.to_ascii_lowercase()
            }
        };

        let page = get("http://alice.localhost:1420").await;
        assert!(page.starts_with("http/1.1 200"));
        assert!(page.contains("access-control-allow-origin: http://alice.localhost:1420"));
        let other = get("http://evil.example").await;
        assert!(other.starts_with("http/1.1 200"));
        assert!(!other.contains("access-control-allow-origin"));
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn apps_on_one_dev_server_hand_off_apart() {
        let alice = handoff_file("alice.localhost", 1420);
        assert_ne!(alice, handoff_file("bob.localhost", 1420));
        assert_ne!(alice, handoff_file("alice.localhost", 1421));
        assert!(alice.ends_with("1420/alice.localhost.json"));
        assert!(handoff_file("[::1]", 1420).ends_with("1420/___1_.json"));
    }
}
