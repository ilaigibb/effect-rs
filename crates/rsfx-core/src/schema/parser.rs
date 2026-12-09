//! Decides whether a JSON value is accepted by a schema, with the rules of Effect's
//! `Schema.toCodecJson` decoder (mirrors `SchemaParser.ts`).
//!
//! Serde builds the Rust value; this module decides acceptance first, so Rust rejects exactly what
//! Effect rejects even where serde would be more lenient (a `null` for an optional key, a missing
//! nullable key, a failed check).

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;

use super::js_regex::JsRegex as Regex;
use serde_json::{Map, Value};

use super::date_time;
use super::js_regex;
use super::representation::{
    Check, Decoding, Document, Element, IndexSignature, LiteralValue, PropertySignature,
    References, Representation,
};

/// Effect check ids the parser enforces. Any other id fails when a parser is built.
pub const SUPPORTED_CHECKS: &[&str] = &[
    "isMinLength",
    "isMaxLength",
    "isLengthBetween",
    "isBetweenLength",
    "isMinCodePoints",
    "isMaxCodePoints",
    "isPattern",
    "isTrimmed",
    "isUUID",
    "isGUID",
    "isULID",
    "isAscii",
    "isBase64",
    "isBase64Url",
    "isStartingWith",
    "isEndingWith",
    "isIncluding",
    "isUppercased",
    "isLowercased",
    "isCapitalized",
    "isUncapitalized",
    "isStringFinite",
    "isStringBigInt",
    "isFinite",
    "isInt",
    "isGreaterThan",
    "isGreaterThanOrEqualTo",
    "isLessThan",
    "isLessThanOrEqualTo",
    "isBetween",
    "isMultipleOf",
    "isUnique",
    "isMinProperties",
    "isMaxProperties",
    "isMinSize",
    "isMaxSize",
    "isGreaterThanBigInt",
    "isGreaterThanOrEqualToBigInt",
    "isLessThanBigInt",
    "isLessThanOrEqualToBigInt",
    "isBetweenBigInt",
];

/// Effect declarations the parser understands, by representation id.
pub const SUPPORTED_DECLARATIONS: &[&str] = &[
    "effect/schema/Option",
    "effect/schema/Redacted",
    "effect/schema/Uint8Array",
    "effect/schema/DateTimeUtc",
    "effect/schema/Date",
    "effect/schema/Json",
    "effect/schema/MutableJson",
    "effect/schema/ReadonlySet",
    "effect/schema/ReadonlyMap",
    "effect/schema/URL",
];

/// Why a value was rejected, or why a schema cannot be checked in Rust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// The value does not satisfy the schema.
    Invalid { path: String, message: String },
    /// The schema uses something rsfx cannot check in Rust.
    Unsupported(String),
    /// Serde could not build or write the Rust value.
    Serde(String),
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { path, message } if path.is_empty() => f.write_str(message),
            Self::Invalid { path, message } => write!(f, "{message}\n  at {path}"),
            Self::Unsupported(message) => write!(f, "unsupported schema: {message}"),
            Self::Serde(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SchemaError {}

/// A compiled schema document that checks JSON values.
#[derive(Debug)]
pub struct Parser {
    document: Document,
    patterns: HashMap<String, Regex>,
}

/// Where a value failed, innermost segment first, and why.
type Issue = (Vec<String>, String);
type Outcome = Result<(), Issue>;
/// A node's value as Effect's parser leaves it. Borrowed only from the input, and only while
/// nothing in it changed, so a container that sees every part borrowed can borrow too.
type Parsed<'a> = Result<Cow<'a, Value>, Issue>;

/// Which way a value crosses: Effect's `catchDecoding` takes part only in decoding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Decode,
    Encode,
}

fn invalid<T>(message: impl Into<String>) -> Result<T, Issue> {
    Err((Vec::new(), message.into()))
}

fn report<T>(outcome: Result<T, Issue>) -> Result<T, SchemaError> {
    outcome.map_err(|(path, message)| SchemaError::Invalid {
        path: path.into_iter().rev().collect(),
        message,
    })
}

fn at<T>(segment: String, outcome: Result<T, Issue>) -> Result<T, Issue> {
    outcome.map_err(|(mut path, message)| {
        path.push(segment);
        (path, message)
    })
}

impl Parser {
    /// Compiles a document. Fails if it uses a check, declaration or pattern Rust cannot enforce.
    pub fn new(document: Document) -> Result<Self, SchemaError> {
        let mut parser = Parser {
            document,
            patterns: HashMap::new(),
        };
        let mut nodes = vec![parser.document.representation.clone()];
        nodes.extend(parser.document.references.values().cloned());
        for node in &nodes {
            parser.prepare(node).map_err(SchemaError::Unsupported)?;
        }
        Ok(parser)
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Checks a JSON value Rust is about to send against the document's root representation, as
    /// Effect's encoder checks it: `catchDecoding` only ever stands in for what arrives.
    pub fn validate(&self, value: &Value) -> Result<(), SchemaError> {
        report(self.check(&self.document.representation, value, Way::Encode))
    }

    /// Effect's decoded form of an accepted value: keys the schema does not declare are dropped,
    /// as Effect drops excess properties, `catchDecoding` stands in for what fails and
    /// `withDecodingDefault` fills what is missing, and each node's checks run on that form.
    /// Serde then sees only what Effect would have kept, so its stricter shapes (externally
    /// tagged enums) and its codecs, which skip checks, agree with Effect.
    pub fn decode(&self, value: &Value) -> Result<Value, SchemaError> {
        report(self.parse(&self.document.representation, value, Way::Decode)).map(Cow::into_owned)
    }

    fn prepare(&mut self, node: &Representation) -> Result<(), String> {
        for check in node.checks() {
            self.prepare_check(check)?;
        }
        match node {
            Representation::Declaration {
                representation,
                type_parameters,
                ..
            } => {
                if !SUPPORTED_DECLARATIONS.contains(&representation.id.as_str()) {
                    return Err(format!(
                        "declaration `{}` has no Rust JSON codec",
                        representation.id
                    ));
                }
                for parameter in type_parameters {
                    self.prepare(parameter)?;
                }
            }
            Representation::Suspend { thunk, .. } => self.prepare(thunk)?,
            Representation::TemplateLiteral { parts, .. } => {
                let source = format!(
                    "^{}$",
                    template_literal_pattern(parts, &self.document.references)?
                );
                if let Entry::Vacant(entry) = self.patterns.entry(source) {
                    let regex = js_regex::compile(entry.key(), "")?;
                    entry.insert(regex);
                }
            }
            Representation::Arrays { elements, rest, .. } => {
                for element in elements {
                    self.prepare(&element.ty)?;
                }
                for item in rest {
                    self.prepare(item)?;
                }
            }
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => {
                for property in property_signatures {
                    self.prepare(&property.ty)?;
                }
                for index in index_signatures {
                    self.prepare(&index.parameter)?;
                    self.prepare(&index.ty)?;
                }
            }
            Representation::Union { types, .. } => {
                for member in types {
                    self.prepare(member)?;
                }
            }
            Representation::Symbol(_) | Representation::UniqueSymbol { .. } => {
                return Err("symbols have no JSON form Rust can share".into());
            }
            _ => {}
        }
        Ok(())
    }

    fn prepare_check(&mut self, check: &Check) -> Result<(), String> {
        match check {
            Check::FilterGroup { checks, .. } => {
                for check in checks {
                    self.prepare_check(check)?;
                }
                Ok(())
            }
            Check::Filter {
                representation,
                annotations,
                ..
            } => {
                let Some(representation) = representation else {
                    let expected = annotations
                        .as_ref()
                        .and_then(|annotations| annotations.get("expected"))
                        .and_then(Value::as_str)
                        .unwrap_or("a custom check");
                    return Err(format!(
                        "check `{expected}` has no representation id; give the Effect filter a `representation` annotation"
                    ));
                };
                let name = representation
                    .id
                    .strip_prefix("effect/schema/")
                    .unwrap_or(&representation.id);
                if !SUPPORTED_CHECKS.contains(&name) {
                    return Err(format!(
                        "check `{}` is not enforced in Rust",
                        representation.id
                    ));
                }
                if name == "isPattern" {
                    let source = representation.payload["source"]
                        .as_str()
                        .unwrap_or_default();
                    let flags = representation.payload["flags"].as_str().unwrap_or_default();
                    let key = pattern_key(source, flags);
                    if let Entry::Vacant(entry) = self.patterns.entry(key) {
                        entry.insert(js_regex::compile(source, flags)?);
                    }
                }
                Ok(())
            }
        }
    }

    /// The member of the root union that Effect picks for `value`: the first whose schema, checks
    /// included, accepts it. `None` when the root is no union or no member accepts.
    pub fn union_member(&self, value: &Value) -> Option<usize> {
        match self.resolve(&self.document.representation) {
            Ok(Representation::Union { types, .. }) => types
                .iter()
                .position(|member| self.check(member, value, Way::Decode).is_ok()),
            _ => None,
        }
    }

    fn resolve<'a>(&'a self, node: &'a Representation) -> Result<&'a Representation, String> {
        let mut node = node;
        loop {
            match node {
                Representation::Reference { reference } => {
                    node = self
                        .document
                        .references
                        .get(reference)
                        .ok_or_else(|| format!("missing reference `{reference}`"))?;
                }
                Representation::Suspend { thunk, .. } => node = thunk,
                other => return Ok(other),
            }
        }
    }

    /// Whether an optional key's value is under `catchDecoding(() => Effect.succeedNone)`, which
    /// leaves a key that fails to decode out, alone or as the member beside `undefined`.
    fn leaves_out(&self, node: &Representation) -> bool {
        let absent = |node: &Representation| {
            self.resolve(node)
                .is_ok_and(|node| node.decoding() == Some(Decoding::Absent))
        };
        absent(node)
            || matches!(self.resolve(node), Ok(Representation::Union { types, .. }) if types.iter().any(absent))
    }

    /// The default `withDecodingDefault` gives a key that is `null`: Effect reads `null` as the
    /// `undefined` beside the schema, unless an earlier member of the union takes `null` itself.
    fn default_for_null<'a>(&'a self, node: &'a Representation) -> Option<&'a Value> {
        let node = self.resolve(node).ok()?;
        let (Decoding::Default(default), Representation::Union { types, .. }) =
            (node.decoding()?, node)
        else {
            return None;
        };
        let taker = types
            .iter()
            .find(|member| self.check(member, &Value::Null, Way::Decode).is_ok())?;
        matches!(self.resolve(taker), Ok(Representation::Undefined(_))).then_some(default)
    }

    fn check(&self, node: &Representation, value: &Value, way: Way) -> Outcome {
        self.parse(node, value, way).map(drop)
    }

    /// Effect's parse: the node's structure builds its value, then the node's checks see it.
    fn parse<'a>(&'a self, node: &'a Representation, value: &'a Value, way: Way) -> Parsed<'a> {
        let node = match self.resolve(node) {
            Ok(node) => node,
            Err(message) => return invalid(message),
        };
        let parsed = self.structure(node, value, way).and_then(|parsed| {
            self.checks(node, &parsed)?;
            Ok(parsed)
        });
        match parsed {
            Err(issue) => match (way, node.decoding()) {
                // `catchDecoding` with a fixed fallback: whatever fails here decodes to the fallback.
                (Way::Decode, Some(Decoding::Fallback(fallback))) => {
                    Ok(Cow::Owned(fallback.clone()))
                }
                _ => Err(issue),
            },
            parsed => parsed,
        }
    }

    fn structure<'a>(&'a self, node: &'a Representation, value: &'a Value, way: Way) -> Parsed<'a> {
        let outcome = match node {
            Representation::Reference { .. } | Representation::Suspend { .. } => {
                unreachable!("resolved")
            }
            Representation::Null(_) | Representation::Undefined(_) | Representation::Void(_) => {
                expect(value.is_null(), "Expected null")
            }
            Representation::Never(_) => invalid("Expected never"),
            Representation::Unknown(_) | Representation::Any(_) => Ok(()),
            Representation::ObjectKeyword(_) => {
                expect(value.is_object() || value.is_array(), "Expected object")
            }
            Representation::String { .. } => expect(value.is_string(), "Expected string"),
            Representation::Number(_) => expect(json_number(value).is_some(), "Expected number"),
            Representation::Boolean(_) => expect(value.is_boolean(), "Expected boolean"),
            Representation::BigInt(_) => expect(
                value.as_str().is_some_and(is_bigint_string),
                "Expected a string representing a bigint",
            ),
            Representation::Symbol(_) | Representation::UniqueSymbol { .. } => {
                invalid("Expected symbol")
            }
            Representation::Literal { literal, .. } => expect(
                literal_matches(literal, value),
                format!("Expected {}", literal_display(literal)),
            ),
            Representation::Enum { enums, .. } => expect(
                enums
                    .iter()
                    .any(|(_, literal)| literal_matches(literal, value)),
                "Expected a value of the enum",
            ),
            Representation::TemplateLiteral { parts, .. } => {
                let Some(text) = value.as_str() else {
                    return invalid("Expected string");
                };
                let source = match template_literal_pattern(parts, &self.document.references) {
                    Ok(pattern) => format!("^{pattern}$"),
                    Err(message) => return invalid(message),
                };
                let matched = self
                    .patterns
                    .get(&source)
                    .is_some_and(|regex| regex.test(text));
                expect(matched, "Expected a string matching the template literal")
            }
            Representation::Arrays { elements, rest, .. } => {
                return self.arrays(elements, rest, value, way);
            }
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => return self.objects(property_signatures, index_signatures, value, way),
            Representation::Union { types, .. } => {
                let mut first_error = None;
                for member in types {
                    match self.parse(member, value, way) {
                        Ok(parsed) => return Ok(parsed),
                        Err(error) => {
                            first_error.get_or_insert(error);
                        }
                    }
                }
                Err(first_error.unwrap_or_else(|| (Vec::new(), "Expected never".into())))
            }
            Representation::Declaration {
                representation,
                type_parameters,
                ..
            } => return self.declaration(&representation.id, type_parameters, value, way),
        };
        outcome.map(|()| Cow::Borrowed(value))
    }

    fn arrays<'a>(
        &'a self,
        elements: &'a [Element],
        rest: &'a [Representation],
        value: &'a Value,
        way: Way,
    ) -> Parsed<'a> {
        let Some(items) = value.as_array() else {
            return invalid("Expected array");
        };
        let mut out = Items::new(items);
        for (index, element) in elements.iter().enumerate() {
            match items.get(index) {
                Some(item) => out.push(at(index.to_string(), self.parse(&element.ty, item, way))?),
                None if element.is_optional => {}
                None => return at(index.to_string(), invalid("Missing key")),
            }
        }
        let Some((rest_item, post)) = rest.split_first() else {
            return match items.len() > elements.len() {
                true => at(elements.len().to_string(), invalid("Unexpected key")),
                false => Ok(out.finish(value)),
            };
        };
        // Missing required elements failed above, so only optional ones can be short here.
        let fixed = elements.len().min(items.len());
        if items.len() < fixed + post.len() {
            return at(items.len().to_string(), invalid("Missing key"));
        }
        let rest_end = items.len() - post.len();
        for (index, item) in items.iter().enumerate().take(rest_end).skip(fixed) {
            out.push(at(index.to_string(), self.parse(rest_item, item, way))?);
        }
        for (offset, post_item) in post.iter().enumerate() {
            let index = rest_end + offset;
            out.push(at(
                index.to_string(),
                self.parse(post_item, &items[index], way),
            )?);
        }
        Ok(out.finish(value))
    }

    fn objects<'a>(
        &'a self,
        properties: &'a [PropertySignature],
        indexes: &'a [IndexSignature],
        value: &'a Value,
        way: Way,
    ) -> Parsed<'a> {
        // Effect's `Struct({})` checks only that the value is not nullish, and keeps no key.
        if properties.is_empty() && indexes.is_empty() {
            return match value {
                Value::Null => invalid("Expected object | array"),
                Value::Object(object) if !object.is_empty() => {
                    Ok(Cow::Owned(Value::Object(Map::new())))
                }
                _ => Ok(Cow::Borrowed(value)),
            };
        }
        let Some(object) = value.as_object() else {
            return invalid("Expected object");
        };
        // Slots are the properties, then the input's keys by position. `None` drops a key.
        let mut changes: Vec<(usize, Option<Value>)> = Vec::new();
        let mut taken = 0;
        for (slot, property) in properties.iter().enumerate() {
            let key = property.name.as_json_key();
            let item = object.get(&key);
            taken += usize::from(item.is_some());
            match item {
                Some(Value::Null)
                    if way == Way::Decode
                        && let Some(default) = self.default_for_null(&property.ty) =>
                {
                    changes.push((slot, Some(default.clone())))
                }
                Some(item) => match self.parse(&property.ty, item, way) {
                    Ok(Cow::Owned(parsed)) => changes.push((slot, Some(parsed))),
                    Ok(Cow::Borrowed(_)) => {}
                    Err(_)
                        if way == Way::Decode
                            && property.is_optional
                            && self.leaves_out(&property.ty) =>
                    {
                        changes.push((slot, None))
                    }
                    Err(issue) => return at(quote(&key), Err(issue)),
                },
                None if property.is_optional => {
                    if way == Way::Decode
                        && let Ok(ty) = self.resolve(&property.ty)
                        && let Some(Decoding::Default(default)) = ty.decoding()
                    {
                        changes.push((slot, Some(default.clone())));
                    }
                }
                None => return at(quote(&key), invalid("Missing key")),
            }
        }
        let is_property = |key: &String| {
            properties
                .iter()
                .any(|property| property.name.as_json_key() == *key)
        };
        // Without index signatures, a key no property took is an excess one.
        if !indexes.is_empty() || taken < object.len() {
            for (position, (key, item)) in object.iter().enumerate() {
                if is_property(key) {
                    continue;
                }
                let key_value = Value::String(key.clone());
                let mut kept = None;
                for index in indexes {
                    if self.check(&index.parameter, &key_value, way).is_ok() {
                        let parsed = at(quote(key), self.parse(&index.ty, item, way))?;
                        kept.get_or_insert(parsed);
                    }
                }
                let slot = properties.len() + position;
                match kept {
                    Some(Cow::Borrowed(_)) => {}
                    Some(Cow::Owned(parsed)) => changes.push((slot, Some(parsed))),
                    None => changes.push((slot, None)),
                }
            }
        }
        if changes.is_empty() {
            return Ok(Cow::Borrowed(value));
        }
        // The same walk again, taking each slot's change or the input's value.
        let mut changes = changes.into_iter().peekable();
        let mut change = |slot: usize| {
            changes
                .next_if(|(at, _)| *at == slot)
                .map(|(_, change)| change)
        };
        let mut out = Map::new();
        for (slot, property) in properties.iter().enumerate() {
            let key = property.name.as_json_key();
            match (change(slot), object.get(&key)) {
                (Some(Some(parsed)), _) => drop(out.insert(key, parsed)),
                (None, Some(item)) => drop(out.insert(key, item.clone())),
                (Some(None), _) | (None, None) => {}
            }
        }
        for (position, (key, item)) in object.iter().enumerate() {
            if is_property(key) {
                continue;
            }
            match change(properties.len() + position) {
                Some(Some(parsed)) => drop(out.insert(key.clone(), parsed)),
                None => drop(out.insert(key.clone(), item.clone())),
                Some(None) => {}
            }
        }
        Ok(Cow::Owned(Value::Object(out)))
    }

    fn declaration<'a>(
        &'a self,
        id: &str,
        parameters: &'a [Representation],
        value: &'a Value,
        way: Way,
    ) -> Parsed<'a> {
        let parameter = |index: usize| {
            parameters
                .get(index)
                .ok_or_else(|| (Vec::new(), format!("{id} needs a type parameter")))
        };
        let outcome = match id {
            "effect/schema/Option" => {
                let Some(object) = value.as_object() else {
                    return invalid("Expected Option");
                };
                return match object.get("_tag").and_then(Value::as_str) {
                    Some("None") if object.len() == 1 => Ok(Cow::Borrowed(value)),
                    Some("None") => Ok(Cow::Owned(serde_json::json!({ "_tag": "None" }))),
                    Some("Some") => match object.get("value") {
                        Some(inner) => {
                            match at(quote("value"), self.parse(parameter(0)?, inner, way))? {
                                Cow::Borrowed(_) if object.len() == 2 => Ok(Cow::Borrowed(value)),
                                inner => Ok(Cow::Owned(
                                    serde_json::json!({ "_tag": "Some", "value": inner }),
                                )),
                            }
                        }
                        None => at(quote("value"), invalid("Missing key")),
                    },
                    _ => invalid("Expected Option"),
                };
            }
            "effect/schema/Redacted" => return self.parse(parameter(0)?, value, way),
            "effect/schema/Uint8Array" => expect(
                value
                    .as_str()
                    .is_some_and(|text| super::types::base64_decode(text).is_some()),
                "Expected a valid Base64 string",
            ),
            "effect/schema/DateTimeUtc" | "effect/schema/Date" => expect(
                value
                    .as_str()
                    .is_some_and(|text| date_time::parse_millis(text).is_some()),
                "Expected a valid date string",
            ),
            "effect/schema/Json" | "effect/schema/MutableJson" => Ok(()),
            "effect/schema/ReadonlySet" => {
                let Some(items) = value.as_array() else {
                    return invalid("Expected array");
                };
                let item = parameter(0)?;
                let mut out = Items::new(items);
                for (index, value) in items.iter().enumerate() {
                    out.push(at(index.to_string(), self.parse(item, value, way))?);
                }
                return Ok(out.finish(value));
            }
            "effect/schema/ReadonlyMap" => {
                let Some(entries) = value.as_array() else {
                    return invalid("Expected array");
                };
                let (key, item) = (parameter(0)?, parameter(1)?);
                let mut out = Items::new(entries);
                for (index, entry) in entries.iter().enumerate() {
                    let pair = entry.as_array().filter(|pair| pair.len() == 2);
                    let Some(pair) = pair else {
                        return at(index.to_string(), invalid("Expected [key, value]"));
                    };
                    let parsed_key = at(
                        index.to_string(),
                        at("0".into(), self.parse(key, &pair[0], way)),
                    )?;
                    let parsed_item = at(
                        index.to_string(),
                        at("1".into(), self.parse(item, &pair[1], way)),
                    )?;
                    out.push(match (parsed_key, parsed_item) {
                        (Cow::Borrowed(_), Cow::Borrowed(_)) => Cow::Borrowed(entry),
                        (k, v) => Cow::Owned(Value::Array(vec![k.into_owned(), v.into_owned()])),
                    });
                }
                return Ok(out.finish(value));
            }
            "effect/schema/URL" => {
                expect(value.as_str().is_some_and(looks_like_url), "Expected a URL")
            }
            other => invalid(format!("declaration `{other}` has no Rust JSON codec")),
        };
        outcome.map(|()| Cow::Borrowed(value))
    }

    fn checks(&self, node: &Representation, value: &Value) -> Outcome {
        for check in node.checks() {
            self.run_check(node, check, value)?;
        }
        Ok(())
    }

    fn run_check(&self, node: &Representation, check: &Check, value: &Value) -> Outcome {
        match check {
            Check::FilterGroup { checks, .. } => {
                for check in checks {
                    self.run_check(node, check, value)?;
                }
                Ok(())
            }
            Check::Filter {
                representation: None,
                ..
            } => invalid("custom check without a representation"),
            Check::Filter {
                representation: Some(representation),
                ..
            } => {
                let name = representation
                    .id
                    .strip_prefix("effect/schema/")
                    .unwrap_or(&representation.id);
                let subject = Subject::of(node, value);
                let ok = self.evaluate(name, &representation.payload, &subject);
                expect(
                    ok,
                    format!("Expected {}", describe_check(name, &representation.payload)),
                )
            }
        }
    }

    fn evaluate(&self, name: &str, payload: &Value, subject: &Subject<'_>) -> bool {
        let number = |key: &str| payload[key].as_f64().unwrap_or(f64::NAN);
        let text = |key: &str| payload[key].as_str().unwrap_or_default();
        let length = || subject.length();
        match (name, subject) {
            ("isMinLength", _) => {
                length().is_some_and(|length| length as f64 >= number("minLength"))
            }
            ("isMaxLength", _) => {
                length().is_some_and(|length| length as f64 <= number("maxLength"))
            }
            ("isLengthBetween" | "isBetweenLength", _) => length().is_some_and(|length| {
                length as f64 >= number("minimum") && length as f64 <= number("maximum")
            }),
            ("isMinCodePoints", Subject::Text(s)) => {
                s.chars().count() as f64 >= number("minCodePoints")
            }
            ("isMaxCodePoints", Subject::Text(s)) => {
                s.chars().count() as f64 <= number("maxCodePoints")
            }
            ("isPattern", Subject::Text(s)) => self
                .patterns
                .get(&pattern_key(text("source"), text("flags")))
                .is_some_and(|regex| regex.test(s)),
            ("isTrimmed", Subject::Text(s)) => js_trim(s) == *s,
            ("isUUID", Subject::Text(s)) => is_uuid(s, payload["version"].as_u64()),
            ("isGUID", Subject::Text(s)) => is_guid(s),
            ("isULID", Subject::Text(s)) => is_ulid(s),
            ("isAscii", Subject::Text(s)) => s.is_ascii(),
            ("isBase64", Subject::Text(s)) => is_base64_shape(s, false),
            ("isBase64Url", Subject::Text(s)) => is_base64_shape(s, true),
            ("isStartingWith", Subject::Text(s)) => s.starts_with(text("startsWith")),
            ("isEndingWith", Subject::Text(s)) => s.ends_with(text("endsWith")),
            ("isIncluding", Subject::Text(s)) => s.contains(text("includes")),
            // JavaScript's `toUpperCase` and `toLowerCase`, which map all of Unicode, as Rust's do.
            ("isUppercased", Subject::Text(s)) => s.to_uppercase() == *s,
            ("isLowercased", Subject::Text(s)) => s.to_lowercase() == *s,
            ("isCapitalized", Subject::Text(s)) => {
                s.chars().next().is_none_or(|c| c.to_uppercase().eq([c]))
            }
            ("isUncapitalized", Subject::Text(s)) => {
                s.chars().next().is_none_or(|c| c.to_lowercase().eq([c]))
            }
            ("isStringFinite", Subject::Text(s)) => is_finite_string(s),
            ("isStringBigInt", Subject::Text(s)) => is_bigint_string(s),
            ("isFinite", Subject::Number(n)) => n.is_finite(),
            ("isInt", Subject::Number(n)) => n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER,
            ("isGreaterThan", Subject::Number(n)) => *n > number("exclusiveMinimum"),
            ("isGreaterThanOrEqualTo", Subject::Number(n)) => *n >= number("minimum"),
            ("isLessThan", Subject::Number(n)) => *n < number("exclusiveMaximum"),
            ("isLessThanOrEqualTo", Subject::Number(n)) => *n <= number("maximum"),
            ("isBetween", Subject::Number(n)) => {
                let lower = match payload["exclusiveMinimum"].as_bool() == Some(true) {
                    true => *n > number("minimum"),
                    false => *n >= number("minimum"),
                };
                let upper = match payload["exclusiveMaximum"].as_bool() == Some(true) {
                    true => *n < number("maximum"),
                    false => *n <= number("maximum"),
                };
                lower && upper
            }
            ("isMultipleOf", Subject::Number(n)) => is_multiple_of(*n, number("divisor").abs()),
            ("isUnique", Subject::Items(items)) => items.iter().enumerate().all(|(index, item)| {
                !items[..index]
                    .iter()
                    .any(|earlier| same_value(earlier, item))
            }),
            ("isMinProperties", Subject::Object(object)) => {
                object.len() as f64 >= number("minProperties")
            }
            ("isMaxProperties", Subject::Object(object)) => {
                object.len() as f64 <= number("maxProperties")
            }
            ("isMinSize", _) => length().is_some_and(|size| size as f64 >= number("minSize")),
            ("isMaxSize", _) => length().is_some_and(|size| size as f64 <= number("maxSize")),
            ("isGreaterThanBigInt", Subject::BigInt(n)) => {
                compare_bigint(n, text("exclusiveMinimum")) == std::cmp::Ordering::Greater
            }
            ("isGreaterThanOrEqualToBigInt", Subject::BigInt(n)) => {
                compare_bigint(n, text("minimum")) != std::cmp::Ordering::Less
            }
            ("isLessThanBigInt", Subject::BigInt(n)) => {
                compare_bigint(n, text("exclusiveMaximum")) == std::cmp::Ordering::Less
            }
            ("isLessThanOrEqualToBigInt", Subject::BigInt(n)) => {
                compare_bigint(n, text("maximum")) != std::cmp::Ordering::Greater
            }
            ("isBetweenBigInt", Subject::BigInt(n)) => {
                let lower = match payload["exclusiveMinimum"].as_bool() == Some(true) {
                    true => compare_bigint(n, text("minimum")) == std::cmp::Ordering::Greater,
                    false => compare_bigint(n, text("minimum")) != std::cmp::Ordering::Less,
                };
                let upper = match payload["exclusiveMaximum"].as_bool() == Some(true) {
                    true => compare_bigint(n, text("maximum")) == std::cmp::Ordering::Less,
                    false => compare_bigint(n, text("maximum")) != std::cmp::Ordering::Greater,
                };
                lower && upper
            }
            _ => false,
        }
    }
}

/// Parsed items, copied out of the input only once one of them changes. Takes every item in order.
struct Items<'a> {
    input: &'a [Value],
    seen: usize,
    out: Option<Vec<Value>>,
}

impl<'a> Items<'a> {
    fn new(input: &'a [Value]) -> Self {
        Self {
            input,
            seen: 0,
            out: None,
        }
    }

    fn push(&mut self, item: Cow<'a, Value>) {
        let (input, seen) = (self.input, self.seen);
        self.seen += 1;
        match (item, &mut self.out) {
            (Cow::Borrowed(_), None) => {}
            (Cow::Borrowed(item), Some(out)) => out.push(item.clone()),
            (Cow::Owned(item), out) => out
                .get_or_insert_with(|| {
                    let mut out = Vec::with_capacity(input.len());
                    out.extend_from_slice(&input[..seen]);
                    out
                })
                .push(item),
        }
    }

    fn finish(self, value: &'a Value) -> Cow<'a, Value> {
        self.out
            .map_or(Cow::Borrowed(value), |out| Cow::Owned(Value::Array(out)))
    }
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The value a check sees: Effect runs checks on the decoded value of the node they sit on.
enum Subject<'a> {
    Text(&'a str),
    Number(f64),
    BigInt(&'a str),
    Items(Vec<&'a Value>),
    Object(&'a Map<String, Value>),
    /// A `Uint8Array`'s byte count; its padded base64 was checked before any check runs.
    Bytes(usize),
    Other,
}

impl<'a> Subject<'a> {
    fn of(node: &Representation, value: &'a Value) -> Self {
        match (node, value) {
            (Representation::BigInt(_), Value::String(text)) => Subject::BigInt(text),
            (Representation::Number(_), value) => {
                json_number(value).map_or(Subject::Other, Subject::Number)
            }
            (Representation::Declaration { representation, .. }, Value::Array(items))
                if representation.id == "effect/schema/ReadonlyMap"
                    || representation.id == "effect/schema/ReadonlySet" =>
            {
                Subject::Items(items.iter().collect())
            }
            (Representation::Declaration { representation, .. }, Value::String(text))
                if representation.id == "effect/schema/Uint8Array" =>
            {
                let padding = text.bytes().rev().take_while(|byte| *byte == b'=').count();
                Subject::Bytes(text.len() / 4 * 3 - padding)
            }
            (_, Value::String(text)) => Subject::Text(text),
            (_, Value::Number(number)) => number.as_f64().map_or(Subject::Other, Subject::Number),
            (_, Value::Array(items)) => Subject::Items(items.iter().collect()),
            (_, Value::Object(object)) => Subject::Object(object),
            _ => Subject::Other,
        }
    }

    /// `.length` in JavaScript: UTF-16 code units for strings.
    fn length(&self) -> Option<usize> {
        match self {
            Subject::Text(text) => Some(text.encode_utf16().count()),
            Subject::Items(items) => Some(items.len()),
            Subject::Bytes(length) => Some(*length),
            _ => None,
        }
    }
}

fn expect(ok: bool, message: impl Into<String>) -> Outcome {
    if ok { Ok(()) } else { invalid(message) }
}

fn quote(key: &str) -> String {
    format!("[{}]", serde_json::to_string(key).unwrap_or_default())
}

fn pattern_key(source: &str, flags: &str) -> String {
    format!("/{source}/{flags}")
}

/// Effect's JSON number: a JSON number, or the strings it uses for non-finite numbers.
pub(crate) fn json_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => match text.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            _ => None,
        },
        _ => None,
    }
}

fn literal_matches(literal: &LiteralValue, value: &Value) -> bool {
    match (literal, value) {
        (LiteralValue::String(expected), Value::String(actual)) => expected == actual,
        (LiteralValue::Number(expected), Value::Number(actual)) => {
            actual.as_f64() == Some(*expected)
        }
        (LiteralValue::Boolean(expected), Value::Bool(actual)) => expected == actual,
        (LiteralValue::Bigint(expected), Value::String(actual)) => {
            is_bigint_string(actual)
                && compare_bigint(actual, expected) == std::cmp::Ordering::Equal
        }
        _ => false,
    }
}

/// Effect's `Equal.equals` on decoded JSON: numbers by value, so `1` and `1.0` are one value,
/// and arrays and objects by their contents.
fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| same_value(l, r))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, l)| right.get(key).is_some_and(|r| same_value(l, r)))
        }
        _ => left == right,
    }
}

fn literal_display(literal: &LiteralValue) -> String {
    match literal {
        LiteralValue::String(text) => serde_json::to_string(text).unwrap_or_default(),
        LiteralValue::Number(number) => number.to_string(),
        LiteralValue::Boolean(boolean) => boolean.to_string(),
        LiteralValue::Bigint(digits) => format!("{digits}n"),
    }
}

fn describe_check(name: &str, payload: &Value) -> String {
    match payload {
        Value::Null => name.to_string(),
        payload => format!("{name} {payload}"),
    }
}

fn is_bigint_string(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Compares two decimal integer strings by value.
pub(crate) fn compare_bigint(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let split = |text: &str| -> (bool, String) {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, text),
        };
        let digits = digits.trim_start_matches('0');
        (negative && !digits.is_empty(), digits.to_string())
    };
    let (left_negative, left_digits) = split(left);
    let (right_negative, right_digits) = split(right);
    let magnitude = left_digits
        .len()
        .cmp(&right_digits.len())
        .then_with(|| left_digits.cmp(&right_digits));
    match (left_negative, right_negative) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => magnitude,
        (true, true) => magnitude.reverse(),
    }
}

fn is_finite_string(text: &str) -> bool {
    let rest = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(index) => (&rest[..index], Some(&rest[index + 1..])),
        None => (rest, None),
    };
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let mantissa_ok = match mantissa.split_once('.') {
        Some((whole, fraction)) => (whole.is_empty() || digits(whole)) && digits(fraction),
        None => digits(mantissa),
    };
    let exponent_ok = exponent
        .is_none_or(|exponent| digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent)));
    mantissa_ok && exponent_ok
}

/// `String.prototype.trim`, which strips JavaScript whitespace and line terminators.
fn js_trim(text: &str) -> &str {
    let is_js_space = |c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200A}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202F}'
                    | '\u{205F}'
                    | '\u{3000}'
                    | '\u{FEFF}'
        )
    };
    text.trim_matches(is_js_space)
}

fn is_hex_group(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn uuid_groups(text: &str) -> Option<[&str; 5]> {
    let groups: Vec<&str> = text.split('-').collect();
    let groups: [&str; 5] = groups.try_into().ok()?;
    let lengths = [8, 4, 4, 4, 12];
    groups
        .iter()
        .zip(lengths)
        .all(|(group, length)| is_hex_group(group, length))
        .then_some(groups)
}

fn is_uuid(text: &str, version: Option<u64>) -> bool {
    let Some(groups) = uuid_groups(text) else {
        return false;
    };
    let version_digit = groups[2].as_bytes()[0];
    let variant = groups[3].as_bytes()[0].to_ascii_lowercase();
    let standard = matches!(variant, b'8' | b'9' | b'a' | b'b');
    match version {
        Some(version) => version_digit == b'0' + version as u8 && standard,
        None => {
            (matches!(version_digit, b'1'..=b'8') && standard)
                || text == "00000000-0000-0000-0000-000000000000"
                || text.eq_ignore_ascii_case("ffffffff-ffff-ffff-ffff-ffffffffffff")
        }
    }
}

fn is_guid(text: &str) -> bool {
    uuid_groups(text).is_some()
}

fn is_ulid(text: &str) -> bool {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZabcdefghjkmnpqrstvwxyz";
    text.len() == 26
        && matches!(text.as_bytes()[0], b'0'..=b'7')
        && text.bytes().all(|byte| ALPHABET.contains(&byte))
}

fn is_base64_shape(text: &str, url: bool) -> bool {
    let body = text.trim_end_matches('=');
    let padding = text.len() - body.len();
    let alphabet_ok = body.bytes().all(|byte| {
        byte.is_ascii_alphanumeric()
            || if url {
                byte == b'-' || byte == b'_'
            } else {
                byte == b'+' || byte == b'/'
            }
    });
    // Base64url may leave its padding out, but never a lone character.
    let length_ok = match (url, padding) {
        (true, 0) => text.len() % 4 != 1,
        _ => text.len().is_multiple_of(4),
    };
    alphabet_ok && padding <= 2 && length_ok
}

fn looks_like_url(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `Number.remainder(n, divisor) === 0`. Two integers divide as floats, as in Effect; otherwise
/// Effect scales both to integers by one power of ten from their shortest decimal forms, which
/// this follows exactly at any size.
fn is_multiple_of(n: f64, divisor: f64) -> bool {
    if !n.is_finite() || !divisor.is_finite() || divisor == 0.0 {
        return false;
    }
    let (n, divisor) = (n.abs(), divisor.abs());
    if n.fract() == 0.0 && divisor.fract() == 0.0 {
        return n % divisor == 0.0;
    }
    if n == 0.0 {
        return true;
    }
    let n_exponent = match n.fract() == 0.0 {
        true => 0,
        false => scientific(n).1,
    };
    let (d_digits, d_exponent) = match divisor.fract() == 0.0 {
        true => (0, 0),
        false => scientific(divisor),
    };
    if d_exponent <= n_exponent {
        // The divisor is the fraction: `n * 10^k` reduces modulo its digits, below 10^17.
        let n = match n.fract() == 0.0 {
            true => integer_mod(n, d_digits),
            false => scientific(n).0 % d_digits,
        };
        let scale = pow_mod(10, (n_exponent - d_exponent) as u32, d_digits);
        return (n * scale).is_multiple_of(d_digits);
    }
    // `n` is the fraction: its digits, below 10^17, divide only by a scaled divisor no larger.
    let (n_digits, n_exponent) = scientific(n);
    let divisor = match divisor.fract() == 0.0 {
        true if divisor < 1e30 => divisor as u128,
        true => return false,
        false => d_digits,
    };
    10u128
        .checked_pow((d_exponent - n_exponent) as u32)
        .and_then(|scale| divisor.checked_mul(scale))
        .is_some_and(|divisor| n_digits.is_multiple_of(divisor))
}

/// A fraction's shortest decimal form as `digits * 10^exponent`, like Effect's
/// `toScientificInteger`.
fn scientific(value: f64) -> (u128, i32) {
    let text = format!("{value:e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exponent: i32 = exponent.parse().unwrap_or(0);
    (
        digits.parse().unwrap_or(0),
        exponent - digits.len() as i32 + 1,
    )
}

/// A positive integral float modulo `modulus` (below 2^57): its mantissa times a power of two.
fn integer_mod(value: f64, modulus: u128) -> u128 {
    let bits = value.to_bits();
    let mantissa = u128::from((bits & ((1 << 52) - 1)) | (1 << 52));
    let shift = ((bits >> 52) & 0x7ff) as i32 - 1075;
    match shift < 0 {
        true => (mantissa >> -shift) % modulus,
        false => mantissa % modulus * pow_mod(2, shift as u32, modulus) % modulus,
    }
}

/// `base^exponent mod modulus`, for a modulus below 2^57 so each product fits.
fn pow_mod(base: u128, mut exponent: u32, modulus: u128) -> u128 {
    let (mut base, mut out) = (base % modulus, 1 % modulus);
    while exponent > 0 {
        if exponent & 1 == 1 {
            out = out * base % modulus;
        }
        base = base * base % modulus;
        exponent >>= 1;
    }
    out
}

/// The JavaScript pattern a template literal's parts must match.
fn template_literal_pattern(
    parts: &[Representation],
    references: &References,
) -> Result<String, String> {
    let mut pattern = String::new();
    for part in parts {
        pattern.push_str(&template_part_pattern(part, references)?);
    }
    Ok(pattern)
}

fn template_part_pattern(part: &Representation, references: &References) -> Result<String, String> {
    Ok(match part {
        Representation::Reference { reference } => {
            let target = references
                .get(reference)
                .ok_or_else(|| format!("missing reference `{reference}`"))?;
            template_part_pattern(target, references)?
        }
        Representation::Literal { literal, .. } => escape_js(&match literal {
            LiteralValue::String(text) => text.clone(),
            LiteralValue::Number(number) => number.to_string(),
            LiteralValue::Boolean(boolean) => boolean.to_string(),
            LiteralValue::Bigint(digits) => digits.clone(),
        }),
        Representation::String { .. } => r"[\s\S]*?".into(),
        Representation::Number(_) => {
            r"(?:[+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[Ee][+-]?\d+)?|Infinity|-Infinity|NaN)".into()
        }
        Representation::BigInt(_) => r"-?\d+".into(),
        Representation::Boolean(_) => "(?:true|false)".into(),
        Representation::TemplateLiteral { parts, .. } => {
            format!("(?:{})", template_literal_pattern(parts, references)?)
        }
        Representation::Union { types, .. } => {
            let members: Result<Vec<String>, String> = types
                .iter()
                .map(|member| template_part_pattern(member, references))
                .collect();
            format!("(?:{})", members?.join("|"))
        }
        other => return Err(format!("template literal part {other:?} is not supported")),
    })
}

fn escape_js(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if r"\^$.*+?()[]{}|/-".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
