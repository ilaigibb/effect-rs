//! Rust code generation from an Effect `SchemaRepresentation` document: the Rust copy of a schema
//! whose home is TypeScript. Types are plain Rust. Each embeds its exact representation (checks
//! included) and gets a small non-generic `JsonCodec` impl, so the output costs rustc little; see
//! `rsfx::schema::codec`.
//!
//! Anything without a faithful Rust form fails here with a message naming the schema and the fix,
//! rather than generating a type that would accept or send different values.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::Value;

use crate::schema::parser::{Parser, SUPPORTED_CHECKS};
use crate::schema::representation::{
    Check, Decoding, LiteralValue, MultiDocument, PropertySignature, RUST_PARAMETERS, RUST_TYPE,
    References, Representation,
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
/// `external` is already a Rust type at the given path, so it is named instead of generated again;
/// for a reference marked with [`RUST_TYPE`], that path replaces the mark's.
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

/// What [`generate_types`] gives.
pub struct Types {
    pub module: String,
    /// Each root's Rust type.
    pub types: Vec<String>,
    /// The items each root generated, so another module can re-export them.
    pub items: Vec<Vec<String>>,
}

/// [`generate_module`] for roots that need no name of their own: a root that would be a newtype or
/// an alias is its plain Rust type instead (`Vec<Todo>`, `String`, `Todo`).
/// A root that holds a check or a `Schema.Number` keeps its newtype: serde reaches the check and
/// Effect's `NaN`/`Infinity` only through a generated type's embedded schema and codec. No item
/// takes a name in `reserved`, which the module gets from elsewhere.
pub fn generate_types(
    document: &MultiDocument,
    names: &[String],
    external: &HashMap<String, String>,
    reserved: &[String],
) -> std::result::Result<Types, Vec<CodegenError>> {
    let mut generator = Generator::new(document);
    generator.reference_names.extend(external.clone());
    generator.taken.extend(reserved.iter().cloned());
    let mut errors = Vec::new();
    let mut types = Vec::new();
    let mut root_items = Vec::new();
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
            } if !property_signatures.is_empty() || index_signatures.is_empty() => true,
            // `T | null` is `Option<T>`, as a field's is.
            Representation::Union { .. } if split_null(representation, &document.references).0 => {
                needs_own_schema(representation, &document.references)
            }
            Representation::Union { .. }
            | Representation::Enum { .. }
            | Representation::TemplateLiteral { .. }
            | Representation::Literal {
                literal: LiteralValue::String(_),
                ..
            } => true,
            other => needs_own_schema(other, &document.references),
        } && rust_type(representation, &document.references).is_none()
            && generic_rust_type(representation, &document.references).is_none();
        let start = generator.allocated.len();
        let result = match named {
            true => generator.root(&item, name, representation).map(|()| item),
            false => generator.map(representation, &item, true, name),
        };
        match result {
            Ok(ty) => {
                let mut items = generator.allocated[start..].to_vec();
                if named {
                    items.insert(0, ty.clone());
                }
                types.push(ty);
                root_items.push(items);
            }
            Err(error) => errors.push(error),
        }
    }
    match errors.is_empty() {
        true => Ok(Types {
            module: generator.finish(),
            types,
            items: root_items,
        }),
        false => Err(errors),
    }
}

/// The path of the Rust type a node is ([`RUST_TYPE`]), marked on it or on the reference it names.
/// A mark that is no crate's path (`bool`) is ignored, and so is a generic one
/// ([`generic_rust_type`]), whose node is generated through.
pub fn rust_type<'a>(node: &'a Representation, references: &'a References) -> Option<&'a str> {
    let node = marked(node, references)?;
    let annotations = node.annotations()?;
    let path = annotations.get(RUST_TYPE)?.as_str()?;
    (path.contains("::") && !annotations.contains_key(RUST_PARAMETERS)).then_some(path)
}

/// A node marked as a generic Rust type ([`RUST_PARAMETERS`]), on it or on the reference it names:
/// the type's path, and the node at each parameter's place, or `None` where nothing is.
pub fn generic_rust_type<'a>(
    node: &'a Representation,
    references: &'a References,
) -> Option<(&'a str, Vec<Option<&'a Representation>>)> {
    let node = marked(node, references)?;
    let annotations = node.annotations()?;
    let path = annotations.get(RUST_TYPE)?.as_str()?;
    let places = annotations.get(RUST_PARAMETERS)?.as_array()?;
    let parameters = places
        .iter()
        .map(|place| {
            place.as_array()?.iter().try_fold(node, |node, step| {
                match (resolve(node, references), step) {
                    (Representation::Union { types, .. }, Value::Number(index)) => {
                        types.get(usize::try_from(index.as_u64()?).ok()?)
                    }
                    (Representation::Arrays { elements, .. }, Value::Number(index)) => elements
                        .get(usize::try_from(index.as_u64()?).ok()?)
                        .map(|element| &element.ty),
                    (
                        Representation::Objects {
                            property_signatures,
                            ..
                        },
                        Value::String(name),
                    ) => property_signatures
                        .iter()
                        .find(|property| property.name.as_json_key() == name.as_str())
                        .map(|property| &property.ty),
                    _ => None,
                }
            })
        })
        .collect();
    path.contains("::").then_some((path, parameters))
}

/// What names a generic type's parameter `index` in the types made for it: the last step of its
/// place (`id` in `[2, "id"]`), else its index.
fn parameter_label(node: &Representation, references: &References, index: usize) -> String {
    marked(node, references)
        .and_then(Representation::annotations)
        .and_then(|annotations| {
            annotations
                .get(RUST_PARAMETERS)?
                .get(index)?
                .as_array()?
                .last()
        })
        .and_then(Value::as_str)
        .map_or_else(|| index.to_string(), pascal_case)
}

/// The node a mark is on: `node`, or the definition it names.
fn marked<'a>(node: &'a Representation, references: &'a References) -> Option<&'a Representation> {
    match node {
        Representation::Reference { reference } => references.get(reference),
        node => Some(node),
    }
}

/// Whether a node, not counting the named types it references, holds a check, a number or a `oneOf`
/// union, or is a record whose keys not every string passes: Effect drops the others, and only a
/// parser can.
/// A declaration's type parameters count their named types' `catchDecoding` too: Effect decodes
/// them in encoded form first, where a named type's own schema would catch.
fn needs_own_schema(representation: &Representation, references: &References) -> bool {
    let needs = |node: &Representation| needs_own_schema(node, references);
    if !representation.checks().is_empty() || representation.decoding().is_some() {
        return true;
    }
    match representation {
        // Rust holds these as a plain `String` and `Json`, which check nothing themselves.
        Representation::Number(_)
        | Representation::TemplateLiteral { .. }
        | Representation::ObjectKeyword(_) => true,
        Representation::Suspend { thunk, .. } => needs(thunk),
        Representation::Declaration {
            type_parameters, ..
        } => type_parameters.iter().any(|parameter| {
            needs(parameter) || catches(parameter, references, &mut HashSet::new())
        }),
        Representation::Arrays { elements, rest, .. } => {
            elements.iter().any(|element| needs(&element.ty)) || rest.iter().any(needs)
        }
        Representation::Objects {
            property_signatures,
            index_signatures,
            ..
        } => {
            property_signatures
                .iter()
                .any(|property| needs(&property.ty))
                || index_signatures.iter().any(|index| {
                    let any_string = matches!(
                        &index.parameter,
                        Representation::String { checks, content: None, .. } if checks.is_empty()
                    );
                    !any_string || needs(&index.ty)
                })
        }
        // Only the parser checks that exactly one member matches.
        Representation::Union { types, options, .. } => {
            options
                .as_ref()
                .is_some_and(|options| options["mode"] == "oneOf")
                || types.iter().any(needs)
        }
        _ => false,
    }
}

/// Whether a `catchDecoding` sits anywhere in a node, its named types included.
fn catches<'a>(
    node: &'a Representation,
    references: &'a References,
    seen: &mut HashSet<&'a str>,
) -> bool {
    if node.decoding_fallback().is_some() {
        return true;
    }
    let children: Vec<&Representation> = match node {
        Representation::Reference { reference } => match references.get(reference) {
            Some(target) if seen.insert(reference) => vec![target],
            _ => Vec::new(),
        },
        Representation::Suspend { thunk, .. } => vec![thunk],
        Representation::Declaration {
            type_parameters: nodes,
            ..
        }
        | Representation::Union { types: nodes, .. } => nodes.iter().collect(),
        Representation::Arrays { elements, rest, .. } => elements
            .iter()
            .map(|element| &element.ty)
            .chain(rest)
            .collect(),
        Representation::Objects {
            property_signatures,
            index_signatures,
            ..
        } => property_signatures
            .iter()
            .map(|property| &property.ty)
            .chain(
                index_signatures
                    .iter()
                    .flat_map(|index| [&index.parameter, &index.ty]),
            )
            .collect(),
        _ => Vec::new(),
    };
    children
        .into_iter()
        .any(|child| catches(child, references, seen))
}

struct Generator<'a> {
    references: &'a BTreeMap<String, Representation>,
    /// Rust item name for each reference, assigned on first use.
    reference_names: HashMap<String, String>,
    taken: HashSet<String>,
    /// Every name `allocate` gave, in order.
    allocated: Vec<String>,
    items: Vec<String>,
    /// Each generated type with the representation it embeds, in `SCHEMAS` order.
    schemas: Vec<(String, Representation)>,
    /// The generic references being mapped, which have no name to stand for them until they are.
    expanding: HashSet<String>,
}

type Result<T> = std::result::Result<T, CodegenError>;

fn fail<T>(path: &str, message: impl Into<String>) -> Result<T> {
    Err(CodegenError {
        path: path.into(),
        message: message.into(),
    })
}

const DERIVES: &str = "#[derive(Clone, Debug, PartialEq)]";
const ORDERED_DERIVES: &str = "#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]";

/// How a struct field reads from and writes to its object key. The parser has already put in
/// every `catchDecoding` fallback and decoding default, so a field only reads what is there.
enum FieldKind {
    Required,
    /// `Schema.optional`: a missing key or `null` is `None`.
    Optional,
    /// `Schema.optionalKey`: only a missing key is `None`.
    OptionalKey,
    /// The keys an index signature takes.
    Rest,
}

struct Field {
    ident: String,
    ty: String,
    key: String,
    kind: FieldKind,
}

impl Field {
    /// The read of this field: `Some` value, or `None` with the error kept in `object`.
    fn read(&self) -> String {
        let key = &self.key;
        match &self.kind {
            FieldKind::Required => format!("object.required({key:?})"),
            FieldKind::Optional => format!("object.optional({key:?})"),
            FieldKind::OptionalKey => format!("object.optional_key({key:?})"),
            FieldKind::Rest => "object.rest()".into(),
        }
    }

    /// Writes the field held in `value` (`&self.name`, or a binding of a variant's fields).
    fn encode(&self, value: &str) -> String {
        let key = &self.key;
        match self.kind {
            FieldKind::Required => {
                format!("object.required({key:?}, {value});")
            }
            FieldKind::Optional | FieldKind::OptionalKey => {
                format!("object.optional({key:?}, {value});")
            }
            FieldKind::Rest => format!("object.rest({value});"),
        }
    }
}

const CODEC: &str = "::rsfx::schema::codec";

const NO_DEFAULT: &str = "a decoding default here has no Rust form: rsfx follows `withDecodingDefault` and `withDecodingDefaultKey` on a struct field. Fix: move it to the field";

/// The `JsonCodec` impl of `name` from the bodies of its two methods.
fn codec_impl(name: &str, decode: &str, encode: &str) -> String {
    format!(
        "impl ::rsfx::schema::JsonCodec for {name} {{\n    fn from_json(json: {CODEC}::Value) -> ::std::result::Result<Self, ::rsfx::schema::SchemaError> {{\n{decode}    }}\n    fn to_json(&self) -> {CODEC}::Value {{\n{encode}    }}\n}}\n"
    )
}

/// `from_json` of an object: `tag` checks the struct's tag, then `build` names the fields.
fn object_decode(tag: Option<(&str, &str)>, build: &str, fields: &[Field]) -> String {
    let binding = match fields.is_empty() && tag.is_none() {
        true => format!("        {CODEC}::empty(&json)?;\n"),
        false => format!("        let mut object = {CODEC}::Object::new(json)?;\n"),
    };
    let tag = tag
        .map(|(key, value)| format!("        object.tag({key:?}, {value:?})?;\n"))
        .unwrap_or_default();
    let build = match (fields.is_empty(), tag.is_empty()) {
        (true, true) => format!("Ok({build} {{}})"),
        (true, false) => format!("Ok({build} {{}})"),
        (false, _) => build_fields(build, fields),
    };
    format!("{binding}{tag}        {build}\n")
}

/// A block reading every field, then building the value. Reads give `Option`s, so a failed read
/// is a plain branch rather than `?` (see `rsfx::schema::codec::Object`).
fn build_fields(build: &str, fields: &[Field]) -> String {
    let mut out = String::from("{");
    for (index, field) in fields.iter().enumerate() {
        let _ = write!(
            out,
            " let Some(field{index}) = {} else {{ return Err(object.error()) }};",
            field.read()
        );
    }
    let inits: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(index, field)| format!("{}: field{index}", field.ident))
        .collect();
    let _ = write!(out, " Ok({build} {{ {} }}) }}", inits.join(", "));
    out
}

/// Statements writing `fields` (and a leading tag) into `object`. `value` names the `i`th field's
/// place (`&self.name`, or a binding of a variant's fields).
fn object_encode(
    tag: Option<(&str, &str)>,
    fields: &[Field],
    value: impl Fn(usize, &Field) -> String,
) -> Vec<String> {
    let mut statements = Vec::new();
    if let Some((key, value)) = tag {
        statements.push(format!("object.tag({key:?}, {value:?});"));
    }
    for (index, field) in fields.iter().enumerate() {
        statements.push(field.encode(&value(index, field)));
    }
    statements
}

fn writer(statements: &[String]) -> String {
    match statements.is_empty() {
        true => format!("        {CODEC}::Writer::new().finish()\n"),
        false => format!(
            "        let mut object = {CODEC}::Writer::new();\n        {}\n        object.finish()\n",
            statements.join("\n        ")
        ),
    }
}

impl<'a> Generator<'a> {
    fn new(document: &'a MultiDocument) -> Self {
        Self {
            references: &document.references,
            reference_names: HashMap::new(),
            taken: HashSet::new(),
            allocated: Vec::new(),
            items: Vec::new(),
            schemas: Vec::new(),
            expanding: HashSet::new(),
        }
    }

    /// A Rust type's path: the one `external` gives its reference, such as `crate::Grade` in its
    /// own crate, else its mark.
    fn rust_path(&self, reference: &str, rust: &str) -> String {
        self.reference_names
            .get(reference)
            .cloned()
            .unwrap_or_else(|| format!("::{rust}"))
    }

    fn finish(self) -> String {
        let mut out =
            String::from("// Generated by rsfx from an Effect schema document. Do not edit.\n");
        out.push_str("#![allow(clippy::all, non_camel_case_types)]\n");
        for item in &self.items {
            out.push('\n');
            out.push_str(item);
        }
        if self.schemas.is_empty() {
            return out;
        }
        // The schemas embed as data: parsing a string costs rustc nothing, building them in code does.
        let mut reached = BTreeMap::new();
        let mut pending: Vec<&Representation> = self.schemas.iter().map(|(_, node)| node).collect();
        while let Some(node) = pending.pop() {
            for reference in references_in(node) {
                if let Some(target) = self.references.get(&reference)
                    && !reached.contains_key(&reference)
                {
                    reached.insert(reference, target);
                    pending.push(target);
                }
            }
        }
        let nodes: Vec<&Representation> = self.schemas.iter().map(|(_, node)| node).collect();
        let json = serde_json::to_string(&serde_json::json!({
            "nodes": nodes,
            "references": reached,
        }))
        .expect("representations serialize");
        let hashes = "#".repeat(longest_hash_run(&json) + 1);
        let types: Vec<String> = self
            .schemas
            .iter()
            .enumerate()
            .map(|(index, (name, _))| format!("    {name} = {index},"))
            .collect();
        let _ = write!(
            out,
            "\n::rsfx::schema::generated!(SCHEMAS;\n{}\n);\n\nstatic SCHEMAS: ::rsfx::schema::Embedded = ::rsfx::schema::Embedded::new(r{hashes}\"{json}\"{hashes});\n",
            types.join("\n")
        );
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
        self.allocated.push(name.clone());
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
        if generic_rust_type(representation, self.references).is_some() {
            let target = self.map(representation, item, false, name)?;
            self.items.push(format!(
                "pub type {item} = {target};
"
            ));
            return Ok(());
        }
        self.define(item, representation, None, name)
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
        // A generic Rust type has no item of its own: each use names it with its parameters.
        if let Some((rust, _)) = generic_rust_type(target, self.references) {
            if !self.expanding.insert(reference.to_string()) {
                return fail(
                    path,
                    format!(
                        "`{reference}` holds itself through `{rust}`, which has no Rust form yet"
                    ),
                );
            }
            let mapped = self.map(target, &item_name(reference, target), false, path);
            self.expanding.remove(reference);
            let mapped = mapped?;
            self.reference_names
                .insert(reference.to_string(), mapped.clone());
            return Ok(mapped);
        }
        let name = match reserved {
            Some(name) => name.to_string(),
            None => self.allocate(&item_name(reference, target)),
        };
        self.reference_names
            .insert(reference.to_string(), name.clone());
        self.define(&name, target, Some(reference), reference)?;
        Ok(name)
    }

    /// Emits a named item for `representation`. A type made for a reference embeds the reference,
    /// so its document keeps the reference's name.
    fn define(
        &mut self,
        name: &str,
        representation: &Representation,
        reference: Option<&str>,
        path: &str,
    ) -> Result<()> {
        supported_checks(representation.checks(), path)?;
        let node = match reference {
            Some(reference) => Representation::reference(reference),
            None => representation.clone(),
        };
        self.schemas.push((name.to_string(), node));
        // A whole schema under `catchDecoding` is the parser's to apply; a default has no key.
        if let Some(Decoding::Default(_)) = representation.decoding() {
            return fail(path, NO_DEFAULT);
        }
        self.define_type(name, &unwrap_decoding(representation), path)
    }

    fn define_type(
        &mut self,
        name: &str,
        representation: &Representation,
        path: &str,
    ) -> Result<()> {
        match representation {
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } if !property_signatures.is_empty() || index_signatures.len() != 1 => {
                let tag = struct_tag(property_signatures);
                let tag = tag
                    .as_ref()
                    .map(|(key, value)| (key.as_str(), value.as_str()));
                let mut fields = Vec::new();
                let mut names = FieldNames::default();
                for property in property_signatures {
                    if tag.is_some_and(|(key, _)| key == property.name.as_json_key()) {
                        continue;
                    }
                    fields.push(self.field(name, property, &mut names, path)?);
                }
                if let Some(index) = index_signatures.first() {
                    if index_signatures.len() > 1 {
                        return fail(
                            path,
                            "an object with several index signatures has no Rust form",
                        );
                    }
                    fields.push(Field {
                        ident: names.allocate("rest"),
                        ty: self.record(name, index, path)?,
                        key: String::new(),
                        kind: FieldKind::Rest,
                    });
                }
                let body: String = fields
                    .iter()
                    .map(|field| format!("    pub {}: {},\n", field.ident, field.ty))
                    .collect();
                let decode = object_decode(tag, "Self", &fields);
                let encode = writer(&object_encode(tag, &fields, |_, field| {
                    format!("&self.{}", field.ident)
                }));
                self.items.push(format!(
                    "{DERIVES}\npub struct {name} {{\n{body}}}\n\n{}",
                    codec_impl(name, &decode, &encode)
                ));
            }
            Representation::Union { types, .. }
                if is_string_literal_union(types, self.references) =>
            {
                let values = string_literals(types, self.references);
                self.string_enum(name, &values);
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
                self.string_enum(name, &values);
            }
            Representation::Literal {
                literal: LiteralValue::String(text),
                ..
            } => self.string_enum(name, std::slice::from_ref(text)),
            Representation::Union { types, .. } if !types.is_empty() => {
                if !self.tagged_union(name, types, path)? {
                    self.untagged_union(name, types, path)?;
                }
            }
            other => {
                // Everything else is a newtype around the mapped type.
                let inner = self.map(other, name, true, path)?;
                let derives = self.derives(other);
                let decode = "        ::rsfx::schema::JsonCodec::from_json(json).map(Self)\n";
                let encode = "        ::rsfx::schema::JsonCodec::to_json(&self.0)\n";
                self.items.push(format!(
                    "{derives}\npub struct {name}(pub {inner});\n\n{}",
                    codec_impl(name, decode, encode)
                ));
            }
        }
        Ok(())
    }

    /// A string-like type can key a record in any module that imports it, which needs `Ord`, so
    /// every one derives it. Only these: each derive costs rustc time on every type it lands on.
    fn derives(&self, representation: &Representation) -> &'static str {
        match is_string_like(representation, self.references) {
            true => ORDERED_DERIVES,
            false => DERIVES,
        }
    }

    fn string_enum(&mut self, name: &str, values: &[String]) {
        let mut variants = String::new();
        let mut decode = String::new();
        let mut encode = String::new();
        let mut names = FieldNames::default();
        for value in values {
            let variant = names.allocate_variant(value);
            let _ = writeln!(variants, "    {variant},");
            let _ = writeln!(decode, "            {value:?} => Self::{variant},");
            let _ = writeln!(encode, "            Self::{variant} => {value:?},");
        }
        let decode = format!(
            "        Ok(match {CODEC}::string(&json)? {{\n{decode}            other => return Err({CODEC}::unknown_member(other)),\n        }})\n"
        );
        let encode = format!("        {CODEC}::Value::from(match self {{\n{encode}        }})\n");
        self.items.push(format!(
            "{ORDERED_DERIVES}\npub enum {name} {{\n{variants}}}\n\n{}",
            codec_impl(name, &decode, &encode)
        ));
    }

    /// A union decoded by trying its members in order.
    fn untagged_union(&mut self, name: &str, types: &[Representation], path: &str) -> Result<()> {
        let mut variants = String::new();
        let mut members = String::new();
        let mut encode = String::new();
        let mut variant_names = FieldNames::default();
        for (index, member) in types.iter().enumerate() {
            // A variant holds its member inline, so a recursive member needs a box.
            let ty = self.map(
                member,
                &format!("{name}Member{index}"),
                true,
                &format!("{path}.{index}"),
            )?;
            let unboxed = ty
                .strip_prefix("Box<")
                .and_then(|inner| inner.strip_suffix('>'))
                .unwrap_or(&ty);
            let variant =
                variant_names.allocate_variant(&variant_label(member, unboxed, self.references));
            let _ = writeln!(variants, "    {variant}({ty}),");
            let _ = writeln!(
                members,
                "            |json| ::rsfx::schema::JsonCodec::from_json(json).map(Self::{variant}),"
            );
            let _ = writeln!(
                encode,
                "            Self::{variant}(value) => ::rsfx::schema::JsonCodec::to_json(value),"
            );
        }
        let decode = format!("        {CODEC}::member(json, &[\n{members}        ])\n");
        let encode = format!("        match self {{\n{encode}        }}\n");
        let derives = self.derives(&Representation::union(types.to_vec()));
        self.items.push(format!(
            "{derives}\npub enum {name} {{\n{variants}}}\n\n{}",
            codec_impl(name, &decode, &encode)
        ));
        Ok(())
    }

    /// A union whose members are all objects with one string-literal key of distinct values
    /// becomes an internally tagged enum. Returns whether it did.
    fn tagged_union(&mut self, name: &str, types: &[Representation], path: &str) -> Result<bool> {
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
                _ => return Ok(false),
            }
        }
        let Some(first) = members.first() else {
            return Ok(false);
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
            return Ok(false);
        };
        let mut variants = String::new();
        let mut decode = String::new();
        let mut encode = String::new();
        let mut variant_names = FieldNames::default();
        let mut held: Vec<(String, String)> = Vec::new();
        for (index, (member, properties)) in types.iter().zip(members).enumerate() {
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
            // A named member keeps its own type, which checks its tag when it decodes.
            if let Representation::Reference { reference } = member {
                let ty = match rust_type(member, self.references) {
                    Some(rust) => self.rust_path(reference, rust),
                    None => self.reference(reference, &format!("{path}.{index}"))?,
                };
                let _ = writeln!(variants, "    {variant}({ty}),");
                let _ = writeln!(
                    decode,
                    "            {tag_value:?} => ::rsfx::schema::JsonCodec::from_json(json).map(Self::{variant}),"
                );
                let _ = writeln!(
                    encode,
                    "            Self::{variant}(value) => ::rsfx::schema::JsonCodec::to_json(value),"
                );
                held.push((variant, ty));
                continue;
            }
            let mut names = FieldNames::default();
            let mut fields = Vec::new();
            for property in properties
                .iter()
                .filter(|property| property.name.as_json_key() != key)
            {
                fields.push(self.field(
                    &format!("{name}{variant}"),
                    property,
                    &mut names,
                    &format!("{path}.{index}"),
                )?);
            }
            let body: String = fields
                .iter()
                .map(|field| format!("        {}: {},\n", field.ident, field.ty))
                .collect();
            let _ = write!(variants, "    {variant} {{\n{body}    }},\n");
            let build = match fields.is_empty() {
                true => format!("{CODEC}::Object::new(json).map(|_| Self::{variant} {{}})"),
                false => format!(
                    "{{ let mut object = {CODEC}::Object::new(json)?; {} }}",
                    build_fields(&format!("Self::{variant}"), &fields)
                ),
            };
            let _ = writeln!(decode, "            {tag_value:?} => {build},");
            // Bound by position: a field named `object` must not shadow the writer.
            let bindings: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(index, field)| format!("{}: field{index}", field.ident))
                .collect();
            let writes = object_encode(Some((&key, &tag_value)), &fields, |index, _| {
                format!("field{index}")
            });
            let _ = writeln!(
                encode,
                "            Self::{variant} {{ {} }} => {{\n                let mut object = {CODEC}::Writer::new();\n                {}\n                object.finish()\n            }}",
                bindings.join(", "),
                writes.join("\n                ")
            );
        }
        let decode = format!(
            "        match {CODEC}::tag(&json, {key:?})?.as_str() {{\n{decode}            other => Err({CODEC}::unknown_tag({key:?}, other)),\n        }}\n"
        );
        let encode = format!("        match self {{\n{encode}        }}\n");
        let mut froms = String::new();
        for (variant, ty) in &held {
            if held.iter().filter(|(_, other)| other == ty).count() == 1 {
                let _ = write!(
                    froms,
                    "\nimpl ::std::convert::From<{ty}> for {name} {{\n    fn from(value: {ty}) -> Self {{\n        Self::{variant}(value)\n    }}\n}}\n"
                );
            }
        }
        self.items.push(format!(
            "{DERIVES}\npub enum {name} {{\n{variants}}}\n\n{}{froms}",
            codec_impl(name, &decode, &encode)
        ));
        Ok(true)
    }

    fn field(
        &mut self,
        owner: &str,
        property: &PropertySignature,
        names: &mut FieldNames,
        path: &str,
    ) -> Result<Field> {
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
        let target = resolve(&property.ty, self.references);
        if property.is_optional
            && let Some(Decoding::Default(_)) = target.decoding()
        {
            // `withDecodingDefault` reads `T | undefined`, and `withDecodingDefaultKey` `T`. The
            // parser puts the default in, so the key is always there.
            let ty = unwrap_decoding(target);
            let inner = without_undefined(&ty, self.references).unwrap_or(ty);
            return Ok(Field {
                ident,
                ty: self.map(&inner, &hint, true, &path)?,
                key,
                kind: FieldKind::Required,
            });
        }
        let ty = unwrap_decoding(&property.ty);
        let undefined =
            without_undefined(&ty, self.references).map(|inner| unwrap_decoding(&inner));
        let (ty, kind) = match (property.is_optional, undefined) {
            (true, None) => {
                let mapped = self.map(&ty, &hint, true, &path)?;
                (format!("Option<{mapped}>"), FieldKind::OptionalKey)
            }
            (false, None) => (self.map(&ty, &hint, true, &path)?, FieldKind::Required),
            // `T | undefined`: JSON writes `undefined` as `null`, which is `None` unless `T`
            // takes `null` itself.
            (optional, Some(inner)) => {
                let mapped = self.map(&inner, &hint, true, &path)?;
                match (optional, self.reads_null_as_undefined(&property.ty, &path)?) {
                    (true, true) => (format!("Option<{mapped}>"), FieldKind::Optional),
                    (true, false) => (format!("Option<{mapped}>"), FieldKind::OptionalKey),
                    (false, true) => (format!("Option<{mapped}>"), FieldKind::Required),
                    (false, false) => (mapped, FieldKind::Required),
                }
            }
        };
        Ok(Field {
            ident,
            ty,
            key,
            kind,
        })
    }

    /// Whether Effect decodes a present `null` for `node` as `undefined`.
    fn reads_null_as_undefined(&self, node: &Representation, path: &str) -> Result<bool> {
        match Parser::reaching(node, self.references) {
            Ok(parser) => Ok(parser.reads_null_as_undefined()),
            Err(error) => fail(path, error.to_string()),
        }
    }

    fn record(
        &mut self,
        owner: &str,
        index: &crate::schema::IndexSignature,
        path: &str,
    ) -> Result<String> {
        let key = self.map(&index.parameter, &format!("{owner}Key"), false, path)?;
        if !is_string_like(&index.parameter, self.references) {
            return fail(
                path,
                "record keys must be strings in JSON; numeric or symbol keys have no Rust form yet",
            );
        }
        let value = self.map(&index.ty, &format!("{owner}Value"), false, path)?;
        Ok(format!("::std::collections::BTreeMap<{key}, {value}>"))
    }

    /// Maps a node to a Rust type. `boxed` says a recursive reference here needs indirection.
    /// Checks stay in the embedded schema, so they never need a type of their own.
    fn map(
        &mut self,
        representation: &Representation,
        hint: &str,
        boxed: bool,
        path: &str,
    ) -> Result<String> {
        if let Some(rust) = rust_type(representation, self.references) {
            return Ok(match representation {
                Representation::Reference { reference } => self.rust_path(reference, rust),
                _ => format!("::{rust}"),
            });
        }
        if let Some((rust, parameters)) = generic_rust_type(representation, self.references) {
            if let Representation::Reference { reference } = representation {
                return self.reference(reference, path);
            }
            let mut types = Vec::new();
            for (index, parameter) in parameters.into_iter().enumerate() {
                let Some(parameter) = parameter else {
                    return fail(
                        path,
                        format!(
                            "type parameter {index} of `{rust}` is not where its mark places it"
                        ),
                    );
                };
                let hint = format!(
                    "{hint}{}",
                    parameter_label(representation, self.references, index)
                );
                // The generic type's schema is its parameters' schemas, so a check written in
                // place needs a type of its own to keep it.
                let own = needs_own_schema(parameter, self.references)
                    && !matches!(parameter, Representation::Reference { .. })
                    && rust_type(parameter, self.references).is_none();
                types.push(match own {
                    true => {
                        let name = self.allocate(&hint);
                        self.define(&name, parameter, None, path)?;
                        name
                    }
                    false => self.map(parameter, &hint, false, path)?,
                });
            }
            return Ok(format!("::{rust}<{}>", types.join(", ")));
        }
        match representation.decoding() {
            None => {}
            Some(Decoding::Default(_)) => return fail(path, NO_DEFAULT),
            Some(_) => {
                return fail(
                    path,
                    "`catchDecoding` here has no Rust form: rsfx follows it on a struct field or on a whole exported schema. Fix: move it to the field, or export the schema it wraps",
                );
            }
        }
        let checks = representation.checks();
        supported_checks(checks, path)?;
        Ok(match representation {
            Representation::Reference { reference } => self.reference(reference, path)?,
            Representation::Suspend { thunk, .. } => {
                let inner = self.map(thunk, hint, boxed, path)?;
                match boxed {
                    true => format!("Box<{inner}>"),
                    false => inner,
                }
            }
            Representation::String {
                content: Some(content),
                ..
            } => {
                let schema = (content["mediaType"] == "application/json")
                    .then(|| {
                        serde_json::from_value::<Representation>(content["schema"].clone()).ok()
                    })
                    .flatten();
                let Some(schema) = schema else {
                    return fail(
                        path,
                        "strings with encoded content other than JSON have no Rust form yet",
                    );
                };
                format!(
                    "::rsfx::schema::JsonString<{}>",
                    self.map(&schema, hint, false, path)?
                )
            }
            Representation::String { .. } => {
                // Effect's UUID, `Schema.String.check(Schema.isUUID())`, versioned or not. Any other
                // check might care about the case `Uuid` loses, so it keeps the string.
                match !checks.is_empty() && checks.iter().all(is_uuid) {
                    true => "::rsfx::schema::Uuid".into(),
                    false => "String".into(),
                }
            }
            // The pattern is checked by the embedded schema.
            Representation::TemplateLiteral { .. } => "String".into(),
            Representation::Boolean(_) => "bool".into(),
            Representation::Number(_) => number_type(checks).into(),
            Representation::BigInt(_) => bigint_type(checks),
            Representation::Null(_) => "::rsfx::schema::Null".into(),
            Representation::Undefined(_) | Representation::Void(_) => "()".into(),
            Representation::Unknown(_) | Representation::Any(_) => "::rsfx::schema::Unknown".into(),
            Representation::Arrays { elements, rest, .. } => {
                match (elements.as_slice(), rest.as_slice()) {
                    ([], [item]) => {
                        format!(
                            "Vec<{}>",
                            self.map(item, &format!("{hint}Item"), false, path)?
                        )
                    }
                    ([first], [item]) if !first.is_optional && first.ty == *item => format!(
                        "::rsfx::schema::NonEmptyArray<{}>",
                        self.map(item, &format!("{hint}Item"), false, path)?
                    ),
                    (elements, [])
                        if !elements.is_empty()
                            && elements.len() <= 7
                            && elements.iter().all(|element| !element.is_optional) =>
                    {
                        let mut items = Vec::new();
                        for (index, element) in elements.iter().enumerate() {
                            items.push(self.map(
                                &element.ty,
                                &format!("{hint}{index}"),
                                boxed,
                                path,
                            )?);
                        }
                        let trailing = if items.len() == 1 { "," } else { "" };
                        format!("({}{trailing})", items.join(", "))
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
                self.record(hint, &index_signatures[0], path)?
            }
            Representation::Union { types, .. } => {
                let (nullable, inner) = split_null(representation, self.references);
                match (nullable, &inner) {
                    // `NullOr(Null)`: nothing is left but `null`.
                    (true, Representation::Union { types, .. }) if types.is_empty() => {
                        "::rsfx::schema::Null".into()
                    }
                    (true, _) => format!("Option<{}>", self.map(&inner, hint, true, path)?),
                    // A union of nothing takes nothing, as `Never` does.
                    (false, _) if types.is_empty() => "::rsfx::Never".into(),
                    (false, _) if types.len() == 1 => self.map(&types[0], hint, boxed, path)?,
                    (false, _) => self.anonymous(representation, hint, path)?,
                }
            }
            Representation::Declaration {
                representation: declaration,
                type_parameters,
                ..
            } => {
                // `TaggedOption` and `Redacted` hold their value inline, so they box as their
                // place does.
                let parameter = |generator: &mut Self, index: usize| -> Result<String> {
                    match type_parameters.get(index) {
                        Some(parameter) => {
                            generator.map(parameter, &format!("{hint}Value"), boxed, path)
                        }
                        None => fail(path, format!("`{}` needs a type parameter", declaration.id)),
                    }
                };
                match declaration.id.as_str() {
                    "effect/schema/Option" => {
                        format!("::rsfx::schema::TaggedOption<{}>", parameter(self, 0)?)
                    }
                    "effect/schema/Redacted" => {
                        format!("::rsfx::Redacted<{}>", parameter(self, 0)?)
                    }
                    "effect/schema/Uint8Array" => "::rsfx::schema::Uint8Array".into(),
                    "effect/schema/DateTimeUtc" => "::rsfx::schema::DateTimeUtc".into(),
                    "effect/schema/Json" | "effect/schema/MutableJson" => {
                        "::rsfx::schema::Json".into()
                    }
                    other => {
                        return fail(
                            path,
                            format!("the declaration `{other}` has no Rust type yet"),
                        );
                    }
                }
            }
            Representation::Never(_) => "::rsfx::Never".into(),
            Representation::Symbol(_) | Representation::UniqueSymbol { .. } => {
                return fail(path, "symbols have no JSON form");
            }
            // Effect's JSON codec takes any array or object here and passes it through
            // (`objectKeywordToJson`); the schema check keeps out everything else.
            Representation::ObjectKeyword(_) => "::rsfx::schema::Json".into(),
            Representation::Literal {
                literal: LiteralValue::String(_),
                ..
            }
            | Representation::Enum { .. }
            | Representation::Objects { .. } => self.anonymous(representation, hint, path)?,
            Representation::Literal {
                literal: LiteralValue::Boolean(value),
                ..
            } => format!("::rsfx::schema::BoolLiteral<{value}>"),
            Representation::Literal {
                literal: LiteralValue::Number(value),
                ..
            } if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 => {
                format!("::rsfx::schema::IntLiteral<{}>", *value as i64)
            }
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
    ) -> Result<String> {
        let name = self.allocate(hint);
        self.define(&name, representation, None, path)?;
        Ok(name)
    }
}

const RESERVED_TYPES: &[&str] = &[
    "Option", "Some", "None", "Result", "Ok", "Err", "Vec", "Box", "String", "Self", "SCHEMAS",
];

fn is_uuid(check: &Check) -> bool {
    matches!(check, Check::Filter { representation: Some(check), .. } if check.id == "effect/schema/isUUID")
}

/// `Schema.Int` is `i64`; the opt-in small sizes are `Int` with exactly their range.
fn number_type(checks: &[Check]) -> &'static str {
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
    let small = match ids.as_slice() {
        ["effect/schema/isInt", "effect/schema/isBetween", ..] => match range(1) {
            Some((0.0, 255.0)) => Some("u8"),
            Some((0.0, 65535.0)) => Some("u16"),
            Some((0.0, 4_294_967_295.0)) => Some("u32"),
            Some((-128.0, 127.0)) => Some("i8"),
            Some((-32768.0, 32767.0)) => Some("i16"),
            Some((-2_147_483_648.0, 2_147_483_647.0)) => Some("i32"),
            _ => None,
        },
        _ => None,
    };
    small.unwrap_or(match ids.as_slice() {
        [
            "effect/schema/isInt",
            "effect/schema/isGreaterThanOrEqualTo",
            ..,
        ] if payload(1)["minimum"].as_f64() == Some(0.0) => "u64",
        ["effect/schema/isInt", ..] => "i64",
        _ => "f64",
    })
}

fn bigint_type(checks: &[Check]) -> String {
    if let [
        Check::Filter {
            representation: Some(representation),
            ..
        },
        ..,
    ] = checks
        && representation.id == "effect/schema/isBetweenBigInt"
        && representation.payload.get("exclusiveMinimum").is_none()
        && representation.payload.get("exclusiveMaximum").is_none()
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
            return format!("::rsfx::schema::StringInt<{ty}>");
        }
    }
    "::rsfx::schema::BigInt".into()
}

/// Fails on checks the runtime parser cannot enforce, naming the schema.
fn supported_checks(checks: &[Check], path: &str) -> Result<()> {
    for check in checks {
        match check {
            Check::FilterGroup { checks, .. } => supported_checks(checks, path)?,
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
            }
        }
    }
    Ok(())
}

/// The reference names a node mentions.
fn references_in(node: &Representation) -> Vec<String> {
    let mut found = Vec::new();
    node.clone()
        .for_each_reference(&mut |reference| found.push(reference.clone()));
    found
}

/// The longest run of `#` right after a `"`, so a raw string can hold `text`.
fn longest_hash_run(text: &str) -> usize {
    text.split('"')
        .skip(1)
        .map(|after| after.chars().take_while(|c| *c == '#').count())
        .max()
        .unwrap_or(0)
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

/// The schema under a node's fallback or default, without them.
fn unwrap_decoding(node: &Representation) -> Representation {
    node.held().without_decoding()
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
        // Only `undefined`: that is the value.
        0 => types[0].clone(),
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
        Representation::Union { types, .. } => {
            !types.is_empty()
                && types
                    .iter()
                    .all(|member| is_string_like(member, references))
        }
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
            Some((property.name.as_json_key().into_owned(), value.clone()))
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

/// Splits `displayName`, `HTTPServer`, `user-id` and `TODO_MAX` into words.
pub fn words(text: &str) -> Vec<String> {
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
    words(text).iter().map(|word| capitalize(word)).collect()
}

/// `word` with its first letter in uppercase.
pub fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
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
    fn dates_and_uuids_are_chrono_and_uuid() {
        let uuid = serde_json::json!({ "_tag": "Filter", "aborted": false,
            "representation": { "id": "effect/schema/isUUID", "payload": { "version": 4 } } });
        let upper = serde_json::json!({ "_tag": "Filter", "aborted": false,
            "representation": { "id": "effect/schema/isPattern", "payload": { "source": "^[A-F0-9-]+$", "flags": "" } } });
        let document = document(serde_json::json!({
            "representations": [{ "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [
                { "name": { "type": "string", "value": "id" }, "isOptional": false, "isMutable": false,
                  "type": { "_tag": "String", "checks": [uuid] } },
                { "name": { "type": "string", "value": "upper" }, "isOptional": false, "isMutable": false,
                  "type": { "_tag": "String", "checks": [uuid, upper] } },
                { "name": { "type": "string", "value": "at" }, "isOptional": false, "isMutable": false,
                  "type": { "_tag": "Declaration", "representation": { "id": "effect/schema/DateTimeUtc", "payload": null }, "typeParameters": [], "checks": [] } }
            ]}],
            "references": {}
        }));
        let code = generate(&document, &["Event".into()]).unwrap();
        assert!(code.contains("pub id: ::rsfx::schema::Uuid,"), "{code}");
        assert!(code.contains("pub upper: String,"), "{code}");
        assert!(
            code.contains("pub at: ::rsfx::schema::DateTimeUtc,"),
            "{code}"
        );
    }

    #[test]
    fn a_null_or_root_is_an_option_unless_it_is_one_of() {
        let union = |options: Value| {
            document(serde_json::json!({
                "representations": [{ "_tag": "Union", "checks": [], "options": options, "types": [
                    { "_tag": "String", "checks": [] },
                    { "_tag": "Literal", "checks": [], "literal": { "type": "string", "value": "a" } },
                    { "_tag": "Null", "checks": [] }
                ] }],
                "references": {}
            }))
        };
        let types = |document| generate_types(&document, &["Found".into()], &HashMap::new(), &[]);
        let plain = types(union(Value::Null)).unwrap_or_else(|_| panic!());
        assert!(plain.types[0].starts_with("Option<"), "{}", plain.types[0]);
        let one_of =
            types(union(serde_json::json!({ "mode": "oneOf" }))).unwrap_or_else(|_| panic!());
        assert_eq!(one_of.types[0], "Found");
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
    fn catch_decoding_off_a_field_or_schema_fails_loudly() {
        let document = document(serde_json::json!({
            "representations": [{ "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [
                { "name": { "type": "string", "value": "tags" }, "isOptional": false, "isMutable": false,
                  "type": { "_tag": "Arrays", "checks": [], "elements": [], "rest": [
                      { "_tag": "String", "checks": [], "annotations": { "rsfx/catchDecoding": { "value": "" } } }
                  ] } }
            ]}],
            "references": {}
        }));
        let errors = generate(&document, &["Thread".into()]).unwrap_err();
        assert_eq!(errors[0].path, "Thread.tags");
        assert!(
            errors[0]
                .message
                .contains("`catchDecoding` here has no Rust form")
        );
    }

    #[test]
    fn a_decoding_default_off_a_field_fails_loudly() {
        let document = document(serde_json::json!({
            "representations": [{ "_tag": "String", "checks": [], "annotations": { "rsfx/decodingDefault": "" } }],
            "references": {}
        }));
        let errors = generate(&document, &["Name".into()]).unwrap_err();
        assert!(
            errors[0]
                .message
                .contains("a decoding default here has no Rust form")
        );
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
        let Types { module, types, .. } =
            generate_types(&document, &names, &external, &[]).unwrap();
        assert_eq!(types, ["Vec<crate::todos::Todo>", "CountSuccess", "Ping"]);
        assert!(module.contains("pub struct CountSuccess(pub f64);"));
        assert!(module.contains("impl ::rsfx::schema::JsonCodec for CountSuccess"));
        assert!(!module.contains("ListSuccess"));
    }

    /// A keyed change, `Snapshot`, `Upsert` or `Remove`, marked as the generic `changes::Change`.
    fn change_of(row: Value, id: Value, places: Value) -> Value {
        let member = |tag: &str, key: &str, ty: Value| {
            serde_json::json!({ "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [
                { "name": { "type": "string", "value": "_tag" }, "isOptional": false, "isMutable": false,
                  "type": { "_tag": "Literal", "literal": { "type": "string", "value": tag } } },
                { "name": { "type": "string", "value": key }, "isOptional": false, "isMutable": false, "type": ty }
            ] })
        };
        let rows = serde_json::json!({ "_tag": "Arrays", "checks": [], "elements": [], "rest": [row.clone()] });
        serde_json::json!({ "_tag": "Union", "checks": [],
            "annotations": { "rsfx/rust": "changes::Change", "rsfx/rustParameters": places },
            "types": [member("Snapshot", "rows", rows), member("Upsert", "row", row), member("Remove", "id", id)] })
    }

    /// A generic mark names the Rust type with its parameters, which generate as usual.
    #[test]
    fn a_node_marked_with_a_generic_rust_type_is_that_type_of_its_parameters() {
        let todo = serde_json::json!({ "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [
            { "name": { "type": "string", "value": "title" }, "isOptional": false, "isMutable": false,
              "type": { "_tag": "String", "checks": [] } }
        ] });
        let places = serde_json::json!([[1, "row"], [2, "id"]]);
        let document = document(serde_json::json!({
            "representations": [
                { "_tag": "Reference", "$ref": "TodoChange" },
                change_of(serde_json::json!({ "_tag": "Reference", "$ref": "Todo" }),
                           serde_json::json!({ "_tag": "String", "checks": [] }), places),
            ],
            "references": {
                "Todo": todo,
                "TodoChange": change_of(serde_json::json!({ "_tag": "Reference", "$ref": "Todo" }),
                                         serde_json::json!({ "_tag": "String", "checks": [] }),
                                         serde_json::json!([[1, "row"], [2, "id"]])),
            }
        }));
        let names = ["WatchSuccess".into(), "Inline".into()];
        let Types { module, types, .. } =
            generate_types(&document, &names, &HashMap::new(), &[]).unwrap();
        assert_eq!(types, ["::changes::Change<Todo, String>"; 2]);
        assert!(module.contains("pub struct Todo {"), "{module}");
        assert!(!module.contains("enum"), "{module}");

        let module = generate(&document, &names).unwrap();
        assert!(
            module.contains("pub type WatchSuccess = ::changes::Change<Todo, String>;"),
            "{module}"
        );
        assert!(
            module.contains("pub type Inline = ::changes::Change<Todo, String>;"),
            "{module}"
        );
    }

    #[test]
    fn a_generic_mark_whose_place_holds_nothing_fails() {
        let change = change_of(
            serde_json::json!({ "_tag": "String", "checks": [] }),
            serde_json::json!({ "_tag": "String", "checks": [] }),
            serde_json::json!([[1, "row"], [2, "key"]]),
        );
        let document =
            document(serde_json::json!({ "representations": [change], "references": {} }));
        let errors = generate(&document, &["Change".into()]).unwrap_err();
        assert!(
            errors[0]
                .message
                .contains("type parameter 1 of `changes::Change`"),
            "{errors:?}"
        );
    }

    /// A generic type's schema is its parameters' schemas, so a parameter's check needs a type to hold it.
    #[test]
    fn a_checked_parameter_of_a_generic_rust_type_keeps_its_check() {
        let id = serde_json::json!({ "_tag": "String", "checks": [{ "_tag": "Filter", "aborted": false,
            "representation": { "id": "effect/schema/isMinLength", "payload": { "minLength": 3 } } }] });
        let row = serde_json::json!({ "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [] });
        let change = change_of(row, id, serde_json::json!([[1, "row"], [2, "id"]]));
        let document =
            document(serde_json::json!({ "representations": [change], "references": {} }));
        let module = generate(&document, &["TodoChange".into()]).unwrap();
        assert!(
            module
                .contains("pub type TodoChange = ::changes::Change<TodoChangeRow, TodoChangeId>;"),
            "{module}"
        );
        assert!(
            module.contains("pub struct TodoChangeId(pub String);"),
            "{module}"
        );
    }

    #[test]
    fn a_generic_rust_type_that_holds_itself_fails() {
        let row = |node: Value| {
            serde_json::json!({ "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [
                { "name": { "type": "string", "value": "next" }, "isOptional": false, "isMutable": false,
                  "type": { "_tag": "Suspend", "checks": [], "thunk": node } }
            ] })
        };
        let places = serde_json::json!([[1, "row"], [2, "id"]]);
        let string = serde_json::json!({ "_tag": "String", "checks": [] });
        let reference = |name: &str| serde_json::json!({ "_tag": "Reference", "$ref": name });
        let inline = serde_json::json!({
            "Node": change_of(row(reference("Node")), string.clone(), places.clone())
        });
        let named = serde_json::json!({
            "Node": change_of(reference("Row"), string, places),
            "Row": row(reference("Node")),
        });
        for references in [inline, named] {
            let document = document(serde_json::json!({
                "representations": [reference("Node")],
                "references": references,
            }));
            let errors = generate(&document, &["Watch".into()]).unwrap_err();
            assert!(
                errors[0]
                    .message
                    .contains("`Node` holds itself through `changes::Change`"),
                "{errors:?}"
            );
        }
    }

    /// A checked string marked with a Rust type is that type too, not a newtype around it.
    #[test]
    fn a_node_marked_with_a_rust_type_is_that_type() {
        let document = document(serde_json::json!({
            "representations": [
                { "_tag": "Reference", "$ref": "UserStatus" },
                { "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [
                    { "name": { "type": "string", "value": "user" }, "isOptional": false, "isMutable": false,
                      "type": { "_tag": "String", "annotations": { "rsfx/rust": "presence::ids::UserId" },
                                "checks": [{ "_tag": "Filter", "aborted": false,
                                             "representation": { "id": "effect/schema/isMinLength", "payload": { "minLength": 8 } } }] } }
                ] }
            ],
            "references": {
                "UserStatus": { "_tag": "Objects", "checks": [], "indexSignatures": [], "propertySignatures": [],
                                "annotations": { "rsfx/rust": "presence::UserStatus" } }
            }
        }));
        let names = ["StatusSuccess".into(), "Lookup".into()];
        let Types { module, types, .. } =
            generate_types(&document, &names, &HashMap::new(), &[]).unwrap();
        assert_eq!(types, ["::presence::UserStatus", "Lookup"]);
        assert!(module.contains("pub user: ::presence::ids::UserId,"));
        assert!(!module.contains("struct UserStatus"));
    }

    #[test]
    fn a_tagged_union_holds_its_rust_typed_members_as_themselves() {
        let member = |tag: &str, rust: &str| {
            serde_json::json!({ "_tag": "Objects", "checks": [], "indexSignatures": [],
                "annotations": { "rsfx/rust": rust },
                "propertySignatures": [{ "name": { "type": "string", "value": "type" },
                    "isOptional": false, "isMutable": false,
                    "type": { "_tag": "Literal", "literal": { "type": "string", "value": tag } } }] })
        };
        let document = document(serde_json::json!({
            "representations": [{ "_tag": "Union", "checks": [], "types": [
                { "_tag": "Reference", "$ref": "Card" },
                { "_tag": "Reference", "$ref": "Badge" },
            ] }],
            "references": {
                "Card": member("card", "presence::Card"),
                "Badge": member("badge", "presence::Badge"),
            }
        }));
        let names = ["Shown".into()];
        let Types { module, .. } = generate_types(&document, &names, &HashMap::new(), &[]).unwrap();
        assert!(module.contains("Card(::presence::Card),"), "{module}");
        assert!(module.contains("impl ::std::convert::From<::presence::Badge> for Shown"));
        assert!(!module.contains("struct Card"));
    }

    /// Effect drops a record's keys that its key schema rejects. Only a generated type's parser
    /// does; serde's map would fail on them.
    #[test]
    fn an_unnamed_record_is_a_plain_map_only_when_any_string_is_a_key() {
        let record = |key: Value| {
            serde_json::json!({ "_tag": "Objects", "checks": [], "propertySignatures": [],
                "indexSignatures": [{ "parameter": key, "type": { "_tag": "Reference", "$ref": "Todo" } }] })
        };
        let document = document(serde_json::json!({
            "representations": [
                record(serde_json::json!({ "_tag": "String", "checks": [] })),
                record(serde_json::json!({ "_tag": "Reference", "$ref": "TodoId" })),
                record(serde_json::json!({ "_tag": "Literal", "literal": { "type": "string", "value": "a" } })),
            ],
            "references": { "TodoId": { "_tag": "String", "checks": [{ "_tag": "Filter", "aborted": false,
                "representation": { "id": "effect/schema/isMinLength", "payload": { "minLength": 1 } } }] } }
        }));
        let external = HashMap::from([
            ("Todo".to_string(), "crate::todos::Todo".to_string()),
            ("TodoId".to_string(), "crate::todos::TodoId".to_string()),
        ]);
        let names = [
            "AllSuccess".into(),
            "ByIdSuccess".into(),
            "LetteredSuccess".into(),
        ];
        let types = generate_types(&document, &names, &external, &[])
            .unwrap()
            .types;
        assert!(
            types[0].contains("BTreeMap<String, crate::todos::Todo>"),
            "{}",
            types[0]
        );
        assert_eq!(types[1..], ["ByIdSuccess", "LetteredSuccess"]);
    }

    /// Effect decodes a declaration's type parameters in encoded form first, so a named type's
    /// `catchDecoding` never runs there; that type's own schema would run it.
    #[test]
    fn a_declaration_over_a_named_catch_gets_its_own_schema() {
        let option = |parameter: Value| {
            serde_json::json!({ "_tag": "Declaration", "checks": [], "typeParameters": [parameter],
                "representation": { "id": "effect/schema/Option", "payload": null } })
        };
        let caught = |x: Value| {
            serde_json::json!({ "_tag": "Objects", "checks": [], "indexSignatures": [],
                "propertySignatures": [{ "name": { "type": "string", "value": "x" },
                    "isOptional": false, "isMutable": false, "type": x }] })
        };
        let document = document(serde_json::json!({
            "representations": [
                option(serde_json::json!({ "_tag": "Reference", "$ref": "Caught" })),
                option(serde_json::json!({ "_tag": "Reference", "$ref": "Todo" })),
            ],
            "references": {
                "Caught": caught(serde_json::json!({ "_tag": "Union", "checks": [],
                    "annotations": { "rsfx/catchDecoding": { "value": "f" } },
                    "types": [{ "_tag": "String", "checks": [] }] })),
                "Todo": caught(serde_json::json!({ "_tag": "String", "checks": [] })),
            }
        }));
        let external = HashMap::from([
            ("Caught".to_string(), "crate::todos::Caught".to_string()),
            ("Todo".to_string(), "crate::todos::Todo".to_string()),
        ]);
        let names = ["GetSuccess".into(), "FindSuccess".into()];
        let types = generate_types(&document, &names, &external, &[])
            .unwrap()
            .types;
        assert_eq!(
            types,
            [
                "GetSuccess",
                "::rsfx::schema::TaggedOption<crate::todos::Todo>"
            ]
        );
    }

    #[test]
    fn a_union_of_nothing_is_never_and_null_or_null_is_null() {
        let field = |ty: Value| {
            serde_json::json!({ "_tag": "Objects", "checks": [], "indexSignatures": [],
                "propertySignatures": [{ "name": { "type": "string", "value": "a" },
                    "isOptional": false, "isMutable": false, "type": ty }] })
        };
        let null_type = serde_json::json!({ "_tag": "Null", "checks": [] });
        let document = document(serde_json::json!({
            "representations": [
                field(serde_json::json!({ "_tag": "Union", "checks": [], "types": [null_type, null_type] })),
                field(serde_json::json!({ "_tag": "Union", "checks": [], "types": [] })),
                { "_tag": "Union", "checks": [], "types": [] },
            ],
            "references": {}
        }));
        let module = generate(&document, &["A".into(), "B".into(), "C".into()]).unwrap();
        assert!(module.contains("pub a: ::rsfx::schema::Null,"), "{module}");
        assert!(module.contains("pub a: ::rsfx::Never,"), "{module}");
        assert!(
            module.contains("pub struct C(pub ::rsfx::Never);"),
            "{module}"
        );
    }

    /// The probe compiles the patterns the field reaches, and nothing it does not reach.
    #[test]
    fn a_field_that_catches_null_with_a_pattern_is_required() {
        let pattern = serde_json::json!({ "_tag": "Filter", "aborted": false,
            "representation": { "id": "effect/schema/isPattern", "payload": { "source": "^a", "flags": "" } } });
        let document = document(serde_json::json!({
            "representations": [{ "_tag": "Objects", "checks": [], "indexSignatures": [],
                "propertySignatures": [{ "name": { "type": "string", "value": "a" },
                    "isOptional": false, "isMutable": false,
                    "type": { "_tag": "Union", "checks": [], "types": [
                        { "_tag": "Union", "checks": [], "annotations": { "rsfx/catchDecoding": { "value": "a" } },
                          "types": [{ "_tag": "String", "checks": [pattern] }] },
                        { "_tag": "Undefined", "checks": [] }
                    ] } }] }],
            "references": { "Unrelated": { "_tag": "String", "checks": [{ "_tag": "Filter", "aborted": false,
                "representation": { "id": "effect/schema/isNotEnforced", "payload": null } }] } }
        }));
        let module = generate(&document, &["Root".into()]).unwrap();
        assert!(module.contains("pub a: String,"), "{module}");
    }

    #[test]
    fn only_a_closed_bigint_range_is_a_rust_integer() {
        let between = |extra: Value| {
            let mut payload =
                serde_json::json!({ "minimum": "0", "maximum": u64::MAX.to_string() });
            payload
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let check = serde_json::json!({ "_tag": "Filter", "aborted": false,
                "representation": { "id": "effect/schema/isBetweenBigInt", "payload": payload } });
            bigint_type(&[serde_json::from_value(check).unwrap()])
        };
        assert_eq!(
            between(serde_json::json!({})),
            "::rsfx::schema::StringInt<u64>"
        );
        for exclusive in ["exclusiveMinimum", "exclusiveMaximum"] {
            assert_eq!(
                between(serde_json::json!({ exclusive: true })),
                "::rsfx::schema::BigInt"
            );
        }
    }
}
