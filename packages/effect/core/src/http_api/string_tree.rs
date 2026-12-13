//! Params, query, headers and form payloads travel as a "string tree": a record whose values are
//! strings or lists of strings. This module decodes one through a type's schema with the rules of
//! Effect's `Schema.toCodecStringTree` (as `HttpApiEndpoint` applies it), and encodes one back.
//!
//! - numbers parse from the finite-number pattern (`+2`, `1e0`, `.5`; not `0x1` or ` 1`), and
//!   also `Infinity`, `-Infinity` and `NaN`, which the schema's checks may then reject.
//! - booleans are exactly `true` or `false`.
//! - a list takes one value or many; a scalar given many values fails.
//! - a union tries its boolean and number members first, as Effect orders them.
//! - an absent key is an absent field.

use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use rsfx::json::number_to_string;
use rsfx::schema::{self, Document, LiteralValue, References, Representation, Schema};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Decodes `pairs` (repeated keys become lists) through `T`'s schema.
pub fn decode<T: Schema + DeserializeOwned + 'static>(
    pairs: &[(String, String)],
) -> Result<T, Error> {
    let mut entries: Vec<(&str, Vec<&str>)> = Vec::new();
    for (key, value) in pairs {
        match entries.iter_mut().find(|(k, _)| k == key) {
            Some((_, values)) => values.push(value),
            None => entries.push((key, vec![value])),
        }
    }
    let document = document::<T>();
    let json = record(&document.representation, &document.references, &entries);
    schema::decode(json).map_err(|error| Error(error.to_string()))
}

/// Encodes `value` (a struct, a map, or `()`) through its schema into pairs. Absent and `null`
/// fields are left out, lists repeat their key, and nested objects are rejected because Effect's
/// server cannot read them back.
pub fn encode<T: Schema + Serialize + 'static>(value: &T) -> Result<Vec<(String, String)>, Error> {
    let json = schema::encode(value).map_err(|error| Error(error.to_string()))?;
    let fields = match json {
        Value::Null => return Ok(Vec::new()),
        Value::Object(fields) => fields,
        other => return Err(Error(format!("expected a struct of fields, got {other}"))),
    };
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
                Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), number_to_string),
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

/// `T`'s document, built once per type: every request decodes through it.
fn document<T: Schema + 'static>() -> Arc<Document> {
    static DOCUMENTS: OnceLock<Mutex<HashMap<TypeId, Arc<Document>>>> = OnceLock::new();
    let documents = DOCUMENTS.get_or_init(Default::default);
    let mut documents = documents.lock().unwrap_or_else(|e| e.into_inner());
    documents
        .entry(TypeId::of::<T>())
        .or_insert_with(|| Arc::new(schema::document::<T>()))
        .clone()
}

fn resolve<'a>(mut node: &'a Representation, references: &'a References) -> &'a Representation {
    loop {
        node = match node {
            Representation::Reference { reference } => match references.get(reference) {
                Some(target) => target,
                None => return node,
            },
            Representation::Suspend { thunk, .. } => thunk,
            _ => return node,
        };
    }
}

/// The record as the JSON the schema's codec reads. The schema itself reports what is wrong.
fn record(node: &Representation, references: &References, entries: &[(&str, Vec<&str>)]) -> Value {
    let node = resolve(node, references);
    if let Representation::Void(_) | Representation::Undefined(_) = node {
        return Value::Null;
    }
    let mut object = Map::new();
    for (key, values) in entries {
        let field = match node {
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => property_signatures
                .iter()
                .find(|property| property.name.as_json_key() == *key)
                .map(|property| &property.ty)
                .or_else(|| index_signatures.first().map(|index| &index.ty)),
            _ => None,
        };
        let value = match field {
            Some(field) => leaves(field, references, values),
            None => strings(values),
        };
        object.insert((*key).to_owned(), value);
    }
    Value::Object(object)
}

fn strings(values: &[&str]) -> Value {
    match values {
        [one] => Value::String((*one).to_owned()),
        many => Value::Array(
            many.iter()
                .map(|value| Value::String((*value).to_owned()))
                .collect(),
        ),
    }
}

/// One field's values: a list for a list type, else the single value.
fn leaves(node: &Representation, references: &References, values: &[&str]) -> Value {
    let node = resolve(node, references);
    match node {
        Representation::Arrays { elements, rest, .. } => Value::Array(
            values
                .iter()
                .enumerate()
                .map(|(at, value)| {
                    let item = elements.get(at).map(|element| &element.ty).or(rest.first());
                    item.map_or_else(
                        || Value::String((*value).to_owned()),
                        |item| leaf(item, references, value),
                    )
                })
                .collect(),
        ),
        Representation::Union { types, .. } if values.len() > 1 => {
            let list = types.iter().find(|member| {
                matches!(resolve(member, references), Representation::Arrays { .. })
            });
            match list {
                Some(list) => leaves(list, references, values),
                None => strings(values),
            }
        }
        _ => match values {
            [one] => leaf(node, references, one),
            many => strings(many),
        },
    }
}

/// One string as the JSON value of `node`'s encoded form, or the string when it is none.
fn leaf(node: &Representation, references: &References, text: &str) -> Value {
    let node = resolve(node, references);
    let coerced = match node {
        Representation::Number(_) => number(text),
        Representation::Boolean(_) => boolean(text),
        Representation::Literal { literal, .. } => match literal {
            LiteralValue::Number(_) => number(text),
            LiteralValue::Boolean(_) => boolean(text),
            LiteralValue::String(_) | LiteralValue::Bigint(_) => None,
        },
        Representation::Union { types, .. } => {
            let scalar = |member: &&Representation| {
                matches!(
                    resolve(member, references),
                    Representation::Boolean(_)
                        | Representation::Number(_)
                        | Representation::Literal {
                            literal: LiteralValue::Boolean(_) | LiteralValue::Number(_),
                            ..
                        }
                )
            };
            types
                .iter()
                .filter(scalar)
                .chain(types.iter().filter(|member| !scalar(member)))
                .map(|member| leaf(member, references, text))
                .find(|value| !value.is_string())
        }
        _ => None,
    };
    coerced.unwrap_or_else(|| Value::String(text.to_owned()))
}

fn boolean(text: &str) -> Option<Value> {
    match text {
        "true" => Some(Value::Bool(true)),
        "false" => Some(Value::Bool(false)),
        _ => None,
    }
}

/// A number as Effect's JSON codec writes it: non-finite ones as their strings.
fn number(text: &str) -> Option<Value> {
    if is_finite_pattern(text) {
        let value = text.parse::<f64>().ok()?;
        // As JSON text would read it: an integral value is an integer to serde.
        if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
            return Some(Value::Number((value as i64).into()));
        }
        return serde_json::Number::from_f64(value).map(Value::Number);
    }
    matches!(text, "Infinity" | "-Infinity" | "NaN").then(|| Value::String(text.to_owned()))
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

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;

    #[derive(Debug, PartialEq, Deserialize, Serialize, Schema)]
    struct Query {
        #[schema(safe_int)]
        id: i64,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "rsfx::schema::number"
        )]
        #[schema(optional_key)]
        ratio: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(optional_key)]
        flag: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(optional_key)]
        tag: Option<Vec<String>>,
        #[serde(rename = "x-name", default, skip_serializing_if = "Option::is_none")]
        #[schema(optional_key)]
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
        for bad in ["1.5", "0x1", " 1", "", "abc", "1.", "Infinity"] {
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
        assert_eq!(number_to_string(1.5), "1.5");
        assert_eq!(number_to_string(3.0), "3");
        assert_eq!(number_to_string(1e-7), "1e-7");
        assert_eq!(encode(&()).unwrap(), vec![]);
    }
}
