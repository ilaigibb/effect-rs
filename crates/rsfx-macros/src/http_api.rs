//! `#[derive(HttpApiError)]`: a struct answers with its serde JSON and its
//! `#[http_api(status = N)]` (500 by default, as an error without `httpApiStatus` in Effect); add
//! `no_content` for an empty body. An enum of newtype variants delegates to each variant.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, LitInt};

struct Options {
    status: u16,
    no_content: bool,
}

fn options(input: &DeriveInput) -> syn::Result<Options> {
    let mut options = Options {
        status: 500,
        no_content: false,
    };
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("http_api"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("status") {
                options.status = meta.value()?.parse::<LitInt>()?.base10_parse()?;
                Ok(())
            } else if meta.path.is_ident("no_content") {
                options.no_content = true;
                Ok(())
            } else {
                Err(meta.error("expected `status = <code>` or `no_content`"))
            }
        })?;
    }
    Ok(options)
}

pub fn derive_error(input: DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "HttpApiError does not support generics",
        ));
    }
    let name = &input.ident;
    let krate = quote!(::rsfx_http_api::http_api_error);
    let body = match &input.data {
        Data::Struct(_) => {
            let Options { status, no_content } = options(&input)?;
            if no_content {
                quote! {
                    fn into_response(self) -> ::rsfx_http_api::http_api_error::Response {
                        #krate::empty_response(#status)
                    }
                    fn from_response(status: ::rsfx_http_api::StatusCode, _body: &[u8]) -> ::core::option::Option<Self> {
                        (status.as_u16() == #status).then(<Self as ::core::default::Default>::default)
                    }
                }
            } else {
                quote! {
                    fn into_response(self) -> ::rsfx_http_api::http_api_error::Response {
                        #krate::json_response(#status, &self)
                    }
                    fn from_response(status: ::rsfx_http_api::StatusCode, body: &[u8]) -> ::core::option::Option<Self> {
                        #krate::json_from_response(#status, status, body)
                    }
                }
            }
        }
        Data::Enum(data) => {
            let mut into = Vec::new();
            let mut from = Vec::new();
            for variant in &data.variants {
                let ident = &variant.ident;
                let Fields::Unnamed(fields) = &variant.fields else {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "each variant must wrap one error type: `Variant(Error)`",
                    ));
                };
                let [field] = &fields.unnamed.iter().collect::<Vec<_>>()[..] else {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "each variant must wrap one error type: `Variant(Error)`",
                    ));
                };
                let ty = &field.ty;
                into.push(
                    quote!(Self::#ident(error) => #krate::EndpointError::into_response(error),),
                );
                from.push(quote! {
                    if let ::core::option::Option::Some(error) = <#ty as #krate::EndpointError>::from_response(status, body) {
                        return ::core::option::Option::Some(Self::#ident(error));
                    }
                });
            }
            quote! {
                fn into_response(self) -> ::rsfx_http_api::http_api_error::Response {
                    match self { #(#into)* }
                }
                fn from_response(status: ::rsfx_http_api::StatusCode, body: &[u8]) -> ::core::option::Option<Self> {
                    #(#from)*
                    ::core::option::Option::None
                }
            }
        }
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                name,
                "HttpApiError cannot be derived for a union",
            ));
        }
    };
    Ok(quote! {
        impl #krate::EndpointError for #name {
            #body
        }
    })
}
