//! Proc macros for rsfx: `#[derive(Schema)]`, `#[derive(HttpApiError)]`, `#[rpc]`, `workflow_proxy!` and
//! `import!`.
//! Their output names `::rsfx`: a user's dependency, and `rsfx-core` itself inside rsfx.

use proc_macro::TokenStream;

mod rpc;

/// Implements `rsfx::rpc::Rpc` for a payload type, as `Rpc.make` in Effect.
///
/// `#[rpc(success = User, error = NotFound)]` on `struct GetUser { .. }`. Options: `tag = "..."`
/// (defaults to the type name), `success` (defaults to `()`), `error` (defaults to `Never`) and
/// `stream` for an RPC that answers with a stream of `success` values.
#[proc_macro_attribute]
pub fn rpc(attr: TokenStream, item: TokenStream) -> TokenStream {
    rpc::expand(attr, item)
}

mod workflow_proxy;

/// The `WorkflowProxy` of a workflow, named by the RPC that runs it: `workflow_proxy!(order_rpcs::ProcessOrder)`
/// takes `ProcessOrderDiscard` and `ProcessOrderResume` from the same module. See
/// `rsfx::workflow::WorkflowProxy`.
#[proc_macro]
pub fn workflow_proxy(input: TokenStream) -> TokenStream {
    workflow_proxy::expand(input.into()).into()
}

mod http_api;

/// `#[derive(HttpApiError)]` for `rsfx::http_api`. See `rsfx::http_api::http_api_error`.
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
#[allow(dead_code)]
mod scan;

/// Imports TypeScript contracts into Rust: `import!({ Todo, TodoRpcs } from "@acme/contracts/todos")`.
/// See the `rsfx` crate.
#[proc_macro]
pub fn import(input: TokenStream) -> TokenStream {
    import::expand(input.into()).into()
}

#[doc(hidden)]
#[proc_macro]
pub fn __import_request(input: TokenStream) -> TokenStream {
    import::request(input.into()).into()
}

#[doc(hidden)]
#[proc_macro]
pub fn __host_files(input: TokenStream) -> TokenStream {
    import::host_files(input.into()).into()
}

#[doc(hidden)]
#[proc_macro]
pub fn __replan(input: TokenStream) -> TokenStream {
    import::replan(input.into()).into()
}

#[doc(hidden)]
#[proc_macro]
pub fn __root_import(input: TokenStream) -> TokenStream {
    import::root_import(input.into()).into()
}

#[doc(hidden)]
#[proc_macro]
pub fn __home_dependency(input: TokenStream) -> TokenStream {
    import::home_dependency(input.into()).into()
}
