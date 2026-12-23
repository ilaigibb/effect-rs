//! How messages become frames: Effect's `RpcSerialization` (`json`, `ndjson`, `jsonRpc`,
//! `ndJsonRpc`). A [`Parser`] holds per-connection state (partial ndjson lines, JSON-RPC
//! batches), as Effect's does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use rsfx::json::to_string;

use crate::rpc::json::{js_number, js_truthy};

/// A wire serialization, as `RpcSerialization` in Effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RpcSerialization {
    Json,
    Ndjson,
    JsonRpc,
    NdJsonRpc,
}

impl RpcSerialization {
    pub const ALL: [RpcSerialization; 4] =
        [Self::Json, Self::Ndjson, Self::JsonRpc, Self::NdJsonRpc];

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Json | Self::JsonRpc => "application/json",
            Self::Ndjson => "application/x-ndjson",
            Self::NdJsonRpc => "application/json-rpc",
        }
    }

    /// Whether one transport frame can carry several messages split by newlines. Effect streams
    /// HTTP responses only for framed serializations.
    pub fn includes_framing(self) -> bool {
        matches!(self, Self::Ndjson | Self::NdJsonRpc)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Ndjson => "ndjson",
            Self::JsonRpc => "jsonRpc",
            Self::NdJsonRpc => "ndJsonRpc",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|serialization| serialization.name() == name)
    }

    pub fn parser(self) -> Parser {
        Parser {
            serialization: self,
            buffer: String::new(),
            batches: Arc::default(),
        }
    }
}

/// The most an unfinished ndjson frame may hold, in UTF-16 code units as Effect counts them:
/// the default `maxBufferSize` of Effect's framed serializations.
pub const MAX_BUFFER_SIZE: usize = 16 * 1024 * 1024;

/// A frame that could not be decoded.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodeError {
    /// Carries the defect Effect would answer with.
    Invalid(Value),
    /// An unfinished frame grew past [`MAX_BUFFER_SIZE`], as Effect's `MaxBufferSizeExceeded`.
    /// A socket answers with the defect, then closes with 1009.
    MaxBufferSizeExceeded,
}

impl DecodeError {
    pub fn defect(&self) -> Value {
        match self {
            Self::Invalid(defect) => defect.clone(),
            Self::MaxBufferSizeExceeded => json!({
                "name": "MaxBufferSizeExceeded",
                "message": max_buffer_size_message(),
            }),
        }
    }
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(defect) => write!(f, "{defect}"),
            Self::MaxBufferSizeExceeded => {
                write!(f, "MaxBufferSizeExceeded: {}", max_buffer_size_message())
            }
        }
    }
}

fn max_buffer_size_message() -> String {
    format!("RPC serialization buffer exceeded the maximum size of {MAX_BUFFER_SIZE}")
}

/// Whether `text` is longer than [`MAX_BUFFER_SIZE`] in UTF-16 code units, which never
/// outnumber its UTF-8 bytes.
fn exceeds_max_buffer_size(text: &str) -> bool {
    text.len() > MAX_BUFFER_SIZE && text.encode_utf16().count() > MAX_BUFFER_SIZE
}

type Batches = Arc<Mutex<HashMap<String, Arc<Mutex<Batch>>>>>;

#[derive(Default)]
struct Batch {
    size: usize,
    responses: Vec<(String, Value)>,
}

/// Turns frames into messages and messages into frames for one connection.
pub struct Parser {
    serialization: RpcSerialization,
    buffer: String,
    batches: Batches,
}

impl Parser {
    /// Decodes a frame into messages. Messages are left as JSON values because the server must
    /// answer malformed ones the way Effect does, which needs the raw shape.
    pub fn decode(&mut self, frame: &str) -> Result<Vec<Value>, DecodeError> {
        match self.serialization {
            RpcSerialization::Json => {
                let decoded = parse(frame).map_err(DecodeError::Invalid)?;
                Ok(match decoded {
                    Value::Array(items) => items,
                    other => vec![other],
                })
            }
            RpcSerialization::Ndjson => self.decode_lines(frame),
            RpcSerialization::JsonRpc => {
                let decoded = parse(frame).map_err(DecodeError::Invalid)?;
                Ok(decode_json_rpc(decoded, &self.batches))
            }
            RpcSerialization::NdJsonRpc => {
                let lines = self.decode_lines(frame)?;
                Ok(lines
                    .into_iter()
                    .flat_map(|line| decode_json_rpc(line, &self.batches))
                    .collect())
            }
        }
    }

    fn decode_lines(&mut self, frame: &str) -> Result<Vec<Value>, DecodeError> {
        // What is left from the last frame holds no newline, so only the new text is searched.
        let mut searched = self.buffer.len();
        self.buffer.push_str(frame);
        let mut items = Vec::new();
        let mut position = 0;
        while let Some(offset) = self.buffer[searched..].find('\n') {
            let newline = searched + offset;
            searched = newline + 1;
            let end = if newline > position && self.buffer.as_bytes()[newline - 1] == b'\r' {
                newline - 1
            } else {
                newline
            };
            if exceeds_max_buffer_size(&self.buffer[position..newline]) {
                self.buffer.clear();
                return Err(DecodeError::MaxBufferSizeExceeded);
            }
            let line = &self.buffer[position..end];
            position = newline + 1;
            if line.is_empty() || line.chars().all(|c| c == ' ' || c == '\t') {
                continue;
            }
            match parse(line) {
                Ok(value) => items.push(value),
                Err(cause) => {
                    self.buffer.clear();
                    return Err(DecodeError::Invalid(json!({
                        "name": "NdjsonDecodeError",
                        "message": "",
                        "cause": cause
                    })));
                }
            }
        }
        self.buffer.drain(..position);
        if exceeds_max_buffer_size(&self.buffer) {
            self.buffer.clear();
            return Err(DecodeError::MaxBufferSizeExceeded);
        }
        Ok(items)
    }

    /// Encodes one message into a frame, or `None` when nothing should be sent (a JSON-RPC
    /// response held back until the rest of its batch is ready).
    pub fn encode(&self, message: &Value) -> Option<String> {
        self.encode_value(message, false)
    }

    /// Encodes several messages into one frame, as the HTTP protocol does for unframed
    /// serializations.
    pub fn encode_many(&self, messages: &[Value]) -> Option<String> {
        self.encode_value(&Value::Array(messages.to_vec()), true)
    }

    fn encode_value(&self, message: &Value, many: bool) -> Option<String> {
        match self.serialization {
            RpcSerialization::Json => Some(stringify(message)),
            RpcSerialization::Ndjson => ndjson_lines(message),
            RpcSerialization::JsonRpc => {
                let mut frames = encode_json_rpc_frames(message, many, &self.batches);
                match frames.len() {
                    0 => None,
                    1 => frames.pop().map(|frame| stringify(&frame)),
                    _ => Some(stringify(&Value::Array(flatten(frames)))),
                }
            }
            // A finished batch stays one line, so a peer reads it as the batch it sent.
            RpcSerialization::NdJsonRpc => ndjson_lines(&Value::Array(encode_json_rpc_frames(
                message,
                many,
                &self.batches,
            ))),
        }
    }
}

/// Effect's ndjson encoder writes an array as one line per item.
fn ndjson_lines(message: &Value) -> Option<String> {
    match message {
        Value::Array(items) if items.is_empty() => None,
        Value::Array(items) => Some(items.iter().map(|item| stringify(item) + "\n").collect()),
        message => Some(stringify(message) + "\n"),
    }
}

fn stringify(value: &Value) -> String {
    to_string(value).expect("JSON values always serialize")
}

/// `JSON.parse`, failing with the `SyntaxError` defect Effect would send. The message is
/// serde_json's, not V8's.
fn parse(text: &str) -> Result<Value, Value> {
    serde_json::from_str(text)
        .map_err(|error| json!({ "name": "SyntaxError", "message": error.to_string() }))
}

fn id_key(id: &Value) -> String {
    match id {
        Value::String(s) => format!("s:{s}"),
        other => format!("n:{other}"),
    }
}

fn decode_json_rpc(decoded: Value, batches: &Batches) -> Vec<Value> {
    match decoded {
        Value::Array(items) => {
            let batch = Arc::new(Mutex::new(Batch::default()));
            let mut messages = Vec::new();
            for item in items {
                if !item.is_object() {
                    continue;
                }
                let message = decode_json_rpc_message(item);
                if message["_tag"] == "Request" && message.get("isNotification").is_none() {
                    batch.lock().unwrap().size += 1;
                    batches
                        .lock()
                        .unwrap()
                        .insert(id_key(&message["id"]), Arc::clone(&batch));
                }
                messages.push(message);
            }
            messages
        }
        decoded if decoded.is_object() => vec![decode_json_rpc_message(decoded)],
        _ => Vec::new(),
    }
}

fn decode_json_rpc_message(decoded: Value) -> Value {
    let Value::Object(mut object) = decoded else {
        unreachable!()
    };
    if object.contains_key("method") {
        let id = object.get("id").cloned();
        let method = object.get("method").cloned().unwrap_or(Value::Null);
        if id.as_ref().is_none_or(Value::is_null)
            && let Some(tag) = method.as_str().and_then(|m| m.strip_prefix("@effect/rpc/"))
        {
            let mut message = Map::new();
            message.insert("_tag".into(), Value::String(tag.into()));
            if let Some(request_id) = object.get("params").and_then(|p| p.get("requestId")) {
                message.insert("requestId".into(), request_id.clone());
            }
            return Value::Object(message);
        }
        let mut message = Map::new();
        message.insert("_tag".into(), "Request".into());
        message.insert(
            "id".into(),
            id.filter(|id| !id.is_null()).unwrap_or_else(|| "".into()),
        );
        message.insert("tag".into(), method);
        message.insert(
            "payload".into(),
            object
                .remove("params")
                .filter(|p| !p.is_null())
                .unwrap_or(Value::Null),
        );
        message.insert(
            "headers".into(),
            object
                .remove("headers")
                .filter(|h| !h.is_null())
                .unwrap_or_else(|| json!([])),
        );
        if !object.contains_key("id") {
            message.insert("isNotification".into(), true.into());
        }
        if object.get("discard") == Some(&Value::Bool(true)) {
            message.insert("discard".into(), true.into());
        }
        if js_truthy(object.get("spanId")) {
            for field in ["traceId", "spanId", "sampled"] {
                if let Some(value) = object.get(field) {
                    message.insert(field.into(), value.clone());
                }
            }
        }
        return Value::Object(message);
    }
    let id = object
        .get("id")
        .filter(|id| !id.is_null())
        .cloned()
        .unwrap_or_else(|| "".into());
    let error = object.get("error");
    if let Some(error) = error.filter(|e| e.get("_tag") == Some(&json!("Defect"))) {
        return json!({ "_tag": "Defect", "defect": error.get("data").cloned().unwrap_or(Value::Null) });
    }
    if object.get("chunk") == Some(&Value::Bool(true)) {
        return json!({ "_tag": "Chunk", "requestId": id, "values": object.get("result").cloned().unwrap_or(Value::Null) });
    }
    let exit = match error.filter(|e| !e.is_null()) {
        Some(error) if error.get("_tag") == Some(&json!("Cause")) => {
            json!({ "_tag": "Failure", "cause": error.get("data").cloned().unwrap_or(Value::Null) })
        }
        Some(error) => json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": error }] }),
        None => {
            json!({ "_tag": "Success", "value": object.get("result").cloned().unwrap_or(Value::Null) })
        }
    };
    json!({ "_tag": "Exit", "requestId": id, "exit": exit })
}

/// `encodeJsonRpcFrames` from Effect: each frame is one message or a finished batch.
fn encode_json_rpc_frames(message: &Value, many: bool, batches: &Batches) -> Vec<Value> {
    let Value::Array(items) = message else {
        return encode_json_rpc_raw(message, batches).into_iter().collect();
    };
    debug_assert!(many);
    items
        .iter()
        .filter_map(|item| encode_json_rpc_raw(item, batches))
        .collect()
}

fn flatten(frames: Vec<Value>) -> Vec<Value> {
    frames
        .into_iter()
        .flat_map(|frame| match frame {
            Value::Array(items) => items,
            frame => vec![frame],
        })
        .collect()
}

fn encode_json_rpc_raw(message: &Value, batches: &Batches) -> Option<Value> {
    if message["_tag"] != "Exit" {
        return Some(encode_json_rpc_message(message));
    }
    let key = id_key(&message["requestId"]);
    let batch = batches.lock().unwrap().remove(&key);
    let Some(batch) = batch else {
        return Some(encode_json_rpc_message(message));
    };
    let mut batch = batch.lock().unwrap();
    batch.responses.retain(|(id, _)| *id != key);
    batch.responses.push((key, message.clone()));
    (batch.size == batch.responses.len()).then(|| {
        Value::Array(
            batch
                .responses
                .iter()
                .map(|(_, m)| encode_json_rpc_message(m))
                .collect(),
        )
    })
}

/// `encodeJsonRpcMessage` from Effect. Fields JavaScript would leave `undefined` are omitted.
fn encode_json_rpc_message(message: &Value) -> Value {
    let tag = message["_tag"].as_str().unwrap_or_default();
    let mut out = Map::new();
    out.insert("jsonrpc".into(), "2.0".into());
    match tag {
        "Request" => {
            out.insert("method".into(), message["tag"].clone());
            out.insert("params".into(), message["payload"].clone());
            if message.get("isNotification") != Some(&Value::Bool(true)) {
                out.insert("id".into(), message["id"].clone());
            }
            if message["headers"].as_array().is_some_and(|h| !h.is_empty()) {
                out.insert("headers".into(), message["headers"].clone());
            }
            if message.get("discard") == Some(&Value::Bool(true)) {
                out.insert("discard".into(), true.into());
            }
            for field in ["traceId", "spanId", "sampled"] {
                if let Some(value) = message.get(field) {
                    out.insert(field.into(), value.clone());
                }
            }
        }
        "Ping" | "Pong" | "Interrupt" | "Ack" | "Eof" => {
            out.insert("method".into(), format!("@effect/rpc/{tag}").into());
            if let Some(request_id) = message.get("requestId") {
                out.insert("params".into(), json!({ "requestId": request_id }));
            }
        }
        "Chunk" => {
            out.insert("chunk".into(), true.into());
            out.insert("id".into(), message["requestId"].clone());
            out.insert("result".into(), message["values"].clone());
        }
        "Exit" => {
            let exit = &message["exit"];
            if !message["requestId"].is_null() {
                out.insert("id".into(), message["requestId"].clone());
            }
            if exit["_tag"] == "Success" {
                out.insert("result".into(), exit["value"].clone());
            } else {
                let cause = &exit["cause"];
                let error = cause
                    .as_array()
                    .and_then(|reasons| reasons.iter().find(|r| r["_tag"] == "Fail"))
                    .map(|reason| &reason["error"]);
                let property = |name: &str| {
                    error
                        .filter(|e| js_truthy(Some(e)))
                        .and_then(|e| e.as_object()?.get(name))
                };
                let code = property("code").map(js_number).unwrap_or(0.0);
                let message = match property("message") {
                    Some(message) => message.clone(),
                    None => Value::String(stringify(cause)),
                };
                let mut error = Map::new();
                error.insert("_tag".into(), "Cause".into());
                error.insert(
                    "code".into(),
                    serde_json::Number::from_f64(code).map_or(Value::Null, Value::Number),
                );
                error.insert("message".into(), message);
                error.insert("data".into(), cause.clone());
                out.insert("error".into(), Value::Object(error));
            }
        }
        "Defect" => {
            let defect = &message["defect"];
            let known = match defect.get("name").and_then(Value::as_str) {
                Some("NdjsonDecodeError") => Some((-32700, "Parse error")),
                Some("JsonRpcDecodeError") => Some((-32600, "Invalid Request")),
                _ => None,
            };
            let error = match known {
                Some((code, text)) => json!({ "code": code, "message": text }),
                None => {
                    json!({ "_tag": "Defect", "code": -32603, "message": "Internal error", "data": defect })
                }
            };
            out.insert("id".into(), Value::Null);
            out.insert("error".into(), error);
        }
        _ => {}
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndjson_buffers_partial_lines() {
        let mut parser = RpcSerialization::Ndjson.parser();
        assert_eq!(parser.decode("{\"a\":").unwrap(), Vec::<Value>::new());
        assert_eq!(
            parser.decode("1}\n\r\n \n{\"b\":2}\r\n").unwrap(),
            vec![json!({"a":1}), json!({"b":2})]
        );
    }

    /// As Effect, the limit counts UTF-16 code units: `é` is two bytes but one unit.
    #[test]
    fn the_buffer_limit_counts_utf16_code_units() {
        let at_limit = "é".repeat(MAX_BUFFER_SIZE);
        let mut parser = RpcSerialization::Ndjson.parser();
        assert_eq!(parser.decode(&at_limit), Ok(Vec::new()));
        let mut parser = RpcSerialization::Ndjson.parser();
        assert_eq!(
            parser.decode(&format!("{at_limit}x")),
            Err(DecodeError::MaxBufferSizeExceeded)
        );
    }

    #[test]
    fn json_rpc_batches_wait_for_every_response() {
        let mut parser = RpcSerialization::JsonRpc.parser();
        let decoded = parser
            .decode(r#"[{"jsonrpc":"2.0","id":5,"method":"Echo"},{"jsonrpc":"2.0","id":6,"method":"Echo"}]"#)
            .unwrap();
        assert_eq!(decoded.len(), 2);
        let exit =
            |id: i32| json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":id}});
        assert_eq!(parser.encode(&exit(6)), None);
        assert_eq!(
            parser.encode(&exit(5)).unwrap(),
            r#"[{"jsonrpc":"2.0","id":6,"result":6},{"jsonrpc":"2.0","id":5,"result":5}]"#
        );
    }
}
