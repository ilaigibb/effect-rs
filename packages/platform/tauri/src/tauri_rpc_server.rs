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

use rsfx::http::http::Extensions;
use rsfx::rpc::{Connection, ConnectionOptions, Outgoing, RpcServer};
use serde_json::Value;
use tauri::ipc::Channel;
use tauri::plugin::Plugin;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, RunEvent, Runtime, State, Url, Webview};

use crate::Builder;
use crate::services::file_system::OpenFiles;
use crate::tauri_services::{self, Hub, WithPlugins};
use crate::tauri_socket::{self, Sockets};

/// The label of the window a request came from, as [`RpcContext::client`] annotations. A dev
/// browser tab's requests have none.
///
/// [`RpcContext::client`]: rsfx::rpc::RpcContext::client
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerWindow(pub String);

pub(crate) struct Clients {
    app: RpcServer,
    platform: RpcServer,
    open: Owned<Arc<Connection>>,
}

const CLOSED: &str = "the rsfx connection is closed";
pub(crate) const NOT_APP_PAGE: &str = "rsfx serves the app's own pages only";

/// What the pages opened, each kept by the webview that opened it, so another page finds
/// nothing. Values drop outside the lock: dropping a connection interrupts its requests.
pub(crate) struct Owned<T> {
    next_id: AtomicU64,
    open: Arc<Mutex<HashMap<u64, Entry<T>>>>,
}

struct Entry<T> {
    value: T,
    webview: String,
    window: String,
}

impl<T> Default for Owned<T> {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            open: Arc::default(),
        }
    }
}

impl<T: Clone> Owned<T> {
    pub(crate) fn get(&self, id: u64, webview: &str) -> Option<T> {
        self.with(id, webview, |value| value.clone())
    }
}

impl<T> Owned<T> {
    pub(crate) fn insert<R: Runtime>(&self, webview: &Webview<R>, value: T) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let entry = Entry {
            value,
            webview: webview.label().to_owned(),
            window: webview.window().label().to_owned(),
        };
        self.open.lock().unwrap().insert(id, entry);
        id
    }

    /// Runs `f` on `id`'s value, if `webview` opened it.
    pub(crate) fn with<U>(&self, id: u64, webview: &str, f: impl FnOnce(&mut T) -> U) -> Option<U> {
        let mut open = self.open.lock().unwrap();
        open.get_mut(&id)
            .filter(|entry| entry.webview == webview)
            .map(|entry| f(&mut entry.value))
    }

    /// Removes `id`, if `webview` opened it.
    pub(crate) fn remove(&self, id: u64, webview: &str) {
        let removed = {
            let mut open = self.open.lock().unwrap();
            match open.get(&id) {
                Some(entry) if entry.webview == webview => open.remove(&id),
                _ => None,
            }
        };
        drop(removed);
    }

    /// A handle that removes entries from a task that outlives the command.
    pub(crate) fn remover(&self) -> impl Fn(u64) + Send + 'static
    where
        T: Send + 'static,
    {
        let open = Arc::clone(&self.open);
        move |id| {
            let removed = open.lock().unwrap().remove(&id);
            drop(removed);
        }
    }

    fn drop_where(&self, matches: impl Fn(&Entry<T>) -> bool) {
        let dropped: Vec<Entry<T>> = {
            let mut open = self.open.lock().unwrap();
            let ids: Vec<u64> = open
                .iter()
                .filter(|(_, entry)| matches(entry))
                .map(|(id, _)| *id)
                .collect();
            ids.iter().filter_map(|id| open.remove(id)).collect()
        };
        drop(dropped);
    }

    pub(crate) fn drop_webview(&self, label: &str) {
        self.drop_where(|entry| entry.webview == label);
    }

    pub(crate) fn drop_window(&self, label: &str) {
        self.drop_where(|entry| entry.window == label);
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
        openers,
        persistence,
        key_value_store,
    } = builder;
    let openers = Arc::new(openers);
    let rsfx = tauri::plugin::Builder::new("rsfx")
        .invoke_handler(tauri::generate_handler![
            connect,
            send,
            disconnect,
            tauri_socket::socket_open,
            tauri_socket::socket_write,
            tauri_socket::socket_ack,
            tauri_socket::socket_close,
        ])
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
                            "rsfx: cannot serve browser tabs on port {dev_port}: {error}. Fix: free the                              port, or move it with Builder::dev_port"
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
            app.manage(persistence.clone());
            app.manage(key_value_store.clone());
            let platform = tauri_services::platform_server(
                app,
                Arc::clone(&hub),
                persistence,
                key_value_store,
            );
            #[cfg(debug_assertions)]
            if let Some((dev, listener, url)) = dev {
                let servers = (app_server.clone(), platform.clone());
                dev.start(listener, &url, servers, Arc::clone(&openers));
            }
            app.manage(Clients {
                app: app_server,
                platform,
                open: Owned::default(),
            });
            app.manage(Sockets::new(openers));
            if deep_links {
                tauri_services::listen_for_deep_links(app, &hub);
            }
            Ok(())
        })
        .on_page_load(|webview, payload| {
            if payload.event() == PageLoadEvent::Started {
                let label = webview.label();
                webview.state::<Clients>().open.drop_webview(label);
                webview.state::<Sockets>().open.drop_webview(label);
            }
        })
        .on_event(|app, event| {
            if let RunEvent::WindowEvent { label, event, .. } = event {
                if let tauri::WindowEvent::Destroyed = event {
                    app.state::<Clients>().open.drop_window(label);
                    app.state::<Sockets>().open.drop_window(label);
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
        return Err(NOT_APP_PAGE.to_owned());
    }
    let window = webview.window().label().to_owned();
    let (server, annotations) = match server.as_str() {
        "app" => {
            let mut annotations = Extensions::new();
            annotations.insert(CallerWindow(window));
            (&clients.app, annotations)
        }
        "platform" => (&clients.platform, annotations(Some(window))),
        other => return Err(format!("no rsfx server named {other}")),
    };
    let (connection, mut outbox) = server.connect(ConnectionOptions {
        supports_ack: true,
        supports_span_propagation: true,
        headers: Vec::new(),
        annotations,
    });
    let id = clients.open.insert(&webview, Arc::new(connection));
    let remove = clients.open.remover();
    tauri::async_runtime::spawn(async move {
        while let Some(outgoing) = outbox.recv().await {
            if let Outgoing::Message(message) = outgoing
                && channel.send(message).is_err()
            {
                return remove(id);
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
    let connection = clients.open.get(id, webview.label()).ok_or(CLOSED)?;
    for message in messages {
        if connection.receive(message).is_break() {
            clients.open.remove(id, webview.label());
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
    clients.open.remove(id, webview.label());
    Ok(())
}
