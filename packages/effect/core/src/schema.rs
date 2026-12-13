//! `effect/Schema` for Rust: a type describes itself as an Effect `SchemaRepresentation`, serde
//! moves it over the wire, and [`decode`]/[`encode`] hold it to the same rules Effect does.
//!
//! ```
//! # extern crate rsfx_core as rsfx;
//! use rsfx::schema::{self, Schema};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Schema, Serialize, Deserialize)]
//! struct User {
//!     #[schema(check(is_min_length(1)))]
//!     name: String,
//!     #[serde(default, skip_serializing_if = "Option::is_none")]
//!     nickname: Option<String>,
//! }
//!
//! let user: User = schema::decode(serde_json::json!({ "name": "Ada" })).unwrap();
//! assert!(schema::decode::<User>(serde_json::json!({ "name": "" })).is_err());
//! ```

mod ast;
pub mod check;
pub mod codec;
mod date_time;
mod js_regex;
pub mod parser;
pub mod representation;
mod types;
pub(crate) use types::base64_encode;

use std::any::TypeId;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use codec::{Embedded, JsonCodec, generated};
pub use date_time::DateTimeUtc;
pub use parser::{Input, Parser, SchemaError, SchemaIssue};
pub use representation::{
    Annotations, Check, Decoding, Document, IndexSignature, LiteralValue, MultiDocument,
    PropertySignature, References, Representation,
};
#[cfg(feature = "derive")]
pub use rsfx_macros::Schema;
pub use types::{
    BigInt, BoolLiteral, IntLiteral, Json, JsonString, NonEmptyArray, Null, StringInt,
    TaggedOption, Uint8Array, double_option, number,
};
pub use uuid::Uuid;

/// `Schema.Unknown`: any JSON value.
pub type Unknown = Value;

/// A Rust type that describes its JSON form as an Effect schema.
///
/// Derive it with `#[derive(Schema)]` next to serde's derives; the derive reads serde's attributes so
/// the description matches what serde writes. Named types register once in the
/// [`DocumentBuilder`] and are referred to by `$ref`, like Effect's identified schemas.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no Effect schema",
    note = "derive it with `#[derive(rsfx::schema::Schema)]`, or describe the field with `#[schema(as = OtherType)]`"
)]
pub trait Schema {
    fn representation(builder: &mut DocumentBuilder) -> Representation;

    /// [`decode`] for this type: the schema, then serde. Generated types decode with their own
    /// codec, which their serde impls also run.
    #[doc(hidden)]
    fn decode_value(value: Value) -> Result<Self, SchemaError>
    where
        Self: Sized + DeserializeOwned + 'static,
    {
        match serde_json::from_value(accepted(TypeId::of::<Self>(), document::<Self>, value)?) {
            Ok(decoded) => Ok(decoded),
            Err(error) => Err(serde_error(error)),
        }
    }

    /// [`encode`] for this type: serde, then the schema.
    #[doc(hidden)]
    fn encode_value(&self) -> Result<Value, SchemaError>
    where
        Self: Sized + Serialize + 'static,
    {
        match serde_json::to_value(self) {
            Ok(json) => validated(TypeId::of::<Self>(), document::<Self>, json),
            Err(error) => Err(serde_error(error)),
        }
    }
}

/// Collects named representations while types describe themselves.
#[derive(Debug, Default)]
pub struct DocumentBuilder {
    references: BTreeMap<String, Representation>,
    taken: HashSet<String>,
    names: HashMap<Owner, String>,
    in_progress: Vec<String>,
}

/// What a reference stands for: a Rust type, or a reference of an [`Embedded`] document.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Owner {
    Type(&'static str),
    Embedded(usize, String),
}

impl DocumentBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `T` under `name` and returns a reference to it. Recursive uses return a suspended
    /// reference, which is how Effect marks recursion. Two different types asking for the same name
    /// get `name_1`, `name_2`, ... like Effect's reference allocation.
    pub fn named<T: ?Sized>(
        &mut self,
        name: &str,
        build: impl FnOnce(&mut Self) -> Representation,
    ) -> Representation {
        let owner = Owner::Type(std::any::type_name::<T>());
        if let Some(existing) = self.names.get(&owner).cloned() {
            let reference = Representation::reference(existing.clone());
            return match self.in_progress.contains(&existing) {
                true => Representation::Suspend {
                    annotations: None,
                    checks: Vec::new(),
                    thunk: Box::new(reference),
                },
                false => reference,
            };
        }
        let key = self.allocate(name);
        self.names.insert(owner, key.clone());
        self.in_progress.push(key.clone());
        let representation = match build(self) {
            // A newtype around a named type is that type's node under its own name, as Effect's
            // `Inner.annotate({ identifier })` is, since a reference holds no annotations.
            Representation::Reference { reference } if self.references.contains_key(&reference) => {
                let mut node = self.references[&reference].clone();
                if let Some(Some(annotations)) = node.annotations_mut() {
                    annotations.remove(representation::RUST_TYPE);
                }
                node
            }
            node => node,
        }
        .annotate("identifier", name);
        self.in_progress.retain(|pending| *pending != key);
        self.references.insert(key.clone(), representation);
        Representation::reference(key)
    }

    /// Marks `representation`, which describes `T`, with [`representation::RUST_TYPE`]. Only a
    /// named type is marked: a built-in such as `bool` or a generic type has no crate's path.
    pub fn mark_rust_type<T: ?Sized>(&mut self, representation: &mut Representation) {
        let path = std::any::type_name::<T>();
        if path.contains('<') {
            return;
        }
        let Representation::Reference { reference } = representation else {
            return;
        };
        let node = self.references.get_mut(reference.as_str());
        if let Some(annotations) = node.and_then(Representation::annotations_mut) {
            annotations
                .get_or_insert_with(Default::default)
                .insert(representation::RUST_TYPE.into(), path.into());
        }
    }

    fn allocate(&mut self, name: &str) -> String {
        let mut key = name.to_string();
        let mut suffix = 0;
        while self.taken.contains(&key) {
            suffix += 1;
            key = format!("{name}_{suffix}");
        }
        self.taken.insert(key.clone());
        key
    }

    /// Adds `node` of an embedded document (`origin` names it) and the references it reaches,
    /// renaming any that collide with a reference already here.
    pub(crate) fn import(
        &mut self,
        origin: usize,
        references: &References,
        node: &Representation,
    ) -> Representation {
        let mut node = node.clone();
        node.for_each_reference(&mut |reference| {
            *reference = self.import_reference(origin, references, reference);
        });
        node
    }

    fn import_reference(&mut self, origin: usize, references: &References, key: &str) -> String {
        let owner = Owner::Embedded(origin, key.to_string());
        if let Some(existing) = self.names.get(&owner) {
            return existing.clone();
        }
        let name = self.allocate(key);
        self.names.insert(owner, name.clone());
        let target = references
            .get(key)
            .unwrap_or_else(|| panic!("generated schemas lack the reference `{key}`"));
        let imported = self.import(origin, references, target);
        self.references.insert(name.clone(), imported);
        name
    }

    /// Follows references and suspensions to the node they name.
    pub fn resolve<'a>(&'a self, mut representation: &'a Representation) -> &'a Representation {
        loop {
            match representation {
                Representation::Reference { reference } => match self.references.get(reference) {
                    Some(target) => representation = target,
                    None => return representation,
                },
                Representation::Suspend { thunk, .. } => representation = thunk,
                other => return other,
            }
        }
    }

    /// The properties of an object representation, for `#[serde(flatten)]` and internally tagged
    /// newtype variants. Panics on anything that is not an object, as serde would fail at runtime.
    pub fn object_fields(
        &self,
        representation: &Representation,
        context: &str,
    ) -> (Vec<PropertySignature>, Vec<IndexSignature>) {
        match self.resolve(representation) {
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => (property_signatures.clone(), index_signatures.clone()),
            other => panic!("{context}: expected a struct or map, found {other:?}"),
        }
    }

    pub fn into_references(self) -> BTreeMap<String, Representation> {
        self.references
    }
}

/// `Option<T>`'s inner type, for optional struct fields (`T | undefined` with the key omitted).
pub trait OptionalField {
    fn inner_representation(builder: &mut DocumentBuilder) -> Representation;
}

impl<T: Schema> OptionalField for Option<T> {
    fn inner_representation(builder: &mut DocumentBuilder) -> Representation {
        T::representation(builder)
    }
}

/// The document of one type.
pub fn document<T: Schema + ?Sized>() -> Document {
    document_of(T::representation)
}

fn document_of(describe: fn(&mut DocumentBuilder) -> Representation) -> Document {
    let mut builder = DocumentBuilder::new();
    let representation = describe(&mut builder);
    Document {
        representation,
        references: builder.into_references(),
    }
}

/// Named schemas exported together, sharing one reference table: a `MultiDocument` plus the name
/// of each representation: what a Rust-home contract sends to TypeScript.
#[derive(Debug, Default)]
pub struct Export {
    builder: DocumentBuilder,
    names: Vec<String>,
    representations: Vec<Representation>,
    /// Each type's path where it is defined, as `type_name` gives it, and the public one.
    public_paths: HashMap<&'static str, String>,
}

impl Export {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `T` under the name the other language should use for it.
    pub fn schema<T: Schema + ?Sized>(mut self, name: &str) -> Self {
        let mut representation = T::representation(&mut self.builder);
        self.builder.mark_rust_type::<T>(&mut representation);
        self.names.push(name.to_string());
        self.representations.push(representation);
        self
    }

    /// [`Export::schema`] for a type that code names at `path` in its crate, such as `Plan` for a
    /// type defined in a private module and re-exported from the root. Its mark, wherever it is
    /// held, is that path, not the one `type_name` gives.
    pub fn schema_at<T: Schema + ?Sized>(mut self, name: &str, path: &str) -> Self {
        let defined = std::any::type_name::<T>();
        let krate = defined.split("::").next().unwrap_or(defined);
        let public = format!("{krate}::{path}");
        if defined != public {
            let shortest = self
                .public_paths
                .entry(defined)
                .or_insert_with(|| public.clone());
            if public.len() < shortest.len() {
                *shortest = public;
            }
        }
        self.schema::<T>(name)
    }

    /// `{ names, representations, references }`: an Effect `MultiDocument` with root names.
    pub fn to_json(&self) -> Value {
        let mut references = self.builder.references.clone();
        for node in references.values_mut() {
            let mark = node
                .annotations_mut()
                .and_then(Option::as_mut)
                .and_then(|annotations| annotations.get_mut(representation::RUST_TYPE));
            if let Some(mark) = mark
                && let Some(public) = mark.as_str().and_then(|path| self.public_paths.get(path))
            {
                *mark = public.as_str().into();
            }
        }
        serde_json::json!({
            "names": self.names,
            "representations": self.representations,
            "references": references,
        })
    }

    /// Prints the export to stdout, for TypeScript to read.
    pub fn print(&self) {
        println!("{}", self.to_json());
    }
}

type Parsers = Mutex<HashMap<(TypeId, Input), Arc<Parser>>>;

fn parsers() -> &'static Parsers {
    static PARSERS: OnceLock<Parsers> = OnceLock::new();
    PARSERS.get_or_init(Default::default)
}

// The generic functions below are instantiated for every type an app decodes or encodes, so each
// is one call into a non-generic function compiled once here.

/// The compiled parser of `T`, built once per type.
pub fn parser<T: Schema + ?Sized + 'static>() -> Result<Arc<Parser>, SchemaError> {
    cached_parser(TypeId::of::<T>(), document::<T>)
}

fn cached_parser(id: TypeId, document: fn() -> Document) -> Result<Arc<Parser>, SchemaError> {
    cached_parser_for(id, document, Input::Json)
}

fn cached_parser_for(
    id: TypeId,
    document: fn() -> Document,
    input: Input,
) -> Result<Arc<Parser>, SchemaError> {
    if let Some(parser) = parsers()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(&(id, input))
    {
        return Ok(parser.clone());
    }
    let parser = Arc::new(Parser::with_input(document(), input)?);
    parsers()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .insert((id, input), parser.clone());
    Ok(parser)
}

fn serde_error(error: serde_json::Error) -> SchemaError {
    SchemaError::Serde(error.to_string())
}

/// Decodes a JSON value the way Effect's `Schema.decodeUnknown(Schema.toCodecJson(schema))` would:
/// the value must satisfy every rule of `T`'s schema, then serde builds it.
pub fn decode<T: Schema + DeserializeOwned + 'static>(value: Value) -> Result<T, SchemaError> {
    T::decode_value(value)
}

/// Decodes JavaScript's own values the way Effect's `Schema.decodeUnknown(schema)` would, as
/// `SqlSchema` decodes the rows a driver returns: see [`Input::Js`] for how they come as JSON.
pub fn decode_js<T: Schema + DeserializeOwned + 'static>(value: Value) -> Result<T, SchemaError> {
    decode(accepted_js(TypeId::of::<T>(), document::<T>, value)?)
}

fn accepted_js(id: TypeId, document: fn() -> Document, value: Value) -> Result<Value, SchemaError> {
    cached_parser_for(id, document, Input::Js)?.decode(value)
}

/// What Effect keeps of `value`, if `T`'s schema accepts it.
fn accepted(id: TypeId, document: fn() -> Document, value: Value) -> Result<Value, SchemaError> {
    cached_parser(id, document)?.decode(value)
}

/// [`decode`] from JSON text.
pub fn decode_str<T: Schema + DeserializeOwned + 'static>(text: &str) -> Result<T, SchemaError> {
    decode(parse(text)?)
}

fn parse(text: &str) -> Result<Value, SchemaError> {
    serde_json::from_str(text).map_err(serde_error)
}

/// Encodes to JSON and checks the result against `T`'s schema, so Rust never sends a value Effect
/// would reject (an out-of-range integer, a non-finite number, a failed check).
pub fn encode<T: Schema + Serialize + 'static>(value: &T) -> Result<Value, SchemaError> {
    value.encode_value()
}

/// The index of the member of union `id` that Effect picks for `value`.
fn union_member(id: TypeId, document: fn() -> Document, value: &Value) -> Option<usize> {
    cached_parser(id, document).ok()?.union_member(value)
}

fn validated(id: TypeId, document: fn() -> Document, json: Value) -> Result<Value, SchemaError> {
    cached_parser(id, document)?.validate(&json)?;
    Ok(json)
}

#[cfg(test)]
mod tests;
