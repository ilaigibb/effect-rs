//! `#[derive(Schema)]`: describes a type's serde JSON form as an Effect schema.
//!
//! The derive only reads attributes and emits calls into `rsfx::schema`; all rules live in the
//! runtime so this stays cheap to compile.

use proc_macro2::{Span, TokenStream, TokenTree};
use quote::quote;
use syn::parse::ParseStream;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Fields, LitStr, Token, Type};

pub fn derive(input: DeriveInput) -> TokenStream {
    match expand(input) {
        Ok(tokens) => tokens,
        Err(error) => error.to_compile_error(),
    }
}

#[derive(Default)]
struct SerdeAttrs {
    rename: Option<String>,
    rename_all: Option<String>,
    rename_all_fields: Option<String>,
    tag: Option<String>,
    content: Option<String>,
    untagged: bool,
    transparent: bool,
    default: bool,
    skip: bool,
    skip_serializing: bool,
    skip_serializing_if: bool,
    flatten: bool,
    with: Option<String>,
    deny_unknown_fields: bool,
}

#[derive(Default)]
struct SchemaAttrs {
    identifier: Option<String>,
    checks: Vec<TokenStream>,
    safe_int: bool,
    optional_key: bool,
    as_type: Option<Type>,
}

fn skip_value(input: ParseStream) -> syn::Result<()> {
    if input.peek(Token![=]) {
        input.parse::<Token![=]>()?;
    }
    while !input.is_empty() && !input.peek(Token![,]) {
        input.parse::<TokenTree>()?;
    }
    Ok(())
}

fn serde_attrs(attrs: &[Attribute]) -> syn::Result<SerdeAttrs> {
    let mut out = SerdeAttrs::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            let string = |meta: &syn::meta::ParseNestedMeta| -> syn::Result<String> {
                if meta.input.peek(syn::token::Paren) {
                    // `rename(serialize = "..", deserialize = "..")`: the wire name we write.
                    let mut found = None;
                    meta.parse_nested_meta(|inner| {
                        let value: LitStr = inner.value()?.parse()?;
                        if inner.path.is_ident("serialize") {
                            found = Some(value.value());
                        }
                        Ok(())
                    })?;
                    return found.ok_or_else(|| meta.error("expected `serialize = \"...\"`"));
                }
                Ok(meta.value()?.parse::<LitStr>()?.value())
            };
            let path = &meta.path;
            if path.is_ident("rename") {
                out.rename = Some(string(&meta)?);
            } else if path.is_ident("rename_all") {
                out.rename_all = Some(string(&meta)?);
            } else if path.is_ident("rename_all_fields") {
                out.rename_all_fields = Some(string(&meta)?);
            } else if path.is_ident("tag") {
                out.tag = Some(string(&meta)?);
            } else if path.is_ident("content") {
                out.content = Some(string(&meta)?);
            } else if path.is_ident("untagged") {
                out.untagged = true;
            } else if path.is_ident("transparent") {
                out.transparent = true;
            } else if path.is_ident("default") {
                out.default = true;
                skip_value(meta.input)?;
            } else if path.is_ident("skip") {
                out.skip = true;
            } else if path.is_ident("skip_serializing") {
                out.skip_serializing = true;
            } else if path.is_ident("skip_serializing_if") {
                out.skip_serializing_if = true;
                skip_value(meta.input)?;
            } else if path.is_ident("flatten") {
                out.flatten = true;
            } else if path.is_ident("with")
                || path.is_ident("serialize_with")
                || path.is_ident("deserialize_with")
            {
                out.with = Some(meta.value()?.parse::<LitStr>()?.value());
            } else if path.is_ident("deny_unknown_fields") {
                out.deny_unknown_fields = true;
            } else {
                skip_value(meta.input)?;
            }
            Ok(())
        })?;
    }
    Ok(out)
}

fn schema_attrs(attrs: &[Attribute]) -> syn::Result<SchemaAttrs> {
    let mut out = SchemaAttrs::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("schema")) {
        attr.parse_nested_meta(|meta| {
            let path = &meta.path;
            if path.is_ident("identifier") {
                out.identifier = Some(meta.value()?.parse::<LitStr>()?.value());
            } else if path.is_ident("check") {
                let content;
                syn::parenthesized!(content in meta.input);
                let tokens: TokenStream = content.parse()?;
                out.checks.extend(split_commas(tokens));
            } else if path.is_ident("safe_int") {
                out.safe_int = true;
            } else if path.is_ident("optional_key") {
                out.optional_key = true;
            } else if path.is_ident("as") {
                out.as_type = Some(meta.value()?.parse()?);
            } else {
                return Err(meta.error(
                    "unknown schema attribute; expected `identifier`, `check(...)`, `safe_int`, `optional_key` or `as`",
                ));
            }
            Ok(())
        })?;
    }
    Ok(out)
}

fn split_commas(tokens: TokenStream) -> Vec<TokenStream> {
    let mut items = vec![TokenStream::new()];
    for token in tokens {
        match &token {
            TokenTree::Punct(punct) if punct.as_char() == ',' => items.push(TokenStream::new()),
            _ => items.last_mut().unwrap().extend([token]),
        }
    }
    items.into_iter().filter(|item| !item.is_empty()).collect()
}

/// serde's `rename_all` rules. `pascal` says whether `name` is a variant (PascalCase) or a field.
fn rename(name: &str, rule: Option<&str>, pascal: bool, span: Span) -> syn::Result<String> {
    let Some(rule) = rule else {
        return Ok(name.to_string());
    };
    let words: Vec<String> = if pascal {
        let mut words = Vec::new();
        for c in name.chars() {
            if c.is_uppercase() || words.is_empty() {
                words.push(String::new());
            }
            words.last_mut().unwrap().push(c);
        }
        words
    } else {
        name.split('_').map(str::to_string).collect()
    };
    let lower: Vec<String> = words.iter().map(|word| word.to_lowercase()).collect();
    let capitalize = |word: &String| {
        let mut chars = word.chars();
        chars
            .next()
            .map(|first| first.to_uppercase().chain(chars).collect::<String>())
            .unwrap_or_default()
    };
    Ok(match rule {
        "lowercase" => name.to_lowercase(),
        "UPPERCASE" => name.to_uppercase(),
        "PascalCase" if pascal => name.to_string(),
        "PascalCase" => lower.iter().map(capitalize).collect(),
        "camelCase" => {
            let pascal_name: String = if pascal {
                name.to_string()
            } else {
                lower.iter().map(capitalize).collect()
            };
            let mut chars = pascal_name.chars();
            chars
                .next()
                .map(|first| first.to_lowercase().chain(chars).collect())
                .unwrap_or_default()
        }
        "snake_case" => lower.join("_"),
        "SCREAMING_SNAKE_CASE" => lower.join("_").to_uppercase(),
        "kebab-case" => lower.join("-"),
        "SCREAMING-KEBAB-CASE" => lower.join("-").to_uppercase(),
        other => {
            return Err(syn::Error::new(
                span,
                format!("unknown serde rename rule `{other}`"),
            ));
        }
    })
}

fn field_name(field: &syn::Field, serde: &SerdeAttrs, rule: Option<&str>) -> syn::Result<String> {
    let ident = field.ident.as_ref().expect("named field");
    let raw = ident.to_string();
    let raw = raw.strip_prefix("r#").unwrap_or(&raw);
    match &serde.rename {
        Some(name) => Ok(name.clone()),
        None => rename(raw, rule, false, ident.span()),
    }
}

fn is_option(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.qself.is_none()
        && path.path.segments.last().is_some_and(|segment| segment.ident == "Option"))
}

fn mentions_wide_int(ty: &Type) -> bool {
    // `StringInt<i64>` is the string-crossing form, so its argument does not count.
    fn scan(tokens: TokenStream) -> bool {
        let mut skipping = 0usize;
        let mut after_string_int = false;
        for token in tokens {
            match &token {
                TokenTree::Punct(punct)
                    if punct.as_char() == '<' && (after_string_int || skipping > 0) =>
                {
                    skipping += 1
                }
                TokenTree::Punct(punct) if punct.as_char() == '>' && skipping > 0 => skipping -= 1,
                _ if skipping > 0 => {}
                TokenTree::Ident(ident)
                    if matches!(
                        ident.to_string().as_str(),
                        "i64" | "u64" | "isize" | "usize" | "i128" | "u128"
                    ) =>
                {
                    return true;
                }
                TokenTree::Group(group) if scan(group.stream()) => return true,
                _ => {}
            }
            after_string_int = matches!(&token, TokenTree::Ident(ident) if ident == "StringInt");
        }
        false
    }
    scan(quote!(#ty))
}

fn checks_tokens(checks: &[TokenStream]) -> TokenStream {
    quote! {{
        #[allow(unused_imports)]
        use ::rsfx::schema::check::*;
        ::std::vec![#(#checks),*]
    }}
}

fn apply_checks(representation: TokenStream, checks: &[TokenStream], context: &str) -> TokenStream {
    if checks.is_empty() {
        return representation;
    }
    let checks = checks_tokens(checks);
    quote! {
        #representation.with_checks(#checks).unwrap_or_else(|error| ::std::panic!("{}: {}", #context, error))
    }
}

/// The representation of a value of type `ty` described by a field's attributes.
fn value_representation(
    ty: &Type,
    schema: &SchemaAttrs,
    serde: &SerdeAttrs,
    context: &str,
) -> syn::Result<TokenStream> {
    if let Some(with) = &serde.with
        && schema.as_type.is_none()
        && !with.starts_with("rsfx::schema::")
        && !with.starts_with("::rsfx::schema::")
    {
        return Err(syn::Error::new(
            ty.span(),
            format!(
                "`{context}` uses serde `with = \"{with}\"`, so its JSON form is not its type's; describe it with `#[schema(as = TypeWithThatJsonForm)]`"
            ),
        ));
    }
    if schema.as_type.is_none() && !schema.safe_int && mentions_wide_int(ty) {
        return Err(syn::Error::new(
            ty.span(),
            format!(
                "`{context}` holds a 64-bit integer, which does not fit a JavaScript number. Use `rsfx::schema::StringInt<i64>` to cross as a bigint string, or add `#[schema(safe_int)]` if values stay within ±2^53"
            ),
        ));
    }
    let described = schema.as_type.as_ref().unwrap_or(ty);
    Ok(quote!(<#described as ::rsfx::schema::Schema>::representation(builder)))
}

fn expand(input: DeriveInput) -> syn::Result<TokenStream> {
    let name = &input.ident;
    let serde = serde_attrs(&input.attrs)?;
    let schema = schema_attrs(&input.attrs)?;
    if serde.deny_unknown_fields {
        return Err(syn::Error::new(
            name.span(),
            "`deny_unknown_fields` makes serde reject keys Effect ignores; remove it so both sides accept the same values",
        ));
    }
    let wire_name = serde.rename.clone().unwrap_or_else(|| name.to_string());
    let body = match &input.data {
        Data::Struct(data) => struct_body(&wire_name, &data.fields, &serde)?,
        Data::Enum(data) => enum_body(data, &serde)?,
        Data::Union(_) => {
            return Err(syn::Error::new(
                name.span(),
                "Schema cannot be derived for unions",
            ));
        }
    };
    let body = apply_checks(body, &schema.checks, &wire_name);

    let mut generics = input.generics;
    let type_params: Vec<_> = generics
        .type_params()
        .map(|param| param.ident.clone())
        .collect();
    let where_clause = generics.make_where_clause();
    for param in &type_params {
        where_clause
            .predicates
            .push(syn::parse_quote!(#param: ::rsfx::schema::Schema));
    }
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    // Generic types are inlined, like Effect's schema functions; name them with `identifier`.
    let representation = match (&schema.identifier, type_params.is_empty()) {
        (Some(identifier), _) => quote!(builder.named::<Self>(#identifier, |builder| #body)),
        (None, true) => quote!(builder.named::<Self>(#wire_name, |builder| #body)),
        (None, false) => body,
    };
    // A contract that holds this type imports back into Rust as this type, and the code generated
    // for it reads and writes it through serde.
    let codec = match generics.params.is_empty() {
        true => quote! {
            impl ::rsfx::schema::JsonCodec for #name
            where
                for<'a> ::rsfx::schema::codec::Serde<'a, Self>: ::rsfx::schema::codec::SerdeCodec<Value = Self>,
            {
                fn from_json(json: ::rsfx::schema::codec::Value) -> ::std::result::Result<Self, ::rsfx::schema::SchemaError> {
                    <::rsfx::schema::codec::Serde<'static, Self> as ::rsfx::schema::codec::SerdeCodec>::from_json(json)
                }
                fn to_json(&self) -> ::rsfx::schema::codec::Value {
                    <::rsfx::schema::codec::Serde<'static, Self> as ::rsfx::schema::codec::SerdeCodec>::to_json(self)
                }
            }
        },
        false => TokenStream::new(),
    };
    Ok(quote! {
        impl #impl_generics ::rsfx::schema::Schema for #name #ty_generics #where_clause {
            fn representation(builder: &mut ::rsfx::schema::DocumentBuilder) -> ::rsfx::schema::Representation {
                #representation
            }
        }
        #codec
    })
}

/// Properties of named fields, pushed onto `properties` / `indexes`.
fn fields_body(
    fields: &syn::FieldsNamed,
    rule: Option<&str>,
    container_default: bool,
    owner: &str,
) -> syn::Result<TokenStream> {
    let mut statements = Vec::new();
    for field in &fields.named {
        let serde = serde_attrs(&field.attrs)?;
        let schema = schema_attrs(&field.attrs)?;
        if serde.skip {
            continue;
        }
        let ty = &field.ty;
        let key = field_name(field, &serde, rule)?;
        let context = format!("{owner}.{key}");
        if serde.flatten {
            let (inner, optional) = match is_option(ty) {
                true => (
                    quote!(<#ty as ::rsfx::schema::OptionalField>::inner_representation(builder)),
                    true,
                ),
                false => (value_representation(ty, &schema, &serde, &context)?, false),
            };
            statements.push(quote! {{
                let inner = #inner;
                let (fields, index) = builder.object_fields(&inner, #context);
                properties.extend(fields.into_iter().map(|mut field| { field.is_optional |= #optional; field }));
                indexes.extend(index);
            }});
            continue;
        }
        let omitted_when_empty = serde.skip_serializing_if || serde.skip_serializing;
        let optional = omitted_when_empty || serde.default || container_default;
        let representation = if is_option(ty) && omitted_when_empty && schema.as_type.is_none() {
            let wide = !schema.safe_int && mentions_wide_int(ty);
            if wide {
                value_representation(ty, &schema, &serde, &context)?;
            }
            let inner =
                quote!(<#ty as ::rsfx::schema::OptionalField>::inner_representation(builder));
            let inner = apply_checks(inner, &schema.checks, &context);
            match schema.optional_key {
                // `Schema.optionalKey(T)`: the key may be missing, but `null` is not `T`.
                true => inner,
                // `Schema.optional(T)`: missing, `undefined` (JSON `null`) or `T`.
                false => quote!(::rsfx::schema::Representation::union(
                    ::std::vec![#inner, ::rsfx::schema::Representation::undefined()]
                )),
            }
        } else {
            apply_checks(
                value_representation(ty, &schema, &serde, &context)?,
                &schema.checks,
                &context,
            )
        };
        statements.push(quote! {
            properties.push(::rsfx::schema::PropertySignature::new(#key, #representation, #optional));
        });
    }
    Ok(quote!(#(#statements)*))
}

fn objects(prefix: TokenStream, fields: TokenStream) -> TokenStream {
    quote! {{
        let mut properties: ::std::vec::Vec<::rsfx::schema::PropertySignature> = ::std::vec::Vec::new();
        let mut indexes: ::std::vec::Vec<::rsfx::schema::IndexSignature> = ::std::vec::Vec::new();
        #prefix
        #fields
        ::rsfx::schema::Representation::Objects {
            annotations: ::std::option::Option::None,
            checks: ::std::vec::Vec::new(),
            property_signatures: properties,
            index_signatures: indexes,
        }
    }}
}

fn tag_property(tag: &str, value: &str) -> TokenStream {
    quote! {
        properties.push(::rsfx::schema::PropertySignature::new(#tag, ::rsfx::schema::Representation::string_literal(#value), false));
    }
}

fn unnamed_representations(
    fields: &syn::FieldsUnnamed,
    owner: &str,
) -> syn::Result<Vec<TokenStream>> {
    let mut out = Vec::new();
    for (index, field) in fields.unnamed.iter().enumerate() {
        let serde = serde_attrs(&field.attrs)?;
        let schema = schema_attrs(&field.attrs)?;
        if serde.skip {
            continue;
        }
        let context = format!("{owner}.{index}");
        out.push(apply_checks(
            value_representation(&field.ty, &schema, &serde, &context)?,
            &schema.checks,
            &context,
        ));
    }
    Ok(out)
}

fn struct_body(wire_name: &str, fields: &Fields, serde: &SerdeAttrs) -> syn::Result<TokenStream> {
    match fields {
        Fields::Named(named) => {
            if serde.transparent {
                let field = named
                    .named
                    .iter()
                    .find(|field| serde_attrs(&field.attrs).is_ok_and(|attrs| !attrs.skip))
                    .ok_or_else(|| {
                        syn::Error::new(named.span(), "transparent struct without a field")
                    })?;
                let field_serde = serde_attrs(&field.attrs)?;
                let schema = schema_attrs(&field.attrs)?;
                let representation =
                    value_representation(&field.ty, &schema, &field_serde, wire_name)?;
                return Ok(apply_checks(representation, &schema.checks, wire_name));
            }
            let prefix = match &serde.tag {
                Some(tag) => tag_property(tag, wire_name),
                None => quote!(),
            };
            Ok(objects(
                prefix,
                fields_body(named, serde.rename_all.as_deref(), serde.default, wire_name)?,
            ))
        }
        Fields::Unnamed(unnamed) => {
            let items = unnamed_representations(unnamed, wire_name)?;
            Ok(match items.len() {
                // A newtype struct is its inner value on the wire.
                1 => items.into_iter().next().unwrap(),
                _ => quote!(::rsfx::schema::Representation::tuple(
                    ::std::vec![#(#items),*]
                )),
            })
        }
        Fields::Unit => Ok(quote!(::rsfx::schema::Representation::null())),
    }
}

fn enum_body(data: &syn::DataEnum, serde: &SerdeAttrs) -> syn::Result<TokenStream> {
    let mut members = Vec::new();
    for variant in &data.variants {
        if let Some(attr) = variant
            .attrs
            .iter()
            .find(|attr| attr.path().is_ident("schema"))
        {
            return Err(syn::Error::new(
                attr.span(),
                "`#[schema(...)]` does not apply to a variant; put it on the variant's field, e.g. `Number(#[schema(safe_int)] i64)`",
            ));
        }
        let variant_serde = serde_attrs(&variant.attrs)?;
        if variant_serde.skip {
            continue;
        }
        let name = match &variant_serde.rename {
            Some(name) => name.clone(),
            None => rename(
                &variant.ident.to_string(),
                serde.rename_all.as_deref(),
                true,
                variant.ident.span(),
            )?,
        };
        let field_rule = variant_serde
            .rename_all
            .as_deref()
            .or(serde.rename_all_fields.as_deref());
        let literal = quote!(::rsfx::schema::Representation::string_literal(#name));
        let payload = match &variant.fields {
            Fields::Unit => None,
            Fields::Named(named) => Some(objects(
                quote!(),
                fields_body(named, field_rule, false, &name)?,
            )),
            Fields::Unnamed(unnamed) => {
                let items = unnamed_representations(unnamed, &name)?;
                Some(match items.len() {
                    1 => items.into_iter().next().unwrap(),
                    _ => quote!(::rsfx::schema::Representation::tuple(
                        ::std::vec![#(#items),*]
                    )),
                })
            }
        };
        let single = |key: TokenStream, value: TokenStream| {
            objects(
                quote!(properties.push(::rsfx::schema::PropertySignature::new(#key, #value, false));),
                quote!(),
            )
        };
        let member = match (serde.untagged, &serde.tag, &serde.content, payload) {
            // Untagged: the payload alone; a unit variant is `null`.
            (true, _, _, None) => quote!(::rsfx::schema::Representation::null()),
            (true, _, _, Some(payload)) => payload,
            // Internally tagged: the tag joins the payload fields.
            (false, Some(tag), None, None) => objects(tag_property(tag, &name), quote!()),
            (false, Some(tag), None, Some(payload)) => match &variant.fields {
                Fields::Named(named) => objects(
                    tag_property(tag, &name),
                    fields_body(named, field_rule, false, &name)?,
                ),
                _ => {
                    let context = format!("internally tagged variant `{name}`");
                    objects(
                        tag_property(tag, &name),
                        quote! {{
                            let inner = #payload;
                            let (fields, index) = builder.object_fields(&inner, #context);
                            properties.extend(fields);
                            indexes.extend(index);
                        }},
                    )
                }
            },
            // Adjacently tagged: `{ tag, content }`.
            (false, Some(tag), Some(content), payload) => {
                let content_property = payload.map(|payload| {
                    quote!(properties.push(::rsfx::schema::PropertySignature::new(#content, #payload, false));)
                });
                objects(tag_property(tag, &name), quote!(#content_property))
            }
            // Externally tagged (serde default): a unit variant is its name, others `{ name: payload }`.
            (false, None, _, None) => literal,
            (false, None, _, Some(payload)) => single(quote!(#name), payload),
        };
        members.push(member);
    }
    Ok(quote!(::rsfx::schema::Representation::union(
        ::std::vec![#(#members),*]
    )))
}

#[cfg(test)]
mod tests {
    #[test]
    fn schema_attributes_on_variants_fail_loudly() {
        let input = syn::parse_quote! {
            enum Count {
                #[schema(safe_int)]
                Number(i64),
                Text(String),
            }
        };
        let error = super::expand(input).unwrap_err().to_string();
        assert!(error.contains("put it on the variant's field"), "{error}");
    }
}
