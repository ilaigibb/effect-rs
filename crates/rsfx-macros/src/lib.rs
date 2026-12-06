//! Proc macros for `rsfx` (`#[derive(EffectSchema, EffectError)]`, `#[effect_rpc]`).

mod schema;

/// Describes a type's serde JSON form as an Effect schema. See `rsfx::schema::Schema`.
#[proc_macro_derive(Schema, attributes(schema))]
pub fn derive_schema(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    schema::derive(syn::parse_macro_input!(input as syn::DeriveInput)).into()
}
