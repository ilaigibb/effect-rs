//! `effect/http/Multipart`: reads a `multipart/form-data` body part by part as it arrives, so a
//! file is never whole in memory.
//!
//! ```ignore
//! let (parts, body) = request.into_parts();
//! let mut form = Multipart::new(&parts.headers, body, MultipartLimits::default())?;
//! while let Some(part) = form.next_part().await? {
//!     match part {
//!         Part::Field(field) => println!("{} = {}", field.key, field.value),
//!         Part::File(mut file) => {
//!             while let Some(chunk) = file.chunk().await? {
//!                 output.write_all(chunk).await?;
//!             }
//!         }
//!     }
//! }
//! ```

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::{Buf, Bytes, BytesMut};
use http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};

use crate::file_system::{self as fs, OpenFlag, OpenOptions, TempOptions};
use crate::http::find_my_way::percent_decode_bytes;
use crate::http::{Body, UrlParams};
use crate::{PlatformError, Scope};

/// The headers of one part, at most.
const MAX_HEADERS_SIZE: usize = 16 * 1024;
const MAX_HEADERS: usize = 100;
/// RFC 2046 allows no longer boundary, and looking for one costs as much as it is long.
const MAX_BOUNDARY_SIZE: usize = 70;
/// The name of a file [`Multipart::persisted`] writes, at most, without its number.
const MAX_FILE_NAME_SIZE: usize = 100;

/// What a body may hold before it is refused. The defaults are Effect's: only a field, which is
/// kept in memory, has a limit. Set the others for a server strangers can reach.
#[derive(Debug, Clone)]
pub struct MultipartLimits {
    pub max_parts: Option<usize>,
    /// In bytes, 10 MiB by default.
    pub max_field_size: usize,
    pub max_file_size: Option<u64>,
    /// Of the whole body, what lies between the parts included.
    pub max_total_size: Option<u64>,
    /// A part whose type contains one of these is a field, even with a file name.
    pub field_mime_types: &'static [&'static str],
}

impl Default for MultipartLimits {
    fn default() -> Self {
        Self {
            max_parts: None,
            max_field_size: 10 * 1024 * 1024,
            max_file_size: None,
            max_total_size: None,
            field_mime_types: &["application/json"],
        }
    }
}

/// Why a body could not be read. Once a [`Multipart`] fails, it fails the same way again.
#[derive(Debug, Clone)]
pub enum MultipartError {
    FileTooLarge,
    FieldTooLarge,
    BodyTooLarge,
    TooManyParts,
    /// The body is not valid multipart, and what is wrong with it.
    Parse(&'static str),
    /// The body stopped arriving, or a file could not be written.
    Internal(Arc<dyn std::error::Error + Send + Sync>),
}

impl MultipartError {
    /// The status Effect answers a request with when it fails like this.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::FileTooLarge | Self::FieldTooLarge | Self::BodyTooLarge | Self::TooManyParts => {
                StatusCode::PAYLOAD_TOO_LARGE
            }
            Self::Parse(_) => StatusCode::BAD_REQUEST,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl fmt::Display for MultipartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileTooLarge => f.write_str("FileTooLarge"),
            Self::FieldTooLarge => f.write_str("FieldTooLarge"),
            Self::BodyTooLarge => f.write_str("BodyTooLarge"),
            Self::TooManyParts => f.write_str("TooManyParts"),
            Self::Parse(why) => write!(f, "Parse: {why}"),
            Self::Internal(error) => write!(f, "InternalError: {error}"),
        }
    }
}

impl std::error::Error for MultipartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(error) => Some(&**error),
            _ => None,
        }
    }
}

impl From<PlatformError> for MultipartError {
    fn from(error: PlatformError) -> Self {
        Self::Internal(Arc::new(error))
    }
}

type Result<T> = std::result::Result<T, MultipartError>;

/// One part of a body.
#[derive(Debug)]
pub enum Part<'a> {
    Field(Field),
    File(FilePart<'a>),
}

/// A small value, read whole. Bytes that are not UTF-8 become `�`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub key: String,
    pub content_type: String,
    pub value: String,
}

/// A file as it arrives. What is not read of it is skipped.
pub struct FilePart<'a> {
    pub key: String,
    /// As the client sent it, so it can hold a path: never join it onto one.
    pub name: String,
    pub content_type: String,
    form: &'a mut Multipart,
}

impl FilePart<'_> {
    /// The next bytes of the file, or `None` at its end.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>> {
        let chunk = self.form.file_chunk().await;
        self.form.remember_failure(chunk)
    }

    /// The whole file in memory, as Effect's `contentEffect`. Set
    /// [`max_file_size`](MultipartLimits::max_file_size) first.
    pub async fn bytes(mut self) -> Result<Vec<u8>> {
        let mut content = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            content.extend_from_slice(&chunk);
        }
        Ok(content)
    }
}

impl fmt::Debug for FilePart<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FilePart")
            .field("key", &self.key)
            .field("name", &self.name)
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

/// What [`Multipart::persisted`] read.
#[derive(Debug, Clone, Default)]
pub struct Persisted {
    pub fields: UrlParams,
    pub files: Vec<PersistedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedFile {
    pub key: String,
    /// As the client sent it. The file at `path` has a safe name with the same extension.
    pub name: String,
    pub content_type: String,
    pub path: PathBuf,
}

/// A multipart body being read.
#[derive(Debug)]
pub struct Multipart {
    body: Body,
    limits: MultipartLimits,
    /// `\r\n--` and the boundary.
    delimiter: Vec<u8>,
    /// What has arrived and is not used yet.
    buffer: BytesMut,
    total_size: u64,
    parts: usize,
    state: State,
    /// What was read of the field `state` names, so a dropped `next_part` loses nothing.
    value: Vec<u8>,
}

/// What the buffer starts with.
#[derive(Debug)]
enum State {
    /// Text before the first part, which means nothing.
    Preamble,
    /// Right after a delimiter: the rest of its line, and the headers of a part.
    Headers,
    Field(Head),
    /// The content of a file, and how much of it was read.
    File(u64),
    Done,
    Failed(MultipartError),
}

#[derive(Debug)]
struct Head {
    key: String,
    filename: Option<String>,
    content_type: String,
}

impl Multipart {
    /// Reads `body` by the boundary its `Content-Type` names. Fails with `Parse` without one.
    pub fn new(headers: &HeaderMap, body: Body, limits: MultipartLimits) -> Result<Self> {
        let boundary = headers
            .get(CONTENT_TYPE)
            .and_then(parse_content_type)
            .and_then(|(_, boundary)| boundary)
            .filter(|boundary| (1..=MAX_BOUNDARY_SIZE).contains(&boundary.len()))
            .ok_or(MultipartError::Parse(
                "the Content-Type has no boundary of 1 to 70 bytes",
            ))?;
        Ok(Self {
            body,
            limits,
            delimiter: format!("\r\n--{boundary}").into_bytes(),
            // The first delimiter has no line before it.
            buffer: BytesMut::from("\r\n"),
            total_size: 0,
            parts: 0,
            state: State::Preamble,
            value: Vec::new(),
        })
    }

    /// The next part, or `None` after the last. Skips what is left of the file before it.
    pub async fn next_part(&mut self) -> Result<Option<Part<'_>>> {
        let part = self.advance().await;
        Ok(match self.remember_failure(part)? {
            None => None,
            Some((head, Some(value))) => Some(Part::Field(Field {
                key: head.key,
                content_type: head.content_type,
                value: String::from_utf8_lossy(&value).into_owned(),
            })),
            Some((head, None)) => Some(Part::File(FilePart {
                name: head.filename.unwrap_or_else(|| head.key.clone()),
                key: head.key,
                content_type: head.content_type,
                form: self,
            })),
        })
    }

    /// `Multipart.toPersisted`: reads every part, and writes the files to a new temporary
    /// directory that is removed when `scope` closes.
    ///
    /// In a handler, take the scope from [`scoped`](crate::scoped). A client that leaves drops the
    /// handler where it waits, and a `Scope::new()` to close at its end is then never closed.
    ///
    /// Unlike Effect's, every file name starts with a number, so two of them never meet on a disk
    /// that ignores case, and none is a device on Windows.
    pub async fn persisted(mut self, scope: &Scope) -> Result<Persisted> {
        let directory = fs::make_temp_directory_scoped(scope, TempOptions::default()).await?;
        let mut persisted = Persisted::default();
        while let Some(part) = self.next_part().await? {
            let mut file = match part {
                Part::Field(field) => {
                    persisted.fields.append(field.key, field.value);
                    continue;
                }
                // A form's file input that was left empty.
                Part::File(file) if file.name.is_empty() => continue,
                Part::File(file) => file,
            };
            let number = persisted.files.len();
            let path = directory.join(format!("{number}-{}", safe_file_name(&file.name)));
            let options = OpenOptions {
                flag: OpenFlag::WriteNew,
                ..OpenOptions::default()
            };
            let output = fs::open_with(&path, options).await?;
            while let Some(chunk) = file.chunk().await? {
                output.write_all(chunk).await?;
            }
            persisted.files.push(PersistedFile {
                key: file.key,
                name: file.name,
                content_type: file.content_type,
                path,
            });
        }
        Ok(persisted)
    }

    fn remember_failure<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            self.state = State::Failed(error.clone());
        }
        result
    }

    /// Moves to the next part: a field with its value, or a file at the start of its content.
    async fn advance(&mut self) -> Result<Option<(Head, Option<Vec<u8>>)>> {
        loop {
            match &self.state {
                State::Done => return Ok(None),
                State::Failed(error) => return Err(error.clone()),
                State::Preamble | State::File(_) => {
                    while self.content().await?.is_some() {}
                    self.state = State::Headers;
                }
                State::Field(_) => {
                    while let Some(chunk) = self.content().await? {
                        if chunk.len() > self.limits.max_field_size - self.value.len() {
                            return Err(MultipartError::FieldTooLarge);
                        }
                        self.value.extend_from_slice(&chunk);
                    }
                    if let State::Field(head) = std::mem::replace(&mut self.state, State::Headers) {
                        return Ok(Some((head, Some(std::mem::take(&mut self.value)))));
                    }
                }
                State::Headers => match self.head().await? {
                    None => self.state = State::Done,
                    Some(head) if self.is_file(&head) => {
                        self.state = State::File(0);
                        return Ok(Some((head, None)));
                    }
                    Some(head) => self.state = State::Field(head),
                },
            }
        }
    }

    fn is_file(&self, head: &Head) -> bool {
        let is_file = head.filename.is_some() || head.content_type == "application/octet-stream";
        let field_types = self.limits.field_mime_types;
        is_file
            && !field_types
                .iter()
                .any(|field_type| head.content_type.contains(field_type))
    }

    async fn file_chunk(&mut self) -> Result<Option<Bytes>> {
        match &self.state {
            State::File(_) => {}
            State::Failed(error) => return Err(error.clone()),
            _ => return Ok(None),
        }
        let chunk = self.content().await?;
        if chunk.is_none() {
            self.state = State::Headers;
        }
        Ok(chunk)
    }

    /// The next bytes before a delimiter, or `None` once the delimiter is taken from the buffer.
    async fn content(&mut self) -> Result<Option<Bytes>> {
        loop {
            let (length, is_delimiter) = until_delimiter(&self.buffer, &self.delimiter);
            if length > 0 {
                let content = self.buffer.split_to(length).freeze();
                if let State::File(size) = &mut self.state {
                    *size += content.len() as u64;
                    if self.limits.max_file_size.is_some_and(|max| *size > max) {
                        return Err(MultipartError::FileTooLarge);
                    }
                }
                return Ok(Some(content));
            }
            if is_delimiter {
                self.buffer.advance(self.delimiter.len());
                return Ok(None);
            }
            self.fill().await?;
        }
    }

    /// The headers of the part after a delimiter, or `None` when that was the last delimiter.
    async fn head(&mut self) -> Result<Option<Head>> {
        const END: &[u8] = b"\r\n\r\n";
        while self.buffer.len() < 2 {
            self.fill().await?;
        }
        if self.buffer.starts_with(b"--") {
            return Ok(None);
        }
        if self.limits.max_parts.is_some_and(|max| self.parts >= max) {
            return Err(MultipartError::TooManyParts);
        }
        let mut searched = 0;
        let size = loop {
            let unread = &self.buffer[searched..];
            if let Some(at) = unread.windows(END.len()).position(|bytes| bytes == END) {
                break searched + at;
            }
            if self.buffer.len() > MAX_HEADERS_SIZE {
                break self.buffer.len();
            }
            searched = self.buffer.len().saturating_sub(END.len() - 1);
            self.fill().await?;
        };
        if size > MAX_HEADERS_SIZE {
            return Err(MultipartError::Parse("the headers of a part are too large"));
        }
        let head = self.buffer.split_to(size + END.len());
        self.parts += 1;
        parse_head(&head[..size]).map(Some)
    }

    /// Waits for more of the body.
    async fn fill(&mut self) -> Result<()> {
        let chunk = match self.body.chunk().await {
            Some(Ok(chunk)) => chunk,
            Some(Err(error)) => return Err(MultipartError::Internal(error.into())),
            None => {
                return Err(MultipartError::Parse(
                    "the body ends before its last boundary",
                ));
            }
        };
        self.total_size += chunk.len() as u64;
        if self
            .limits
            .max_total_size
            .is_some_and(|max| self.total_size > max)
        {
            return Err(MultipartError::BodyTooLarge);
        }
        self.buffer.extend_from_slice(&chunk);
        Ok(())
    }
}

/// How much of `buffer` is content, and whether a whole delimiter follows it. An end that may turn
/// out to be the start of one is not content yet.
fn until_delimiter(buffer: &[u8], delimiter: &[u8]) -> (usize, bool) {
    let mut from = 0;
    while let Some(at) = buffer[from..].iter().position(|byte| *byte == b'\r') {
        let at = from + at;
        let rest = &buffer[at..];
        if rest.starts_with(delimiter) {
            return (at, true);
        }
        if delimiter.starts_with(rest) {
            return (at, false);
        }
        from = at + 1;
    }
    (buffer.len(), false)
}

/// Reads what is between a delimiter and the empty line before the content.
fn parse_head(head: &[u8]) -> Result<Head> {
    // Every other line feed is refused by `HeaderValue`.
    let mut lines = Vec::new();
    let mut rest = head;
    while let Some(at) = rest.windows(2).position(|bytes| bytes == b"\r\n") {
        lines.push(&rest[..at]);
        rest = &rest[at + 2..];
    }
    lines.push(rest);

    let (after_delimiter, lines) = lines.split_first().expect("pushed above");
    if !after_delimiter.iter().all(|byte| is_blank(*byte as char)) {
        return Err(MultipartError::Parse("a boundary is not alone on its line"));
    }
    if lines.is_empty() || lines.len() > MAX_HEADERS {
        return Err(MultipartError::Parse("a part has no headers, or too many"));
    }
    let mut headers = HeaderMap::new();
    for line in lines {
        let (name, value) =
            parse_header(line).ok_or(MultipartError::Parse("a header is invalid"))?;
        headers.append(name, value);
    }

    let mut dispositions = headers.get_all(CONTENT_DISPOSITION).iter();
    let (key, filename) = match (dispositions.next(), dispositions.next()) {
        (None, _) => (String::new(), None),
        (Some(disposition), None) => parse_disposition(disposition)
            .ok_or(MultipartError::Parse("a Content-Disposition is invalid"))?,
        _ => return Err(MultipartError::Parse("a part has two Content-Dispositions")),
    };
    let content_type = match headers.get(CONTENT_TYPE).and_then(parse_content_type) {
        Some((content_type, _)) => content_type,
        None if filename.is_some() => "application/octet-stream".to_owned(),
        None => "text/plain".to_owned(),
    };
    Ok(Head {
        key,
        filename,
        content_type,
    })
}

fn parse_header(line: &[u8]) -> Option<(HeaderName, HeaderValue)> {
    let colon = line.iter().position(|byte| *byte == b':')?;
    let value = line[colon + 1..].trim_ascii();
    Some((
        HeaderName::from_bytes(&line[..colon]).ok()?,
        HeaderValue::from_bytes(value).ok()?,
    ))
}

/// The media type in lower case, and its boundary.
fn parse_content_type(value: &HeaderValue) -> Option<(String, Option<String>)> {
    let value = String::from_utf8_lossy(value.as_bytes());
    let (media_type, parameters) = parse_parameters(&value)?;
    let (kind, subtype) = media_type.split_once('/')?;
    if !is_token(kind) || !is_token(subtype) {
        return None;
    }
    let boundary = parameters.iter().rev().find(|(name, _)| name == "boundary");
    Some((media_type, boundary.map(|(_, value)| unescape(value))))
}

/// The name of a part and of its file, or `None` when the header is malformed, names something
/// twice, or is a `form-data` without a name.
///
/// Backslashes stay as they are: a browser may send a Windows path.
fn parse_disposition(value: &HeaderValue) -> Option<(String, Option<String>)> {
    let value = String::from_utf8_lossy(value.as_bytes());
    let (disposition, parameters) = parse_parameters(&value)?;
    let mut names: Vec<_> = parameters.iter().map(|(name, _)| name).collect();
    names.sort_unstable();
    if !is_token(&disposition) || names.windows(2).any(|names| names[0] == names[1]) {
        return None;
    }
    let get = |wanted: &str| {
        let found = parameters.iter().find(|(name, _)| name == wanted);
        found.map(|(_, value)| (*value).to_owned())
    };
    let key = match get("name") {
        None if disposition == "form-data" => return None,
        key => key.unwrap_or_default(),
    };
    let filename = match get("filename*") {
        Some(encoded) => Some(decode_extended(&encoded)?),
        None => get("filename"),
    };
    Some((key, filename))
}

/// Splits `value; name=token; name="quoted"` into the value and the parameters, names in lower
/// case and quoted text without its quotes but with its escapes. `None` when anything else is
/// there.
fn parse_parameters(header: &str) -> Option<(String, Vec<(String, &str)>)> {
    let end = header.find(';').unwrap_or(header.len());
    let (value, mut rest) = header.split_at(end);
    let mut parameters = Vec::new();
    while !rest.is_empty() {
        let (name, after) = rest.strip_prefix(';')?.split_once('=')?;
        let name = name.trim_matches(is_blank);
        if !is_token(name) {
            return None;
        }
        let after = after.trim_start_matches(is_blank);
        let value;
        (value, rest) = match after.strip_prefix('"') {
            Some(quoted) => {
                let end = closing_quote(quoted)?;
                (&quoted[..end], &quoted[end + 1..])
            }
            None => {
                let end = after
                    .find(|c| c == ';' || is_blank(c))
                    .unwrap_or(after.len());
                let (token, rest) = after.split_at(end);
                is_token(token).then_some((token, rest))?
            }
        };
        rest = rest.trim_start_matches(is_blank);
        parameters.push((name.to_ascii_lowercase(), value));
    }
    Some((
        value.trim_matches(is_blank).to_ascii_lowercase(),
        parameters,
    ))
}

fn closing_quote(quoted: &str) -> Option<usize> {
    let mut escaped = false;
    quoted.bytes().position(|byte| {
        let is_quote = byte == b'"' && !escaped;
        escaped = byte == b'\\' && !escaped;
        is_quote
    })
}

fn unescape(quoted: &str) -> String {
    let mut chars = quoted.chars();
    let next = || match chars.next()? {
        '\\' => chars.next(),
        other => Some(other),
    };
    std::iter::from_fn(next).collect()
}

/// The value of a `filename*`, as RFC 8187 writes it: `UTF-8'en'%E2%82%AC.txt`.
fn decode_extended(value: &str) -> Option<String> {
    let mut pieces = value.splitn(3, '\'');
    let (charset, language, text) = (pieces.next()?, pieces.next()?, pieces.next()?);
    let is_language = |c: char| c.is_ascii_alphanumeric() || c == '-';
    let is_text = |c: char| c.is_ascii_alphanumeric() || "%!#$&+.^_`|~-".contains(c);
    if !language.chars().all(is_language) || !text.chars().all(is_text) {
        return None;
    }
    let bytes = percent_decode_bytes(text)?;
    if charset.eq_ignore_ascii_case("utf-8") {
        String::from_utf8(bytes).ok()
    } else if charset.eq_ignore_ascii_case("iso-8859-1") {
        // The first 256 characters of Unicode are this charset.
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        None
    }
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn is_token(text: &str) -> bool {
    let is_token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    !text.is_empty() && text.chars().all(is_token)
}

/// The end of a client's file name, which is where its extension is, as a name any disk takes
/// after a number: no folders, and nothing Windows refuses or reads as something else.
fn safe_file_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let is_refused = |c: char| c.is_control() || "<>:\"|?*".contains(c);
    let name = name.replace(is_refused, "_");
    let name = name.trim_end_matches(['.', ' ']);
    let mut start = name.len().saturating_sub(MAX_FILE_NAME_SIZE);
    while !name.is_char_boundary(start) {
        start += 1;
    }
    match &name[start..] {
        "" => "file".to_owned(),
        name => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// Sends its chunks one by one, and then waits forever if told to.
    struct Chunks(std::vec::IntoIter<Bytes>, bool);

    impl futures_core::Stream for Chunks {
        type Item = std::result::Result<Bytes, std::io::Error>;

        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            match self.0.next() {
                Some(chunk) => Poll::Ready(Some(Ok(chunk))),
                None if self.1 => Poll::Pending,
                None => Poll::Ready(None),
            }
        }
    }

    fn chunks(body: &[u8], size: usize) -> Body {
        let chunks: Vec<_> = body.chunks(size).map(Bytes::copy_from_slice).collect();
        Body::stream(Chunks(chunks.into_iter(), false))
    }

    fn form(body: Body, limits: MultipartLimits) -> Multipart {
        let content_type = HeaderValue::from_static("multipart/form-data; boundary=----b");
        Multipart::new(
            &HeaderMap::from_iter([(CONTENT_TYPE, content_type)]),
            body,
            limits,
        )
        .unwrap()
    }

    /// Every part as one line: `key=value` or `key:name:type=content`.
    async fn read(form: &mut Multipart) -> Result<Vec<String>> {
        let mut parts = Vec::new();
        while let Some(part) = form.next_part().await? {
            parts.push(match part {
                Part::Field(field) => format!("{}={}", field.key, field.value),
                Part::File(file) => {
                    let head = format!("{}:{}:{}", file.key, file.name, file.content_type);
                    let content = file.bytes().await?;
                    format!("{head}={}", String::from_utf8_lossy(&content))
                }
            });
        }
        Ok(parts)
    }

    /// Reads a body in one chunk and byte by byte, which must not differ.
    async fn read_all(body: &str) -> Result<Vec<String>> {
        let whole = read(&mut form(
            body.to_owned().into(),
            MultipartLimits::default(),
        ))
        .await;
        for size in [1, 2, 3, 7] {
            let body = chunks(body.as_bytes(), size);
            let split = read(&mut form(body, MultipartLimits::default())).await;
            assert_eq!(
                format!("{split:?}"),
                format!("{whole:?}"),
                "in chunks of {size}"
            );
        }
        whole
    }

    fn part(headers: &str, content: &str) -> String {
        format!("------b\r\n{headers}\r\n\r\n{content}\r\n")
    }

    fn field(name: &str, value: &str) -> String {
        part(
            &format!("Content-Disposition: form-data; name=\"{name}\""),
            value,
        )
    }

    fn file(name: &str, content: &str) -> String {
        let headers = format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
             Content-Type: text/plain"
        );
        part(&headers, content)
    }

    const LAST: &str = "------b--\r\n";

    #[tokio::test]
    async fn reads_fields_and_files() {
        let big = "A".repeat(100_000);
        let body = field("foo", "bar") + &file("foo.txt", &big) + &field("empty", "") + LAST;
        let expected = [
            "foo=bar",
            &format!("file:foo.txt:text/plain={big}"),
            "empty=",
        ];
        assert_eq!(read_all(&body).await.unwrap(), expected);
        assert_eq!(read_all(LAST).await.unwrap(), [""; 0]);
        // Without a last line break, and with text around the parts.
        let body = format!("preamble\r\n--\r\n{}------b--", field("a", "1"));
        assert_eq!(read_all(&body).await.unwrap(), ["a=1"]);
        let body = field("a", "1") + LAST + &field("epilogue", "2");
        assert_eq!(read_all(&body).await.unwrap(), ["a=1"]);
        // Blanks may follow a boundary.
        let body = field("a", "1").replace("------b\r\n", "------b \t\r\n") + LAST;
        assert_eq!(read_all(&body).await.unwrap(), ["a=1"]);
    }

    #[tokio::test]
    async fn content_may_look_like_a_boundary() {
        for content in [
            "\r",
            "\n",
            "\r\n",
            "\r\r\n",
            "\r\n--",
            "\r\n------",
            "\r\n-----b",
            "------b",
            "\r\r\n----",
            "\r\n\r\n",
            "a\r\n------\r\n------",
            "\n------b",
            "\r------b",
        ] {
            let body = file("a", content) + &field("b", content) + LAST;
            let expected = [
                format!("file:a:text/plain={content}"),
                format!("b={content}"),
            ];
            assert_eq!(read_all(&body).await.unwrap(), expected, "{content:?}");
        }
    }

    #[tokio::test]
    async fn a_file_can_be_left_unread() {
        let body = file("a.txt", &"a".repeat(5000)) + &file("b.txt", "content") + LAST;
        let mut form = form(chunks(body.as_bytes(), 100), MultipartLimits::default());
        let Some(Part::File(mut first)) = form.next_part().await.unwrap() else {
            panic!("not a file");
        };
        assert!(first.chunk().await.unwrap().is_some());
        assert_eq!(
            read(&mut form).await.unwrap(),
            ["file:b.txt:text/plain=content"]
        );
        assert!(form.next_part().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_end_of_a_file_is_not_the_next_part() {
        let body = file("a.txt", "one") + &file("b.txt", "two") + LAST;
        let mut form = form(body.into(), MultipartLimits::default());
        let Some(Part::File(mut first)) = form.next_part().await.unwrap() else {
            panic!("not a file");
        };
        assert_eq!(first.chunk().await.unwrap().unwrap(), "one");
        assert!(first.chunk().await.unwrap().is_none());
        assert!(first.chunk().await.unwrap().is_none());
        assert_eq!(
            read(&mut form).await.unwrap(),
            ["file:b.txt:text/plain=two"]
        );
    }

    /// The parts that have arrived come out while the client keeps the rest to itself.
    #[tokio::test(start_paused = true)]
    async fn does_not_wait_for_more_than_it_needs() {
        let body = file("a.txt", "contents") + &field("description", "test") + LAST;
        let body: Vec<_> = body
            .as_bytes()
            .chunks(64)
            .map(Bytes::copy_from_slice)
            .collect();
        let body = Body::stream(Chunks(body.into_iter(), true));
        let mut form = form(body, MultipartLimits::default());
        let parts = tokio::time::timeout(std::time::Duration::from_secs(2), read(&mut form));
        let expected = ["file:a.txt:text/plain=contents", "description=test"];
        assert_eq!(parts.await.unwrap().unwrap(), expected);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_read_loses_nothing() {
        struct Channel(tokio::sync::mpsc::UnboundedReceiver<Bytes>);
        impl futures_core::Stream for Channel {
            type Item = std::result::Result<Bytes, std::io::Error>;
            fn poll_next(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<Option<Self::Item>> {
                self.0.poll_recv(cx).map(|chunk| chunk.map(Ok))
            }
        }
        let (next, receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut form = form(Body::stream(Channel(receiver)), MultipartLimits::default());
        let body = field("a", "12345") + LAST;
        for byte in body.bytes().take(body.len() - LAST.len()) {
            next.send(Bytes::copy_from_slice(&[byte])).unwrap();
            let wait = std::time::Duration::from_millis(1);
            assert!(tokio::time::timeout(wait, form.next_part()).await.is_err());
        }
        next.send(Bytes::from_static(LAST.as_bytes())).unwrap();
        assert_eq!(read(&mut form).await.unwrap(), ["a=12345"]);
    }

    #[tokio::test]
    async fn refuses_what_is_over_a_limit() {
        let limits = MultipartLimits::default;
        let three = file("a", "aa") + &file("b", "bb") + &field("c", "cc") + LAST;
        let size = three.len();
        // The last boundary ends the form, two bytes before the body ends.
        for (limits, expected, read_before) in [
            (
                MultipartLimits {
                    max_parts: Some(2),
                    ..limits()
                },
                "TooManyParts",
                2,
            ),
            (
                MultipartLimits {
                    max_parts: Some(0),
                    ..limits()
                },
                "TooManyParts",
                0,
            ),
            (
                MultipartLimits {
                    max_file_size: Some(1),
                    ..limits()
                },
                "FileTooLarge",
                0,
            ),
            (
                MultipartLimits {
                    max_field_size: 1,
                    ..limits()
                },
                "FieldTooLarge",
                2,
            ),
            (
                MultipartLimits {
                    max_field_size: 0,
                    ..limits()
                },
                "FieldTooLarge",
                2,
            ),
            (
                MultipartLimits {
                    max_total_size: Some(size as u64 - 3),
                    ..limits()
                },
                "BodyTooLarge",
                3,
            ),
        ] {
            let mut form = form(chunks(three.as_bytes(), 1), limits);
            let mut parts = 0;
            let error = loop {
                match form.next_part().await {
                    Ok(Some(Part::File(file))) => match file.bytes().await {
                        Ok(_) => parts += 1,
                        Err(error) => break error,
                    },
                    Ok(Some(_)) => parts += 1,
                    Ok(None) => panic!("{expected} was not refused"),
                    Err(error) => break error,
                }
            };
            assert_eq!((&*error.to_string(), parts), (expected, read_before));
            assert_eq!(error.status(), 413);
            // It stays failed, for a caller that missed the error of a file.
            assert_eq!(form.next_part().await.unwrap_err().to_string(), expected);
        }
        let exact = MultipartLimits {
            max_parts: Some(3),
            max_file_size: Some(2),
            max_field_size: 2,
            max_total_size: Some(size as u64),
            ..limits()
        };
        assert_eq!(
            read(&mut form(three.clone().into(), exact))
                .await
                .unwrap()
                .len(),
            3
        );
        // A file that is skipped counts too.
        let limits = MultipartLimits {
            max_file_size: Some(1),
            ..limits()
        };
        let mut form = form(three.into(), limits);
        assert!(form.next_part().await.is_ok());
        assert_eq!(
            form.next_part().await.unwrap_err().to_string(),
            "FileTooLarge"
        );
    }

    #[tokio::test]
    async fn a_body_that_stops_fails_the_file() {
        let start = file("a.txt", "hello");
        let start = &start[..start.len() - 2];
        let error = read_all(start).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Parse: the body ends before its last boundary"
        );
        assert_eq!(error.status(), 400);
        for end in 0..start.len() {
            assert!(read_all(&start[..end]).await.is_err(), "cut at {end}");
        }

        struct Fails(Option<Bytes>);
        impl futures_core::Stream for Fails {
            type Item = std::result::Result<Bytes, std::io::Error>;
            fn poll_next(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
            ) -> Poll<Option<Self::Item>> {
                let next = self
                    .0
                    .take()
                    .ok_or_else(|| std::io::Error::other("read failed"));
                Poll::Ready(Some(next))
            }
        }
        let body = Body::stream(Fails(Some(Bytes::copy_from_slice(start.as_bytes()))));
        let mut form = form(body, MultipartLimits::default());
        let Some(Part::File(mut file)) = form.next_part().await.unwrap() else {
            panic!("not a file");
        };
        assert_eq!(file.chunk().await.unwrap().unwrap(), "hello");
        let error = file.chunk().await.unwrap_err();
        assert_eq!(error.status(), 500);
        assert_eq!(
            std::error::Error::source(&error).unwrap().to_string(),
            "read failed"
        );
    }

    /// The first is Effect's own table.
    #[tokio::test]
    async fn reads_file_names() {
        for (disposition, expected) in [
            ("filename*=UTF-8'en'%E2%82%AC.txt", Some("€.txt")),
            ("filename*=iso-8859-1''%E4.txt", Some("ä.txt")),
            (
                "filename*=UTF-8''%E2%82%AC.txt; filename=\"fallback.txt\"",
                Some("€.txt"),
            ),
            ("filename=my file.txt", None),
            ("filename*=UTF-8''%ZZ.txt", None),
            ("\tfilename = \"file.txt\"", Some("file.txt")),
            ("filename=\"first.txt\"; FILENAME=\"second.txt\"", None),
            ("filename=\"a\tb\\\tc.txt\"", Some("a\tb\\\tc.txt")),
            ("filename=\"日本語.txt\"", Some("日本語.txt")),
            ("filename=\"C:\\dir\\a.txt\"", Some("C:\\dir\\a.txt")),
            ("filename=\"a;b=c.txt\"", Some("a;b=c.txt")),
            ("filename=\"a\\\"b.txt\"", Some("a\\\"b.txt")),
            ("filename=token.txt", Some("token.txt")),
            ("filename=\"\"", Some("")),
            ("filename=\"open.txt", None),
            ("filename=\"a.txt\\\"", None),
            ("filename=\"a.txt\"x", None),
            ("filename=", None),
            ("filename", None),
            ("=a.txt", None),
            ("name=\"again\"", None),
            ("filename*=UTF-8''%+1.txt", None),
            ("filename*=UTF-8''%E2%82.txt", None),
            ("filename*=UTF-8''%4", None),
            ("filename*=utf-16''a.txt", None),
            ("filename*=a.txt", None),
            ("filename*=\"UTF-8''a b.txt\"", None),
        ] {
            let headers = format!("Content-Disposition: form-data; name=\"upload\"; {disposition}");
            let result = read_all(&(part(&headers, "content") + LAST)).await;
            match expected {
                Some(name) => {
                    let expected = format!("upload:{name}:application/octet-stream=content");
                    assert_eq!(result.unwrap(), [expected], "{disposition}");
                }
                None => {
                    let error = result.expect_err(disposition).to_string();
                    assert_eq!(
                        error, "Parse: a Content-Disposition is invalid",
                        "{disposition}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn tells_fields_from_files() {
        let named = "Content-Disposition: form-data; name=a";
        for (headers, expected) in [
            (
                format!("{named}; filename=b\r\ncontent-TYPE:  Text/HTML; charset=utf-8 "),
                "a:b:text/html=1",
            ),
            (
                format!("{named}\r\nContent-Type: application/octet-stream"),
                "a:a:application/octet-stream=1",
            ),
            (format!("{named}\r\nContent-Type: image/png"), "a=1"),
            (
                format!("{named}; filename=b\r\nContent-Type: application/json"),
                "a=1",
            ),
            (format!("{named}\r\nContent-Type: nonsense"), "a=1"),
            ("X-Other: 1".to_owned(), "=1"),
        ] {
            assert_eq!(
                read_all(&(part(&headers, "1") + LAST)).await.unwrap(),
                [expected]
            );
        }
    }

    #[tokio::test]
    async fn refuses_invalid_headers() {
        let named = "Content-Disposition: form-data; name=a";
        let many = format!("{named}{}", "\r\nx: y".repeat(100));
        let large = format!("{named}\r\nx: {}", "y".repeat(MAX_HEADERS_SIZE));
        for headers in [
            "Content-Disposition: form-data",
            "Content-Disposition:",
            "Content-Disposition: form data; name=a",
            "no colon",
            ": no name",
            "bad name: x",
            "x : y",
            &format!("{named}\r\n folded: x"),
            &format!("{named}\r\nx: a\nb: c"),
            &format!("{named}\r\nx: a\rb"),
            &format!("{named}\r\nx: \0"),
            &format!("{named}\r\n{named}"),
            &many,
            &large,
        ] {
            let error = read_all(&(part(headers, "1") + LAST))
                .await
                .expect_err(headers);
            assert_eq!(error.status(), 400, "{headers:?}");
        }
        for body in [
            "------b\r\n\r\nno headers\r\n------b--",
            "------bX\r\nContent-Disposition: form-data; name=a\r\n\r\n1\r\n------b--",
            "------b-\r\nContent-Disposition: form-data; name=a\r\n\r\n1\r\n------b--",
            "------b\nContent-Disposition: form-data; name=a\n\n1\n------b--",
            "no boundary",
            "",
        ] {
            assert_eq!(
                read_all(body).await.expect_err(body).status(),
                400,
                "{body:?}"
            );
        }
        // Headers without an end do not fill the memory.
        let endless = Bytes::from(format!("------b\r\nx: {}", "y".repeat(1000)));
        let endless = std::iter::once(endless).chain((0..1000).map(|_| "y".repeat(1000).into()));
        let endless = Body::stream(Chunks(endless.collect::<Vec<_>>().into_iter(), true));
        let mut form = form(endless, MultipartLimits::default());
        let error = form.next_part().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Parse: the headers of a part are too large"
        );
        assert!(form.buffer.len() < 2 * MAX_HEADERS_SIZE);
    }

    #[test]
    fn reads_the_boundary() {
        for (content_type, expected) in [
            ("multipart/form-data; boundary=abc", Some("abc")),
            (
                "Multipart/Form-Data;charset=utf-8;BOUNDARY=\"a b\"",
                Some("a b"),
            ),
            (
                "multipart/form-data; boundary=\"a\tb\\\tc\\\"\"",
                Some("a\tb\tc\""),
            ),
            ("multipart/form-data; boundary=\"\"", None),
            ("multipart/form-data; boundary=", None),
            ("multipart/form-data; boundary=a b", None),
            ("multipart/form-data", None),
            ("multipart; boundary=abc", None),
            ("; boundary=abc", None),
            ("", None),
        ] {
            let headers = HeaderMap::from_iter([(CONTENT_TYPE, content_type.parse().unwrap())]);
            let form = Multipart::new(&headers, Body::empty(), MultipartLimits::default());
            let delimiter = form.map(|form| form.delimiter).ok();
            let expected = expected.map(|boundary| format!("\r\n--{boundary}").into_bytes());
            assert_eq!(delimiter, expected, "{content_type}");
        }
        for (length, is_read) in [(70, true), (71, false), (100_000, false)] {
            let content_type = format!("multipart/form-data; boundary={}", "b".repeat(length));
            let headers = HeaderMap::from_iter([(CONTENT_TYPE, content_type.parse().unwrap())]);
            let form = Multipart::new(&headers, Body::empty(), MultipartLimits::default());
            assert_eq!(form.is_ok(), is_read, "{length}");
        }
        let missing = Multipart::new(&HeaderMap::new(), Body::empty(), MultipartLimits::default());
        assert_eq!(missing.unwrap_err().status(), 400);
    }

    #[tokio::test]
    async fn persists_files_in_a_folder_of_their_own() {
        let long = format!("{}.pdf", "文".repeat(90));
        let names = [
            "same.txt",
            "same.txt",
            "SAME.txt",
            ".",
            "..",
            &long,
            "../../up.txt",
            "C:\\x\\..\\back.txt",
            "/etc/passwd",
            "NUL",
            "a:stream",
            "dots. .",
            "a<b>|?*.txt",
            "..\\..",
            "a/",
        ];
        let mut body = field("a", "1") + &field("a", "2") + &file("", "");
        for (index, name) in names.iter().enumerate() {
            body += &file(name, &format!("content {index}"));
        }
        body += LAST;
        let scope = Scope::new();
        let form = form(chunks(body.as_bytes(), 50), MultipartLimits::default());
        let persisted = form.persisted(&scope).await.unwrap();
        assert_eq!(
            persisted.fields.get_all("a").collect::<Vec<_>>(),
            ["1", "2"]
        );
        let sent: Vec<_> = persisted.files.iter().map(|file| &*file.name).collect();
        assert_eq!(sent, names);

        let folder = persisted.files[0].path.parent().unwrap().to_owned();
        for (index, file) in persisted.files.iter().enumerate() {
            assert_eq!(file.path.parent(), Some(&*folder), "{}", file.name);
            assert!(file.path.file_name().unwrap().len() <= 128);
            assert_eq!(
                std::fs::read_to_string(&file.path).unwrap(),
                format!("content {index}")
            );
        }
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), names.len());
        let written = |index: usize| {
            persisted.files[index]
                .path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        };
        assert_eq!(written(0), "0-same.txt");
        assert_eq!(written(4), "4-file");
        assert!(written(5).ends_with("文.pdf"));
        assert_eq!(written(7), "7-back.txt");
        assert_eq!(written(10), "10-a_stream");
        assert_eq!(written(11), "11-dots");
        scope.close().await;
        assert!(!folder.exists());
    }

    #[tokio::test]
    async fn a_failed_upload_leaves_nothing_after_its_scope() {
        let scope = Scope::new();
        let limits = MultipartLimits {
            max_file_size: Some(3),
            ..MultipartLimits::default()
        };
        let body = file("a", "abc") + &file("b", "abcd") + LAST;
        let error = form(body.into(), limits)
            .persisted(&scope)
            .await
            .unwrap_err();
        assert!(matches!(error, MultipartError::FileTooLarge));
        scope.close().await;
    }
}
