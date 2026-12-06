//! Proc macros for `rsfx` (`#[derive(EffectSchema, EffectError)]`, `#[effect_rpc]`).

use proc_macro::TokenStream;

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
