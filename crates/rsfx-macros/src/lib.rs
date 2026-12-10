//! Proc macros for rsfx: `#[derive(Schema)]`, `#[derive(HttpApiError)]`, `#[rpc]` and `import!`.
//! Each crate re-exports the ones it uses.

use proc_macro::TokenStream;

/// rsfx's own crates, which depend on each other directly. A new one that uses these macros
/// belongs here.
const OWN_CRATES: [&str; 12] = [
    "rsfx-build",
    "rsfx-cli",
    "rsfx-core",
    "rsfx-http",
    "rsfx-http-api",
    "rsfx-macros",
    "rsfx-platform-tauri",
    "rsfx-rpc",
    "rsfx-socket",
    "rsfx-sql",
    "rsfx-sql-sqlite",
    "rsfx-ts",
];

/// The path generated code takes to one of rsfx's crates: the crate itself inside rsfx's own
/// crates, and through the `rsfx` crate, the only one a user adds, everywhere else.
fn crate_path(direct: &str, through_rsfx: &str) -> String {
    let package = std::env::var("CARGO_PKG_NAME").unwrap_or_default();
    match OWN_CRATES.contains(&package.as_str()) {
        true => format!("::{direct}"),
        false => format!("::rsfx::{through_rsfx}"),
    }
}

mod rpc;

/// Implements `rsfx_rpc::Rpc` for a payload type, as `Rpc.make` in Effect.
///
/// `#[rpc(success = User, error = NotFound)]` on `struct GetUser { .. }`. Options: `tag = "..."`
/// (defaults to the type name), `success` (defaults to `()`), `error` (defaults to `Never`) and
/// `stream` for an RPC that answers with a stream of `success` values.
#[proc_macro_attribute]
pub fn rpc(attr: TokenStream, item: TokenStream) -> TokenStream {
    rpc::expand(attr, item)
}

mod http_api;

/// `#[derive(HttpApiError)]` for `rsfx_http_api`. See `rsfx_http_api::http_api_error`.
#[proc_macro_derive(HttpApiError, attributes(http_api))]
pub fn derive_http_api_error(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    http_api::derive_error(syn::parse_macro_input!(input as syn::DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

mod schema;

/// Describes a type's serde JSON form as an Effect schema. See `rsfx::schema::Schema`.
#[proc_macro_derive(Schema, attributes(schema))]
pub fn derive_schema(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    schema::derive(syn::parse_macro_input!(input as syn::DeriveInput)).into()
}

mod import;
mod module_name;

/// Imports TypeScript contracts into Rust: `import!({ Todo, TodoRpcs } from "@acme/contracts/todos")`.
/// See the `rsfx-ts` crate.
#[proc_macro]
pub fn import(input: TokenStream) -> TokenStream {
    import::expand(input.into()).into()
}

#[doc(hidden)]
#[proc_macro]
pub fn __import_request(input: TokenStream) -> TokenStream {
    import::request(input.into()).into()
}
