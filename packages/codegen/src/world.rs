//! What `rsfx-codegen import` reports about the imported packages: every TypeScript file their
//! exports reach, what each file exports, and one schema document for all of it. Mirrors
//! `src/import.ts`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct World {
    pub packages: Vec<Package>,
    pub files: Vec<File>,
    pub items: Vec<Item>,
    /// Every RPC the groups hold, once each however many groups share it.
    pub rpcs: Vec<RpcItem>,
    pub representations: Vec<Value>,
    pub references: serde_json::Map<String, Value>,
    /// Every file the load read. The cache is stale when one of them changes.
    pub inputs: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    pub dir: PathBuf,
    /// Export subpath (`.`, `./todos`) to the file it resolves to, relative to `dir`.
    pub exports: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct File {
    pub package: usize,
    /// Relative to the package directory, with `/` separators.
    pub file: String,
    pub exports: Vec<Export>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Export {
    Item {
        name: String,
        item: usize,
    },
    Unsupported {
        name: String,
        /// The file that defines it.
        home: usize,
        unsupported: Unsupported,
        detail: String,
    },
}

impl Export {
    pub fn name(&self) -> &str {
        match self {
            Export::Item { name, .. } | Export::Unsupported { name, .. } => name,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unsupported {
    Schema,
    Function,
    HttpApi,
    Value,
}

/// A schema, constant, RPC group or RPC middleware, defined once in its home file and re-exported
/// by the others.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub home: usize,
    #[serde(flatten)]
    pub kind: ItemKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ItemKind {
    /// A schema, or a `Workflow.make`'s payload, named after the workflow.
    Schema {
        representation: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workflow: Option<WorkflowItem>,
    },
    Constant {
        value: Value,
    },
    RpcGroup {
        members: Vec<MemberItem>,
    },
    /// An `RpcMiddleware.Service`: the key RPCs list it by, and its error, if it can fail.
    Middleware {
        key: String,
        error: Option<usize>,
    },
    /// An `HttpApi`: its groups and their endpoints.
    HttpApi {
        identifier: String,
        groups: Vec<GroupItem>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupItem {
    pub identifier: String,
    /// Its endpoints go in the API's own module, as they sit at the root of Effect's client.
    pub top_level: bool,
    pub endpoints: Vec<EndpointItem>,
}

/// One endpoint. Each part is the representation of the schema it was declared with, or `None`.
/// `errors` holds each declared error's status, `_tag`, and the JSON an empty body decodes to
/// when the error is sent as one. An endpoint Rust cannot make has only its `problem`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EndpointItem {
    pub name: String,
    pub method: String,
    pub path: String,
    pub params: Option<usize>,
    pub query: Option<usize>,
    pub headers: Option<usize>,
    pub payload: Option<PayloadItem>,
    pub success: SuccessItem,
    pub error: Option<usize>,
    pub errors: Vec<ErrorCaseItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "encoding", rename_all = "camelCase")]
pub enum PayloadItem {
    Json {
        representation: usize,
    },
    Form {
        representation: usize,
    },
    /// `Schema.Uint8Array` with `asUint8Array`, read whole.
    Uint8array,
    /// `Schema.String` with `asText`, read whole.
    Text,
    /// `StreamUint8Array`, read as it arrives.
    #[serde(rename_all = "camelCase")]
    Stream {
        max_bytes: Option<u64>,
    },
}

impl PayloadItem {
    pub fn representation(&self) -> Option<usize> {
        match self {
            Self::Json { representation } | Self::Form { representation } => Some(*representation),
            Self::Uint8array | Self::Text | Self::Stream { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SuccessItem {
    pub status: u16,
    /// `None` for a success with no body, or one of raw bytes or text.
    pub representation: Option<usize>,
    pub encoding: SuccessEncoding,
    /// The response headers of a `WithHeaders` success.
    pub headers: Option<usize>,
    /// A raw body's content type when it is not its encoding's default.
    #[serde(default, rename = "contentType")]
    pub content_type: Option<String>,
}

/// How a success's body crosses: JSON (or none), `asUint8Array`, `asText`, or `StreamUint8Array`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SuccessEncoding {
    Json,
    Uint8array,
    Text,
    Stream,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ErrorCaseItem {
    pub status: u16,
    pub tag: Option<String>,
    pub empty: Option<String>,
}

/// What a `Workflow.make` adds to its payload: its tag, its success and error as representations,
/// or `None` for void and for one that cannot fail, and its annotations with JSON values.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkflowItem {
    pub tag: String,
    pub success: Option<usize>,
    pub error: Option<usize>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub annotations: serde_json::Map<String, serde_json::Value>,
}

/// One RPC. Each part is a representation, or `None` for a void payload or success and for an
/// RPC that cannot fail. `error` is what its handler can fail with: its error and its stream's.
/// An RPC Rust cannot make has no parts, only the `problem`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcItem {
    pub tag: String,
    pub stream: bool,
    pub payload: Option<usize>,
    pub success: Option<usize>,
    pub error: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// An RPC in one group. `failure` is every failure its `Exit` carries there, when the group's
/// middleware adds to the RPC's `error`. A `problem` is why this group's copy cannot cross.
/// `middleware` and `annotations` are what a server reads of it: its middleware keys, and its
/// annotations with JSON values.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemberItem {
    pub rpc: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub middleware: Vec<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub annotations: serde_json::Map<String, serde_json::Value>,
}
