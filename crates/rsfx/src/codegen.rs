//! Rust code generation from an Effect `SchemaRepresentation` document: the Rust copy of a schema
//! whose home is TypeScript. The output derives `Schema` and serde, so the generated types describe
//! themselves back as an equivalent document and keep the same checks.
//!
//! Anything without a faithful Rust form fails here with a message naming the schema and the fix,
//! rather than generating a type that would accept or send different values.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::Value;

use crate::schema::parser::SUPPORTED_CHECKS;
use crate::schema::representation::{
    Check, LiteralValue, MultiDocument, PropertySignature, Representation,
};

/// A schema the generator could not translate, with where it was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodegenError {
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for CodegenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

impl std::error::Error for CodegenError {}

/// Generates one Rust module for the named roots of a document. Roots share the document's
/// references; each root becomes a type (or alias) named exactly `pascal_case(name)`, reserved
/// before any reference takes a name.
pub fn generate(
    document: &MultiDocument,
    names: &[String],
) -> std::result::Result<String, Vec<CodegenError>> {
    generate_module(document, names, &HashMap::new())
}

/// [`generate`] for one of several modules generated from one document. Each reference in
/// `external` is already a Rust type at the given path, so it is named instead of generated again.
pub fn generate_module(
    document: &MultiDocument,
    names: &[String],
    external: &HashMap<String, String>,
) -> std::result::Result<String, Vec<CodegenError>> {
    let mut generator = Generator::new(document);
    generator.reference_names.extend(external.clone());
    let mut errors = Vec::new();
    let items: Vec<String> = names.iter().map(|name| generator.allocate(name)).collect();
    for ((name, item), representation) in names.iter().zip(&items).zip(&document.representations) {
        if *item != pascal_case(name) {
            let message = format!(
                "another root already takes the Rust name `{}`",
                pascal_case(name)
            );
            errors.push(CodegenError {
                path: name.clone(),
                message,
            });
        } else if let Err(error) = generator.root(item, name, representation) {
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(generator.finish())
    } else {
        Err(errors)
    }
}

/// [`generate_module`] for roots that need no name of their own: a root that would be a newtype or
/// an alias is its plain Rust type instead (`Vec<Todo>`, `String`, `Todo`). Gives the module and
/// each root's type.
/// A root that holds a `Schema.Number` keeps its newtype, whose number codec sends `NaN` and the
/// infinities as Effect does; plain serde would send `null`.
pub fn generate_types(
    document: &MultiDocument,
    names: &[String],
    external: &HashMap<String, String>,
) -> std::result::Result<(String, Vec<String>), Vec<CodegenError>> {
    let mut generator = Generator::new(document);
    generator.reference_names.extend(external.clone());
    let mut errors = Vec::new();
    let mut types = Vec::new();
    let items: Vec<String> = names.iter().map(|name| generator.allocate(name)).collect();
    for ((name, item), representation) in names.iter().zip(items).zip(&document.representations) {
        if item != pascal_case(name) {
            let message = format!(
                "another root already takes the Rust name `{}`",
                pascal_case(name)
            );
            errors.push(CodegenError {
                path: name.clone(),
                message,
            });
            continue;
        }
        let named = match representation {
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => !property_signatures.is_empty() || index_signatures.is_empty(),
            Representation::Union { .. }
            | Representation::Enum { .. }
            | Representation::TemplateLiteral { .. }
            | Representation::Literal {
                literal: LiteralValue::String(_),
                ..
            } => true,
            _ => false,
        };
        let result = match named {
            true => generator.root(&item, name, representation).map(|()| item),
            false => generator
                .map(representation, &item, true, name)
                .map(|mapped| match mapped.checks.is_empty() && !holds_numbers(&mapped.ty) {
                    true => mapped.ty,
                    false => {
                        let checks = match mapped.checks.is_empty() {
                            true => String::new(),
                            false => format!("#[schema(check({}))]\n", mapped.checks.join(", ")),
                        };
                        let derives = generator.newtype_derives(&item, &mapped.ty);
                        generator.items.push(format!(
                            "{derives}\n#[serde(transparent)]\n{checks}pub struct {item}({}pub {});\n",
                            value_attrs(mapped.wide, &mapped.ty),
                            mapped.ty
                        ));
                        item
                    }
                }),
        };
        match result {
            Ok(ty) => types.push(ty),
            Err(error) => errors.push(error),
        }
    }
    match errors.is_empty() {
        true => Ok((generator.finish(), types)),
        false => Err(errors),
    }
}

/// What a representation maps to: a Rust type, plus checks that must sit on this exact node.
struct Mapped {
    ty: String,
    checks: Vec<String>,
    /// The type mentions a 64-bit integer, so its field needs `#[schema(safe_int)]`.
    wide: bool,
}

impl Mapped {
    fn plain(ty: impl Into<String>) -> Self {
        Self {
            ty: ty.into(),
            checks: Vec::new(),
            wide: false,
        }
    }
}

struct Generator<'a> {
    references: &'a BTreeMap<String, Representation>,
    /// Rust item name for each reference, assigned on first use.
    reference_names: HashMap<String, String>,
    taken: HashSet<String>,
    /// Generated string types, which also derive `Eq`, `Hash` and `Ord` so they can key maps.
    ordered: HashSet<String>,
    items: Vec<String>,
}

type Result<T> = std::result::Result<T, CodegenError>;

fn fail<T>(path: &str, message: impl Into<String>) -> Result<T> {
    Err(CodegenError {
        path: path.into(),
        message: message.into(),
    })
}

const DERIVES: &str = "#[derive(Clone, Debug, PartialEq, ::serde::Serialize, ::serde::Deserialize, ::rsfx::schema::Schema)]";
const ORDERED_DERIVES: &str = "#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::serde::Serialize, ::serde::Deserialize, ::rsfx::schema::Schema)]";

impl<'a> Generator<'a> {
    fn new(document: &'a MultiDocument) -> Self {
        Self {
            references: &document.references,
            reference_names: HashMap::new(),
            taken: HashSet::new(),
            ordered: HashSet::new(),
            items: Vec::new(),
        }
    }

    fn finish(self) -> String {
        let mut out =
            String::from("// Generated by rsfx from an Effect schema document. Do not edit.\n");
        out.push_str("#![allow(clippy::all, non_camel_case_types)]\n");
        for item in self.items {
            out.push('\n');
            out.push_str(&item);
        }
        out
    }

    fn allocate(&mut self, preferred: &str) -> String {
        let base = pascal_case(preferred);
        let base = if base.is_empty() || base.starts_with(|c: char| c.is_ascii_digit()) {
            format!("T{base}")
        } else {
            base
        };
        let mut name = base.clone();
        let mut suffix = 1;
        while self.taken.contains(&name) || RESERVED_TYPES.contains(&name.as_str()) {
            suffix += 1;
            name = format!("{base}{suffix}");
        }
        self.taken.insert(name.clone());
        name
    }

    /// `item` is the root's reserved Rust name. A root that points at a reference not named yet
    /// gives the reference that name; otherwise the root is an alias.
    fn root(&mut self, item: &str, name: &str, representation: &Representation) -> Result<()> {
        if let Representation::Reference { reference } = representation {
            let target = self.reference_as(reference, name, Some(item))?;
            if target != item {
                self.items.push(format!("pub type {item} = {target};\n"));
            }
            return Ok(());
        }
        self.define(item, name, representation, None, name)
    }

    /// The Rust name of a referenced definition, generating it on first use.
    fn reference(&mut self, reference: &str, path: &str) -> Result<String> {
        self.reference_as(reference, path, None)
    }

    fn reference_as(
        &mut self,
        reference: &str,
        path: &str,
        reserved: Option<&str>,
    ) -> Result<String> {
        if let Some(name) = self.reference_names.get(reference) {
            return Ok(name.clone());
        }
        let Some(target) = self.references.get(reference) else {
            return fail(path, format!("missing reference `{reference}`"));
        };
        let preferred = item_name(reference, target);
        let name = match reserved {
            Some(name) => name.to_string(),
            None => self.allocate(&preferred),
        };
        self.reference_names
            .insert(reference.to_string(), name.clone());
        self.define(&name, &preferred, target, Some(reference), reference)?;
        Ok(name)
    }

    /// Emits a named item for `representation`. `identifier` is the reference name to keep in the
    /// Rust type's own document.
    fn define(
        &mut self,
        name: &str,
        wire: &str,
        representation: &Representation,
        identifier: Option<&str>,
        path: &str,
    ) -> Result<()> {
        let identifier_attr = |serde_name: &str| match identifier {
            Some(identifier) if identifier != serde_name => {
                format!("#[schema(identifier = {identifier:?})]\n")
            }
            _ => String::new(),
        };
        let container_checks = checks_attr(representation.checks(), path)?;
        match representation {
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } if !property_signatures.is_empty() || index_signatures.is_empty() => {
                let tag = struct_tag(property_signatures);
                let mut body = String::new();
                let mut fields = FieldNames::default();
                for property in property_signatures {
                    if tag
                        .as_ref()
                        .is_some_and(|(key, _)| *key == property.name.as_json_key())
                    {
                        continue;
                    }
                    body.push_str(&self.field(name, property, &mut fields, path)?);
                }
                if let Some(index) = index_signatures.first() {
                    if index_signatures.len() > 1 {
                        return fail(
                            path,
                            "an object with several index signatures has no Rust form",
                        );
                    }
                    let map = self.record(name, index, path)?;
                    let rest = fields.allocate("rest");
                    body.push_str(&format!(
                        "    #[serde(flatten)]\n{}    pub {rest}: {},\n",
                        value_attrs(map.wide, &map.ty),
                        map.ty
                    ));
                }
                let (serde_attr, serde_name) = match &tag {
                    Some((key, value)) => (
                        format!("#[serde(tag = {key:?}, rename = {value:?})]\n"),
                        value.clone(),
                    ),
                    None if pascal_case(wire) != name => {
                        (format!("#[serde(rename = {wire:?})]\n"), wire.to_string())
                    }
                    None => (String::new(), name.to_string()),
                };
                self.items.push(format!(
                    "{DERIVES}\n{serde_attr}{}{container_checks}pub struct {name} {{\n{body}}}\n",
                    identifier_attr(&serde_name)
                ));
            }
            Representation::Union { types, .. }
                if is_string_literal_union(types, self.references) =>
            {
                let values = string_literals(types, self.references);
                self.string_enum(name, &values, &identifier_attr(name), &container_checks);
            }
            Representation::Enum { enums, .. } => {
                let mut values = Vec::new();
                for (_, value) in enums {
                    match value {
                        LiteralValue::String(text) => values.push(text.clone()),
                        _ => {
                            return fail(
                                path,
                                "a numeric enum has no Rust form yet; use string members",
                            );
                        }
                    }
                }
                self.string_enum(name, &values, &identifier_attr(name), &container_checks);
            }
            Representation::Literal {
                literal: LiteralValue::String(text),
                ..
            } => {
                self.string_enum(
                    name,
                    std::slice::from_ref(text),
                    &identifier_attr(name),
                    &container_checks,
                );
            }
            Representation::Union { types, .. } => {
                if let Some(body) = self.tagged_union(name, types, path)? {
                    self.items.push(format!("{DERIVES}\n{body}"));
                } else {
                    let mut variants = String::new();
                    let mut variant_names = FieldNames::default();
                    for (index, member) in types.iter().enumerate() {
                        let mapped = self.nested(
                            member,
                            &format!("{name}Member{index}"),
                            false,
                            &format!("{path}.{index}"),
                        )?;
                        let variant = variant_names.allocate_variant(&variant_label(
                            member,
                            &mapped.ty,
                            self.references,
                        ));
                        variants.push_str(&format!(
                            "    {}{variant}({}),\n",
                            value_attrs(mapped.wide, &mapped.ty),
                            mapped.ty
                        ));
                    }
                    self.items.push(format!(
                        "{DERIVES}\n#[serde(untagged)]\n{}{container_checks}pub enum {name} {{\n{variants}}}\n",
                        identifier_attr(name)
                    ));
                }
            }
            other => {
                // Everything else is a newtype around the mapped type. Checks stay on the newtype.
                let mut mapped = self.map(other, name, true, path)?;
                let checks = mapped.checks.drain(..).collect::<Vec<_>>();
                let checks = match checks.is_empty() {
                    true => String::new(),
                    false => format!("#[schema(check({}))]\n", checks.join(", ")),
                };
                let derives = self.newtype_derives(name, &mapped.ty);
                self.items.push(format!(
                    "{derives}\n#[serde(transparent)]\n{}{checks}pub struct {name}({}pub {});\n",
                    identifier_attr(name),
                    value_attrs(mapped.wide, &mapped.ty),
                    mapped.ty
                ));
            }
        }
        Ok(())
    }

    /// A newtype over a string orders like its string.
    fn newtype_derives(&mut self, name: &str, inner: &str) -> &'static str {
        if inner == "String" || self.ordered.contains(inner) {
            self.ordered.insert(name.to_string());
            return ORDERED_DERIVES;
        }
        DERIVES
    }

    fn string_enum(&mut self, name: &str, values: &[String], identifier_attr: &str, checks: &str) {
        let mut variants = String::new();
        let mut names = FieldNames::default();
        for value in values {
            let variant = names.allocate_variant(value);
            variants.push_str(&format!(
                "    #[serde(rename = {value:?})]\n    {variant},\n"
            ));
        }
        self.ordered.insert(name.to_string());
        self.items.push(format!(
            "{ORDERED_DERIVES}\n{identifier_attr}{checks}pub enum {name} {{\n{variants}}}\n"
        ));
    }

    /// A union whose members are all objects with one string-literal key of distinct values
    /// becomes an internally tagged enum.
    fn tagged_union(
        &mut self,
        name: &str,
        types: &[Representation],
        path: &str,
    ) -> Result<Option<String>> {
        let mut members = Vec::new();
        for member in types {
            match resolve(member, self.references) {
                Representation::Objects {
                    property_signatures,
                    index_signatures,
                    checks,
                    ..
                } if index_signatures.is_empty() && checks.is_empty() => {
                    members.push(property_signatures)
                }
                _ => return Ok(None),
            }
        }
        let Some(first) = members.first() else {
            return Ok(None);
        };
        let candidates = first
            .iter()
            .filter(|property| !property.is_optional)
            .map(|property| property.name.as_json_key());
        let mut discriminant = None;
        'keys: for key in candidates {
            let mut seen = HashSet::new();
            for properties in &members {
                let literal = properties
                    .iter()
                    .find(|property| property.name.as_json_key() == key && !property.is_optional)
                    .and_then(|property| match resolve(&property.ty, self.references) {
                        Representation::Literal {
                            literal: LiteralValue::String(text),
                            checks,
                            ..
                        } if checks.is_empty() => Some(text.clone()),
                        _ => None,
                    });
                match literal {
                    Some(value) if seen.insert(value.clone()) => {}
                    _ => continue 'keys,
                }
            }
            discriminant = Some(key);
            break;
        }
        let Some(key) = discriminant else {
            return Ok(None);
        };
        let mut variants = String::new();
        let mut variant_names = FieldNames::default();
        for (index, properties) in members.into_iter().enumerate() {
            let tag_value = properties
                .iter()
                .find(|property| property.name.as_json_key() == key)
                .and_then(|property| match resolve(&property.ty, self.references) {
                    Representation::Literal {
                        literal: LiteralValue::String(text),
                        ..
                    } => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let variant = variant_names.allocate_variant(&tag_value);
            let mut fields = FieldNames::default();
            let mut body = String::new();
            for property in properties
                .iter()
                .filter(|property| property.name.as_json_key() != key)
            {
                let field = self.field(
                    &format!("{name}{variant}"),
                    property,
                    &mut fields,
                    &format!("{path}.{index}"),
                )?;
                // Enum variant fields take no visibility.
                let field = field.replace("    pub ", "    ");
                body.push_str(
                    &field
                        .replace("\n    ", "\n        ")
                        .replacen("    ", "        ", 1),
                );
            }
            variants.push_str(&format!(
                "    #[serde(rename = {tag_value:?})]\n    {variant} {{\n{body}    }},\n"
            ));
        }
        Ok(Some(format!(
            "#[serde(tag = {key:?})]\npub enum {name} {{\n{variants}}}\n"
        )))
    }

    fn field(
        &mut self,
        owner: &str,
        property: &PropertySignature,
        names: &mut FieldNames,
        path: &str,
    ) -> Result<String> {
        let key = match &property.name {
            crate::schema::representation::PropertyKey::String(key) => key.clone(),
            crate::schema::representation::PropertyKey::Number(number) => number.to_string(),
            crate::schema::representation::PropertyKey::Symbol(_) => {
                return fail(path, "symbol keys have no JSON form");
            }
        };
        let ident = names.allocate(&key);
        let path = format!("{path}.{key}");
        let hint = format!("{owner}{}", pascal_case(&key));
        let mut attrs = Vec::new();
        if raw_ident(&ident) != key {
            attrs.push(format!("#[serde(rename = {key:?})]"));
        }
        let (ty, wide, checks) = match (
            property.is_optional,
            without_undefined(&property.ty, self.references),
        ) {
            (true, Some(inner)) => {
                // `Schema.optional(T)`: key may be missing; `undefined` (JSON `null`) is accepted.
                let (nullable, inner) = split_null(&inner, self.references);
                if nullable {
                    let mapped = self.nested(&inner, &hint, true, &path)?;
                    attrs.push("#[serde(default, skip_serializing_if = \"Option::is_none\", with = \"::rsfx::schema::double_option\")]".into());
                    (
                        format!("Option<Option<{}>>", mapped.ty),
                        mapped.wide,
                        Vec::new(),
                    )
                } else {
                    let mapped = self.map(&inner, &hint, true, &path)?;
                    attrs.push(
                        "#[serde(default, skip_serializing_if = \"Option::is_none\")]".into(),
                    );
                    (format!("Option<{}>", mapped.ty), mapped.wide, mapped.checks)
                }
            }
            (true, None) => {
                let mapped = self.map(&property.ty, &hint, true, &path)?;
                attrs.push("#[serde(default, skip_serializing_if = \"Option::is_none\")]".into());
                attrs.push("#[schema(optional_key)]".into());
                (format!("Option<{}>", mapped.ty), mapped.wide, mapped.checks)
            }
            (false, Some(inner)) => {
                // A required `T | undefined`: JSON writes `undefined` as `null`, so it is `Option<T>`.
                let mapped = self.nested(&inner, &hint, true, &path)?;
                (format!("Option<{}>", mapped.ty), mapped.wide, Vec::new())
            }
            (false, None) => {
                let mapped = self.map(&property.ty, &hint, true, &path)?;
                (mapped.ty, mapped.wide, mapped.checks)
            }
        };
        if wide {
            attrs.push("#[schema(safe_int)]".into());
        }
        // `double_option` already owns this field's serde; `Option<Option<f64>>` keeps serde's numbers.
        if holds_numbers(&ty) && !attrs.iter().any(|attr| attr.contains("double_option")) {
            attrs.push(NUMBER_ATTR.into());
        }
        if !checks.is_empty() {
            attrs.push(format!("#[schema(check({}))]", checks.join(", ")));
        }
        let mut out = String::new();
        for attr in attrs {
            let _ = writeln!(out, "    {attr}");
        }
        let _ = writeln!(out, "    pub {ident}: {ty},");
        Ok(out)
    }

    fn record(
        &mut self,
        owner: &str,
        index: &crate::schema::IndexSignature,
        path: &str,
    ) -> Result<Mapped> {
        let key = self.nested(&index.parameter, &format!("{owner}Key"), false, path)?;
        if !is_string_like(&index.parameter, self.references) {
            return fail(
                path,
                "record keys must be strings in JSON; numeric or symbol keys have no Rust form yet",
            );
        }
        let value = self.nested(&index.ty, &format!("{owner}Value"), false, path)?;
        Ok(Mapped {
            ty: format!("::std::collections::BTreeMap<{}, {}>", key.ty, value.ty),
            checks: Vec::new(),
            wide: key.wide || value.wide,
        })
    }

    /// Maps a node in a position that cannot carry checks (array items, map values, union members):
    /// checks move onto a generated newtype.
    fn nested(
        &mut self,
        representation: &Representation,
        hint: &str,
        boxed: bool,
        path: &str,
    ) -> Result<Mapped> {
        let mapped = self.map(representation, hint, boxed, path)?;
        if mapped.checks.is_empty() {
            return Ok(mapped);
        }
        let name = self.allocate(hint);
        let derives = self.newtype_derives(&name, &mapped.ty);
        self.items.push(format!(
            "{derives}\n#[serde(transparent)]\n#[schema(check({}))]\npub struct {name}({}pub {});\n",
            mapped.checks.join(", "),
            value_attrs(mapped.wide, &mapped.ty),
            mapped.ty
        ));
        Ok(Mapped::plain(name))
    }

    /// Maps a node to a Rust type. `boxed` says a recursive reference here needs indirection.
    fn map(
        &mut self,
        representation: &Representation,
        hint: &str,
        boxed: bool,
        path: &str,
    ) -> Result<Mapped> {
        let checks = representation.checks();
        Ok(match representation {
            Representation::Reference { reference } => {
                Mapped::plain(self.reference(reference, path)?)
            }
            Representation::Suspend { thunk, .. } => {
                let inner = self.map(thunk, hint, boxed, path)?;
                match boxed {
                    true => Mapped {
                        ty: format!("Box<{}>", inner.ty),
                        ..inner
                    },
                    false => inner,
                }
            }
            Representation::String { content, .. } => {
                if content.is_some() {
                    return fail(
                        path,
                        "strings with encoded content (Schema.fromJsonString and friends) have no Rust form yet",
                    );
                }
                Mapped {
                    ty: "String".into(),
                    checks: check_exprs(checks, path)?,
                    wide: false,
                }
            }
            Representation::Boolean(_) => Mapped {
                ty: "bool".into(),
                checks: check_exprs(checks, path)?,
                wide: false,
            },
            Representation::Number(_) => number_type(checks, path)?,
            Representation::BigInt(_) => bigint_type(checks, path)?,
            Representation::Null(_) => Mapped {
                ty: "::rsfx::schema::Null".into(),
                checks: check_exprs(checks, path)?,
                wide: false,
            },
            Representation::Undefined(_) | Representation::Void(_) => Mapped {
                ty: "()".into(),
                checks: check_exprs(checks, path)?,
                wide: false,
            },
            Representation::Unknown(_) | Representation::Any(_) => Mapped {
                ty: "::rsfx::schema::Unknown".into(),
                checks: check_exprs(checks, path)?,
                wide: false,
            },
            Representation::Arrays { elements, rest, .. } => {
                let checks = check_exprs(checks, path)?;
                match (elements.as_slice(), rest.as_slice()) {
                    ([], [item]) => {
                        let item = self.nested(item, &format!("{hint}Item"), false, path)?;
                        Mapped {
                            ty: format!("Vec<{}>", item.ty),
                            checks,
                            wide: item.wide,
                        }
                    }
                    ([first], [item]) if !first.is_optional && first.ty == *item => {
                        let item = self.nested(item, &format!("{hint}Item"), false, path)?;
                        Mapped {
                            ty: format!("::rsfx::schema::NonEmptyArray<{}>", item.ty),
                            checks,
                            wide: item.wide,
                        }
                    }
                    (elements, [])
                        if !elements.is_empty()
                            && elements.len() <= 7
                            && elements.iter().all(|element| !element.is_optional) =>
                    {
                        let mut items = Vec::new();
                        let mut wide = false;
                        for (index, element) in elements.iter().enumerate() {
                            let mapped =
                                self.nested(&element.ty, &format!("{hint}{index}"), boxed, path)?;
                            wide |= mapped.wide;
                            items.push(mapped.ty);
                        }
                        let trailing = if items.len() == 1 { "," } else { "" };
                        Mapped {
                            ty: format!("({}{trailing})", items.join(", ")),
                            checks,
                            wide,
                        }
                    }
                    _ => {
                        return fail(
                            path,
                            "tuples with optional elements or a rest after elements have no Rust form yet",
                        );
                    }
                }
            }
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } if property_signatures.is_empty() && index_signatures.len() == 1 => {
                let mut mapped = self.record(hint, &index_signatures[0], path)?;
                mapped.checks = check_exprs(checks, path)?;
                mapped
            }
            Representation::Union { types, .. } => {
                let (nullable, inner) = split_null(representation, self.references);
                if nullable {
                    let mapped = self.nested(&inner, hint, true, path)?;
                    let checks = check_exprs(checks, path)?;
                    return Ok(Mapped {
                        ty: format!("Option<{}>", mapped.ty),
                        checks,
                        wide: mapped.wide,
                    });
                }
                if types.len() == 1 {
                    return self.map(&types[0], hint, boxed, path);
                }
                self.anonymous(representation, hint, path)?
            }
            Representation::Declaration {
                representation: declaration,
                type_parameters,
                ..
            } => {
                let checks = check_exprs(checks, path)?;
                let parameter = |generator: &mut Self, index: usize| -> Result<Mapped> {
                    match type_parameters.get(index) {
                        Some(parameter) => {
                            generator.nested(parameter, &format!("{hint}Value"), false, path)
                        }
                        None => fail(path, format!("`{}` needs a type parameter", declaration.id)),
                    }
                };
                match declaration.id.as_str() {
                    "effect/schema/Option" => {
                        let inner = parameter(self, 0)?;
                        Mapped {
                            ty: format!("::rsfx::schema::TaggedOption<{}>", inner.ty),
                            checks,
                            wide: inner.wide,
                        }
                    }
                    "effect/schema/Redacted" => {
                        let inner = parameter(self, 0)?;
                        Mapped {
                            ty: format!("::rsfx::Redacted<{}>", inner.ty),
                            checks,
                            wide: inner.wide,
                        }
                    }
                    "effect/schema/Uint8Array" => Mapped {
                        ty: "::rsfx::schema::Uint8Array".into(),
                        checks,
                        wide: false,
                    },
                    "effect/schema/DateTimeUtc" => Mapped {
                        ty: "::rsfx::schema::DateTimeUtc".into(),
                        checks,
                        wide: false,
                    },
                    "effect/schema/Json" | "effect/schema/MutableJson" => Mapped {
                        ty: "::rsfx::schema::Json".into(),
                        checks,
                        wide: false,
                    },
                    other => {
                        return fail(
                            path,
                            format!("the declaration `{other}` has no Rust type yet"),
                        );
                    }
                }
            }
            Representation::Never(_) => return fail(path, "`Schema.Never` has no values to send"),
            Representation::Symbol(_) | Representation::UniqueSymbol { .. } => {
                return fail(path, "symbols have no JSON form");
            }
            Representation::ObjectKeyword(_) => {
                return fail(
                    path,
                    "`Schema.Object` has no Rust form; describe its fields",
                );
            }
            Representation::TemplateLiteral { .. } => self.verbatim(representation, hint)?,
            Representation::Literal {
                literal: LiteralValue::String(_),
                ..
            }
            | Representation::Enum { .. }
            | Representation::Objects { .. } => self.anonymous(representation, hint, path)?,
            Representation::Literal {
                literal: LiteralValue::Boolean(value),
                ..
            } => Mapped {
                ty: format!("::rsfx::schema::BoolLiteral<{value}>"),
                checks: check_exprs(checks, path)?,
                wide: false,
            },
            Representation::Literal {
                literal: LiteralValue::Number(value),
                ..
            } if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 => Mapped {
                ty: format!("::rsfx::schema::IntLiteral<{}>", *value as i64),
                checks: check_exprs(checks, path)?,
                wide: false,
            },
            Representation::Literal { .. } => {
                return fail(path, "fractional and bigint literals have no Rust form yet");
            }
        })
    }

    /// A named item for a node that has no name in the document.
    fn anonymous(
        &mut self,
        representation: &Representation,
        hint: &str,
        path: &str,
    ) -> Result<Mapped> {
        let name = self.allocate(hint);
        self.define(&name, &name, representation, None, path)?;
        Ok(Mapped::plain(name))
    }

    /// A string newtype that carries the exact representation, for nodes the derive cannot spell.
    fn verbatim(&mut self, representation: &Representation, hint: &str) -> Result<Mapped> {
        let name = self.allocate(hint);
        let json = serde_json::to_string(representation).unwrap_or_default();
        self.items.push(format!(
            "#[derive(Clone, Debug, PartialEq, ::serde::Serialize, ::serde::Deserialize)]\n#[serde(transparent)]\npub struct {name}(pub String);\n\n\
             impl ::rsfx::schema::Schema for {name} {{\n    fn representation(_: &mut ::rsfx::schema::DocumentBuilder) -> ::rsfx::schema::Representation {{\n        \
             ::rsfx::schema::Representation::from_json(r#\"{json}\"#)\n    }}\n}}\n"
        ));
        Ok(Mapped::plain(name))
    }
}

const RESERVED_TYPES: &[&str] = &[
    "Option", "Some", "None", "Result", "Ok", "Err", "Vec", "Box", "String", "Self",
];

/// `Schema.Int` is `i64`; the opt-in small sizes are `Int` with exactly their range.
fn number_type(checks: &[Check], path: &str) -> Result<Mapped> {
    let ids: Vec<&str> = checks
        .iter()
        .map(|check| check.id().unwrap_or_default())
        .collect();
    let payload = |index: usize| match &checks[index] {
        Check::Filter {
            representation: Some(representation),
            ..
        } => representation.payload.clone(),
        _ => Value::Null,
    };
    let range = |index: usize| -> Option<(f64, f64)> {
        let payload = payload(index);
        let exclusive =
            payload.get("exclusiveMinimum").is_some() || payload.get("exclusiveMaximum").is_some();
        (!exclusive).then_some((payload["minimum"].as_f64()?, payload["maximum"].as_f64()?))
    };
    let consumed_ty = match ids.as_slice() {
        ["effect/schema/isInt", "effect/schema/isBetween", ..] => match range(1) {
            Some((0.0, 255.0)) => Some(("u8", 2)),
            Some((0.0, 65535.0)) => Some(("u16", 2)),
            Some((0.0, 4_294_967_295.0)) => Some(("u32", 2)),
            Some((-128.0, 127.0)) => Some(("i8", 2)),
            Some((-32768.0, 32767.0)) => Some(("i16", 2)),
            Some((-2_147_483_648.0, 2_147_483_647.0)) => Some(("i32", 2)),
            _ => None,
        },
        _ => None,
    };
    let consumed_ty = consumed_ty.or_else(|| match ids.as_slice() {
        [
            "effect/schema/isInt",
            "effect/schema/isGreaterThanOrEqualTo",
            ..,
        ] if payload(1)["minimum"].as_f64() == Some(0.0) => Some(("u64", 2)),
        ["effect/schema/isInt", ..] => Some(("i64", 1)),
        _ => None,
    });
    let (ty, consumed) = consumed_ty.unwrap_or(("f64", 0));
    Ok(Mapped {
        ty: ty.into(),
        checks: check_exprs(&checks[consumed..], path)?,
        wide: matches!(ty, "i64" | "u64"),
    })
}

fn bigint_type(checks: &[Check], path: &str) -> Result<Mapped> {
    if let [
        Check::Filter {
            representation: Some(representation),
            ..
        },
        rest @ ..,
    ] = checks
        && representation.id == "effect/schema/isBetweenBigInt"
        && representation.payload.get("exclusiveMinimum").is_none()
    {
        let bounds = (
            representation.payload["minimum"].as_str(),
            representation.payload["maximum"].as_str(),
        );
        let ty = match bounds {
            (Some(min), Some(max))
                if min == i64::MIN.to_string() && max == i64::MAX.to_string() =>
            {
                Some("i64")
            }
            (Some(min), Some(max)) if min == "0" && max == u64::MAX.to_string() => Some("u64"),
            (Some(min), Some(max))
                if min == i128::MIN.to_string() && max == i128::MAX.to_string() =>
            {
                Some("i128")
            }
            (Some(min), Some(max)) if min == "0" && max == u128::MAX.to_string() => Some("u128"),
            _ => None,
        };
        if let Some(ty) = ty {
            return Ok(Mapped {
                ty: format!("::rsfx::schema::StringInt<{ty}>"),
                checks: check_exprs(rest, path)?,
                wide: true,
            });
        }
    }
    Ok(Mapped {
        ty: "::rsfx::schema::BigInt".into(),
        checks: check_exprs(checks, path)?,
        wide: false,
    })
}

/// Attributes a field or newtype of type `ty` needs: `safe_int` for 64-bit integers, and the
/// `number` codec so `NaN` and infinities cross as Effect's strings.
fn value_attrs(wide: bool, ty: &str) -> String {
    let mut attrs = String::new();
    if wide {
        attrs.push_str("#[schema(safe_int)] ");
    }
    if holds_numbers(ty) {
        attrs.push_str(NUMBER_ATTR);
        attrs.push(' ');
    }
    attrs
}

const NUMBER_ATTR: &str = "#[serde(with = \"::rsfx::schema::number\")]";

/// `f64`, alone or in the containers `rsfx::schema::number` reads.
fn holds_numbers(ty: &str) -> bool {
    if ty == "f64" {
        return true;
    }
    if let Some(items) = ty.strip_prefix('(').and_then(|rest| rest.strip_suffix(')')) {
        // Tuples of up to 4 numbers. Splitting at a nested ", " leaves a malformed piece, never numbers.
        let items: Vec<&str> = items
            .split(", ")
            .map(|item| item.trim_end_matches(','))
            .collect();
        return items.len() <= 4 && items.iter().all(|item| holds_numbers(item));
    }
    let inner = |prefix: &str| {
        ty.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix('>'))
    };
    if let Some(inner) = inner("Option<")
        .or_else(|| inner("Box<"))
        .or_else(|| inner("Vec<"))
    {
        return holds_numbers(inner);
    }
    inner("::std::collections::BTreeMap<")
        .and_then(|entry| entry.split_once(", "))
        .is_some_and(|(_, value)| holds_numbers(value))
}

fn checks_attr(checks: &[Check], path: &str) -> Result<String> {
    let exprs = check_exprs(checks, path)?;
    Ok(match exprs.is_empty() {
        true => String::new(),
        false => format!("#[schema(check({}))]\n", exprs.join(", ")),
    })
}

/// Rust expressions for checks, named after their Effect constructors where possible.
fn check_exprs(checks: &[Check], path: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for check in checks {
        match check {
            Check::FilterGroup { checks, .. } => out.extend(check_exprs(checks, path)?),
            Check::Filter {
                representation: None,
                annotations,
                ..
            } => {
                let expected = annotations
                    .as_ref()
                    .and_then(|annotations| annotations.get("expected"))
                    .and_then(Value::as_str)
                    .unwrap_or("a custom check");
                return fail(
                    path,
                    format!(
                        "the check `{expected}` has no representation id, so Rust cannot enforce it; give the filter a `representation` annotation"
                    ),
                );
            }
            Check::Filter {
                representation: Some(representation),
                ..
            } => {
                let name = representation
                    .id
                    .strip_prefix("effect/schema/")
                    .unwrap_or(&representation.id);
                if !SUPPORTED_CHECKS.contains(&name) {
                    return fail(
                        path,
                        format!(
                            "the check `{}` is not enforced in Rust yet",
                            representation.id
                        ),
                    );
                }
                let payload = &representation.payload;
                let number = |key: &str| payload[key].as_f64().map(float_literal);
                let text = |key: &str| payload[key].as_str().map(|text| format!("{text:?}"));
                let expr = match name {
                    "isMinLength" => number("minLength")
                        .map(|n| format!("is_min_length({})", n.trim_end_matches(".0"))),
                    "isMaxLength" => number("maxLength")
                        .map(|n| format!("is_max_length({})", n.trim_end_matches(".0"))),
                    "isPattern" if payload["flags"].as_str() == Some("") => {
                        text("source").map(|source| format!("is_pattern({source})"))
                    }
                    "isUUID" if payload["version"].is_null() => Some("is_uuid()".into()),
                    "isGreaterThan" => {
                        number("exclusiveMinimum").map(|n| format!("is_greater_than({n})"))
                    }
                    "isGreaterThanOrEqualTo" => {
                        number("minimum").map(|n| format!("is_greater_than_or_equal_to({n})"))
                    }
                    "isLessThan" => {
                        number("exclusiveMaximum").map(|n| format!("is_less_than({n})"))
                    }
                    "isLessThanOrEqualTo" => {
                        number("maximum").map(|n| format!("is_less_than_or_equal_to({n})"))
                    }
                    "isStartingWith" => {
                        text("startsWith").map(|prefix| format!("is_starting_with({prefix})"))
                    }
                    "isEndingWith" => {
                        text("endsWith").map(|suffix| format!("is_ending_with({suffix})"))
                    }
                    "isIncluding" => text("includes").map(|part| format!("is_including({part})")),
                    _ if payload.is_null() => Some(format!("{}()", snake_case(name))),
                    _ => None,
                };
                out.push(expr.unwrap_or_else(|| {
                    format!(
                        "::rsfx::schema::Check::filter({:?}, ::rsfx::schema::check::json({:?}))",
                        representation.id,
                        payload.to_string()
                    )
                }));
            }
        }
    }
    Ok(out)
}

fn float_literal(value: f64) -> String {
    let text = format!("{value:?}");
    if text.contains(['.', 'e', 'i', 'N']) {
        text
    } else {
        format!("{text}.0")
    }
}

fn resolve<'a>(
    mut representation: &'a Representation,
    references: &'a BTreeMap<String, Representation>,
) -> &'a Representation {
    loop {
        match representation {
            Representation::Reference { reference } => match references.get(reference) {
                Some(target) => representation = target,
                None => return representation,
            },
            Representation::Suspend { thunk, .. } => representation = thunk,
            other => return other,
        }
    }
}

/// `T` for `T | undefined` (a union with an `Undefined` member), or `None` if undefined is not allowed.
fn without_undefined(
    representation: &Representation,
    references: &BTreeMap<String, Representation>,
) -> Option<Representation> {
    let Representation::Union { types, checks, .. } = resolve(representation, references) else {
        return None;
    };
    if !checks.is_empty() {
        return None;
    }
    let is_undefined = |member: &Representation| matches!(resolve(member, references), Representation::Undefined(keyword) if keyword.checks.is_empty());
    if !types.iter().any(is_undefined) {
        return None;
    }
    let rest: Vec<Representation> = types
        .iter()
        .filter(|member| !is_undefined(member))
        .cloned()
        .collect();
    Some(match rest.len() {
        1 => rest.into_iter().next().unwrap(),
        _ => Representation::union(rest),
    })
}

/// Splits `T | null` into `(true, T)`.
fn split_null(
    representation: &Representation,
    references: &BTreeMap<String, Representation>,
) -> (bool, Representation) {
    let resolved = resolve(representation, references);
    let Representation::Union { types, checks, .. } = resolved else {
        return (false, representation.clone());
    };
    let is_null = |member: &Representation| matches!(resolve(member, references), Representation::Null(keyword) if keyword.checks.is_empty());
    if !checks.is_empty() || !types.iter().any(is_null) {
        return (false, representation.clone());
    }
    let rest: Vec<Representation> = types
        .iter()
        .filter(|member| !is_null(member))
        .cloned()
        .collect();
    (
        true,
        match rest.len() {
            1 => rest.into_iter().next().unwrap(),
            _ => Representation::union(rest),
        },
    )
}

fn is_string_literal_union(
    types: &[Representation],
    references: &BTreeMap<String, Representation>,
) -> bool {
    !types.is_empty()
        && types.iter().all(|member| {
            matches!(resolve(member, references), Representation::Literal { literal: LiteralValue::String(_), checks, .. } if checks.is_empty())
        })
}

fn string_literals(
    types: &[Representation],
    references: &BTreeMap<String, Representation>,
) -> Vec<String> {
    types
        .iter()
        .filter_map(|member| match resolve(member, references) {
            Representation::Literal {
                literal: LiteralValue::String(text),
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn is_string_like(
    representation: &Representation,
    references: &BTreeMap<String, Representation>,
) -> bool {
    match resolve(representation, references) {
        Representation::String { .. }
        | Representation::TemplateLiteral { .. }
        | Representation::Enum { .. } => true,
        Representation::Literal {
            literal: LiteralValue::String(_),
            ..
        } => true,
        Representation::Union { types, .. } => types
            .iter()
            .all(|member| is_string_like(member, references)),
        _ => false,
    }
}

/// A struct-level serde tag: the first required property whose type is one string literal.
fn struct_tag(properties: &[PropertySignature]) -> Option<(String, String)> {
    properties.iter().find_map(|property| match &property.ty {
        Representation::Literal {
            literal: LiteralValue::String(value),
            checks,
            ..
        } if !property.is_optional && checks.is_empty() => {
            Some((property.name.as_json_key(), value.clone()))
        }
        _ => None,
    })
}

fn item_name(reference: &str, target: &Representation) -> String {
    let annotations = target.annotations();
    let identifier = annotations
        .and_then(|annotations| annotations.get("identifier"))
        .and_then(Value::as_str);
    // Effect names a class's encoded side `<Name>Encoded` and keeps `<Name>` as `~identifier`.
    let class_identifier = annotations
        .and_then(|annotations| annotations.get("~identifier"))
        .and_then(Value::as_str);
    identifier
        .or(class_identifier)
        .unwrap_or(reference)
        .to_string()
}

fn variant_label(
    member: &Representation,
    ty: &str,
    references: &BTreeMap<String, Representation>,
) -> String {
    match member {
        // A type from another module is a path; the variant takes its name.
        Representation::Reference { .. } => ty.rsplit("::").next().unwrap_or(ty).to_string(),
        _ => match resolve(member, references) {
            Representation::String { .. } => "String".into(),
            Representation::Number(_) => "Number".into(),
            Representation::Boolean(_) => "Boolean".into(),
            Representation::Arrays { .. } => "Array".into(),
            Representation::Null(_) | Representation::Undefined(_) | Representation::Void(_) => {
                "Null".into()
            }
            Representation::Literal {
                literal: LiteralValue::String(text),
                ..
            } => text.clone(),
            Representation::Literal {
                literal: LiteralValue::Boolean(value),
                ..
            } => value.to_string(),
            Representation::Literal {
                literal: LiteralValue::Number(value),
                ..
            } => format!("Literal{}", value.to_string().replace('-', "Minus")),
            _ => ty.rsplit("::").next().unwrap_or(ty).to_string(),
        },
    }
}

#[derive(Default)]
struct FieldNames(HashSet<String>);

impl FieldNames {
    fn allocate(&mut self, key: &str) -> String {
        let mut base = snake_case(key);
        if base.is_empty() || base.starts_with(|c: char| c.is_ascii_digit()) {
            base = format!("field_{base}");
        }
        let mut name = base.clone();
        let mut suffix = 1;
        while self.0.contains(&name) {
            suffix += 1;
            name = format!("{base}_{suffix}");
        }
        self.0.insert(name.clone());
        match name.as_str() {
            "self" | "Self" | "super" | "crate" | "_" => format!("{name}_"),
            other if KEYWORDS.contains(&other) => format!("r#{other}"),
            _ => name,
        }
    }

    fn allocate_variant(&mut self, label: &str) -> String {
        let mut base = pascal_case(label);
        if base.is_empty() || base.starts_with(|c: char| c.is_ascii_digit()) {
            base = format!("V{base}");
        }
        let mut name = base.clone();
        let mut suffix = 1;
        while self.0.contains(&name) || name == "Self" {
            suffix += 1;
            name = format!("{base}{suffix}");
        }
        self.0.insert(name.clone());
        name
    }
}

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum", "extern", "false",
    "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "static", "struct", "trait", "true", "type", "unsafe", "use", "where",
    "while", "abstract", "become", "box", "do", "final", "macro", "override", "priv", "typeof",
    "unsized", "virtual", "yield", "try",
];

fn raw_ident(ident: &str) -> &str {
    ident.strip_prefix("r#").unwrap_or(ident)
}

fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (index, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        let boundary = c.is_ascii_uppercase()
            && !current.is_empty()
            && (current
                .chars()
                .last()
                .is_some_and(|last| last.is_ascii_lowercase() || last.is_ascii_digit())
                || chars
                    .get(index + 1)
                    .is_some_and(|next| next.is_ascii_lowercase()));
        if boundary {
            words.push(std::mem::take(&mut current));
        }
        current.push(c);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn snake_case(text: &str) -> String {
    words(text)
        .iter()
        .map(|word| word.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("_")
}

/// The Rust name of a root: [`generate`] names each root `pascal_case(name)`.
pub fn pascal_case(text: &str) -> String {
    words(text)
        .iter()
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(json: Value) -> MultiDocument {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn names_follow_rust_conventions() {
        assert_eq!(snake_case("displayName"), "display_name");
        assert_eq!(snake_case("HTTPServer"), "http_server");
        assert_eq!(pascal_case("user-id"), "UserId");
        assert_eq!(FieldNames::default().allocate("type"), "r#type");
    }

    #[test]
    fn unsupported_schemas_fail_with_a_path() {
        let document = document(serde_json::json!({
            "representations": [{ "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [
                { "name": { "type": "string", "value": "when" }, "isOptional": false, "isMutable": false,
                  "type": { "_tag": "Declaration", "representation": { "id": "effect/schema/Duration", "payload": null }, "typeParameters": [], "checks": [] } }
            ]}],
            "references": {}
        }));
        let errors = generate(&document, &["Meeting".into()]).unwrap_err();
        assert_eq!(errors[0].path, "Meeting.when");
        assert!(errors[0].message.contains("effect/schema/Duration"));
    }

    #[test]
    fn unnamed_roots_are_plain_types_unless_they_hold_numbers() {
        let document = document(serde_json::json!({
            "representations": [
                { "_tag": "Arrays", "checks": [], "elements": [], "rest": [{ "_tag": "Reference", "$ref": "Todo" }] },
                { "_tag": "Number", "checks": [] },
                { "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [] }
            ],
            "references": {}
        }));
        let external = HashMap::from([("Todo".to_string(), "crate::todos::Todo".to_string())]);
        let names = ["ListSuccess".into(), "CountSuccess".into(), "Ping".into()];
        let (module, types) = generate_types(&document, &names, &external).unwrap();
        assert_eq!(types, ["Vec<crate::todos::Todo>", "CountSuccess", "Ping"]);
        assert!(module.contains(
            "pub struct CountSuccess(#[serde(with = \"::rsfx::schema::number\")] pub f64);"
        ));
        assert!(!module.contains("ListSuccess"));
    }
}
