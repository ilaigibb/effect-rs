//! Pieces of the messages both sides exchange (`RpcMessage` in Effect). Envelopes themselves are
//! built and read as JSON values, because a server must answer malformed ones exactly as Effect
//! does.

use std::fmt;

use crate::http::Headers;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A request id: Effect allows a string or a number.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(serde_json::Number),
    String(String),
}

impl RequestId {
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Number(number) => Some(Self::Number(number.clone())),
            Value::String(string) => Some(Self::String(string.clone())),
            _ => None,
        }
    }

    pub(crate) fn to_value(&self) -> Value {
        match self {
            Self::Number(number) => Value::Number(number.clone()),
            Self::String(string) => Value::String(string.clone()),
        }
    }
}

impl From<u64> for RequestId {
    fn from(id: u64) -> Self {
        Self::Number(id.into())
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => write!(f, "{number}"),
            Self::String(string) => f.write_str(string),
        }
    }
}

/// The wire form of headers, `[[name, value], ...]`.
pub(crate) fn headers_to_value(headers: &Headers) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|(key, value)| Value::Array(vec![key.into(), value.into()]))
            .collect(),
    )
}

/// Reads the wire form of headers, failing on anything but `[[string, string], ...]`.
pub(crate) fn headers_from_value(value: &Value) -> Option<Headers> {
    let mut pairs = Vec::new();
    for entry in value.as_array()? {
        let [Value::String(key), Value::String(value)] = entry.as_array()?.as_slice() else {
            return None;
        };
        pairs.push((key.as_str(), value.as_str()));
    }
    Some(pairs.into_iter().collect())
}
