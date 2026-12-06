//! Params, query, headers and form payloads travel as a "string tree": a record whose values are
//! strings or lists of strings. This module decodes one into a serde type with the rules of
//! Effect's `Schema.toCodecStringTree` (as `HttpApiEndpoint` applies it), and encodes one back.
//!
//! - numbers parse from the finite-number pattern (`+2`, `1e0`, `.5`; not `0x1` or ` 1`), and
//!   integers must be safe integers. `f64` also takes `Infinity`, `-Infinity` and `NaN`.
//! - booleans are exactly `true` or `false`.
//! - a sequence takes one value or many; a scalar given many values fails.
//! - an absent key is an absent field (so `Option` fields are `None`).

use std::fmt;

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor,
};
use serde::{Serialize, forward_to_deserialize_any};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl de::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

/// Decodes `pairs` (repeated keys become lists) into `T`.
pub fn decode<T: DeserializeOwned>(pairs: &[(String, String)]) -> Result<T, Error> {
    let mut entries: Vec<(&str, Vec<&str>)> = Vec::new();
    for (key, value) in pairs {
        match entries.iter_mut().find(|(k, _)| k == key) {
            Some((_, values)) => values.push(value),
            None => entries.push((key, vec![value])),
        }
    }
    T::deserialize(Record(&entries))
}

/// Encodes `value` (a struct, a map, or `()`) into pairs. `None` fields are left out, lists repeat
/// their key, and nested objects are rejected because Effect's server cannot read them back.
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<(String, String)>, Error> {
    // Through JSON text rather than `serde_json::Value`, whose maps would sort the keys.
    let json = serde_json::to_string(value).map_err(|e| Error(e.to_string()))?;
    if json == "null" {
        return Ok(Vec::new());
    }
    let Fields(fields) = serde_json::from_str(&json)
        .map_err(|_| Error(format!("expected a struct of fields, got {json}")))?;
    let mut pairs = Vec::new();
    for (key, value) in fields {
        let values = match value {
            Value::Array(items) => items,
            other => vec![other],
        };
        for value in values {
            let text = match value {
                Value::Null => continue,
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), js_number),
                Value::String(s) => s,
                Value::Array(_) | Value::Object(_) => {
                    return Err(Error(format!(
                        "field {key:?} must encode to a string or a list of strings"
                    )));
                }
            };
            pairs.push((key.clone(), text));
        }
    }
    Ok(pairs)
}

struct Fields(Vec<(String, Value)>);

impl<'de> serde::Deserialize<'de> for Fields {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldsVisitor;
        impl<'de> Visitor<'de> for FieldsVisitor {
            type Value = Fields;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
                let mut fields = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    fields.push(entry);
                }
                Ok(Fields(fields))
            }
        }
        deserializer.deserialize_map(FieldsVisitor)
    }
}

/// `String(n)` in JavaScript.
pub fn js_number(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if n == 0.0 {
        return "0".into();
    }
    let magnitude = n.abs();
    if (1e-6..1e21).contains(&magnitude) {
        return format!("{n}");
    }
    let formatted = format!("{n:e}");
    match formatted.split_once('e') {
        Some((mantissa, exponent)) if !exponent.starts_with('-') => {
            format!("{mantissa}e+{exponent}")
        }
        _ => formatted,
    }
}

fn is_finite_pattern(text: &str) -> bool {
    let s = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = match mantissa.split_once('.') {
        Some((int, frac)) => (int.is_empty() || digits(int)) && digits(frac),
        None => digits(mantissa),
    };
    let exponent_ok = exponent.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)));
    mantissa_ok && exponent_ok
}

fn parse_number(text: &str, allow_non_finite: bool) -> Option<f64> {
    if is_finite_pattern(text) {
        return text.parse::<f64>().ok();
    }
    match text {
        "Infinity" if allow_non_finite => Some(f64::INFINITY),
        "-Infinity" if allow_non_finite => Some(f64::NEG_INFINITY),
        "NaN" if allow_non_finite => Some(f64::NAN),
        _ => None,
    }
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn parse_int(text: &str) -> Result<i64, Error> {
    match parse_number(text, false) {
        Some(n) if n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER => Ok(n as i64),
        _ => Err(Error(format!("expected an integer, got {text:?}"))),
    }
}

struct Record<'a>(&'a [(&'a str, Vec<&'a str>)]);

impl<'de> de::Deserializer<'de> for Record<'_> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_map(Entries {
            entries: self.0.iter(),
            value: None,
        })
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option
        seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

struct Entries<'a, I> {
    entries: I,
    value: Option<&'a [&'a str]>,
}

impl<'de, 'a, I: Iterator<Item = &'a (&'a str, Vec<&'a str>)>> MapAccess<'de> for Entries<'a, I> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let Some((key, values)) = self.entries.next() else {
            return Ok(None);
        };
        self.value = Some(values);
        seed.deserialize(key.to_string().into_deserializer())
            .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let values = self
            .value
            .take()
            .ok_or_else(|| Error("value without a key".into()))?;
        seed.deserialize(Leaf(values))
    }
}

/// One record value: one or more strings.
struct Leaf<'a>(&'a [&'a str]);

impl Leaf<'_> {
    fn single(&self) -> Result<&str, Error> {
        match self.0 {
            [one] => Ok(one),
            _ => Err(Error(format!("expected one value, got {}", self.0.len()))),
        }
    }
}

macro_rules! ints {
    ($($method:ident => $visit:ident as $ty:ty),*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            let text = self.single()?;
            let n = parse_int(text)?;
            let n = <$ty>::try_from(n).map_err(|_| Error(format!("{text:?} is out of range")))?;
            visitor.$visit(n)
        }
    )*};
}

impl<'de> de::Deserializer<'de> for Leaf<'_> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            [one] => visitor.visit_string(one.to_string()),
            _ => self.deserialize_seq(visitor),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.single()? {
            "true" => visitor.visit_bool(true),
            "false" => visitor.visit_bool(false),
            other => Err(Error(format!("expected true or false, got {other:?}"))),
        }
    }

    ints! {
        deserialize_i8 => visit_i8 as i8, deserialize_i16 => visit_i16 as i16,
        deserialize_i32 => visit_i32 as i32, deserialize_i64 => visit_i64 as i64,
        deserialize_u8 => visit_u8 as u8, deserialize_u16 => visit_u16 as u16,
        deserialize_u32 => visit_u32 as u32, deserialize_u64 => visit_u64 as u64
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let text = self.single()?;
        visitor.visit_f64(
            parse_number(text, true)
                .ok_or_else(|| Error(format!("expected a number, got {text:?}")))?,
        )
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_f64(visitor)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_string(self.single()?.to_string())
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_seq(Items(self.0.iter()))
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_enum(self.single()?.to_string().into_deserializer())
    }

    forward_to_deserialize_any! {
        i128 u128 bytes byte_buf unit unit_struct tuple tuple_struct map struct identifier ignored_any
    }
}

struct Items<'a, I: Iterator<Item = &'a &'a str>>(I);

impl<'de, 'a, I: Iterator<Item = &'a &'a str>> SeqAccess<'de> for Items<'a, I> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        match self.0.next() {
            Some(value) => seed
                .deserialize(Leaf(std::slice::from_ref(value)))
                .map(Some),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;

    #[derive(Debug, PartialEq, Deserialize, Serialize)]
    struct Query {
        id: i64,
        ratio: Option<f64>,
        flag: Option<bool>,
        tag: Option<Vec<String>>,
        #[serde(rename = "x-name")]
        name: Option<String>,
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn decodes_numbers_like_effect() {
        let id = |text: &str| decode::<Query>(&pairs(&[("id", text)])).map(|q| q.id).ok();
        assert_eq!(id("42"), Some(42));
        assert_eq!(id("+2"), Some(2));
        assert_eq!(id("1e0"), Some(1));
        assert_eq!(id("007"), Some(7));
        assert_eq!(id("-1"), Some(-1));
        for bad in [
            "1.5",
            "0x1",
            " 1",
            "",
            "abc",
            "9007199254740993",
            "1.",
            "Infinity",
        ] {
            assert_eq!(id(bad), None, "{bad:?}");
        }
        let ratio = |text: &str| {
            decode::<Query>(&pairs(&[("id", "1"), ("ratio", text)]))
                .map(|q| q.ratio)
                .ok()
                .flatten()
        };
        assert_eq!(ratio(".5"), Some(0.5));
        assert_eq!(ratio("Infinity"), Some(f64::INFINITY));
    }

    #[test]
    fn decodes_lists_options_and_booleans() {
        let q: Query = decode(&pairs(&[
            ("id", "1"),
            ("tag", "a"),
            ("flag", "true"),
            ("x-name", "n"),
        ]))
        .unwrap();
        assert_eq!(
            q,
            Query {
                id: 1,
                ratio: None,
                flag: Some(true),
                tag: Some(vec!["a".into()]),
                name: Some("n".into())
            }
        );
        let q: Query = decode(&pairs(&[("id", "1"), ("tag", "a"), ("tag", "b")])).unwrap();
        assert_eq!(q.tag, Some(vec!["a".into(), "b".into()]));
        assert!(decode::<Query>(&pairs(&[("id", "1"), ("id", "2")])).is_err());
        assert!(decode::<Query>(&pairs(&[("id", "1"), ("flag", "yes")])).is_err());
        assert!(decode::<Query>(&pairs(&[])).is_err());
        assert_eq!(decode::<()>(&pairs(&[("a", "b")])), Ok(()));
    }

    #[test]
    fn encodes_like_effect_client() {
        let q = Query {
            id: 1,
            ratio: Some(1e21),
            flag: Some(false),
            tag: Some(vec!["a".into(), "b".into()]),
            name: None,
        };
        assert_eq!(
            encode(&q).unwrap(),
            pairs(&[
                ("id", "1"),
                ("ratio", "1e+21"),
                ("flag", "false"),
                ("tag", "a"),
                ("tag", "b")
            ])
        );
        assert_eq!(js_number(1.5), "1.5");
        assert_eq!(js_number(3.0), "3");
        assert_eq!(js_number(1e-7), "1e-7");
        assert_eq!(encode(&()).unwrap(), vec![]);
    }
}
