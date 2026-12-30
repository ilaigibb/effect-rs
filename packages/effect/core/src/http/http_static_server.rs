//! `effect/http/HttpStaticServer`: a [`Handler`] that serves the files of a directory, with
//! ranges, validators and the types of [`mime`].
//!
//! ```ignore
//! let site = HttpStaticServer::new("dist")?.spa(true);
//! let router = HttpRouter::new().add(Method::GET, "/*", site)?;
//! ```

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::SystemTime;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_core::Stream;
use futures_core::future::BoxFuture;
use http::header::{
    ACCEPT, ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG,
    HeaderName, IF_MATCH, IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, IF_UNMODIFIED_SINCE,
    LAST_MODIFIED, LOCATION, RANGE,
};
use http::request::Parts;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};

use crate::file_system::{self as fs, File, FileInfo, FileType};
use crate::http::etag::Etag;
use crate::http::find_my_way::percent_decode;
use crate::http::headers::parse_http_date;
use crate::http::{Body, Handler, empty_response, mime};
use crate::path::resolve_within;
use crate::{PlatformError, SystemErrorTag};

/// How much of a file is read, and held, at a time.
const CHUNK_SIZE: u64 = 64 * 1024;

/// Serves what is inside a directory to `GET` and `HEAD`, and 404 for everything else.
///
/// Nothing outside is served: not by a `..`, a drive, a share or another name Windows gives a
/// file, nor through a link that leads out. Everything inside is, dot files too. A route in front
/// does not guard a folder inside, since `/x/../private/a` is a way around it: give private files
/// a folder of their own.
///
/// A file goes out with a weak [`Etag`], `Last-Modified` and `Accept-Ranges`, and a request may
/// ask for one range of it. A directory answers with its index, or with a redirect to itself when
/// the URL lacks the last `/`.
#[derive(Debug, Clone)]
pub struct HttpStaticServer {
    root: PathBuf,
    index: Option<String>,
    spa: bool,
    prefix: String,
    cache_control: Option<HeaderValue>,
}

impl HttpStaticServer {
    /// Serves `root`, which may be made later. Fails only when it is relative and the current
    /// directory cannot be read.
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            root: crate::path::resolve(root)?,
            index: Some("index.html".to_owned()),
            spa: false,
            prefix: String::new(),
            cache_control: None,
        })
    }

    /// The file a directory answers with instead of `index.html`, or `None` for a 404.
    pub fn index(mut self, index: Option<&str>) -> Self {
        self.index = index.map(str::to_owned);
        self
    }

    /// Answers a page that does not exist with the root's index, for an app that routes in the
    /// browser. A page is a path without an extension, asked for as `text/html`.
    pub fn spa(mut self, spa: bool) -> Self {
        self.spa = spa;
        self
    }

    /// The path of the root's own URL, such as `/files` when the route is `/files/*`.
    pub fn prefix(mut self, prefix: &str) -> Self {
        self.prefix = prefix.to_owned();
        self
    }

    /// Sends `Cache-Control` with every file.
    pub fn cache_control(mut self, value: HeaderValue) -> Self {
        self.cache_control = Some(value);
        self
    }

    async fn respond(&self, request: &Parts) -> Result<Response<Body>, PlatformError> {
        let not_found = || Ok(empty_response(StatusCode::NOT_FOUND));
        if request.method != Method::GET && request.method != Method::HEAD {
            return not_found();
        }
        let url_path = request.uri.path();
        let Some(name) = self.below_prefix(url_path).and_then(percent_decode) else {
            return not_found();
        };
        // Every leading separator belongs to the URL: `//host/x` is not a share.
        let name = name.trim_start_matches(std::path::is_separator);
        let found = if has_alias(name) {
            None
        } else {
            let Some(path) = self.file_path(name) else {
                return not_found();
            };
            match self.inside(&path).await {
                Ok(Some((_, info))) => Some((path, info)),
                Ok(None) => return not_found(),
                Err(error) if is_missing(&error) => None,
                Err(error) => return Err(error),
            }
        };
        let Some((path, info)) = found else {
            let is_page = self.spa && Path::new(name).extension().is_none();
            return match &self.index {
                Some(index) if is_page && accepts_html(&request.headers) => {
                    self.serve(request, &self.root.join(index)).await
                }
                _ => not_found(),
            };
        };
        match (info.kind, &self.index) {
            (FileType::File, _) => self.serve(request, &path).await,
            (FileType::Directory, Some(_)) if !url_path.ends_with('/') => {
                Ok(redirect_to_directory(url_path, request.uri.query()))
            }
            (FileType::Directory, Some(index)) => self.serve(request, &path.join(index)).await,
            _ => not_found(),
        }
    }

    /// What is left of a URL's path without the prefix, which is compared as `HttpRouter` does:
    /// segment by segment, decoded and without case.
    fn below_prefix<'a>(&self, url_path: &'a str) -> Option<&'a str> {
        let read = |segment: &str| Some(percent_decode(segment)?.to_lowercase());
        let mut rest = url_path;
        for expected in self.prefix.split('/').filter(|segment| !segment.is_empty()) {
            let path = rest.trim_start_matches('/');
            let (segment, after) = path.split_at(path.find('/').unwrap_or(path.len()));
            if read(segment)? != read(expected)? {
                return None;
            }
            rest = after;
        }
        Some(rest)
    }

    /// The path a decoded name has below the root, by its text alone.
    fn file_path(&self, name: &str) -> Option<PathBuf> {
        if name.contains('\0') {
            return None;
        }
        resolve_within(&self.root, name).ok()?
    }

    /// Where `path` really is and what it is, unless a link leads it out of the root.
    async fn inside(&self, path: &Path) -> Result<Option<(PathBuf, FileInfo)>, PlatformError> {
        let real = fs::real_path(path).await?;
        if !real.starts_with(fs::real_path(&self.root).await?) {
            return Ok(None);
        }
        let info = fs::stat(&real).await?;
        Ok(Some((real, info)))
    }

    async fn serve(&self, request: &Parts, path: &Path) -> Result<Response<Body>, PlatformError> {
        let real = match self.inside(path).await {
            Ok(Some((real, info))) if info.kind == FileType::File => real,
            Ok(_) => return Ok(empty_response(StatusCode::NOT_FOUND)),
            Err(error) => return Err(error),
        };
        let file = fs::open(&real).await?;
        // Of the open file, so the headers and the bytes are of one file though it is replaced.
        let info = file.stat().await?;
        let etag = Etag::weak(&info);

        let mut headers = HeaderMap::new();
        let mut set = |name: HeaderName, value: String| {
            headers.insert(name, value.try_into().expect("made of visible ASCII"));
        };
        set(ETAG, etag.to_string());
        if let Some(modified) = info.mtime {
            set(LAST_MODIFIED, http_date(modified));
        }
        if let Some(value) = &self.cache_control {
            headers.insert(CACHE_CONTROL, value.clone());
        }
        if let Some(status) = refused(&request.headers, &etag, info.mtime) {
            let mut response = empty_response(status);
            // What a 200 would have said, for the copy the client keeps.
            if status == StatusCode::NOT_MODIFIED {
                *response.headers_mut() = headers;
            }
            return Ok(response);
        }

        headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type(path)));
        headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        let range = text(&request.headers, RANGE)
            .filter(|_| request.method == Method::GET)
            .filter(|_| match request.headers.get(IF_RANGE) {
                Some(value) => value
                    .to_str()
                    .is_ok_and(|value| etag.matches_if_range(value)),
                None => true,
            })
            .map_or(ByteRange::Whole, |range| parse_range(range, info.size));
        let (status, start, length) = match range {
            ByteRange::Whole => (StatusCode::OK, 0, info.size),
            ByteRange::Part { start, end } => {
                let value = format!("bytes {start}-{end}/{}", info.size);
                headers.insert(CONTENT_RANGE, value.try_into().expect("made of ASCII"));
                (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
            }
            ByteRange::Unsatisfiable => {
                let mut response = empty_response(StatusCode::RANGE_NOT_SATISFIABLE);
                let value = format!("bytes */{}", info.size);
                let value = value.try_into().expect("made of ASCII");
                response.headers_mut().insert(CONTENT_RANGE, value);
                return Ok(response);
            }
        };
        headers.insert(CONTENT_LENGTH, length.into());
        let mut response = Response::new(match request.method == Method::HEAD || length == 0 {
            true => Body::empty(),
            false => Body::stream(FilePart::new(file, start, length)),
        });
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        Ok(response)
    }
}

impl Handler for HttpStaticServer {
    fn call(
        &self,
        request: Request<Body>,
    ) -> impl Future<Output = Response<Body>> + Send + 'static {
        let server = self.clone();
        async move {
            let (request, _) = request.into_parts();
            match server.respond(&request).await {
                Ok(response) => response,
                Err(error) if is_missing(&error) => empty_response(StatusCode::NOT_FOUND),
                Err(error) => {
                    tracing::warn!(%error, path = request.uri.path(), "cannot serve a file");
                    empty_response(StatusCode::INTERNAL_SERVER_ERROR)
                }
            }
        }
    }
}

/// Nothing is there, or the path goes on below a file.
fn is_missing(error: &PlatformError) -> bool {
    matches!(
        error.tag(),
        Some(SystemErrorTag::NotFound | SystemErrorTag::BadResource)
    )
}

/// Whether a part of a path is a name that [`is_alias`], so that no file has it.
fn has_alias(path: &str) -> bool {
    path.split(std::path::is_separator)
        .any(|name| !matches!(name, "" | "." | "..") && is_alias(name))
}

/// Whether Windows would open something else than a file of this name: a stream of a file
/// (`a.txt::$DATA`), a device (`NUL.txt`), or the file without its last dots and spaces, which
/// makes `.. ` the parent.
fn is_alias(name: &str) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let stem = stem.to_uppercase();
    let numbered = |port: &str| {
        let number = stem.strip_prefix(port);
        number
            .is_some_and(|n| n.chars().count() == 1 && n.contains(|c| "0123456789¹²³".contains(c)))
    };
    name.contains(':')
        || name.ends_with(['.', ' '])
        || matches!(&*stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || numbered("COM")
        || numbered("LPT")
}

/// Text says its charset, as Effect's own table does.
fn content_type(path: &Path) -> &'static str {
    match mime::get_type(path) {
        Some("text/html") => "text/html; charset=utf-8",
        Some("text/css") => "text/css; charset=utf-8",
        Some("text/javascript") => "text/javascript; charset=utf-8",
        Some("application/json") => "application/json; charset=utf-8",
        Some("application/xml") => "application/xml; charset=utf-8",
        Some("text/plain") => "text/plain; charset=utf-8",
        Some("text/csv") => "text/csv; charset=utf-8",
        Some("text/markdown") => "text/markdown; charset=utf-8",
        Some("text/yaml") => "text/yaml; charset=utf-8",
        Some("image/svg+xml") => "image/svg+xml; charset=utf-8",
        Some(other) => other,
        None => "application/octet-stream",
    }
}

fn text(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

fn accepts_html(headers: &HeaderMap) -> bool {
    text(headers, ACCEPT).is_some_and(|accept| accept.to_ascii_lowercase().contains("text/html"))
}

fn redirect_to_directory(path: &str, query: Option<&str>) -> Response<Body> {
    // One leading slash, or `//host` would send the browser to another server.
    let path = path.trim_start_matches('/').replace('\\', "%5C");
    let query = query.map_or_else(String::new, |query| format!("?{query}"));
    let mut response = empty_response(StatusCode::MOVED_PERMANENTLY);
    match HeaderValue::try_from(format!("/{path}/{query}")) {
        Ok(location) => {
            response.headers_mut().insert(LOCATION, location);
            response
        }
        Err(_) => empty_response(StatusCode::NOT_FOUND),
    }
}

/// The status that answers a request whose conditions a file does not meet, in the order of
/// RFC 9110 §13.2.2.
fn refused(headers: &HeaderMap, etag: &Etag, modified: Option<SystemTime>) -> Option<StatusCode> {
    // An invalid date is no condition.
    let modified_since = |name| {
        let since = parse_http_date(text(headers, name)?)?;
        Some(DateTime::<Utc>::from(modified?).timestamp() > since.timestamp())
    };
    // A list may span several headers, and one that is not text matches nothing.
    let list = |name: HeaderName| {
        let values = headers
            .get_all(&name)
            .iter()
            .map(|value| value.to_str().unwrap_or("?"));
        let values: Vec<_> = values.collect();
        (!values.is_empty()).then(|| values.join(", "))
    };
    let precondition_failed = match list(IF_MATCH) {
        Some(tags) => !etag.matches_if_match(&tags),
        None => modified_since(IF_UNMODIFIED_SINCE) == Some(true),
    };
    if precondition_failed {
        return Some(StatusCode::PRECONDITION_FAILED);
    }
    let not_modified = match list(IF_NONE_MATCH) {
        Some(tags) => etag.matches_if_none_match(&tags),
        None => modified_since(IF_MODIFIED_SINCE) == Some(false),
    };
    not_modified.then_some(StatusCode::NOT_MODIFIED)
}

/// `Sun, 06 Nov 1994 08:49:37 GMT`.
fn http_date(time: SystemTime) -> String {
    let time = DateTime::<Utc>::from(time);
    time.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// What a `Range` header asks of a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// All of it: the header asks for several ranges, for no bytes, or is malformed, all of which
    /// a server may ignore.
    Whole,
    /// The bytes from `start` to `end`, `end` included, for a 206.
    Part { start: u64, end: u64 },
    /// Bytes it does not have, for a 416.
    Unsatisfiable,
}

/// Reads a `Range` header for a body of `size` bytes.
pub fn parse_range(header: &str, size: u64) -> ByteRange {
    let header = header.trim();
    let unit = header
        .get(..6)
        .filter(|unit| unit.eq_ignore_ascii_case("bytes="));
    let Some((start, end)) = unit.and_then(|_| header[6..].split_once('-')) else {
        return ByteRange::Whole;
    };
    // A number too large for a `u64` is past the end of any file.
    let number = |text: &str| {
        let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| text.parse::<u64>().unwrap_or(u64::MAX))
    };
    let (start_text, end_text) = (start.trim(), end.trim());
    let (start, end) = match (number(start_text), number(end_text)) {
        (Some(start), Some(end)) => (start, end),
        (Some(start), None) if end_text.is_empty() => (start, u64::MAX),
        (None, Some(0)) if start_text.is_empty() => return ByteRange::Unsatisfiable,
        (None, Some(last)) if start_text.is_empty() => (size.saturating_sub(last), u64::MAX),
        _ => return ByteRange::Whole,
    };
    match start < size && start <= end {
        true => ByteRange::Part {
            start,
            end: end.min(size - 1),
        },
        false => ByteRange::Unsatisfiable,
    }
}

type Read = Result<Option<Vec<u8>>, PlatformError>;

/// `remaining` bytes of an open file from `position`. It fails when the file ends before, since
/// the length is promised.
struct FilePart {
    file: File,
    position: u64,
    remaining: u64,
    read: Option<BoxFuture<'static, Read>>,
}

impl FilePart {
    fn new(file: File, position: u64, remaining: u64) -> Self {
        Self {
            file,
            position,
            remaining,
            read: None,
        }
    }
}

impl Stream for FilePart {
    type Item = io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(None);
        }
        let read = this.read.get_or_insert_with(|| {
            let (file, position) = (this.file.clone(), this.position);
            let size = this.remaining.min(CHUNK_SIZE) as usize;
            Box::pin(async move { file.read_alloc_at(size, position).await })
        });
        let chunk = ready!(read.as_mut().poll(cx));
        this.read = None;
        Poll::Ready(Some(match chunk {
            Ok(Some(chunk)) => {
                this.position += chunk.len() as u64;
                this.remaining -= chunk.len() as u64;
                Ok(chunk.into())
            }
            Ok(None) => {
                this.remaining = 0;
                Err(io::ErrorKind::UnexpectedEof.into())
            }
            Err(error) => {
                this.remaining = 0;
                Err(io::Error::other(error))
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Scope;
    use crate::http::{HttpClient, HttpRouter, HttpServer};

    /// `root/` with a few files, beside a `secret.txt` that must never be served.
    struct Site {
        _scope: Scope,
        folder: PathBuf,
        server: HttpStaticServer,
    }

    async fn site() -> Site {
        let scope = Scope::new();
        let folder = fs::make_temp_directory_scoped(&scope, fs::TempOptions::default());
        let folder = folder.await.unwrap();
        for (path, content) in [
            ("secret.txt", "secret"),
            ("root/index.html", "<h1>home</h1>"),
            ("root/file.txt", "0123456789"),
            ("root/empty.txt", ""),
            ("root/script.js", "let a"),
            ("root/a b/é+.JSON", "{}"),
            ("root/docs/index.html", "docs"),
            ("root/bare/note.md", "note"),
            ("root/..dots", "dots"),
        ] {
            let path = folder.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let server = HttpStaticServer::new(folder.join("root")).unwrap();
        Site {
            _scope: scope,
            folder,
            server,
        }
    }

    async fn ask(
        server: &HttpStaticServer,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let (parts, body) = server
            .call(request.body(Body::empty()).unwrap())
            .await
            .into_parts();
        let body = body.bytes().await.unwrap();
        (
            parts.status,
            parts.headers,
            String::from_utf8(body.into()).unwrap(),
        )
    }

    async fn get(server: &HttpStaticServer, path: &str) -> (u16, String) {
        let (status, _, body) = ask(server, "GET", path, &[]).await;
        (status.as_u16(), body)
    }

    fn served(body: &str) -> (u16, String) {
        (200, body.to_owned())
    }

    fn missing() -> (u16, String) {
        (404, String::new())
    }

    #[tokio::test]
    async fn serves_files_with_their_headers() {
        let Site { server, .. } = &site().await;
        let server = &server
            .clone()
            .cache_control(HeaderValue::from_static("no-cache"));
        let (status, headers, body) = ask(server, "GET", "/file.txt?v=1", &[]).await;
        assert_eq!((status.as_u16(), body.as_str()), (200, "0123456789"));
        assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
        assert_eq!(headers["content-length"], "10");
        assert_eq!(headers["accept-ranges"], "bytes");
        assert_eq!(headers["cache-control"], "no-cache");
        assert!(headers["etag"].to_str().unwrap().starts_with("W/\"a-"));
        assert!(parse_http_date(headers["last-modified"].to_str().unwrap()).is_some());

        assert_eq!(get(server, "/empty.txt").await, served(""));
        assert_eq!(get(server, "/a%20b/%C3%A9%2B.JSON").await, served("{}"));
        assert_eq!(get(server, "//file.txt").await, served("0123456789"));
        assert_eq!(get(server, "/docs/../file.txt").await, served("0123456789"));
        assert_eq!(get(server, "/..dots").await, served("dots"));
        assert_eq!(get(server, "/nope.txt").await, missing());
        assert_eq!(get(server, "/file.txt/below").await, missing());
        let (_, headers, _) = ask(server, "GET", "/script.js", &[]).await;
        assert_eq!(headers["content-type"], "text/javascript; charset=utf-8");
    }

    #[tokio::test]
    async fn never_leaves_the_root() {
        let Site { server, folder, .. } = &site().await;
        let root = folder.join("root");
        let absolute = folder
            .join("secret.txt")
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let mut paths = vec![
            "/../secret.txt".to_owned(),
            "/%2e%2e/secret.txt".to_owned(),
            "/..%2fsecret.txt".to_owned(),
            "/%2E%2E%2Fsecret.txt".to_owned(),
            "/..%5csecret.txt".to_owned(),
            "/docs/../../secret.txt".to_owned(),
            "/docs%5c..%5c..%5csecret.txt".to_owned(),
            "/..".to_owned(),
            "/../".to_owned(),
            "/../root/file.txt/../../secret.txt".to_owned(),
            "/file.txt%00.html".to_owned(),
            "/%00".to_owned(),
            "/%".to_owned(),
            "/%ff".to_owned(),
            "/.%2e%20/secret.txt".to_owned(),
            "/..%20/secret.txt".to_owned(),
            "/..%2e/secret.txt".to_owned(),
            "/..;/secret.txt".to_owned(),
        ];
        for prefix in [
            "",
            "/",
            "//",
            "///",
            "%2f%2f",
            "%5c",
            "%5c%5c%3f%5c",
            "%5c%5c.%5c",
            "//%3f/",
        ] {
            paths.push(format!("/{prefix}{}", absolute.trim_start_matches('/')));
        }
        for path in &paths {
            let (status, body) = get(server, path).await;
            assert_ne!(body, "secret", "{path}");
            assert_eq!(status, 404, "{path}");
        }
        // The same answers when a request could be a page of an app.
        let app = server.clone().spa(true);
        for path in &paths {
            let (_, _, body) = ask(&app, "GET", path, &[("accept", "text/html")]).await;
            assert_ne!(body, "secret", "{path}");
        }
        // A folder beside the root whose name starts with the root's.
        std::fs::create_dir(folder.join("root-private")).unwrap();
        std::fs::write(folder.join("root-private/a.txt"), "secret").unwrap();
        assert_eq!(get(server, "/../root-private/a.txt").await, missing());
        assert!(root.join("file.txt").exists());
    }

    /// Names that Windows opens as something else than their own file.
    #[cfg(windows)]
    #[tokio::test]
    async fn refuses_the_names_windows_reads_differently() {
        let Site { server, folder, .. } = &site().await;
        std::fs::write(folder.join("root/file.txt:hidden"), "stream").unwrap();
        for path in [
            "/file.txt:hidden",
            "/file.txt::$DATA",
            "/file.txt%3A%3A$DATA",
            "/file.txt.",
            "/file.txt%20",
            "/file.txt.%20.",
            "/docs./index.html",
            "/C:file.txt",
            "/c:/windows/win.ini",
            "/NUL",
            "/nul.txt",
            "/con",
            "/docs/aux.html",
            "/COM1",
            "/lpt9.log",
            "/com%C2%B9",
            "/CONIN$",
            "/a%3Cb",
            "/%7C",
            "/*",
        ] {
            assert_eq!(get(server, path).await, missing(), "{path}");
        }
        assert_eq!(get(server, "/FILE.txt").await, served("0123456789"));
        assert_eq!(get(server, "/docs%5Cindex.html").await, served("docs"));
        std::fs::write(folder.join("root/console.txt"), "a name of its own").unwrap();
        assert_eq!(
            get(server, "/console.txt").await,
            served("a name of its own")
        );
    }

    /// Links to directories, as junctions on Windows, where a symbolic link needs a privilege.
    #[tokio::test]
    async fn a_link_out_of_the_root_is_not_followed() {
        let Site { server, folder, .. } = &site().await;
        std::fs::create_dir(folder.join("outside")).unwrap();
        std::fs::write(folder.join("outside/secret.txt"), "secret").unwrap();
        std::fs::write(folder.join("outside/index.html"), "secret").unwrap();
        let link = |to: &str, at: &str| {
            let (to, at) = (folder.join(to), folder.join(at));
            #[cfg(unix)]
            std::os::unix::fs::symlink(to, at).unwrap();
            #[cfg(windows)]
            {
                // `mklink` reads a `/` as the start of an option.
                let windows = |path: PathBuf| path.to_str().unwrap().replace('/', "\\");
                let (to, at) = (windows(to), windows(at));
                let mut command = std::process::Command::new("cmd");
                let made = command
                    .args(["/c", "mklink", "/J"])
                    .arg(at)
                    .arg(to)
                    .output()
                    .unwrap();
                assert!(made.status.success());
            }
        };
        link("outside", "root/out");
        link("root/docs", "root/inside");
        for path in [
            "/out/secret.txt",
            "/out/",
            "/out",
            "/out/index.html",
            "/docs/../out/secret.txt",
        ] {
            assert_eq!(get(server, path).await, missing(), "{path}");
        }
        assert_eq!(get(server, "/inside/").await, served("docs"));
        // An index that is itself a link out.
        #[cfg(unix)]
        {
            link("secret.txt", "root/bare/index.html");
            assert_eq!(get(server, "/bare/").await, missing());
        }
        // A root that is a link still serves what it leads to.
        link("root", "linked");
        let linked = HttpStaticServer::new(folder.join("linked")).unwrap();
        assert_eq!(get(&linked, "/file.txt").await, served("0123456789"));
    }

    #[tokio::test]
    async fn a_directory_answers_with_its_index() {
        let Site { server, .. } = &site().await;
        assert_eq!(get(server, "/").await, served("<h1>home</h1>"));
        assert_eq!(get(server, "/docs/").await, served("docs"));
        assert_eq!(get(server, "/bare/").await, missing());
        for (path, location) in [
            ("/docs", "/docs/"),
            ("/docs?a=1&b", "/docs/?a=1&b"),
            // Never `//docs/`, which is another server.
            ("//docs", "/docs/"),
            ("/a%20b", "/a%20b/"),
        ] {
            let (status, headers, _) = ask(server, "GET", path, &[]).await;
            assert_eq!(status, StatusCode::MOVED_PERMANENTLY, "{path}");
            assert_eq!(headers["location"], location);
        }
        let without = server.clone().index(None);
        assert_eq!(get(&without, "/docs/").await, missing());
        assert_eq!(get(&without, "/docs").await, missing());
        let other = server.clone().index(Some("note.md"));
        assert_eq!(get(&other, "/bare/").await, served("note"));
    }

    #[tokio::test]
    async fn an_app_answers_its_pages_with_the_index() {
        let site = site().await;
        let server = &site.server;
        let app = server.clone().spa(true);
        let page = [("accept", "text/HTML,*/*;q=0.8")];
        let (status, headers, body) = ask(&app, "GET", "/users/1", &page).await;
        assert_eq!((status.as_u16(), body.as_str()), (200, "<h1>home</h1>"));
        assert_eq!(headers["content-type"], "text/html; charset=utf-8");
        for (path, accept) in [
            ("/users/1", "application/json"),
            ("/missing.js", "text/html"),
            ("//assets/missing.js", "text/html"),
        ] {
            let (status, _, _) = ask(&app, "GET", path, &[("accept", accept)]).await;
            assert_eq!(status, 404, "{path}");
        }
        assert_eq!(ask(server, "GET", "/users/1", &page).await.0, 404);
        // Names no file on Windows can have are pages too, and never opened.
        std::fs::write(site.folder.join("root/users"), "a file").unwrap();
        for path in [
            "/worlds/minecraft:overworld",
            "/worlds/minecraft%3Aoverworld",
            "/a:b",
            "/users/con",
            "/con",
            "/users/a%20",
        ] {
            assert_eq!(
                ask(&app, "GET", path, &page).await.2,
                "<h1>home</h1>",
                "{path}"
            );
        }
        for path in ["/con.txt", "/file.txt::$DATA", "/../secret", "/%00"] {
            assert_eq!(ask(&app, "GET", path, &page).await.0, 404, "{path}");
        }
    }

    #[tokio::test]
    async fn a_prefix_is_not_part_of_the_file() {
        let Site { server, .. } = &site().await;
        let server = &server.clone().prefix("/files/");
        assert_eq!(get(server, "/files/file.txt").await, served("0123456789"));
        assert_eq!(get(server, "/files/").await, served("<h1>home</h1>"));
        assert_eq!(get(server, "/filesfile.txt").await, missing());
        assert_eq!(get(server, "/file.txt").await, missing());
        assert_eq!(get(server, "/files/../../secret.txt").await, missing());
        for (path, location) in [("/files", "/files/"), ("/files/docs", "/files/docs/")] {
            let (_, headers, _) = ask(server, "GET", path, &[]).await;
            assert_eq!(headers["location"], location);
        }
    }

    /// Every way a router reads the prefix, and no way out of the root through one.
    #[tokio::test]
    async fn a_prefix_is_read_as_the_router_reads_it() {
        let Site { server, .. } = &site().await;
        let files = server.clone().prefix("/My Files/v1");
        let route = "/My Files/v1/*";
        let router = HttpRouter::new().add(Method::GET, route, files).unwrap();
        for prefix in [
            "/My%20Files/v1",
            "/my%20files/V1",
            "//My%20Files//v1",
            "/M%79%20Files/%761",
        ] {
            for (path, expected) in [
                ("/file.txt", served("0123456789")),
                ("//docs/index.html", served("docs")),
                ("/../secret.txt", missing()),
                ("/..%2Fsecret.txt", missing()),
                ("/../../../secret.txt", missing()),
                ("/%5C..%5C..%5Csecret.txt", missing()),
            ] {
                let request = Request::get(format!("{prefix}{path}")).body(Body::empty());
                let (parts, body) = router.call(request.unwrap()).await.into_parts();
                let body = String::from_utf8(body.bytes().await.unwrap().into()).unwrap();
                assert_eq!((parts.status.as_u16(), body), expected, "{prefix}{path}");
            }
        }
    }

    #[tokio::test]
    async fn sends_ranges() {
        let Site { server, .. } = &site().await;
        for (range, content_range, expected) in [
            ("bytes=2-5", "bytes 2-5/10", "2345"),
            ("bytes=0-0", "bytes 0-0/10", "0"),
            ("bytes=8-", "bytes 8-9/10", "89"),
            ("bytes=-3", "bytes 7-9/10", "789"),
            ("BYTES= 5 - 99 ", "bytes 5-9/10", "56789"),
        ] {
            let (status, headers, body) =
                ask(server, "GET", "/file.txt", &[("range", range)]).await;
            assert_eq!(status, StatusCode::PARTIAL_CONTENT, "{range}");
            assert_eq!(headers["content-range"], content_range);
            assert_eq!(headers["content-length"], expected.len().to_string());
            assert_eq!(body, expected);
        }
        let (status, headers, body) =
            ask(server, "GET", "/file.txt", &[("range", "bytes=10-")]).await;
        assert_eq!((status.as_u16(), body.as_str()), (416, ""));
        assert_eq!(headers["content-range"], "bytes */10");
        let (status, _, _) = ask(server, "GET", "/empty.txt", &[("range", "bytes=0-")]).await;
        assert_eq!(status, 416);
        // `HEAD` has no range.
        let (status, headers, body) =
            ask(server, "HEAD", "/file.txt", &[("range", "bytes=2-5")]).await;
        assert_eq!((status.as_u16(), body.as_str()), (200, ""));
        assert_eq!(headers["content-length"], "10");
        assert!(!headers.contains_key("content-range"));
        // A weak tag and a date cannot vouch for the bytes the client has.
        let etag = headers["etag"].to_str().unwrap();
        for if_range in [etag, headers["last-modified"].to_str().unwrap(), "\"x\""] {
            let asked = [("range", "bytes=2-5"), ("if-range", if_range)];
            let (status, _, body) = ask(server, "GET", "/file.txt", &asked).await;
            assert_eq!((status.as_u16(), body.as_str()), (200, "0123456789"));
        }
    }

    #[test]
    fn reads_ranges_as_effect_does() {
        use ByteRange::{Part, Unsatisfiable, Whole};
        // `u64::MAX` bytes: nothing here may overflow.
        let max = u64::MAX;
        for (header, size, expected) in [
            (
                "bytes=0-",
                max,
                Part {
                    start: 0,
                    end: max - 1,
                },
            ),
            (
                "bytes=-2",
                max,
                Part {
                    start: max - 2,
                    end: max - 1,
                },
            ),
            (
                "bytes=0-18446744073709551615",
                max,
                Part {
                    start: 0,
                    end: max - 1,
                },
            ),
            (
                "bytes=0-99999999999999999999999",
                10,
                Part { start: 0, end: 9 },
            ),
            (
                "bytes=-99999999999999999999999",
                10,
                Part { start: 0, end: 9 },
            ),
            ("bytes=99999999999999999999999-", 10, Unsatisfiable),
            ("bytes=-0", 10, Unsatisfiable),
            ("bytes=-1", 0, Unsatisfiable),
            ("bytes=0-0", 0, Unsatisfiable),
            ("bytes=5-2", 10, Unsatisfiable),
            ("bytes=0-1,3-4", 10, Whole),
            ("bytes=", 10, Whole),
            ("bytes=-", 10, Whole),
            ("bytes=a-b", 10, Whole),
            ("bytes=+1-2", 10, Whole),
            ("bytes=1", 10, Whole),
            ("bytes=--1", 10, Whole),
            ("items=0-1", 10, Whole),
            ("bytés=0-1", 10, Whole),
            ("", 10, Whole),
        ] {
            assert_eq!(parse_range(header, size), expected, "{header}");
        }
    }

    #[test]
    fn conditions_come_in_the_rfcs_order() {
        let etag = Etag::Strong("v1,part".into());
        let modified = parse_http_date("Sun, 06 Nov 1994 10:00:00 GMT").unwrap();
        let earlier = "Sat, 05 Nov 1994 10:00:00 GMT";
        let same = "Sun, 06 Nov 1994 10:00:00 GMT";
        type Case<'a> = (&'a [(&'static str, &'a str)], Option<u16>);
        let conditions: &[Case<'_>] = &[
            (
                &[("if-match", "\"stale\""), ("if-none-match", "\"v1,part\"")],
                Some(412),
            ),
            (&[("if-match", "W/\"v1,part\"")], Some(412)),
            (
                &[
                    ("if-match", "\"other\", \"v1,part\""),
                    ("if-none-match", "\"v1,part\""),
                ],
                Some(304),
            ),
            (
                &[("if-match", "\"other\""), ("if-match", "\"v1,part\"")],
                None,
            ),
            (
                &[
                    ("if-unmodified-since", earlier),
                    ("if-none-match", "\"v1,part\""),
                ],
                Some(412),
            ),
            (&[("if-none-match", "\"stale\", W/\"v1,part\"")], Some(304)),
            (
                &[
                    ("if-none-match", "\"stale\""),
                    ("if-none-match", "\"v1,part\""),
                ],
                Some(304),
            ),
            (&[("if-none-match", "\"v1\", \"part\"")], None),
            (
                &[("if-none-match", "\"stale\""), ("if-modified-since", same)],
                None,
            ),
            (&[("if-unmodified-since", same)], None),
            (&[("if-unmodified-since", "invalid")], None),
            (
                &[
                    ("if-match", "\"v1,part\""),
                    ("if-unmodified-since", earlier),
                ],
                None,
            ),
            (&[("if-modified-since", same)], Some(304)),
            (&[("if-modified-since", earlier)], None),
            (
                &[("if-modified-since", "Sunday, 06-Nov-94 10:00:00 GMT")],
                Some(304),
            ),
            // The last form has no zone, and is UTC.
            (&[("if-modified-since", "Sun Nov  6 08:49:37 1994")], None),
            (
                &[("if-modified-since", "Sun Nov  6 10:00:00 1994")],
                Some(304),
            ),
        ];
        for (sent, expected) in conditions {
            let mut headers = HeaderMap::new();
            for (name, value) in *sent {
                headers.append(*name, value.parse().unwrap());
            }
            let status = refused(&headers, &etag, Some(modified.into()));
            assert_eq!(status.map(|status| status.as_u16()), *expected, "{sent:?}");
        }
        assert_eq!(http_date(modified.into()), same);
    }

    #[tokio::test]
    async fn a_client_revalidates_its_copy() {
        let Site { server, folder, .. } = &site().await;
        let (_, first, _) = ask(server, "GET", "/file.txt", &[]).await;
        let etag = first["etag"].to_str().unwrap();
        let (status, headers, body) =
            ask(server, "GET", "/file.txt", &[("if-none-match", etag)]).await;
        assert_eq!((status.as_u16(), body.as_str()), (304, ""));
        assert_eq!(headers["etag"], etag);
        assert_eq!(headers["last-modified"], first["last-modified"]);
        assert!(!headers.contains_key("content-length"));
        std::fs::write(folder.join("root/file.txt"), "changed!").unwrap();
        let (status, _, body) = ask(server, "GET", "/file.txt", &[("if-none-match", etag)]).await;
        assert_eq!((status.as_u16(), body.as_str()), (200, "changed!"));
    }

    #[tokio::test]
    async fn a_file_cut_while_it_is_sent_fails_the_body() {
        let Site { server, folder, .. } = &site().await;
        let path = folder.join("root/big.bin");
        std::fs::write(&path, vec![1; 3 * CHUNK_SIZE as usize]).unwrap();
        let request = Request::get("/big.bin").body(Body::empty()).unwrap();
        let mut body = server.call(request).await.into_body();
        assert_eq!(
            body.chunk().await.unwrap().unwrap().len() as u64,
            CHUNK_SIZE
        );
        fs::truncate(&path, CHUNK_SIZE).await.unwrap();
        assert!(body.chunk().await.unwrap().is_err());
        assert!(body.chunk().await.is_none());
    }

    /// Through a router and real sockets: `HEAD`, a method no route has, and a big file whole.
    #[tokio::test]
    async fn serves_over_http() {
        let Site { server, folder, .. } = &site().await;
        let big: Vec<u8> = (0..1_000_003_u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(folder.join("root/big.bin"), &big).unwrap();
        let router = HttpRouter::new()
            .add(Method::GET, "/*", server.clone())
            .unwrap();
        let http = HttpServer::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", http.local_addr().unwrap());
        tokio::spawn(http.serve(router));
        let client = HttpClient::new();
        let send = |method: &str, path: &str| {
            let request = Request::builder()
                .method(method)
                .uri(format!("{url}{path}"));
            client.execute(request.body(Body::empty()).unwrap())
        };
        let response = send("GET", "/big.bin").await.unwrap();
        assert_eq!(
            response.headers()["content-type"],
            "application/octet-stream"
        );
        assert_eq!(response.into_body().bytes().await.unwrap(), big);
        let response = send("HEAD", "/big.bin").await.unwrap();
        assert_eq!(response.headers()["content-length"], big.len().to_string());
        assert_eq!(response.into_body().bytes().await.unwrap(), "");
        assert_eq!(send("GET", "/").await.unwrap().status(), 200);
        assert_eq!(send("POST", "/file.txt").await.unwrap().status(), 404);
        assert_eq!(ask(server, "DELETE", "/file.txt", &[]).await.0, 404);
    }
}
