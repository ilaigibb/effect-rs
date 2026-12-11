//! The Rust twin of conformance/rpc/contract.ts. Shared by the conformance server example and the
//! tests that call the real Effect server.

use rsfx::rpc::{rpc, rpc_group};
use rsfx::schema::{DateTimeUtc, Schema};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub struct TestError {
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub struct Unauthorized {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EchoReply {
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpanInfo {
    pub trace_id: String,
    pub parent_span_id: Option<String>,
    pub sampled: bool,
}

#[rpc(success = EchoReply)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Echo {
    pub message: String,
}

/// A derived type the handler returns as it is, never passing through `schema::encode`.
#[derive(Debug, Clone, PartialEq, Schema, Serialize, Deserialize)]
pub struct Stamped {
    pub at: DateTimeUtc,
}

#[rpc(success = Stamped)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stamp;

#[rpc(success = f64)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Add {
    pub a: f64,
    pub b: f64,
}

#[rpc]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Void;

#[rpc(error = TestError)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fail {
    pub message: String,
}

#[rpc]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Die;

#[rpc]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Crash;

#[rpc(stream, success = u32)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamCount {
    pub count: u32,
}

#[rpc(stream, success = u32)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamEach {
    pub count: u32,
}

#[rpc(stream, success = u32, error = TestError)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamFail {
    pub count: u32,
}

#[rpc(stream, success = u32)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamEmpty;

macro_rules! keyed {
    ($($(#[$rpc:meta])* $name:ident),* $(,)?) => {$(
        $(#[$rpc])*
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $name {
            pub key: String,
        }
    )*};
}

keyed! {
    #[rpc(stream, success = u32)] StreamNever,
    #[rpc] SlowEnsuring,
    #[rpc] SlowScoped,
    #[rpc(success = String)] Uninterruptible,
    #[rpc(success = String)] Wait,
    #[rpc] Release,
    #[rpc] Record,
    #[rpc(success = Vec<String>)] GetLog,
}

#[rpc(success = Vec<(String, String)>)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Headers;

#[rpc(success = SpanInfo)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Span;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceReport {
    pub handler: String,
    pub rpc: String,
    pub api: String,
}

#[rpc(success = TraceReport)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Propagate {
    pub rpc: String,
    pub api: String,
}

#[rpc(success = String, error = Unauthorized)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhoAmI;

#[rpc(tag = "server.getConfig")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetConfig {}

#[rpc(stream, success = String)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subscribe {
    pub key: String,
}

#[rpc]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Publish {
    pub key: String,
    pub value: String,
}

rpc_group!(pub struct Conformance {
    Echo, Add, Void, Fail, Die, Crash, StreamCount, StreamEach, StreamFail, StreamEmpty, StreamNever,
    SlowEnsuring, SlowScoped, Uninterruptible, Wait, Release, Record, GetLog, Headers, Span, Propagate,
    WhoAmI, GetConfig, Subscribe, Publish, Stamp,
});
