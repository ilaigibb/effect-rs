//! Proc macros for `rsfx` (`#[derive(EffectSchema, EffectError)]`, `#[effect_rpc]`).

mod http_api;

/// `#[derive(HttpApiError)]` for `rsfx_http_api`. See `rsfx_http_api::http_api_error`.
#[proc_macro_derive(HttpApiError, attributes(http_api))]
pub fn derive_http_api_error(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    http_api::derive_error(syn::parse_macro_input!(input as syn::DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
