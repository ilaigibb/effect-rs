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

use std::fmt;

use rsfx::json::number_to_string;
use rsfx::schema::{self, LiteralValue, Parser, References, Representation, Schema};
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

/// Headers as Node presents them to Effect: lowercase names, repeated values joined.
pub(crate) fn header_pairs(headers: &http::HeaderMap) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for name in headers.keys() {
        let separator = if name == http::header::COOKIE {
            "; "
        } else {
            ", "
        };
        let value = headers
            .get_all(name)
            .iter()
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
            .collect::<Vec<_>>()
            .join(separator);
        pairs.push((name.as_str().to_owned(), value));
    }
    pairs
}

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
    let parser = schema::parser::<T>().map_err(|error| Error(error.to_string()))?;
    let tree = Tree {
        parser: &parser,
        references: &parser.document().references,
    };
    let json = tree.record(&parser.document().representation, &entries);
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

/// A string tree read through one document: a field's strings become the JSON value of the first
/// candidate its schema accepts, as Effect tries a union's members in turn.
struct Tree<'a> {
    parser: &'a Parser,
    references: &'a References,
}

impl Tree<'_> {
    /// The record as the JSON the schema's codec reads. The schema itself reports what is wrong.
    fn record(&self, node: &Representation, entries: &[(&str, Vec<&str>)]) -> Value {
        let node = resolve(node, self.references);
        match node {
            Representation::Void(_) | Representation::Undefined(_) => return Value::Null,
            Representation::Union { types, .. } => {
                return self.first(
                    types
                        .iter()
                        .map(|member| (member, self.record(member, entries))),
                );
            }
            _ => {}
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
                Some(field) => self.leaves(field, values),
                None => strings(values),
            };
            object.insert((*key).to_owned(), value);
        }
        Value::Object(object)
    }

    /// One field's values: a list for a list type, else the single value. A union with a list
    /// member takes many values as the list, and one value as the list when no other member
    /// accepts it.
    fn leaves(&self, node: &Representation, values: &[&str]) -> Value {
        let node = resolve(node, self.references);
        match node {
            Representation::Arrays { elements, rest, .. } => Value::Array(
                values
                    .iter()
                    .enumerate()
                    .map(|(at, value)| {
                        let item = elements.get(at).map(|element| &element.ty).or(rest.first());
                        item.map_or_else(
                            || Value::String((*value).to_owned()),
                            |item| self.leaf(item, value),
                        )
                    })
                    .collect(),
            ),
            Representation::Union { types, .. } => {
                let list = types.iter().find(|member| {
                    matches!(
                        resolve(member, self.references),
                        Representation::Arrays { .. }
                    )
                });
                match (values, list) {
                    ([one], Some(list)) => {
                        let scalar = self.leaf(node, one);
                        match self.parser.accepts(node, &scalar) {
                            true => scalar,
                            false => self.leaves(list, values),
                        }
                    }
                    ([one], None) => self.leaf(node, one),
                    (many, Some(list)) => self.leaves(list, many),
                    (many, None) => strings(many),
                }
            }
            _ => match values {
                [one] => self.leaf(node, one),
                many => strings(many),
            },
        }
    }

    /// One string as the JSON value of `node`'s encoded form, or the string when it is none.
    fn leaf(&self, node: &Representation, text: &str) -> Value {
        let node = resolve(node, self.references);
        let coerced = match node {
            Representation::Number(_) => number(text),
            Representation::Boolean(_) => boolean(text),
            // Effect's string tree reads a literal as its exact spelling: `1`, never `+1`.
            Representation::Literal { literal, .. } => match literal {
                LiteralValue::Number(value) if number_to_string(*value) == text => {
                    serde_json::Number::from_f64(*value).map(Value::Number)
                }
                LiteralValue::Boolean(_) => boolean(text),
                _ => None,
            },
            Representation::Union { types, .. } => {
                let scalar = |member: &&Representation| {
                    matches!(
                        resolve(member, self.references),
                        Representation::Boolean(_)
                            | Representation::Number(_)
                            | Representation::Literal {
                                literal: LiteralValue::Boolean(_) | LiteralValue::Number(_),
                                ..
                            }
                    )
                };
                let ordered = types
                    .iter()
                    .filter(scalar)
                    .chain(types.iter().filter(|member| !scalar(member)));
                Some(self.first(ordered.map(|member| (member, self.leaf(member, text)))))
            }
            _ => None,
        };
        coerced.unwrap_or_else(|| Value::String(text.to_owned()))
    }

    /// The first candidate its member accepts. When none does, the first that is not a string,
    /// else the first, so the schema reports the error.
    fn first<'n>(&self, candidates: impl Iterator<Item = (&'n Representation, Value)>) -> Value {
        let candidates: Vec<(&Representation, Value)> = candidates.collect();
        let accepted = candidates
            .iter()
            .position(|(member, value)| self.parser.accepts(member, value));
        let at = accepted.unwrap_or_else(|| {
            candidates
                .iter()
                .position(|(_, value)| !value.is_string())
                .unwrap_or(0)
        });
        candidates
            .into_iter()
            .nth(at)
            .map_or(Value::Null, |(_, value)| value)
    }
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
        // `1e999` is a finite spelling of Infinity, which JSON carries as its string.
        if !value.is_finite() {
            return Some(Value::String(number_to_string(value)));
        }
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

    #[derive(Debug, PartialEq, Deserialize, Serialize, Schema)]
    #[serde(untagged)]
    enum IdOrName {
        Id(i32),
        Name(String),
    }

    #[derive(Debug, PartialEq, Deserialize, Serialize, Schema)]
    struct Unions {
        key: IdOrName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tags: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(optional_key)]
        one: Option<rsfx::schema::IntLiteral<1>>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "rsfx::schema::number"
        )]
        #[schema(optional_key)]
        ratio: Option<f64>,
    }

    #[test]
    fn a_union_takes_the_first_member_its_schema_accepts() {
        let key = |text: &str| decode::<Unions>(&pairs(&[("key", text)])).map(|q| q.key);
        assert_eq!(key("7"), Ok(IdOrName::Id(7)));
        assert_eq!(key("1.5"), Ok(IdOrName::Name("1.5".into())));
        let tags = |list: &[(&str, &str)]| decode::<Unions>(&pairs(list)).map(|q| q.tags);
        assert_eq!(
            tags(&[("key", "a"), ("tags", "x")]),
            Ok(Some(vec!["x".into()]))
        );
        assert_eq!(
            tags(&[("key", "a"), ("tags", "x"), ("tags", "y")]),
            Ok(Some(vec!["x".into(), "y".into()]))
        );
    }

    #[test]
    fn literals_and_large_numbers_read_as_effect_spells_them() {
        let one = |text: &str| decode::<Unions>(&pairs(&[("key", "a"), ("one", text)])).is_ok();
        assert!(one("1"));
        assert!(!one("+1"));
        assert!(!one("1e0"));
        let ratio = decode::<Unions>(&pairs(&[("key", "a"), ("ratio", "1e999")]));
        assert_eq!(ratio.map(|q| q.ratio), Ok(Some(f64::INFINITY)));
    }

    #[derive(Debug, PartialEq, Deserialize, Serialize, Schema)]
    #[serde(untagged)]
    enum Either {
        Count { n: i32 },
        Flag { b: bool },
    }

    #[test]
    fn a_union_of_records_reads_each_through_its_member() {
        assert_eq!(
            decode::<Either>(&pairs(&[("n", "1")])),
            Ok(Either::Count { n: 1 })
        );
        assert_eq!(
            decode::<Either>(&pairs(&[("b", "true")])),
            Ok(Either::Flag { b: true })
        );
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
