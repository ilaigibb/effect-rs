//! Serves files on this computer to `<img>`, `<video>` and CSS: the custom protocol in the window,
//! the dev server in a browser tab. A protocol's response is sent whole, so a range request gets
//! at most [`MAX_RANGE`] bytes and video asks for the rest as it plays.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

use rsfx::http::http::{HeaderMap, HeaderValue, Response, StatusCode, header};

const MAX_RANGE: u64 = 8 * 1024 * 1024;

/// The file a request names: its URL path, after the base, is the percent-encoded file path.
pub fn path_of(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n`, within a file of `size` bytes. One range only.
fn range(value: &str, size: u64) -> Option<(u64, u64)> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        (size.checked_sub(suffix.min(size))?, size.checked_sub(1)?)
    } else {
        let start: u64 = start.parse().ok()?;
        let end = if end.is_empty() {
            size.checked_sub(1)?
        } else {
            end.parse::<u64>().ok()?.min(size.checked_sub(1)?)
        };
        (start, end)
    };
    (start <= end).then(|| (start, end.min(start + MAX_RANGE - 1)))
}

fn empty(status: StatusCode) -> Response<Vec<u8>> {
    Response::builder().status(status).body(Vec::new()).unwrap()
}

/// The response for `path`, honoring `Range` and `If-None-Match`. `reader` is the page origin that
/// may read the bytes, which `<img crossorigin>` and canvas reads need from another origin.
pub fn serve(path: &Path, request: &HeaderMap, reader: Option<&HeaderValue>) -> Response<Vec<u8>> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return empty(StatusCode::NOT_FOUND);
    };
    let Ok(metadata) = file.metadata() else {
        return empty(StatusCode::NOT_FOUND);
    };
    if !metadata.is_file() {
        return empty(StatusCode::NOT_FOUND);
    }
    let size = metadata.len();
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_millis());
    let etag = format!("\"{size:x}-{modified:x}\"");
    let builder = Response::builder()
        .header(header::CONTENT_TYPE, content_type(path))
        // A file is data, never a page: an SVG or HTML file opened as a document runs no script
        // and gets an origin of its own, so it can't read other files through this server.
        .header(
            header::CONTENT_SECURITY_POLICY,
            "sandbox; default-src 'none'; style-src 'unsafe-inline'",
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, &etag)
        // Revalidate each time: the file can change, and the ETag keeps it cheap.
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::VARY, "Origin");
    let builder = match reader {
        Some(origin) => builder.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
        None => builder,
    };
    if request
        .get(header::IF_NONE_MATCH)
        .is_some_and(|value| value.as_bytes() == etag.as_bytes())
    {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Vec::new())
            .unwrap();
    }
    let requested = request
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let (status, start, end) = match requested {
        None => (StatusCode::OK, 0, size.saturating_sub(1)),
        Some(value) => match range(value, size) {
            Some((start, end)) => (StatusCode::PARTIAL_CONTENT, start, end),
            None => {
                return builder
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                    .body(Vec::new())
                    .unwrap();
            }
        },
    };
    let length = if size == 0 { 0 } else { end - start + 1 };
    let mut body = Vec::with_capacity(length as usize);
    if file.seek(SeekFrom::Start(start)).is_err()
        || file.take(length).read_to_end(&mut body).is_err()
    {
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let builder = builder.status(status);
    let builder = if status == StatusCode::PARTIAL_CONTENT {
        builder.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"))
    } else {
        builder
    };
    builder.body(body).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(range("bytes=0-", 10), Some((0, 9)));
        assert_eq!(range("bytes=2-4", 10), Some((2, 4)));
        assert_eq!(range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(range("bytes=5-100", 10), Some((5, 9)));
        assert_eq!(range("bytes=10-", 10), None);
        assert_eq!(range("bytes=0-", 0), None);
        assert_eq!(range("bytes=0-", 100 * MAX_RANGE), Some((0, MAX_RANGE - 1)));
    }

    #[test]
    fn paths() {
        assert_eq!(path_of("C%3A%5Ca%20b.png").as_deref(), Some(r"C:\a b.png"));
        assert_eq!(path_of("%2Ftmp%2Fx").as_deref(), Some("/tmp/x"));
        assert_eq!(path_of("%zz"), None);
    }
}
