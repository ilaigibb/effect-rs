use std::any::Any;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// An unexpected failure, carried as the JSON that `Schema.Defect()` puts on the wire.
///
/// Effect encodes a thrown `Error` as `{"name","message"}` (plus `cause` when it has one) and any
/// other value as itself, so a defect is any JSON value.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Defect(pub Value);

impl Defect {
    /// A defect that is a plain string, what `Effect.die("boom")` sends.
    pub fn message(message: impl Into<String>) -> Self {
        Self(Value::String(message.into()))
    }

    /// A defect shaped like a thrown JavaScript `Error`.
    pub fn error(name: impl Into<String>, message: impl Into<String>) -> Self {
        let mut object = serde_json::Map::new();
        object.insert("name".into(), Value::String(name.into()));
        object.insert("message".into(), Value::String(message.into()));
        Self(Value::Object(object))
    }

    /// The defect for a panic payload. A panic is Rust's thrown exception, so it crosses the wire
    /// the way Effect sends a crashing handler: `{"name":"Error","message":<panic message>}`.
    /// Only with `panic = "unwind"`: under `panic = "abort"` the process exits instead.
    pub fn from_panic(payload: Box<dyn Any + Send>) -> Self {
        let payload = match payload.downcast::<Die>() {
            Ok(die) => return die.0,
            Err(payload) => payload,
        };
        let message = if let Some(message) = payload.downcast_ref::<&str>() {
            (*message).to_owned()
        } else if let Some(message) = payload.downcast_ref::<String>() {
            message.clone()
        } else {
            "panic".to_owned()
        };
        Self::error("Error", message)
    }
}

impl From<&str> for Defect {
    fn from(message: &str) -> Self {
        Self::message(message)
    }
}

impl From<String> for Defect {
    fn from(message: String) -> Self {
        Self::message(message)
    }
}

impl fmt::Debug for Defect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Defect({})", self.0)
    }
}

impl fmt::Display for Defect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Value::String(message) => f.write_str(message),
            Value::Object(object) => match (object.get("name"), object.get("message")) {
                (Some(Value::String(name)), Some(Value::String(message))) => {
                    write!(f, "{name}: {message}")
                }
                _ => write!(f, "{}", self.0),
            },
            other => write!(f, "{other}"),
        }
    }
}

/// Panic payload used by [`die`] so the defect crosses unchanged instead of as a crash.
struct Die(Defect);

/// Fails the current fiber with a defect, like `Effect.die`. Use it for broken invariants a
/// caller cannot handle. A plain `panic!` is a crash and crosses as an `Error` defect instead.
/// It unwinds, so under `panic = "abort"` it ends the process like any panic.
pub fn die(defect: impl Into<Defect>) -> ! {
    std::panic::panic_any(Die(defect.into()))
}
