//! RPC over Tauri's IPC, for the TypeScript `TauriRpcClient`: `connect` opens a connection to
//! the app's server or the platform's and answers on a Tauri [`Channel`], which keeps the
//! replies' order; `send` hands it the client's messages in batches, in order. Streams wait for
//! an `Ack` per chunk, as over websockets.
//!
//! A connection belongs to the webview that opened it: `send` and `disconnect` from another one
//! find nothing. Only the app's own pages connect, so a window showing an outside page, such as a
//! sign-in window, gets nothing. A connection ends, interrupting its requests, when its client
//! disconnects, its page reloads or navigates, or its window is destroyed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rsfx_rpc::http::http::Extensions;
use rsfx_rpc::{Connection, ConnectionOptions, Outgoing, RpcServer};
use serde_json::Value;
use tauri::ipc::Channel;
use tauri::plugin::Plugin;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, RunEvent, Runtime, State, Url, Webview};

use crate::Builder;
use crate::services::file_system::OpenFiles;
use crate::tauri_services::{self, Hub, WithPlugins};

/// The label of the window a request came from, as [`RpcContext::client`] annotations. A dev
/// browser tab's requests have none.
///
/// [`RpcContext::client`]: rsfx_rpc::RpcContext::client
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerWindow(pub String);

pub(crate) struct Clients {
    app: RpcServer,
    platform: RpcServer,
    next_id: AtomicU64,
    open: Arc<Mutex<HashMap<u64, Client>>>,
}

struct Client {
    connection: Arc<Connection>,
    webview: String,
    window: String,
}

const CLOSED: &str = "the rsfx connection is closed";

impl Clients {
    fn get(&self, id: u64, webview: &str) -> Result<Arc<Connection>, String> {
        let open = self.open.lock().unwrap();
        match open.get(&id) {
            Some(client) if client.webview == webview => Ok(Arc::clone(&client.connection)),
            _ => Err(CLOSED.to_owned()),
        }
    }

    fn drop_where(&self, matches: impl Fn(&Client) -> bool) {
        // Dropped outside the lock: a connection's drop interrupts its requests.
        let dropped: Vec<Client> = {
            let mut open = self.open.lock().unwrap();
            let ids: Vec<u64> = open
                .iter()
                .filter(|(_, client)| matches(client))
                .map(|(id, _)| *id)
                .collect();
            ids.iter().filter_map(|id| open.remove(id)).collect()
        };
        drop(dropped);
    }
}

/// Annotations for a connection to the platform server: who calls, and the files it opens.
pub(crate) fn annotations(window: Option<String>) -> Extensions {
    let mut annotations = Extensions::new();
    if let Some(window) = window {
        annotations.insert(CallerWindow(window));
    }
    annotations.insert(Arc::new(OpenFiles::default()));
    annotations
}

/// Whether `url` is one of the app's own pages: its bundled assets, or the dev server in debug.
pub(crate) fn is_app_page<R: Runtime>(app: &AppHandle<R>, url: &Url) -> bool {
    let bundled = match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some("tauri.localhost"),
        _ => false,
    };
    bundled
        || cfg!(debug_assertions)
            && app
                .config()
                .build
                .dev_url
                .as_ref()
                .is_some_and(|dev| dev.origin() == url.origin())
}

pub(crate) fn plugin<R: Runtime>(builder: Builder) -> impl Plugin<R> {
    let Builder {
        app_server,
        dev_port,
        single_instance,
        deep_links,
    } = builder;
    let rsfx = tauri::plugin::Builder::new("rsfx")
        .invoke_handler(tauri::generate_handler![connect, send, disconnect])
        .register_asynchronous_uri_scheme_protocol(
            tauri_services::SCHEME,
            tauri_services::serve_file,
        )
        .setup(move |app, _| {
            // Debug builds also serve browser tabs of the dev URL.
            #[cfg(debug_assertions)]
            let dev = app.config().build.dev_url.clone().and_then(|url| {
                match crate::dev_server::DevServer::bind(dev_port, &url) {
                    Ok((dev, listener)) => Some((dev, listener, url)),
                    Err(error) => {
                        eprintln!(
                            "rsfx: cannot serve browser tabs on port {dev_port}: {error}. Fix: free the \
                             port, or move it with Builder::dev_port"
                        );
                        None
                    }
                }
            });
            #[cfg(debug_assertions)]
            let dev_file_base = dev.as_ref().map(|(dev, ..)| dev.file_base());
            #[cfg(not(debug_assertions))]
            let dev_file_base = {
                let _ = dev_port;
                None
            };
            let hub = Arc::new(Hub::new(dev_file_base));
            app.manage(Arc::clone(&hub));
            let platform = tauri_services::platform_server(app, Arc::clone(&hub));
            #[cfg(debug_assertions)]
            if let Some((dev, listener, url)) = dev {
                dev.start(listener, &url, app_server.clone(), platform.clone());
            }
            app.manage(Clients {
                app: app_server,
                platform,
                next_id: AtomicU64::new(0),
                open: Arc::default(),
            });
            if deep_links {
                tauri_services::listen_for_deep_links(app, &hub);
            }
            Ok(())
        })
        .on_page_load(|webview, payload| {
            if payload.event() == PageLoadEvent::Started {
                let label = webview.label();
                webview
                    .state::<Clients>()
                    .drop_where(|client| client.webview == label);
            }
        })
        .on_event(|app, event| {
            if let RunEvent::WindowEvent { label, event, .. } = event {
                if let tauri::WindowEvent::Destroyed = event {
                    app.state::<Clients>()
                        .drop_where(|client| &client.window == label);
                }
                app.state::<Arc<Hub>>().window_event(label, event);
            }
        })
        .build();
    WithPlugins::new(rsfx, single_instance, deep_links)
}

#[tauri::command]
async fn connect<R: Runtime>(
    app: AppHandle<R>,
    webview: Webview<R>,
    clients: State<'_, Clients>,
    server: String,
    channel: Channel<Value>,
) -> Result<u64, String> {
    let url = webview.url().map_err(|error| error.to_string())?;
    if !is_app_page(&app, &url) {
        return Err("rsfx serves the app's own pages only".to_owned());
    }
    let window = webview.window().label().to_owned();
    let (server, annotations) = match server.as_str() {
        "app" => {
            let mut annotations = Extensions::new();
            annotations.insert(CallerWindow(window.clone()));
            (&clients.app, annotations)
        }
        "platform" => (&clients.platform, annotations(Some(window.clone()))),
        other => return Err(format!("no rsfx server named {other}")),
    };
    let (connection, mut outbox) = server.connect(ConnectionOptions {
        supports_ack: true,
        supports_span_propagation: true,
        headers: Vec::new(),
        annotations,
    });
    let id = clients.next_id.fetch_add(1, Ordering::Relaxed);
    clients.open.lock().unwrap().insert(
        id,
        Client {
            connection: Arc::new(connection),
            webview: webview.label().to_owned(),
            window,
        },
    );
    let open = Arc::clone(&clients.open);
    tauri::async_runtime::spawn(async move {
        while let Some(outgoing) = outbox.recv().await {
            if let Outgoing::Message(message) = outgoing
                && channel.send(message).is_err()
            {
                let client = open.lock().unwrap().remove(&id);
                drop(client);
                return;
            }
        }
    });
    Ok(id)
}

/// Hands the connection a batch of client messages, in the order the client sent them.
#[tauri::command]
async fn send<R: Runtime>(
    webview: Webview<R>,
    clients: State<'_, Clients>,
    id: u64,
    messages: Vec<Value>,
) -> Result<(), String> {
    let connection = clients.get(id, webview.label())?;
    for message in messages {
        if connection.receive(message).is_break() {
            clients.drop_where(|client| Arc::ptr_eq(&client.connection, &connection));
            return Err(CLOSED.to_owned());
        }
    }
    Ok(())
}

#[tauri::command]
async fn disconnect<R: Runtime>(
    webview: Webview<R>,
    clients: State<'_, Clients>,
    id: u64,
) -> Result<(), String> {
    let label = webview.label();
    let client = {
        let mut open = clients.open.lock().unwrap();
        match open.get(&id) {
            Some(client) if client.webview == label => open.remove(&id),
            _ => None,
        }
    };
    drop(client);
    Ok(())
}
