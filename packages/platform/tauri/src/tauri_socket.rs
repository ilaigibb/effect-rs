//! Effect `Socket`s from the page to byte streams the app's Rust opens, for the TypeScript
//! `TauriSocket`. `socket_open` asks the opener registered for the name's first segment, then
//! sends what the stream reads down a Tauri [`Channel`] as raw bytes, and ends it with one JSON
//! message. `socket_write` takes a raw invoke body, the socket's id in a header; the page keeps
//! one write in flight, so they arrive in order.
//!
//! A socket belongs to its webview and closes as RPC connections do: when the page closes it,
//! reloads or navigates, or its window is destroyed. Its slot is taken before the opener runs, so
//! these cancel an open still under way too, and closing stops a write the stream is holding.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::FutureExt;
use futures_util::future::{self, BoxFuture, Either};
use serde_json::json;
use tauri::ipc::{Channel, InvokeBody, InvokeResponseBody, Request};
use tauri::{AppHandle, Runtime, State, Webview};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::{Semaphore, watch};

use crate::CallerWindow;
use crate::tauri_rpc_server::{NOT_APP_PAGE, Owned, is_app_page};

/// What a socket opener registered with [`Builder::socket`](crate::Builder::socket) is asked to
/// open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketRequest {
    /// The name after its first segment: `"3"` for `"core/3"`, empty for `"core"`.
    pub path: String,
    /// The window that opens it. A dev browser tab is no window, so it has none.
    pub window: Option<CallerWindow>,
}

pub(crate) trait ByteStream: AsyncRead + AsyncWrite + Send {}
impl<T: AsyncRead + AsyncWrite + Send> ByteStream for T {}

pub(crate) type Opened = Pin<Box<dyn ByteStream>>;

type Opener =
    Box<dyn Fn(SocketRequest) -> BoxFuture<'static, Result<Opened, String>> + Send + Sync>;

/// The streams the app lets its pages open: its openers by name, and the hosts `net` reaches.
#[derive(Default)]
pub(crate) struct Openers {
    by_name: HashMap<String, Opener>,
    net: HashSet<String>,
}

impl Openers {
    pub(crate) fn add<F, Fut, S, E>(&mut self, name: &str, open: F)
    where
        F: Fn(SocketRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<S, E>> + Send + 'static,
        S: AsyncRead + AsyncWrite + Send + 'static,
        E: std::fmt::Display,
    {
        assert!(
            !name.contains('/') && name != "net",
            "rsfx: a socket name is one segment and not `net`, but got `{name}`"
        );
        let opener: Opener = Box::new(move |request| {
            open(request)
                .map(|opened| {
                    opened
                        .map(|stream| Box::pin(stream) as Opened)
                        .map_err(|error| error.to_string())
                })
                .boxed()
        });
        self.by_name.insert(name.to_owned(), opener);
    }

    pub(crate) fn allow_net(&mut self, host: String) {
        self.net.insert(host);
    }

    pub(crate) async fn open(
        &self,
        name: &str,
        window: Option<CallerWindow>,
    ) -> Result<Opened, String> {
        let (first, path) = name.split_once('/').unwrap_or((name, ""));
        if first == "net" {
            if !self.net.contains(path) {
                return Err(format!(
                    "rsfx: the app does not let its pages connect to {path}. Fix: list it in the \
                     rsfx plugin's Builder::net"
                ));
            }
            let stream = tokio::net::TcpStream::connect(path).await;
            return stream
                .map(|stream| Box::pin(stream) as Opened)
                .map_err(|error| format!("rsfx: cannot connect to {path}: {error}"));
        }
        let Some(open) = self.by_name.get(first) else {
            return Err(format!(
                "rsfx: no socket opener named `{first}`. Fix: register one on the rsfx plugin with \
                 Builder::socket(\"{first}\", ..)"
            ));
        };
        let path = path.to_owned();
        open(SocketRequest { path, window }).await
    }
}

/// Rust stops reading a stream once this many bytes wait in the page unacked.
const WINDOW: usize = 1 << 20;
const CHUNK: usize = 64 << 10;
const ID_HEADER: &str = "rsfx-socket";
const CLOSED: &str = "the rsfx socket is closed";

pub(crate) struct Sockets {
    openers: Arc<Openers>,
    pub(crate) open: Owned<Slot>,
}

/// A socket's place in the registry, from before its opener runs.
pub(crate) struct Slot {
    // Dropped with the slot, which wakes everything working on the socket to stop.
    stop: watch::Sender<()>,
    socket: Option<Arc<OpenSocket>>,
}

struct OpenSocket {
    write: tokio::sync::Mutex<WriteHalf<Opened>>,
    credit: Arc<Semaphore>,
}

/// Resolves once the socket's slot is gone.
async fn stopped(mut stop: watch::Receiver<()>) {
    let _ = stop.changed().await;
}

impl Sockets {
    pub(crate) fn new(openers: Arc<Openers>) -> Self {
        Self {
            openers,
            open: Owned::default(),
        }
    }
}

#[tauri::command]
pub(crate) async fn socket_open<R: Runtime>(
    app: AppHandle<R>,
    webview: Webview<R>,
    sockets: State<'_, Sockets>,
    name: String,
    channel: Channel<InvokeResponseBody>,
) -> Result<u64, String> {
    let url = webview.url().map_err(|error| error.to_string())?;
    if !is_app_page(&app, &url) {
        return Err(NOT_APP_PAGE.to_owned());
    }
    let window = CallerWindow(webview.window().label().to_owned());
    let label = webview.label();
    let (stop, stop_signal) = watch::channel(());
    let id = sockets.open.insert(&webview, Slot { stop, socket: None });
    let opening = std::pin::pin!(sockets.openers.open(&name, Some(window)));
    let opened = match future::select(opening, std::pin::pin!(stopped(stop_signal.clone()))).await {
        Either::Left((opened, _)) => opened,
        Either::Right(_) => return Err(CLOSED.to_owned()),
    };
    let stream = opened.inspect_err(|_| sockets.open.remove(id, label))?;
    let (read, write) = tokio::io::split(stream);
    let credit = Arc::new(Semaphore::new(WINDOW));
    let socket = Arc::new(OpenSocket {
        write: tokio::sync::Mutex::new(write),
        credit: Arc::clone(&credit),
    });
    // The page may have closed it, or reloaded, while the opener ran.
    sockets
        .open
        .with(id, label, |slot| slot.socket = Some(socket))
        .ok_or(CLOSED)?;
    let remove = sockets.open.remover();
    tauri::async_runtime::spawn(async move {
        let reading = std::pin::pin!(read_to_page(read, &credit, &channel));
        if let Either::Right(_) =
            future::select(std::pin::pin!(stopped(stop_signal)), reading).await
        {
            remove(id);
        }
    });
    Ok(id)
}

/// Sends what `read` reads to the page until it ends, then `{}`, or `{ "error": .. }` if it fails.
async fn read_to_page(
    mut read: ReadHalf<Opened>,
    credit: &Semaphore,
    channel: &Channel<InvokeResponseBody>,
) {
    let mut buffer = vec![0; CHUNK];
    let end = loop {
        let length = match read.read(&mut buffer).await {
            Ok(0) => break json!({}),
            Ok(length) => length,
            Err(error) => break json!({ "error": error.to_string() }),
        };
        // `socket_ack` gives the credit back as the page reads.
        match credit.acquire_many(length as u32).await {
            Ok(permits) => permits.forget(),
            Err(_) => return,
        }
        let bytes = InvokeResponseBody::Raw(buffer[..length].to_vec());
        if channel.send(bytes).is_err() {
            return;
        }
    };
    let _ = channel.send(InvokeResponseBody::Json(end.to_string()));
}

#[tauri::command]
pub(crate) async fn socket_write<R: Runtime>(
    webview: Webview<R>,
    sockets: State<'_, Sockets>,
    request: Request<'_>,
) -> Result<(), String> {
    let id = request
        .headers()
        .get(ID_HEADER)
        .and_then(|id| id.to_str().ok()?.parse().ok())
        .ok_or("rsfx: socket_write needs the socket's id in its rsfx-socket header")?;
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("rsfx: socket_write takes raw bytes".to_owned());
    };
    let (socket, stop) = sockets
        .open
        .with(id, webview.label(), |slot| {
            Some((Arc::clone(slot.socket.as_ref()?), slot.stop.subscribe()))
        })
        .flatten()
        .ok_or(CLOSED)?;
    let writing = async {
        let mut write = socket.write.lock().await;
        write.write_all(bytes).await?;
        write.flush().await
    };
    match future::select(std::pin::pin!(writing), std::pin::pin!(stopped(stop))).await {
        Either::Left((written, _)) => written.map_err(|error| error.to_string()),
        Either::Right(_) => Err(CLOSED.to_owned()),
    }
}

/// The page read `bytes` more of what Rust sent.
#[tauri::command]
pub(crate) async fn socket_ack<R: Runtime>(
    webview: Webview<R>,
    sockets: State<'_, Sockets>,
    id: u64,
    bytes: usize,
) -> Result<(), String> {
    sockets
        .open
        .with(id, webview.label(), |slot| {
            let socket = slot.socket.as_ref()?;
            socket.credit.add_permits(bytes.min(WINDOW));
            Some(())
        })
        .flatten()
        .ok_or_else(|| CLOSED.to_owned())
}

#[tauri::command]
pub(crate) async fn socket_close<R: Runtime>(
    webview: Webview<R>,
    sockets: State<'_, Sockets>,
    id: u64,
) -> Result<(), String> {
    sockets.open.remove(id, webview.label());
    Ok(())
}
