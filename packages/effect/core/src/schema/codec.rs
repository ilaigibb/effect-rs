//! The JSON codec of types generated from Effect schemas, compiled once here so generated code
//! stays a few lines per type.
//!
//! A generated type implements [`JsonCodec`] with plain, non-generic code (read these keys, build
//! this struct), and embeds its schema as JSON in an [`Embedded`] document instead of building it
//! in code. Serde reaches the codec through [`generated!`](crate::schema::generated), so generated
//! types still work anywhere serde does. Acceptance stays with [`super::Parser`]: every way in
//! (`schema::decode`, serde) runs it over the embedded schema first, so these decoders only read
//! the value it gives, with fallbacks and defaults already in place and nothing to apply again.
//! Every way out checks the written JSON the same way.

use std::any::TypeId;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Map;

use super::representation::{References, Representation};
use super::types::{base64_decode, base64_encode};
use super::{
    BigInt, BoolLiteral, DateTimeUtc, DocumentBuilder, IntLiteral, Json, JsonString, NonEmptyArray,
    Null, Schema, SchemaError, SchemaIssue, StringInt, TaggedOption, Uint8Array,
};
use crate::Redacted;

/// A value's JSON form under Effect's `Schema.toCodecJson`.
pub trait JsonCodec: Sized {
    fn from_json(json: Value) -> Result<Self, SchemaError>;
    fn to_json(&self) -> Value;
}

/// `JsonCodec` through serde, for `#[derive(Schema)]` types: generated code that holds one reads
/// and writes it with its serde impls, which its `Schema` describes. The derive implements
/// `JsonCodec` where `for<'a> Serde<'a, T>: SerdeCodec`, a bound rustc checks only where the impl
/// is used, so a type with only `Serialize` still derives.
#[doc(hidden)]
pub struct Serde<'a, T>(std::marker::PhantomData<&'a T>);

#[doc(hidden)]
pub trait SerdeCodec {
    type Value;
    fn from_json(json: Value) -> Result<Self::Value, SchemaError>;
    fn to_json(value: &Self::Value) -> Value;
}

impl<T: Serialize + serde::de::DeserializeOwned> SerdeCodec for Serde<'_, T> {
    type Value = T;

    fn from_json(json: Value) -> Result<T, SchemaError> {
        serde_json::from_value(json).map_err(|error| SchemaError::Serde(error.to_string()))
    }

    fn to_json(value: &T) -> Value {
        serde_json::to_value(value).unwrap_or(Value::Null)
    }
}

fn invalid(message: impl Into<String>) -> SchemaError {
    SchemaError::Invalid(vec![SchemaIssue {
        path: String::new(),
        message: message.into(),
    }])
}

/// Prefixes `segment` (`["key"]` or `[0]`) to the error's paths, as the parser writes paths.
pub(crate) fn at(error: SchemaError, segment: &dyn std::fmt::Display) -> SchemaError {
    match error {
        SchemaError::Invalid(mut issues) => {
            for issue in &mut issues {
                issue.path.insert_str(0, &format!("[{segment}]"));
            }
            SchemaError::Invalid(issues)
        }
        other => other,
    }
}

fn key_segment(key: &str) -> String {
    serde_json::to_string(key).unwrap_or_default()
}

/// The fields of a JSON object being decoded into a struct or a struct variant.
///
/// A failed read gives `None` and keeps its error for [`Object::error`], so generated decoders
/// branch with `let ... else` instead of `?`, which would instantiate `Try` glue per field type.
pub struct Object {
    entries: Map<String, Value>,
    error: Option<SchemaError>,
}

// The generic methods are instantiated for every field type of every generated type, so each is a
// call to `T`'s codec around non-generic work, with no closures or iterator adapters.
impl Object {
    pub fn new(json: Value) -> Result<Self, SchemaError> {
        entries(json).map(|entries| Self {
            entries,
            error: None,
        })
    }

    fn fail(&mut self, error: SchemaError) {
        self.error.get_or_insert(error);
    }

    /// A required key. A missing key fails even when `null` would decode, as in the parser: in an
    /// untagged union a member whose key is absent must not match.
    pub fn required<T: JsonCodec>(&mut self, key: &str) -> Option<T> {
        match self.entries.remove(key) {
            Some(json) => self.present(key, json).flatten(),
            None => {
                self.fail(at(invalid("Missing key"), &key_segment(key)));
                None
            }
        }
    }

    /// `Schema.optional(T)` where `T` takes no `null`: a missing key and `null` (JSON's
    /// `undefined`) are both `None`.
    pub fn optional<T: JsonCodec>(&mut self, key: &str) -> Option<Option<T>> {
        match self.entries.remove(key) {
            None | Some(Value::Null) => Some(None),
            Some(json) => self.present(key, json),
        }
    }

    /// `Schema.optionalKey(T)`, or `Schema.optional(T)` where `T` takes `null`: only a missing
    /// key is `None`; a present `null` is `T`'s.
    pub fn optional_key<T: JsonCodec>(&mut self, key: &str) -> Option<Option<T>> {
        match self.entries.remove(key) {
            None => Some(None),
            Some(json) => self.present(key, json),
        }
    }

    fn present<T: JsonCodec>(&mut self, key: &str, json: Value) -> Option<Option<T>> {
        match T::from_json(json) {
            Ok(value) => Some(Some(value)),
            Err(error) => {
                self.fail(at(error, &key_segment(key)));
                None
            }
        }
    }

    /// Checks a struct's tag key holds `expected`. A wrong tag fails at once: in an untagged union
    /// the fields alone may fit, and only the tag tells members apart.
    pub fn tag(&mut self, key: &str, expected: &str) -> Result<(), SchemaError> {
        match self.entries.remove(key) {
            Some(Value::String(tag)) if tag == expected => Ok(()),
            _ => Err(at(
                invalid(format!("Expected {expected:?}")),
                &key_segment(key),
            )),
        }
    }

    /// The tag of an internally tagged enum.
    pub fn take_tag(&mut self, key: &str) -> Result<String, SchemaError> {
        match self.entries.remove(key) {
            Some(Value::String(tag)) => Ok(tag),
            _ => Err(at(invalid("Expected string"), &key_segment(key))),
        }
    }

    /// Every key not taken yet, for an index signature (a record) beside named fields.
    pub fn rest<T: JsonCodec>(&mut self) -> Option<T> {
        match T::from_json(Value::Object(std::mem::take(&mut self.entries))) {
            Ok(value) => Some(value),
            Err(error) => {
                self.fail(error);
                None
            }
        }
    }

    /// The first failed read; for the arm where some read gave `None`.
    pub fn error(self) -> SchemaError {
        self.error
            .unwrap_or_else(|| invalid("Expected an object of this shape"))
    }
}

/// An empty struct: like Effect's `Struct({})`, it takes any value but `null`.
pub fn empty(json: &Value) -> Result<(), SchemaError> {
    match json {
        Value::Null => Err(invalid("Expected object | array")),
        _ => Ok(()),
    }
}

/// The tag of a tagged union's member, leaving the value whole for the member's own decoder.
pub fn tag(json: &Value, key: &str) -> Result<String, SchemaError> {
    match json.get(key) {
        Some(Value::String(tag)) => Ok(tag.clone()),
        _ if !json.is_object() => Err(invalid("Expected object")),
        _ => Err(at(invalid("Expected string"), &key_segment(key))),
    }
}

/// An unknown tag of an internally tagged enum.
pub fn unknown_tag(key: &str, tag: &str) -> SchemaError {
    at(
        invalid(format!("Unexpected tag {tag:?}")),
        &key_segment(key),
    )
}

/// Builds the JSON object of a struct or a struct variant, keys in field order.
#[derive(Default)]
pub struct Writer(Map<String, Value>);

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tag(&mut self, key: &str, tag: &str) {
        self.0.insert(key.to_string(), Value::from(tag));
    }

    pub fn required<T: JsonCodec>(&mut self, key: &str, value: &T) {
        self.put(key, value.to_json());
    }

    fn put(&mut self, key: &str, json: Value) {
        self.0.insert(key.to_string(), json);
    }

    /// An optional key: `None` leaves it out.
    pub fn optional<T: JsonCodec>(&mut self, key: &str, value: &Option<T>) {
        if let Some(value) = value {
            self.put(key, value.to_json());
        }
    }

    /// Index-signature entries, written after the named fields.
    pub fn rest<T: JsonCodec>(&mut self, value: &T) {
        if let Value::Object(entries) = value.to_json() {
            self.0.extend(entries);
        }
    }

    pub fn finish(self) -> Value {
        Value::Object(self.0)
    }
}

type Member<T> = fn(Value) -> Result<T, SchemaError>;

/// An untagged union `T`: the member Effect picks, the first whose schema accepts the value, checks
/// included. Member codecs skip checks, so trying them in order could pick an earlier member whose
/// checks fail. Falls back to [`first`] when `T`'s schema accepts no member.
pub fn member<T: Schema + 'static>(json: Value, members: &[Member<T>]) -> Result<T, SchemaError> {
    match super::union_member(TypeId::of::<T>(), super::document::<T>, &json) {
        Some(index) => members[index](json),
        None => first(json, members),
    }
}

/// An untagged union: the first member that decodes, in order, as serde's untagged enums do.
pub fn first<T>(json: Value, members: &[Member<T>]) -> Result<T, SchemaError> {
    if let Some((last, members)) = members.split_last() {
        for member in members {
            if let Ok(value) = member(json.clone()) {
                return Ok(value);
            }
        }
        if let Ok(value) = last(json) {
            return Ok(value);
        }
    }
    Err(invalid("Expected a member of the union"))
}

/// The text of a string, for string enums.
pub fn string(json: &Value) -> Result<&str, SchemaError> {
    json.as_str().ok_or_else(|| invalid("Expected string"))
}

/// A string outside a string enum.
pub fn unknown_member(text: &str) -> SchemaError {
    invalid(format!("Unexpected value {text:?}"))
}

/// [`super::decode`] for a generated type: its schema accepts the value, then its codec builds it.
pub fn decode<T: JsonCodec + Schema + 'static>(value: Value) -> Result<T, SchemaError> {
    T::from_json(super::accepted(
        TypeId::of::<T>(),
        super::document::<T>,
        value,
    )?)
}

/// [`super::encode`] for a generated type.
pub fn encode<T: JsonCodec + Schema + 'static>(value: &T) -> Result<Value, SchemaError> {
    super::validated(TypeId::of::<T>(), super::document::<T>, value.to_json())
}

/// serde's `Serialize` for a generated type. Like [`encode`], it refuses what Effect would reject.
pub fn serialize<T: JsonCodec + Schema + 'static, S: Serializer>(
    value: &T,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match encode(value) {
        Ok(json) => json.serialize(serializer),
        Err(error) => Err(serde::ser::Error::custom(error)),
    }
}

/// serde's `Deserialize` for a generated type, so serde accepts exactly what [`decode`] does.
pub fn deserialize<'de, T: JsonCodec + Schema + 'static, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    match decode(Value::deserialize(deserializer)?) {
        Ok(value) => Ok(value),
        Err(error) => Err(serde::de::Error::custom(error)),
    }
}

/// serde through a type's schema, for a Rust type an RPC names: its own serde runs none of the
/// schema's checks. A field takes it as `#[serde(with = "::rsfx::schema::codec::checked")]`.
pub mod checked {
    use serde::de::DeserializeOwned;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::Value;
    use crate::schema::Schema;

    pub fn serialize<T: Schema + Serialize + 'static, S: Serializer>(
        value: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match crate::schema::encode(value) {
            Ok(json) => json.serialize(serializer),
            Err(error) => Err(serde::ser::Error::custom(error)),
        }
    }

    pub fn deserialize<'de, T: Schema + DeserializeOwned + 'static, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<T, D::Error> {
        crate::schema::decode(Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// The schemas of one generated module: `{ nodes, references }`, parsed on first use. Node `i` is
/// the representation of the module's `i`th type.
pub struct Embedded {
    json: &'static str,
    parsed: OnceLock<EmbeddedDocument>,
}

#[derive(Deserialize)]
struct EmbeddedDocument {
    nodes: Vec<Representation>,
    references: References,
}

impl Embedded {
    pub const fn new(json: &'static str) -> Self {
        Self {
            json,
            parsed: OnceLock::new(),
        }
    }

    /// Node `index`, with the references it reaches added to `builder`.
    pub fn node(&'static self, builder: &mut DocumentBuilder, index: usize) -> Representation {
        let document = self
            .parsed
            .get_or_init(|| serde_json::from_str(self.json).expect("generated schemas are valid"));
        let origin = self as *const Self as usize;
        builder.import(origin, &document.references, &document.nodes[index])
    }
}

/// Implements `Schema` and serde for generated types: `generated!(SCHEMAS; User = 0, Post = 1)`
/// gives type `User` node 0 of the module's `SCHEMAS`.
#[doc(hidden)]
#[macro_export]
macro_rules! __schema_generated {
    ($schemas:ident; $($ty:ident = $index:literal),* $(,)?) => {$(
        impl $crate::schema::Schema for $ty {
            fn representation(builder: &mut $crate::schema::DocumentBuilder) -> $crate::schema::Representation {
                $schemas.node(builder, $index)
            }
            fn decode_value(value: $crate::schema::codec::Value) -> ::std::result::Result<Self, $crate::schema::SchemaError> {
                $crate::schema::codec::decode(value)
            }
            fn encode_value(&self) -> ::std::result::Result<$crate::schema::codec::Value, $crate::schema::SchemaError> {
                $crate::schema::codec::encode(self)
            }
        }
        impl $crate::schema::codec::serde::Serialize for $ty {
            fn serialize<S: $crate::schema::codec::serde::Serializer>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error> {
                $crate::schema::codec::serialize(self, serializer)
            }
        }
        impl<'de> $crate::schema::codec::serde::Deserialize<'de> for $ty {
            fn deserialize<D: $crate::schema::codec::serde::Deserializer<'de>>(deserializer: D) -> ::std::result::Result<Self, D::Error> {
                $crate::schema::codec::deserialize(deserializer)
            }
        }
    )*};
}
pub use crate::__schema_generated as generated;
#[doc(hidden)]
pub use serde;
pub use serde_json::Value;

// ---------------------------------------------------------------- std and rsfx types

impl JsonCodec for String {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        match json {
            Value::String(text) => Ok(text),
            _ => Err(invalid("Expected string")),
        }
    }
    fn to_json(&self) -> Value {
        Value::String(self.clone())
    }
}

impl JsonCodec for bool {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        json.as_bool().ok_or_else(|| invalid("Expected boolean"))
    }
    fn to_json(&self) -> Value {
        Value::Bool(*self)
    }
}

/// `Schema.Number`: `NaN` and the infinities cross as Effect's strings.
impl JsonCodec for f64 {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        super::parser::json_number(&json).ok_or_else(|| invalid("Expected number"))
    }
    fn to_json(&self) -> Value {
        match *self {
            // Safe integers write as JavaScript does (`1`, not `1.0`); `-0.0` keeps its sign.
            value
                if value.fract() == 0.0
                    && value.abs() <= 9_007_199_254_740_991.0
                    && !(value == 0.0 && value.is_sign_negative()) =>
            {
                Value::from(value as i64)
            }
            value if value.is_finite() => Value::from(value),
            value if value.is_nan() => Value::from("NaN"),
            value if value > 0.0 => Value::from("Infinity"),
            _ => Value::from("-Infinity"),
        }
    }
}

macro_rules! integer {
    ($($ty:ty),*) => {$(
        /// A JSON number with no fraction, in this type's range.
        impl JsonCodec for $ty {
            fn from_json(json: Value) -> Result<Self, SchemaError> {
                let number = match &json {
                    Value::Number(number) => number,
                    _ => return Err(invalid("Expected number")),
                };
                number
                    .as_i64()
                    .and_then(|value| <$ty>::try_from(value).ok())
                    .or_else(|| number.as_u64().and_then(|value| <$ty>::try_from(value).ok()))
                    .or_else(|| {
                        let value = number.as_f64()?;
                        (value.fract() == 0.0 && value >= <$ty>::MIN as f64 && value <= <$ty>::MAX as f64)
                            .then_some(value as $ty)
                    })
                    .ok_or_else(|| invalid(concat!("Expected an integer in the range of ", stringify!($ty))))
            }
            fn to_json(&self) -> Value {
                Value::from(*self)
            }
        }
    )*};
}
integer!(i8, i16, i32, i64, u8, u16, u32, u64);

/// `Schema.Never`: no JSON decodes to it, so `Option<Never>` is always `null` and `Vec<Never>`
/// always empty.
impl JsonCodec for crate::Never {
    fn from_json(_: Value) -> Result<Self, SchemaError> {
        Err(invalid("Expected never"))
    }
    fn to_json(&self) -> Value {
        match *self {}
    }
}

/// `Schema.Void` and `Schema.Undefined`: JSON `null`.
impl JsonCodec for () {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        match json {
            Value::Null => Ok(()),
            _ => Err(invalid("Expected null")),
        }
    }
    fn to_json(&self) -> Value {
        Value::Null
    }
}

impl JsonCodec for Null {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        <()>::from_json(json).map(|()| Null)
    }
    fn to_json(&self) -> Value {
        Value::Null
    }
}

/// `Schema.NullOr(T)`.
impl<T: JsonCodec> JsonCodec for Option<T> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        match json {
            Value::Null => Ok(None),
            json => T::from_json(json).map(Some),
        }
    }
    fn to_json(&self) -> Value {
        match self {
            Some(value) => value.to_json(),
            None => Value::Null,
        }
    }
}

impl<T: JsonCodec> JsonCodec for Box<T> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        T::from_json(json).map(Box::new)
    }
    fn to_json(&self) -> Value {
        (**self).to_json()
    }
}

fn items(json: Value) -> Result<Vec<Value>, SchemaError> {
    match json {
        Value::Array(items) => Ok(items),
        _ => Err(invalid("Expected array")),
    }
}

fn entries(json: Value) -> Result<Map<String, Value>, SchemaError> {
    match json {
        Value::Object(entries) => Ok(entries),
        _ => Err(invalid("Expected object")),
    }
}

impl<T: JsonCodec> JsonCodec for Vec<T> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        let items = items(json)?;
        let mut out = Vec::with_capacity(items.len());
        for (index, item) in items.into_iter().enumerate() {
            match T::from_json(item) {
                Ok(value) => out.push(value),
                Err(error) => return Err(at(error, &index)),
            }
        }
        Ok(out)
    }
    fn to_json(&self) -> Value {
        slice_to_json(self)
    }
}

fn slice_to_json<T: JsonCodec>(values: &[T]) -> Value {
    let mut items = Vec::with_capacity(values.len());
    for value in values {
        items.push(value.to_json());
    }
    Value::Array(items)
}

impl<T: JsonCodec> JsonCodec for NonEmptyArray<T> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        Self::new(Vec::from_json(json)?).ok_or_else(|| invalid("Expected a non-empty array"))
    }
    fn to_json(&self) -> Value {
        slice_to_json(self)
    }
}

/// `Schema.Record(K, V)`: keys are JSON object keys, so `K` reads from and writes to a string.
impl<K: JsonCodec + Ord, V: JsonCodec> JsonCodec for BTreeMap<K, V> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        let mut out = BTreeMap::new();
        for (key, value) in entries(json)? {
            let segment = key_segment(&key);
            let key = match K::from_json(Value::String(key)) {
                Ok(key) => key,
                Err(error) => return Err(at(error, &segment)),
            };
            match V::from_json(value) {
                Ok(value) => out.insert(key, value),
                Err(error) => return Err(at(error, &segment)),
            };
        }
        Ok(out)
    }
    fn to_json(&self) -> Value {
        let mut entries = Map::new();
        for (key, value) in self {
            entries.insert(object_key(key.to_json()), value.to_json());
        }
        Value::Object(entries)
    }
}

fn object_key(json: Value) -> String {
    match json {
        Value::String(key) => key,
        other => other.to_string(),
    }
}

macro_rules! tuple {
    ($len:literal: $($name:ident $index:tt),+) => {
        impl<$($name: JsonCodec),+> JsonCodec for ($($name,)+) {
            fn from_json(json: Value) -> Result<Self, SchemaError> {
                match json {
                    Value::Array(items) if items.len() == $len => {
                        let mut items = items.into_iter();
                        Ok(($($name::from_json(items.next().unwrap_or_default()).map_err(|error| at(error, &$index))?,)+))
                    }
                    _ => Err(invalid(concat!("Expected an array of ", $len))),
                }
            }
            fn to_json(&self) -> Value {
                Value::Array(vec![$(self.$index.to_json()),+])
            }
        }
    };
}
tuple!(1: A 0);
tuple!(2: A 0, B 1);
tuple!(3: A 0, B 1, C 2);
tuple!(4: A 0, B 1, C 2, D 3);
tuple!(5: A 0, B 1, C 2, D 3, E 4);
tuple!(6: A 0, B 1, C 2, D 3, E 4, F 5);
tuple!(7: A 0, B 1, C 2, D 3, E 4, F 5, G 6);

/// `Schema.Unknown`.
impl JsonCodec for Value {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        Ok(json)
    }
    fn to_json(&self) -> Value {
        self.clone()
    }
}

impl JsonCodec for Json {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        Ok(Json(json))
    }
    fn to_json(&self) -> Value {
        self.0.clone()
    }
}

impl<const V: bool> JsonCodec for BoolLiteral<V> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        match json {
            Value::Bool(value) if value == V => Ok(Self),
            _ => Err(invalid(format!("Expected {V}"))),
        }
    }
    fn to_json(&self) -> Value {
        Value::Bool(V)
    }
}

impl<const V: i64> JsonCodec for IntLiteral<V> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        match json.as_f64() {
            Some(value) if value == V as f64 => Ok(Self),
            _ => Err(invalid(format!("Expected {V}"))),
        }
    }
    fn to_json(&self) -> Value {
        Value::from(V)
    }
}

/// `Schema.Option(T)`: `{ "_tag": "Some", "value": ... }` or `{ "_tag": "None" }`.
impl<T: JsonCodec> JsonCodec for TaggedOption<T> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        let mut object = Object::new(json)?;
        match object.take_tag("_tag")?.as_str() {
            "None" => Ok(TaggedOption::None),
            "Some" => match object.required("value") {
                Some(value) => Ok(TaggedOption::Some(value)),
                None => Err(object.error()),
            },
            other => Err(unknown_tag("_tag", other)),
        }
    }
    fn to_json(&self) -> Value {
        let mut object = Writer::new();
        match self {
            TaggedOption::None => object.tag("_tag", "None"),
            TaggedOption::Some(value) => {
                object.tag("_tag", "Some");
                object.required("value", value);
            }
        }
        object.finish()
    }
}

impl<T: JsonCodec> JsonCodec for Redacted<T> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        T::from_json(json).map(Redacted::new)
    }
    fn to_json(&self) -> Value {
        self.value().to_json()
    }
}

impl JsonCodec for Uint8Array {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        base64_decode(string(&json)?)
            .map(Uint8Array)
            .ok_or_else(|| invalid("Expected a valid Base64 string"))
    }
    fn to_json(&self) -> Value {
        Value::String(base64_encode(&self.0))
    }
}

impl JsonCodec for DateTimeUtc {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        let millis = super::date_time::parse_millis(string(&json)?)
            .ok_or_else(|| invalid("Expected a valid UTC DateTime string"))?;
        // JavaScript's `Date` reaches years ±275760, chrono only ±262143.
        DateTimeUtc::from_timestamp_millis(millis).ok_or_else(|| invalid(OUT_OF_CHRONO_RANGE))
    }
    fn to_json(&self) -> Value {
        Value::String(super::date_time::Iso(self.timestamp_millis()).to_string())
    }
}

/// Why a date Effect takes does not decode: `rsfx::testing::roundtrip` counts it as a known gap.
#[doc(hidden)]
pub const OUT_OF_CHRONO_RANGE: &str = "Expected a date between the years -262143 and 262142";

impl JsonCodec for uuid::Uuid {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        uuid::Uuid::parse_str(string(&json)?).map_err(|_| invalid("Expected a UUID"))
    }
    fn to_json(&self) -> Value {
        Value::String(self.to_string())
    }
}

impl JsonCodec for BigInt {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        BigInt::parse(string(&json)?)
            .ok_or_else(|| invalid("Expected a string representing a bigint"))
    }
    fn to_json(&self) -> Value {
        Value::String(self.as_str().to_string())
    }
}

impl<T: JsonCodec> JsonCodec for JsonString<T> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        let text = String::from_json(json)?;
        let value = serde_json::from_str(&text)
            .map_err(|_| invalid("Expected a string that will be decoded as JSON"))?;
        T::from_json(value).map(JsonString)
    }
    fn to_json(&self) -> Value {
        Value::String(self.0.to_json().to_string())
    }
}

macro_rules! string_int {
    ($($ty:ty),*) => {$(
        impl JsonCodec for StringInt<$ty> {
            fn from_json(json: Value) -> Result<Self, SchemaError> {
                let text = BigInt::from_json(json)?;
                text.as_str().parse().map(StringInt).map_err(|_| invalid("bigint out of range"))
            }
            fn to_json(&self) -> Value {
                Value::String(self.0.to_string())
            }
        }
    )*};
}
string_int!(i64, u64, i128, u128);

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn optional_and_optional_key_read_null_differently() {
        let mut object = Object::new(json!({ "a": null, "b": null })).unwrap();
        assert_eq!(object.optional::<String>("a"), Some(None));
        // `optionalKey(NullOr(T))`: a present `null` is kept apart from a missing key.
        assert_eq!(object.optional_key::<Option<String>>("b"), Some(Some(None)));
        assert_eq!(object.optional_key::<Option<String>>("c"), Some(None));
        assert_eq!(object.required::<String>("d"), None);
        assert_eq!(object.required::<String>("e"), None);
        // The first failed read is the one reported.
        assert_eq!(object.error().to_string(), "Missing key\n  at [\"d\"]");
    }

    #[test]
    fn numbers_cross_like_javascript() {
        assert_eq!(
            f64::from_json(json!("NaN")).unwrap().to_bits(),
            f64::NAN.to_bits()
        );
        assert_eq!(f64::INFINITY.to_json(), json!("Infinity"));
        assert_eq!(2.0f64.to_json().to_string(), "2");
        assert_eq!((-0.0f64).to_json().to_string(), "-0.0");
        assert_eq!(i64::from_json(json!(3.0)).unwrap(), 3);
        assert!(u8::from_json(json!(256)).is_err());
        assert!(i64::from_json(json!(1.5)).is_err());
    }

    #[test]
    fn untagged_members_decode_in_order() {
        let members: [fn(Value) -> Result<String, SchemaError>; 2] = [
            |json| f64::from_json(json).map(|number| format!("number {number}")),
            |json| String::from_json(json).map(|text| format!("string {text}")),
        ];
        assert_eq!(first(json!(1), &members).unwrap(), "number 1");
        assert_eq!(first(json!("a"), &members).unwrap(), "string a");
        assert!(first(json!(true), &members).is_err());
    }
}
