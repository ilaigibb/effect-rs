//! The platform server: [`services`](crate::services) wired to their RPCs, and what needs Tauri
//! (dialogs, opening links, the calling window, app events, the file protocol) done through
//! Tauri's and its official plugins' Rust APIs.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures_util::{Stream, StreamExt, stream};
use rsfx::persistence::{BackingPersistence, KeyValueStore, KeyValueStoreError, PersistenceError};
use rsfx::rpc::{Failure, RpcContext, RpcServer, RpcServerBuilder};
use rsfx::schema::Uint8Array;
use tauri::ipc::Invoke;
use tauri::plugin::{Plugin, TauriPlugin};
use tauri::webview::PageLoadPayload;
use tauri::{
    AppHandle, Manager, RunEvent, Runtime, UriSchemeContext, UriSchemeResponder, Url, Webview,
    WebviewWindow, Window,
};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{broadcast, oneshot};

use crate::services::file_system::{self as fs, OpenFiles};
use crate::services::{file_server, http_client};
use crate::tauri_rpc_server::{CallerWindow, is_app_page};
use crate::tauri_rpcs::*;

/// The custom protocol serving files: `rsfx://localhost/<path>`, or `http://rsfx.localhost/<path>`
/// where the webview needs http (Windows).
pub(crate) const SCHEME: &str = "rsfx";

/// App and window events, fanned out to every stream that asked for them.
pub(crate) struct Hub {
    app: broadcast::Sender<AppEvent>,
    windows: broadcast::Sender<(String, WindowEvent)>,
    /// The deep links the app was launched with, which every new `App.events` gets first.
    launched_with: Mutex<Vec<String>>,
    /// The dev server's file base, for browser tabs.
    dev_file_base: Option<String>,
}

impl Hub {
    pub fn new(dev_file_base: Option<String>) -> Self {
        Self {
            app: broadcast::channel(64).0,
            windows: broadcast::channel(256).0,
            launched_with: Mutex::default(),
            dev_file_base,
        }
    }

    pub fn window_event(&self, label: &str, event: &tauri::WindowEvent) {
        let event = match event {
            tauri::WindowEvent::Focused(focused) => WindowEvent::Focused { focused: *focused },
            tauri::WindowEvent::Resized(_) => WindowEvent::Resized {},
            tauri::WindowEvent::CloseRequested { .. } => WindowEvent::CloseRequested {},
            _ => return,
        };
        let _ = self.windows.send((label.to_owned(), event));
    }

    fn app_event(&self, event: AppEvent) {
        let _ = self.app.send(event);
    }
}

/// The plugin `rsfx` and the official plugins it owns: single-instance and deep-link. Tauri holds
/// its plugin store while a plugin sets up, so `rsfx` can't add them then; it runs them itself, and
/// their commands stay unreachable. Dialogs and opening use the app's own dialog and opener
/// plugins, which the app may also want for itself, and a plugin set up twice runs twice.
pub(crate) struct WithPlugins<R: Runtime> {
    /// Set up in order, `rsfx` last. Single-instance goes first: a second launch exits there.
    plugins: Vec<Box<dyn Plugin<R>>>,
}

impl<R: Runtime> WithPlugins<R> {
    pub fn new(rsfx: TauriPlugin<R>, single_instance: bool, deep_links: bool) -> Self {
        let mut plugins: Vec<Box<dyn Plugin<R>>> = Vec::new();
        if single_instance {
            plugins.push(Box::new(tauri_plugin_single_instance::init(
                |app, args, cwd| {
                    if let Some(hub) = app.try_state::<Arc<Hub>>() {
                        hub.app_event(AppEvent::OpenedAgain { args, cwd });
                    }
                },
            )));
        }
        if deep_links {
            plugins.push(Box::new(tauri_plugin_deep_link::init()));
        }
        plugins.push(Box::new(rsfx));
        Self { plugins }
    }
}

impl<R: Runtime> Plugin<R> for WithPlugins<R> {
    fn name(&self) -> &'static str {
        "rsfx"
    }

    fn initialize(
        &mut self,
        app: &AppHandle<R>,
        _: serde_json::Value,
    ) -> Result<(), Box<dyn std::error::Error>> {
        for plugin in &mut self.plugins {
            let config = app.config().plugins.0.get(plugin.name()).cloned();
            plugin.initialize(app, config.unwrap_or_default())?;
        }
        Ok(())
    }

    fn window_created(&mut self, window: Window<R>) {
        for plugin in &mut self.plugins {
            plugin.window_created(window.clone());
        }
    }

    fn webview_created(&mut self, webview: Webview<R>) {
        for plugin in &mut self.plugins {
            plugin.webview_created(webview.clone());
        }
    }

    fn on_navigation(&mut self, webview: &Webview<R>, url: &Url) -> bool {
        self.plugins
            .iter_mut()
            .all(|plugin| plugin.on_navigation(webview, url))
    }

    fn on_page_load(&mut self, webview: &Webview<R>, payload: &PageLoadPayload<'_>) {
        for plugin in &mut self.plugins {
            plugin.on_page_load(webview, payload);
        }
    }

    fn on_event(&mut self, app: &AppHandle<R>, event: &RunEvent) {
        // Every plugin is set up by now, whatever order the app added them in.
        if let RunEvent::Ready = event {
            expect_app_plugins(app);
        }
        for plugin in &mut self.plugins {
            plugin.on_event(app, event);
        }
    }

    fn extend_api(&mut self, invoke: Invoke<R>) -> bool {
        let rsfx = self.plugins.last_mut().expect("rsfx is last");
        rsfx.extend_api(invoke)
    }
}

/// Fails at startup, not at the first dialog, when the app lacks a plugin the services use.
fn expect_app_plugins<R: Runtime>(app: &AppHandle<R>) {
    assert!(
        app.try_state::<tauri_plugin_dialog::Dialog<R>>().is_some(),
        "rsfx: add `tauri_plugin_dialog::init()` to the app, which `Dialog` uses"
    );
    assert!(
        app.try_state::<tauri_plugin_opener::Opener<R>>().is_some(),
        "rsfx: add `tauri_plugin_opener::init()` to the app, which `Opener` uses"
    );
}

/// Hands deep links to `App.events`: the ones the app launched with, then each one opened.
pub(crate) fn listen_for_deep_links<R: Runtime>(app: &AppHandle<R>, hub: &Arc<Hub>) {
    let deep_link = app.deep_link();
    // A dev build is not installed, so it registers its schemes itself.
    #[cfg(all(debug_assertions, any(windows, target_os = "linux")))]
    if let Err(error) = deep_link.register_all() {
        eprintln!("rsfx: cannot register the app's deep link schemes: {error}");
    }
    if let Ok(Some(urls)) = deep_link.get_current() {
        *hub.launched_with.lock().unwrap() = urls.iter().map(ToString::to_string).collect();
    }
    let hub = Arc::clone(hub);
    deep_link.on_open_url(move |event| {
        for url in event.urls() {
            hub.app_event(AppEvent::DeepLink {
                url: url.to_string(),
            });
        }
    });
}

fn files(context: &RpcContext) -> Arc<OpenFiles> {
    Arc::clone(
        context
            .client()
            .get::<Arc<OpenFiles>>()
            .expect("every platform connection is annotated with its open files"),
    )
}

fn window<R: Runtime>(
    app: &AppHandle<R>,
    context: &RpcContext,
) -> Result<WebviewWindow<R>, WindowFailure> {
    let Some(CallerWindow(label)) = context.client().get::<CallerWindow>() else {
        return Err(WindowFailure {
            description: "a browser tab has no window".into(),
        });
    };
    app.get_webview_window(label).ok_or_else(|| WindowFailure {
        description: format!("the window {label} is gone"),
    })
}

fn window_failure(error: tauri::Error) -> WindowFailure {
    WindowFailure {
        description: error.to_string(),
    }
}

/// Runs `f` on the calling window.
async fn on_window<R: Runtime>(
    app: AppHandle<R>,
    context: RpcContext,
    f: impl FnOnce(WebviewWindow<R>) -> tauri::Result<()>,
) -> Result<(), Failure<WindowFailure>> {
    Ok(f(window(&app, &context)?).map_err(window_failure)?)
}

/// A handler's result from a typed one: its error is the RPC's own, never a defect.
async fn typed<T, E>(result: impl Future<Output = Result<T, E>>) -> Result<T, Failure<E>> {
    Ok(result.await?)
}

fn kv<T>(result: Result<T, KeyValueStoreError>) -> Result<T, Failure<KeyValueStoreFailure>> {
    result.map_err(|error| {
        Failure::Fail(KeyValueStoreFailure {
            message: error.message,
            method: error.method.to_owned(),
            key: error.key,
        })
    })
}

fn persisted<T>(result: Result<T, PersistenceError>) -> Result<T, Failure<PersistenceFailure>> {
    result.map_err(|error| {
        Failure::Fail(PersistenceFailure {
            message: match error.cause {
                Some(cause) => format!("{}: {cause}", error.message),
                None => error.message,
            },
        })
    })
}

/// The page's `TauriPersistence`, answered by `persistence`.
fn persistence_handlers(
    builder: RpcServerBuilder<TauriRpcs>,
    persistence: BackingPersistence,
) -> RpcServerBuilder<TauriRpcs> {
    let (get, set, remove) = (
        persistence.clone(),
        persistence.clone(),
        persistence.clone(),
    );
    builder
        .handle(
            move |PersistenceGetMany {
                      store_id,
                      keys,
                      now,
                  },
                  _| {
                let store = get.make(&store_id);
                async move { persisted(store.get_many_at(&keys, now).await) }
            },
        )
        .handle(move |PersistenceSetMany { store_id, entries }, _| {
            let store = set.make(&store_id);
            let entries = entries
                .into_iter()
                .map(|entry| (entry.key, entry.value, entry.expires))
                .collect();
            async move { persisted(store.set_many_until(entries).await) }
        })
        .handle(move |PersistenceRemove { store_id, key }, _| {
            let store = remove.make(&store_id);
            async move { persisted(store.remove(&key).await) }
        })
        .handle(move |PersistenceClear { store_id }, _| {
            let store = persistence.make(&store_id);
            async move { persisted(store.clear().await) }
        })
}

/// The page's `TauriKeyValueStore`, answered by `store`.
fn key_value_store_handlers(
    builder: RpcServerBuilder<TauriRpcs>,
    store: KeyValueStore,
) -> RpcServerBuilder<TauriRpcs> {
    let (get, get_bytes, set, set_bytes) =
        (store.clone(), store.clone(), store.clone(), store.clone());
    let (remove, clear, clear_prefix, size) =
        (store.clone(), store.clone(), store.clone(), store.clone());
    builder
        .handle(move |KeyValueStoreGet { key }, _| {
            let store = get.clone();
            async move { kv(store.get(&key).await) }
        })
        .handle(move |KeyValueStoreGetUint8Array { key }, _| {
            let store = get_bytes.clone();
            async move { kv(store.get_uint8_array(&key).await).map(|bytes| bytes.map(Uint8Array)) }
        })
        .handle(move |KeyValueStoreSet { key, value }, _| {
            let store = set.clone();
            async move { kv(store.set(&key, value).await) }
        })
        .handle(move |KeyValueStoreSetUint8Array { key, value }, _| {
            let store = set_bytes.clone();
            async move { kv(store.set(&key, value.0).await) }
        })
        .handle(move |KeyValueStoreRemove { key }, _| {
            let store = remove.clone();
            async move { kv(store.remove(&key).await) }
        })
        .handle(move |_: KeyValueStoreClear, _| {
            let store = clear.clone();
            async move { kv(store.clear().await) }
        })
        .handle(move |KeyValueStoreClearPrefix { prefix }, _| {
            let store = clear_prefix.clone();
            async move { kv(store.clear_prefix(&prefix).await) }
        })
        .handle(move |_: KeyValueStoreSize, _| {
            let store = size.clone();
            async move { kv(store.size().await).map(|size| size as u64) }
        })
        .handle(move |_: KeyValueStoreKeys, _| {
            let store = store.clone();
            async move { kv(store.keys().await) }
        })
}

fn opener_failure(error: tauri_plugin_opener::Error) -> OpenerFailure {
    OpenerFailure {
        description: error.to_string(),
    }
}

/// A file dialog for `app`, parented to the calling window when there is one, opening at
/// `default_path` as `@tauri-apps/plugin-dialog` does: in it when it is a directory, else in its
/// folder with its name filled in.
fn file_dialog<R: Runtime>(
    app: &AppHandle<R>,
    context: &RpcContext,
    title: Option<String>,
    default_path: Option<String>,
    filters: Vec<DialogFilter>,
) -> tauri_plugin_dialog::FileDialogBuilder<R> {
    let mut dialog = app.dialog().file();
    if let Ok(window) = window(app, context) {
        dialog = dialog.set_parent(&window);
    }
    if let Some(title) = title {
        dialog = dialog.set_title(title);
    }
    if let Some(path) = default_path.map(PathBuf::from) {
        if path.is_dir() {
            dialog = dialog.set_directory(path);
        } else {
            if let Some(parent) = path.parent().filter(|parent| parent.is_dir()) {
                dialog = dialog.set_directory(parent);
            }
            if let Some(name) = path.file_name() {
                dialog = dialog.set_file_name(name.to_string_lossy());
            }
        }
    }
    for filter in filters {
        let extensions: Vec<&str> = filter.extensions.iter().map(String::as_str).collect();
        dialog = dialog.add_filter(filter.name, &extensions);
    }
    dialog
}

fn path_string(path: tauri_plugin_dialog::FilePath) -> Option<String> {
    path.into_path().ok().map(|path| path.display().to_string())
}

fn window_events(
    hub: &Hub,
    label: String,
) -> impl Stream<Item = Result<WindowEvent, Failure<WindowFailure>>> + Send + use<> {
    let receiver = hub.windows.subscribe();
    stream::unfold(receiver, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok(item) => return Some((item, receiver)),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .filter_map(move |(window, event)| {
        let mine = window == label;
        async move { mine.then_some(Ok(event)) }
    })
}

fn app_events(
    hub: &Hub,
) -> impl Stream<Item = Result<AppEvent, Failure<rsfx::rpc::Never>>> + Send + use<> {
    let launched: Vec<_> = hub
        .launched_with
        .lock()
        .unwrap()
        .iter()
        .map(|url| Ok(AppEvent::DeepLink { url: url.clone() }))
        .collect();
    let receiver = hub.app.subscribe();
    let live = stream::unfold(receiver, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok(event) => return Some((Ok(event), receiver)),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    stream::iter(launched).chain(live)
}

/// The base `FileUrls` puts before a path: the protocol in a window, the dev server in a tab.
fn file_url_base<R: Runtime>(app: &AppHandle<R>, hub: &Hub, context: &RpcContext) -> String {
    let caller = context.client().get::<CallerWindow>();
    if caller.is_none()
        && let Some(base) = &hub.dev_file_base
    {
        return base.clone();
    }
    if !cfg!(any(windows, target_os = "android")) {
        return format!("{SCHEME}://localhost/");
    }
    // Tauri serves custom protocols over https to a window that uses `useHttpsScheme`.
    let https = caller.is_some_and(|CallerWindow(label)| {
        let configured = app.config().app.windows.iter();
        configured
            .filter(|window| window.label == *label)
            .any(|window| window.use_https_scheme)
            || app
                .get_webview_window(label)
                .and_then(|window| window.url().ok())
                .is_some_and(|url| {
                    url.scheme() == "https" && url.host_str() == Some("tauri.localhost")
                })
    });
    let scheme = if https { "https" } else { "http" };
    format!("{scheme}://{SCHEME}.localhost/")
}

/// Serves the `rsfx` protocol to the app's own pages.
pub(crate) fn serve_file<R: Runtime>(
    context: UriSchemeContext<'_, R>,
    request: tauri::http::Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = context.app_handle();
    let allowed = app
        .get_webview_window(context.webview_label())
        .and_then(|webview| webview.url().ok())
        .is_some_and(|url| is_app_page(app, &url));
    let path = request
        .uri()
        .path()
        .strip_prefix('/')
        .and_then(file_server::path_of);
    let headers = request.headers().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let response = match path {
            Some(path) if allowed => file_server::serve(
                Path::new(&path),
                &headers,
                headers.get(tauri::http::header::ORIGIN),
            ),
            _ => tauri::http::Response::builder()
                .status(tauri::http::StatusCode::FORBIDDEN)
                .body(Vec::new())
                .unwrap(),
        };
        responder.respond(response);
    });
}

pub(crate) fn platform_server<R: Runtime>(
    app: &AppHandle<R>,
    hub: Arc<Hub>,
    persistence: BackingPersistence,
    store: KeyValueStore,
) -> RpcServer {
    let http = reqwest::Client::new();
    let (dialogs, windows) = (app.clone(), app.clone());
    let (events, urls) = (Arc::clone(&hub), Arc::clone(&hub));
    let (opener, files_app) = (app.clone(), app.clone());
    let builder =
        RpcServer::builder::<TauriRpcs>()
            .handle(|payload: Access, _| typed(fs::access(payload)))
            .handle(|payload: CopyPath, _| typed(fs::copy(payload)))
            .handle(|payload: CopyFile, _| typed(fs::copy_file(payload)))
            .handle(|payload: Chmod, _| typed(fs::chmod_path(payload)))
            .handle(|payload: Chown, _| typed(fs::chown_path(payload)))
            .handle(|payload: Link, _| typed(fs::link(payload)))
            .handle(|payload: Stat, _| typed(fs::stat(payload)))
            .handle(|payload: Lstat, _| typed(fs::lstat(payload)))
            .handle(|payload: MakeDirectory, _| typed(fs::make_directory(payload)))
            .handle(|payload: MakeTempDirectory, _| typed(fs::make_temp_directory(payload)))
            .handle(|payload: MakeTempFile, _| typed(fs::make_temp_file(payload)))
            .handle(|payload: ReadDirectory, _| typed(fs::read_directory_names(payload)))
            .handle(|payload: ReadDirectoryEntries, _| typed(fs::read_directory_entries(payload)))
            .handle(|payload: ReadFile, _| typed(fs::read_file(payload)))
            .handle(|payload: ReadLink, _| typed(fs::read_link(payload)))
            .handle(|payload: RealPath, _| typed(fs::real_path_of(payload)))
            .handle(|payload: Remove, _| typed(fs::remove_path(payload)))
            .handle(|payload: Rename, _| typed(fs::rename(payload)))
            .handle(|payload: Symlink, _| typed(fs::symlink_path(payload)))
            .handle(|payload: Truncate, _| typed(fs::truncate(payload)))
            .handle(|payload: Utimes, _| typed(fs::utimes(payload)))
            .handle(|payload: WriteFile, _| typed(fs::write_file(payload)))
            .handle(|payload: Open, context| typed(fs::open(files(&context), payload)))
            .handle(|payload: Close, context| {
                std::future::ready(fs::close(&files(&context), payload).map_err(Failure::Fail))
            })
            .handle(|payload: Fstat, context| async move {
                Ok(fs::fstat(&files(&context), payload).await?)
            })
            .handle(|payload: Fsync, context| async move {
                Ok(fs::fsync(&files(&context), payload).await?)
            })
            .handle(|payload: Ftruncate, context| async move {
                Ok(fs::ftruncate(&files(&context), payload).await?)
            })
            .handle(|payload: Read, context| async move {
                Ok(fs::read(&files(&context), payload).await?)
            })
            .handle(|payload: Write, context| async move {
                Ok(fs::write(&files(&context), payload).await?)
            })
            .handle_stream(move |payload: HttpExecute, _| {
                http_client::execute(http.clone(), payload).map(|item| item.map_err(Failure::Fail))
            })
            .handle({
                let app = dialogs.clone();
                move |payload: DialogOpen, context| {
                    let dialog = file_dialog(
                        &app,
                        &context,
                        payload.title,
                        payload.default_path,
                        payload.filters,
                    );
                    let (send, picked) = oneshot::channel();
                    let one = |path: Option<_>| path.map(|path| vec![path]);
                    match (payload.directory, payload.multiple) {
                        (true, true) => dialog.pick_folders(|paths| drop(send.send(paths))),
                        (true, false) => dialog.pick_folder(move |path| drop(send.send(one(path)))),
                        (false, true) => dialog.pick_files(|paths| drop(send.send(paths))),
                        (false, false) => dialog.pick_file(move |path| drop(send.send(one(path)))),
                    }
                    async move {
                        let paths = picked.await.ok().flatten();
                        Ok(paths.map(|paths| paths.into_iter().filter_map(path_string).collect()))
                    }
                }
            })
            .handle({
                let app = dialogs.clone();
                move |payload: DialogSave, context| {
                    let (send, picked) = oneshot::channel();
                    file_dialog(
                        &app,
                        &context,
                        payload.title,
                        payload.default_path,
                        payload.filters,
                    )
                    .save_file(|path| drop(send.send(path)));
                    async move { Ok(picked.await.ok().flatten().and_then(path_string)) }
                }
            })
            .handle(move |payload: DialogMessage, context| {
                let mut dialog = dialogs
                    .dialog()
                    .message(payload.message)
                    .kind(match payload.kind {
                        MessageKind::Info => MessageDialogKind::Info,
                        MessageKind::Warning => MessageDialogKind::Warning,
                        MessageKind::Error => MessageDialogKind::Error,
                    })
                    .buttons(match payload.buttons {
                        MessageButtons::Ok => MessageDialogButtons::Ok,
                        MessageButtons::OkCancel => MessageDialogButtons::OkCancel,
                        MessageButtons::YesNo => MessageDialogButtons::YesNo,
                    });
                if let Some(title) = payload.title {
                    dialog = dialog.title(title);
                }
                if let Ok(window) = window(&dialogs, &context) {
                    dialog = dialog.parent(&window);
                }
                let (send, answered) = oneshot::channel();
                dialog.show(|confirmed| {
                    let _ = send.send(confirmed);
                });
                // A dialog dropped without an answer counts as cancelled.
                async move { Ok(answered.await.unwrap_or(false)) }
            })
            .handle({
                let app = opener.clone();
                move |payload: OpenUrl, _| {
                    // The opener plugin's own default scope: a page can't launch programs by URL.
                    let scheme = payload.url.split_once(':').map(|(scheme, _)| scheme);
                    let result = match scheme.map(str::to_ascii_lowercase).as_deref() {
                        Some("http" | "https" | "mailto" | "tel") => app
                            .opener()
                            .open_url(payload.url, None::<&str>)
                            .map_err(opener_failure),
                        _ => Err(OpenerFailure {
                            description: format!(
                                "rsfx opens http, https, mailto and tel links only, not {}",
                                payload.url
                            ),
                        }),
                    };
                    std::future::ready(result.map_err(Failure::Fail))
                }
            })
            .handle({
                let app = opener.clone();
                move |payload: OpenPath, _| {
                    let result = app
                        .opener()
                        .open_path(payload.path, None::<&str>)
                        .map_err(opener_failure);
                    std::future::ready(result.map_err(Failure::Fail))
                }
            })
            .handle(move |payload: RevealItemInDir, _| {
                let result = opener
                    .opener()
                    .reveal_item_in_dir(payload.path)
                    .map_err(opener_failure);
                std::future::ready(result.map_err(Failure::Fail))
            })
            .handle({
                let app = windows.clone();
                move |_: WindowMinimize, context| {
                    on_window(app.clone(), context, |window| window.minimize())
                }
            })
            .handle({
                let app = windows.clone();
                move |_: WindowToggleMaximize, context| {
                    on_window(app.clone(), context, |window| {
                        if window.is_maximized()? {
                            window.unmaximize()
                        } else {
                            window.maximize()
                        }
                    })
                }
            })
            .handle({
                let app = windows.clone();
                move |_: WindowClose, context| {
                    on_window(app.clone(), context, |window| window.close())
                }
            })
            .handle({
                let app = windows.clone();
                move |_: WindowShow, context| {
                    on_window(app.clone(), context, |window| window.show())
                }
            })
            .handle({
                let app = windows.clone();
                move |_: WindowSetFocus, context| {
                    on_window(app.clone(), context, |window| window.set_focus())
                }
            })
            .handle({
                let app = windows.clone();
                move |payload: WindowSetTitle, context| {
                    on_window(app.clone(), context, move |window| {
                        window.set_title(&payload.title)
                    })
                }
            })
            .handle({
                let app = windows.clone();
                move |payload: WindowSetDecorations, context| {
                    on_window(app.clone(), context, move |window| {
                        window.set_decorations(payload.decorations)
                    })
                }
            })
            .handle({
                let app = windows.clone();
                move |_: WindowGetState, context| {
                    let state = window(&app, &context).and_then(|window| {
                        Ok(WindowState {
                            label: window.label().to_owned(),
                            maximized: window.is_maximized().map_err(window_failure)?,
                            minimized: window.is_minimized().map_err(window_failure)?,
                            fullscreen: window.is_fullscreen().map_err(window_failure)?,
                            focused: window.is_focused().map_err(window_failure)?,
                            visible: window.is_visible().map_err(window_failure)?,
                        })
                    });
                    std::future::ready(state.map_err(Failure::Fail))
                }
            })
            .handle_stream({
                let hub = Arc::clone(&hub);
                move |_: WindowEvents, context| match context.client().get::<CallerWindow>() {
                    Some(CallerWindow(label)) => window_events(&hub, label.clone()).boxed(),
                    None => stream::iter([Err(WindowFailure {
                        description: "a browser tab has no window".into(),
                    }
                    .into())])
                    .boxed(),
                }
            })
            .handle_stream(move |_: AppEvents, _| app_events(&events))
            .handle(move |_: FileUrlBase, context| {
                std::future::ready(Ok(file_url_base(&files_app, &urls, &context)))
            })
            .include(|builder| persistence_handlers(builder, persistence))
            .include(|builder| key_value_store_handlers(builder, store));
    builder
        .build()
        .expect("the platform server handles every RPC of TauriRpcs")
}
