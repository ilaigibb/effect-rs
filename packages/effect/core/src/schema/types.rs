//! Schemas for std types, and Rust types for Effect schemas whose JSON form std types cannot carry.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::check::{
    is_between, is_between_big_int, is_greater_than_or_equal_to, is_int, is_max_code_points,
    is_min_code_points, is_uuid,
};
use super::date_time::DateTimeUtc;
use super::representation::{Element, Keyword, Representation};
use super::{DocumentBuilder, Schema};
use crate::Redacted;

fn with(
    representation: Representation,
    checks: impl IntoIterator<Item = super::Check>,
) -> Representation {
    representation
        .with_checks(checks)
        .expect("keywords take checks")
}

impl Schema for String {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::string()
    }
}

impl Schema for str {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::string()
    }
}

impl Schema for char {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        with(
            Representation::string(),
            [is_min_code_points(1), is_max_code_points(1)],
        )
    }
}

impl Schema for bool {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::boolean()
    }
}

/// `Schema.Number`. Serde alone writes `NaN` and infinities as `null`, which [`super::encode`]
/// rejects; fields that may hold them use [`number`] to write Effect's strings.
impl Schema for f64 {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::number()
    }
}

impl Schema for crate::Never {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::Never(Keyword::default())
    }
}

/// `()` is serde's `null`, Effect's `Schema.Void`.
impl Schema for () {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::Void(Keyword::default())
    }
}

macro_rules! small_int {
    ($($ty:ty),*) => {$(
        /// `Schema.Int` bounded to this type's range: the opt-in small sizes of the number lock.
        impl Schema for $ty {
            fn representation(_: &mut DocumentBuilder) -> Representation {
                with(Representation::number(), [is_int(), is_between(<$ty>::MIN as f64, <$ty>::MAX as f64)])
            }
        }
    )*};
}
small_int!(u8, u16, u32, i8, i16, i32);

macro_rules! safe_int {
    ($($ty:ty: $unsigned:expr),*) => {$(
        /// `Schema.Int`: a JSON number limited to JavaScript's safe integers on both sides.
        /// Struct fields of this type need `#[schema(safe_int)]`; see the number lock in the roadmap.
        impl Schema for $ty {
            fn representation(_: &mut DocumentBuilder) -> Representation {
                match $unsigned {
                    true => with(Representation::number(), [is_int(), is_greater_than_or_equal_to(0.0)]),
                    false => with(Representation::number(), [is_int()]),
                }
            }
        }
    )*};
}
safe_int!(i64: false, isize: false, u64: true, usize: true);

impl<T: Schema> Schema for Option<T> {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        Representation::union(vec![T::representation(builder), Representation::null()])
    }
}

macro_rules! delegate {
    ($($ty:ident),*) => {$(
        impl<T: Schema + ?Sized> Schema for $ty<T> {
            fn representation(builder: &mut DocumentBuilder) -> Representation {
                T::representation(builder)
            }
        }
    )*};
}
delegate!(Box, Arc, Rc);

impl<T: Schema + ?Sized> Schema for &T {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        T::representation(builder)
    }
}

impl<T: Schema> Schema for Vec<T> {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        Representation::array(T::representation(builder))
    }
}

impl<T: Schema> Schema for VecDeque<T> {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        Representation::array(T::representation(builder))
    }
}

impl<T: Schema> Schema for [T] {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        Representation::array(T::representation(builder))
    }
}

macro_rules! set {
    ($($ty:ident),*) => {$(
        /// `Schema.ReadonlySet`, a JSON array.
        impl<T: Schema> Schema for $ty<T> {
            fn representation(builder: &mut DocumentBuilder) -> Representation {
                Representation::declaration("effect/schema/ReadonlySet", vec![T::representation(builder)])
            }
        }
    )*};
}
set!(HashSet, BTreeSet);

macro_rules! map {
    ($($ty:ident),*) => {$(
        /// `Schema.Record(K, V)`, a JSON object. `K` must serialize as a string.
        impl<K: Schema, V: Schema> Schema for $ty<K, V> {
            fn representation(builder: &mut DocumentBuilder) -> Representation {
                Representation::record(K::representation(builder), V::representation(builder))
            }
        }
    )*};
}
map!(HashMap, BTreeMap);

macro_rules! tuple {
    ($(($($name:ident),+)),*) => {$(
        impl<$($name: Schema),+> Schema for ($($name,)+) {
            fn representation(builder: &mut DocumentBuilder) -> Representation {
                Representation::tuple(vec![$($name::representation(builder)),+])
            }
        }
    )*};
}
tuple!(
    (A),
    (A, B),
    (A, B, C),
    (A, B, C, D),
    (A, B, C, D, E),
    (A, B, C, D, E, F),
    (A, B, C, D, E, F, G)
);

/// `Schema.Unknown`: any JSON value.
impl Schema for Value {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::Unknown(Keyword::default())
    }
}

impl<T: Schema> Schema for Redacted<T> {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        Representation::declaration("effect/schema/Redacted", vec![T::representation(builder)])
    }
}

impl Schema for DateTimeUtc {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::declaration("effect/schema/DateTimeUtc", Vec::new())
    }
}

/// `Schema.String.check(Schema.isUUID())`, Effect's UUID. `uuid` writes it in lowercase, so one
/// Effect sent in uppercase comes back lowercase.
impl Schema for uuid::Uuid {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        with(Representation::string(), [is_uuid()])
    }
}

/// `Schema.Null`: only `null`. (`()` is also `null` on the wire, but is Effect's `Schema.Void`.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Null;

impl Serialize for Null {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_unit()
    }
}

impl<'de> Deserialize<'de> for Null {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        <()>::deserialize(deserializer).map(|()| Null)
    }
}

impl Schema for Null {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::null()
    }
}

/// `Schema.Literal(true)` or `Schema.Literal(false)`: only that boolean.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BoolLiteral<const V: bool>;

impl<const V: bool> Serialize for BoolLiteral<V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(V)
    }
}

impl<'de, const V: bool> Deserialize<'de> for BoolLiteral<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match bool::deserialize(deserializer)? {
            value if value == V => Ok(Self),
            value => Err(serde::de::Error::custom(format_args!(
                "expected {V}, found {value}"
            ))),
        }
    }
}

impl<const V: bool> Schema for BoolLiteral<V> {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::literal(super::LiteralValue::Boolean(V))
    }
}

/// `Schema.Literal(1)`: only that integer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct IntLiteral<const V: i64>;

impl<const V: i64> Serialize for IntLiteral<V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(V)
    }
}

impl<'de, const V: i64> Deserialize<'de> for IntLiteral<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // JSON `1.0` is Effect's `1` too.
        match f64::deserialize(deserializer)? {
            value if value == V as f64 => Ok(Self),
            value => Err(serde::de::Error::custom(format_args!(
                "expected {V}, found {value}"
            ))),
        }
    }
}

impl<const V: i64> Schema for IntLiteral<V> {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::literal(super::LiteralValue::Number(V as f64))
    }
}

/// `Schema.Json`: any JSON value. Use `serde_json::Value` for `Schema.Unknown`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Json(pub Value);

impl Deref for Json {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.0
    }
}

impl Schema for Json {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::declaration("effect/schema/Json", Vec::new())
    }
}

/// `Schema.NonEmptyArray(T)`: a JSON array with at least one item.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct NonEmptyArray<T>(Vec<T>);

impl<T> NonEmptyArray<T> {
    pub fn new(items: Vec<T>) -> Option<Self> {
        (!items.is_empty()).then_some(Self(items))
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

impl<T> Deref for NonEmptyArray<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for NonEmptyArray<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let items = Vec::<T>::deserialize(deserializer)?;
        Self::new(items).ok_or_else(|| serde::de::Error::custom("Expected a non-empty array"))
    }
}

impl<T: Schema> Schema for NonEmptyArray<T> {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        let item = T::representation(builder);
        Representation::Arrays {
            annotations: None,
            checks: Vec::new(),
            elements: vec![Element {
                is_optional: false,
                ty: item.clone(),
                annotations: None,
            }],
            rest: vec![item],
        }
    }
}

/// `Schema.Option(T)`: `{ "_tag": "Some", "value": ... }` or `{ "_tag": "None" }` on the wire.
/// Effect APIs that send `null` for absence use `Schema.NullOr`, which is a plain `Option<T>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "_tag", content = "value")]
pub enum TaggedOption<T> {
    None,
    Some(T),
}

impl<T> From<Option<T>> for TaggedOption<T> {
    fn from(option: Option<T>) -> Self {
        option.map_or(TaggedOption::None, TaggedOption::Some)
    }
}

impl<T> From<TaggedOption<T>> for Option<T> {
    fn from(option: TaggedOption<T>) -> Self {
        match option {
            TaggedOption::None => None,
            TaggedOption::Some(value) => Some(value),
        }
    }
}

impl<T: Schema> Schema for TaggedOption<T> {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        Representation::declaration("effect/schema/Option", vec![T::representation(builder)])
    }
}

/// `Schema.Uint8Array`: bytes as a padded standard base64 string.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Uint8Array(pub Vec<u8>);

impl Deref for Uint8Array {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl Serialize for Uint8Array {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&base64_encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Uint8Array {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        base64_decode(&text)
            .map(Uint8Array)
            .ok_or_else(|| serde::de::Error::custom("Expected a valid Base64 string"))
    }
}

impl Schema for Uint8Array {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::declaration("effect/schema/Uint8Array", Vec::new())
    }
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = chunk.iter().enumerate().fold(0u32, |acc, (index, byte)| {
            acc | (*byte as u32) << (16 - 8 * index)
        });
        for index in 0..4 {
            match index <= chunk.len() {
                true => out.push(BASE64[(triple >> (18 - 6 * index) & 63) as usize] as char),
                false => out.push('='),
            }
        }
    }
    out
}

/// Strict standard base64 with padding, as Effect's `Uint8Array` JSON codec requires.
pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let bytes = text.as_bytes();
    for (chunk_index, chunk) in bytes.chunks(4).enumerate() {
        let last = chunk_index == bytes.len() / 4 - 1;
        let padding = chunk.iter().rev().take_while(|byte| **byte == b'=').count();
        if padding > 2 || (padding > 0 && !last) {
            return None;
        }
        let mut triple = 0u32;
        for (index, byte) in chunk[..4 - padding].iter().enumerate() {
            let value = BASE64.iter().position(|candidate| candidate == byte)? as u32;
            triple |= value << (18 - 6 * index);
        }
        // Bits past the last byte must be zero, or the text is not the encoding of any bytes.
        let kept = 3 - padding;
        if triple & ((1 << (8 * (3 - kept))) - 1) != 0 {
            return None;
        }
        out.extend((0..kept).map(|index| (triple >> (16 - 8 * index)) as u8));
    }
    Some(out)
}

/// `Schema.BigInt`: an integer of any size, as a decimal string on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigInt(String);

impl BigInt {
    /// Parses `-?\d+`, normalizing leading zeros and `-0` the way JavaScript's `BigInt` does.
    pub fn parse(text: &str) -> Option<Self> {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, text),
        };
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let digits = digits.trim_start_matches('0');
        Some(match (negative, digits.is_empty()) {
            (_, true) => Self("0".into()),
            (true, false) => Self(format!("-{digits}")),
            (false, false) => Self(digits.into()),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

macro_rules! bigint_from {
    ($($ty:ty),*) => {$(
        impl From<$ty> for BigInt {
            fn from(value: $ty) -> Self {
                Self(value.to_string())
            }
        }
    )*};
}
bigint_from!(i64, u64, i128, u128);

impl Serialize for BigInt {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for BigInt {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text)
            .ok_or_else(|| serde::de::Error::custom("Expected a string representing a bigint"))
    }
}

impl Schema for BigInt {
    fn representation(_: &mut DocumentBuilder) -> Representation {
        Representation::BigInt(Keyword::default())
    }
}

/// A 64- or 128-bit integer that crosses as a bigint string, so no digit is lost in JavaScript.
/// This is how Rust's wide integers cross by default (the number lock); plain `i64` crosses as a
/// JSON number only when marked `#[schema(safe_int)]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StringInt<T>(pub T);

impl<T: fmt::Display> Serialize for StringInt<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de, T: std::str::FromStr> Deserialize<'de> for StringInt<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let normalized = BigInt::parse(&text)
            .ok_or_else(|| serde::de::Error::custom("Expected a string representing a bigint"))?;
        normalized
            .0
            .parse()
            .map(StringInt)
            .map_err(|_| serde::de::Error::custom("bigint out of range"))
    }
}

macro_rules! string_int {
    ($($ty:ty),*) => {$(
        impl Schema for StringInt<$ty> {
            fn representation(_: &mut DocumentBuilder) -> Representation {
                with(Representation::BigInt(Keyword::default()), [is_between_big_int(<$ty>::MIN, <$ty>::MAX)])
            }
        }
    )*};
}
string_int!(i64, u64, i128, u128);

/// A value that crosses as a string of its JSON, as `Schema.fromJsonString(T)` does: Modrinth's
/// `?ids=["a","b"]` is a `JsonString<Vec<String>>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JsonString<T>(pub T);

impl<T> Deref for JsonString<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> From<T> for JsonString<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

/// Serde helpers for `Option<Option<T>>` fields that keep `null` apart from a missing key, which is
/// how `Schema.optional(Schema.NullOr(T))` behaves:
/// `#[serde(default, skip_serializing_if = "Option::is_none", with = "rsfx::schema::double_option")]`.
pub mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(
        value: &Option<Option<T>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(inner) => inner.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

/// serde `with` module for `Schema.Number` fields: Effect writes `NaN` and the infinities as the
/// strings `"NaN"`, `"Infinity"` and `"-Infinity"`, where serde alone writes `null` and cannot read
/// them back. Works on `f64` and on `Option`, `Vec`, `Box` and `BTreeMap` values of it.
pub mod number {
    use std::collections::BTreeMap;
    use std::fmt;

    use serde::de::{self, DeserializeOwned, Visitor};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Numbers, S: Serializer>(
        value: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.serialize_numbers(serializer)
    }

    pub fn deserialize<'de, T: Numbers, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<T, D::Error> {
        T::deserialize_numbers(deserializer)
    }

    /// A value holding `Schema.Number`s.
    pub trait Numbers: Sized {
        fn serialize_numbers<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error>;
        fn deserialize_numbers<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Self, D::Error>;
    }

    struct Ref<'a, T>(&'a T);

    impl<T: Numbers> Serialize for Ref<'_, T> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.0.serialize_numbers(serializer)
        }
    }

    struct Owned<T>(T);

    impl<'de, T: Numbers> Deserialize<'de> for Owned<T> {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            T::deserialize_numbers(deserializer).map(Owned)
        }
    }

    impl Numbers for f64 {
        fn serialize_numbers<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            match *self {
                value if value.is_finite() => serializer.serialize_f64(value),
                value if value.is_nan() => serializer.serialize_str("NaN"),
                value if value > 0.0 => serializer.serialize_str("Infinity"),
                _ => serializer.serialize_str("-Infinity"),
            }
        }

        fn deserialize_numbers<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Self, D::Error> {
            deserializer.deserialize_any(NumberVisitor)
        }
    }

    struct NumberVisitor;

    impl Visitor<'_> for NumberVisitor {
        type Value = f64;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a number, \"NaN\", \"Infinity\" or \"-Infinity\"")
        }

        fn visit_f64<E>(self, value: f64) -> Result<f64, E> {
            Ok(value)
        }

        fn visit_i64<E>(self, value: i64) -> Result<f64, E> {
            Ok(value as f64)
        }

        fn visit_u64<E>(self, value: u64) -> Result<f64, E> {
            Ok(value as f64)
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<f64, E> {
            match value {
                "NaN" => Ok(f64::NAN),
                "Infinity" => Ok(f64::INFINITY),
                "-Infinity" => Ok(f64::NEG_INFINITY),
                _ => Err(E::invalid_value(de::Unexpected::Str(value), &self)),
            }
        }
    }

    impl<T: Numbers> Numbers for Option<T> {
        fn serialize_numbers<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            match self {
                Some(value) => serializer.serialize_some(&Ref(value)),
                None => serializer.serialize_none(),
            }
        }

        fn deserialize_numbers<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Self, D::Error> {
            Option::<Owned<T>>::deserialize(deserializer)
                .map(|value| value.map(|Owned(value)| value))
        }
    }

    impl<T: Numbers> Numbers for Box<T> {
        fn serialize_numbers<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            (**self).serialize_numbers(serializer)
        }

        fn deserialize_numbers<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Self, D::Error> {
            T::deserialize_numbers(deserializer).map(Box::new)
        }
    }

    impl<T: Numbers> Numbers for Vec<T> {
        fn serialize_numbers<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_seq(self.iter().map(Ref))
        }

        fn deserialize_numbers<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Self, D::Error> {
            Vec::<Owned<T>>::deserialize(deserializer)
                .map(|items| items.into_iter().map(|Owned(item)| item).collect())
        }
    }

    macro_rules! tuple {
        ($($name:ident $index:tt),+) => {
            impl<$($name: Numbers),+> Numbers for ($($name,)+) {
                fn serialize_numbers<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                    ($(Ref(&self.$index),)+).serialize(serializer)
                }

                fn deserialize_numbers<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                    let value = <($(Owned<$name>,)+)>::deserialize(deserializer)?;
                    Ok(($(value.$index.0,)+))
                }
            }
        };
    }

    tuple!(T0 0);
    tuple!(T0 0, T1 1);
    tuple!(T0 0, T1 1, T2 2);
    tuple!(T0 0, T1 1, T2 2, T3 3);

    impl<K: Serialize + DeserializeOwned + Ord, T: Numbers> Numbers for BTreeMap<K, T> {
        fn serialize_numbers<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_map(self.iter().map(|(key, value)| (key, Ref(value))))
        }

        fn deserialize_numbers<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Self, D::Error> {
            let entries = BTreeMap::<K, Owned<T>>::deserialize(deserializer)?;
            Ok(entries
                .into_iter()
                .map(|(key, Owned(value))| (key, value))
                .collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_effect_strictness() {
        assert_eq!(base64_encode(&[1, 2, 255]), "AQL/");
        assert_eq!(base64_decode("AQL/"), Some(vec![1, 2, 255]));
        assert_eq!(base64_decode("AQ=="), Some(vec![1]));
        assert_eq!(base64_decode("AQ"), None);
        assert_eq!(base64_decode("-_8="), None);
        assert_eq!(base64_decode("AR=="), None);
        assert_eq!(base64_decode(""), Some(vec![]));
    }

    #[test]
    fn bigint_normalizes_like_javascript() {
        assert_eq!(BigInt::parse("007").unwrap().as_str(), "7");
        assert_eq!(BigInt::parse("-0").unwrap().as_str(), "0");
        assert!(BigInt::parse("1.5").is_none());
        assert!(BigInt::parse(" 1").is_none());
    }
}
