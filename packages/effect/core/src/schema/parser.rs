//! Decides whether a JSON value is accepted by a schema, with the rules of Effect's
//! `Schema.toCodecJson` decoder, or of the schema itself for JavaScript values (mirrors
//! `SchemaParser.ts`).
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

use super::ast::{self, CandidateIndex};
use super::date_time;
use super::js_regex;
use super::representation::{
    Check, Decoding, Document, Element, IndexSignature, LiteralValue, PropertySignature,
    References, Representation,
};
use crate::json::number_to_string;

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
    /// The value does not satisfy the schema: one issue, or one per member of a union that all
    /// failed, as Effect reports them.
    Invalid(Vec<SchemaIssue>),
    /// The schema uses something rsfx cannot check in Rust.
    Unsupported(String),
    /// Serde could not build or write the Rust value.
    Serde(String),
}

/// Where a value failed and why, as Effect's default formatter writes them: the path as
/// `["key"][0]`, and the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaIssue {
    pub path: String,
    pub message: String,
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(issues) => {
                for (index, issue) in issues.iter().enumerate() {
                    if index > 0 {
                        f.write_str("\n")?;
                    }
                    f.write_str(&issue.message)?;
                    if !issue.path.is_empty() {
                        write!(f, "\n  at {}", issue.path)?;
                    }
                }
                Ok(())
            }
            Self::Unsupported(message) => write!(f, "unsupported schema: {message}"),
            Self::Serde(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SchemaError {}

/// What a parser's input is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Input {
    /// JSON from the wire, as `Schema.toCodecJson(schema)` decodes it.
    Json,
    /// JavaScript's own values, as `schema` itself decodes them: what a SQL driver hands Effect.
    /// JSON can't hold bytes or non-finite numbers, so they come as their JSON codec's strings,
    /// and a string that spells one reads as one.
    Js,
}

/// A compiled schema document that checks JSON values.
#[derive(Debug)]
pub struct Parser {
    input: Input,
    /// Boxed so its nodes keep their addresses, which key `templates` and `unions`.
    document: Box<Document>,
    /// `isPattern` regexes by source, then flags.
    patterns: HashMap<String, HashMap<String, Regex>>,
    /// Template literal regexes by the address of their node in `document`.
    templates: HashMap<usize, Regex>,
    /// Each union's candidate index, by the address of its node in `document`.
    unions: HashMap<usize, CandidateIndex>,
}

/// Where a value failed, innermost segment first, and why: one entry, or one per member of a
/// union that all failed.
type Issue = Vec<(Vec<String>, Cow<'static, str>)>;

/// What Effect's parser makes of a value.
enum Parsed {
    /// The input, unchanged.
    Same,
    /// A new value: a default, a fallback, a dropped key or a canonical spelling.
    Changed(Value),
    /// `undefined`, which an `Undefined` schema reads from JSON's `null`.
    Undefined,
    /// Effect's `missing`: no value, so an optional key or element is left out.
    Missing,
}

/// A parse and the node whose kind its checks see: the member that matched, for a union.
type Step<'n> = Result<(Parsed, &'n Representation), Issue>;

/// Which way a value crosses: Effect's `catchDecoding` and decoding defaults take part only in
/// decoding, and encoding checks a container's input rather than what it writes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Decode,
    /// Decoding inside a declaration's type parameters (`Option`, `Redacted`, ...) or a node with
    /// a decoding default. Effect checks them in their encoded form first, which has no
    /// `catchDecoding`, so one there never sees a failure.
    DecodeDeclared,
    Encode,
}

fn invalid<T>(message: impl Into<Cow<'static, str>>) -> Result<T, Issue> {
    Err(vec![(Vec::new(), message.into())])
}

fn report<T>(outcome: Result<T, Issue>) -> Result<T, SchemaError> {
    outcome.map_err(|issues| {
        let issues = issues.into_iter().map(|(path, message)| SchemaIssue {
            path: path.into_iter().rev().collect(),
            message: message.into_owned(),
        });
        SchemaError::Invalid(issues.collect())
    })
}

fn at<T>(segment: impl FnOnce() -> String, outcome: Result<T, Issue>) -> Result<T, Issue> {
    outcome.map_err(|mut issues| {
        let segment = segment();
        for (path, _) in &mut issues {
            path.push(segment.clone());
        }
        issues
    })
}

impl Parser {
    /// Compiles a document for JSON input. Fails if it uses a check, declaration or pattern Rust
    /// cannot enforce.
    pub fn new(document: Document) -> Result<Self, SchemaError> {
        Self::with_input(document, Input::Json)
    }

    /// [`Parser::new`], for the given input.
    pub fn with_input(document: Document, input: Input) -> Result<Self, SchemaError> {
        let mut parser = Parser {
            input,
            document: Box::new(document),
            patterns: HashMap::new(),
            templates: HashMap::new(),
            unions: HashMap::new(),
        };
        let Parser {
            document,
            patterns,
            templates,
            unions,
            ..
        } = &mut parser;
        let mut prepare = Prepare {
            input,
            references: &document.references,
            patterns,
            templates,
            unions,
        };
        prepare
            .node(&document.representation)
            .and_then(|()| {
                document
                    .references
                    .values()
                    .try_for_each(|node| prepare.node(node))
            })
            .map_err(SchemaError::Unsupported)?;
        Ok(parser)
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Checks a JSON value Rust is about to send against the document's root representation, as
    /// Effect's encoder checks it, and gives it as Effect writes it: dates take Effect's spelling,
    /// which serde's own (chrono's) does not always match. `catchDecoding` only ever stands in for
    /// what arrives, and no key is dropped.
    pub fn encode(&self, value: Value) -> Result<Value, SchemaError> {
        match report(self.parse(&self.document.representation, Some(&value), Way::Encode))? {
            Parsed::Changed(changed) => Ok(changed),
            _ => Ok(value),
        }
    }

    /// Effect's decoded form of an accepted value, as it encodes again: keys the schema does not
    /// declare are dropped, as Effect drops excess properties, `catchDecoding` stands in for what
    /// fails, `withDecodingDefault` fills what is missing, bigints and dates take their canonical
    /// spelling, and each node's checks run on that form. Serde then sees only what Effect would
    /// have kept, so its stricter shapes (externally tagged enums) and its codecs, which skip
    /// checks, agree with Effect. A value nothing changes comes back as it is, without a copy.
    pub fn decode(&self, value: Value) -> Result<Value, SchemaError> {
        match report(self.parse(&self.document.representation, Some(&value), Way::Decode))? {
            Parsed::Same | Parsed::Undefined => Ok(value),
            Parsed::Changed(changed) => Ok(changed),
            Parsed::Missing => report(invalid("Expected a value")),
        }
    }

    /// The member of the root union that Effect picks for `value`: the first candidate whose
    /// schema, checks included, accepts it. `None` when the root is no union or no member accepts.
    pub fn union_member(&self, value: &Value) -> Option<usize> {
        let node = self.resolve(&self.document.representation).ok()?;
        // Codegen makes the enum from the union a fallback holds.
        let node = node.held();
        let Representation::Union { types, .. } = node else {
            return None;
        };
        self.candidates(node, value)
            .into_iter()
            .find(|&index| self.parse(&types[index], Some(value), Way::Decode).is_ok())
    }

    /// A parser for `node` that compiles only the references it reaches, so a schema it never
    /// reaches cannot fail it.
    #[cfg(feature = "codegen")]
    pub(crate) fn reaching(
        node: &Representation,
        references: &References,
    ) -> Result<Self, SchemaError> {
        let mut reached = References::new();
        let mut pending = vec![node.clone()];
        while let Some(mut next) = pending.pop() {
            next.for_each_reference(&mut |reference| {
                if let Some(target) = references.get(reference)
                    && !reached.contains_key(reference)
                {
                    reached.insert(reference.clone(), target.clone());
                    pending.push(target.clone());
                }
            });
        }
        Parser::new(Document {
            representation: node.clone(),
            references: reached,
        })
    }

    /// Whether Effect decodes a present `null` for the root as `undefined`, which only an
    /// `Undefined` member takes, rather than as a value of the root's other members.
    #[cfg(feature = "codegen")]
    pub(crate) fn reads_null_as_undefined(&self) -> bool {
        matches!(
            self.parse(
                &self.document.representation,
                Some(&Value::Null),
                Way::Decode
            ),
            Ok(Parsed::Undefined)
        )
    }

    fn resolve<'n>(&'n self, node: &'n Representation) -> Result<&'n Representation, String> {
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

    /// The members of `union` that `value` can be, in the order Effect's JSON codec tries them.
    fn candidates(&self, union: &Representation, value: &Value) -> Vec<usize> {
        self.unions
            .get(&address(union))
            .map(|index| index.candidates(value))
            .unwrap_or_default()
    }

    /// Effect's issue for a value of the wrong type: the node's `message`, else what it expects.
    fn mismatch<T>(&self, node: &Representation) -> Result<T, Issue> {
        let message = node
            .annotations()
            .and_then(|annotations| annotations.get("message"));
        match message.and_then(Value::as_str) {
            Some(message) => invalid(message.to_string()),
            None => invalid(format!(
                "Expected {}",
                ast::expected(&self.document.references, node, self.input)
            )),
        }
    }

    /// The node's value as it is, if `ok`; else Effect's issue for the wrong type.
    fn same(&self, node: &Representation, ok: bool) -> Result<Parsed, Issue> {
        match ok {
            true => Ok(Parsed::Same),
            false => self.mismatch(node),
        }
    }

    /// Whether a key or element the encoded form may leave out is required once decoded: a
    /// decoding default makes it so, and then a `catchDecoding` that leaves it out fails.
    fn defaulted(&self, node: &Representation) -> bool {
        self.resolve(node)
            .is_ok_and(|node| node.decoding_default().is_some())
    }

    fn parse(
        &self,
        node: &Representation,
        input: Option<&Value>,
        way: Way,
    ) -> Result<Parsed, Issue> {
        self.step(node, input, way).map(|(parsed, _)| parsed)
    }

    /// Effect's parse of one node: `input` is `None` for a missing key or element. The node's
    /// structure builds its value and its checks see it, then a decoding default fills what is
    /// missing or `undefined`, and `catchDecoding` stands in for a failure.
    fn step<'n>(&'n self, node: &'n Representation, input: Option<&Value>, way: Way) -> Step<'n> {
        let node = match self.resolve(node) {
            Ok(node) => node,
            Err(message) => return invalid(message),
        };
        let inner = match (way, node.decoding_default()) {
            (Way::Decode, Some(_)) => Way::DecodeDeclared,
            _ => way,
        };
        let local = match input {
            Some(value) => self.local(node, value, inner),
            None => Ok((Parsed::Missing, node)),
        };
        if way == Way::Encode {
            return local;
        }
        match local {
            Ok((Parsed::Same | Parsed::Changed(_), _)) => local,
            Ok(_) => match node.decoding_default() {
                Some(default) => self.substitute(node, default, way),
                None => local,
            },
            Err(issue) if way == Way::DecodeDeclared => Err(issue),
            Err(issue) => match node.decoding_fallback() {
                Some(Decoding::Fallback(fallback)) => self.substitute(node, fallback, way),
                Some(Decoding::Absent) => Ok((Parsed::Missing, node)),
                _ => Err(issue),
            },
        }
    }

    /// A default or fallback in place of the input. Effect decodes it as it decodes a value, so a
    /// default's own missing keys fill and its checks run.
    fn substitute<'n>(&'n self, node: &'n Representation, value: &Value, way: Way) -> Step<'n> {
        let (parsed, leaf) = self.local(node, value, way)?;
        let parsed = match parsed {
            Parsed::Same | Parsed::Undefined => Parsed::Changed(value.clone()),
            other => other,
        };
        Ok((parsed, leaf))
    }

    /// The node's structure, then its checks: on the decoded value, or, encoding, on the input.
    fn local<'n>(&'n self, node: &'n Representation, value: &Value, way: Way) -> Step<'n> {
        let (parsed, leaf) = self.structure(node, value, way)?;
        let checks = node.checks();
        if !checks.is_empty() {
            let checked = match (&parsed, way) {
                (Parsed::Missing, _) => return Ok((parsed, leaf)),
                (Parsed::Changed(changed), Way::Decode | Way::DecodeDeclared) => changed,
                _ => value,
            };
            self.run_checks(checks, &Subject::of(leaf, checked))?;
        }
        Ok((parsed, leaf))
    }

    fn structure<'n>(&'n self, node: &'n Representation, value: &Value, way: Way) -> Step<'n> {
        let parsed = match node {
            Representation::Reference { .. } | Representation::Suspend { .. } => {
                unreachable!("resolved")
            }
            Representation::Null(_) => self.same(node, value.is_null()),
            Representation::Void(_) if self.input == Input::Js => Ok(Parsed::Same),
            Representation::Undefined(_) if self.input == Input::Js => self.mismatch(node),
            Representation::Undefined(_) | Representation::Void(_) => match value.is_null() {
                true if way != Way::Encode => Ok(Parsed::Undefined),
                ok => same(ok, "Expected null"),
            },
            Representation::Never(_) => self.mismatch(node),
            Representation::Unknown(_) | Representation::Any(_) => Ok(Parsed::Same),
            Representation::ObjectKeyword(_) => {
                self.same(node, value.is_object() || value.is_array())
            }
            Representation::String { .. } => self.same(node, value.is_string()),
            // Effect's JSON codec writes a number that may not be finite as a number or one of
            // three strings, and one checked finite as a number only.
            Representation::Number(_) if self.input == Input::Js => {
                self.same(node, json_number(value).is_some())
            }
            Representation::Number(_) => match (value, ast::is_plain_number(node)) {
                (Value::Number(_), _) => Ok(Parsed::Same),
                (_, true) => self.mismatch(node),
                (Value::String(_), false) if json_number(value).is_some() => Ok(Parsed::Same),
                (Value::String(_), false) => invalid(format!("Expected {}", ast::NON_FINITE)),
                (_, false) => invalid(format!("Expected number | {}", ast::NON_FINITE)),
            },
            Representation::Boolean(_) => self.same(node, value.is_boolean()),
            // No JavaScript value a driver hands over as JSON is a bigint.
            Representation::BigInt(_) if self.input == Input::Js => self.mismatch(node),
            // Effect's JSON codec reads a bigint from a string, checked to spell one.
            Representation::BigInt(_) => match value.as_str() {
                Some(text) if is_bigint_string(text) => Ok(match way {
                    Way::Encode => Parsed::Same,
                    _ => canonical_bigint(text).map_or(Parsed::Same, Parsed::Changed),
                }),
                Some(_) => invalid("Expected a string representing a bigint"),
                None => invalid("Expected string"),
            },
            Representation::Symbol(_) | Representation::UniqueSymbol { .. } => {
                invalid("Expected symbol")
            }
            Representation::Literal { literal, .. } => self.same(
                node,
                literal_matches(literal, value)
                    && !(self.input == Input::Js && matches!(literal, LiteralValue::Bigint(_))),
            ),
            Representation::Enum { enums, .. } => self.same(
                node,
                enums
                    .iter()
                    .any(|(_, literal)| literal_matches(literal, value)),
            ),
            Representation::TemplateLiteral { .. } => match value.as_str() {
                Some(text) => same(
                    self.templates
                        .get(&address(node))
                        .is_some_and(|regex| regex.test(text)),
                    "Expected a string matching template literal parts",
                ),
                None => invalid("Expected string"),
            },
            Representation::Arrays { elements, rest, .. } => match value.as_array() {
                Some(items) => self.arrays(elements, rest, items, way),
                None => self.mismatch(node),
            },
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => match value.as_object() {
                // Effect's `Struct({})` takes any value but null, and keeps it as it is.
                _ if property_signatures.is_empty() && index_signatures.is_empty() => {
                    self.same(node, !value.is_null())
                }
                Some(object) => self.objects(property_signatures, index_signatures, object, way),
                None => self.mismatch(node),
            },
            Representation::Union { types, options, .. } => {
                return self.union(node, types, options.as_ref(), value, way);
            }
            Representation::Declaration {
                representation,
                type_parameters,
                ..
            } => match self.input {
                Input::Json => self.declaration(&representation.id, type_parameters, value, way),
                Input::Js => self.js_declaration(node, &representation.id, value),
            },
        };
        parsed.map(|parsed| (parsed, node))
    }

    /// Effect's union: only the members the input can be are tried, and when every one fails,
    /// each one's issue is reported, or what the union expects when the input can be none.
    fn union<'n>(
        &'n self,
        node: &'n Representation,
        types: &'n [Representation],
        options: Option<&Value>,
        value: &Value,
        way: Way,
    ) -> Step<'n> {
        let one_of = options.is_some_and(|options| options["mode"] == "oneOf");
        let candidates = self.candidates(node, value);
        if candidates.is_empty() {
            return self.mismatch(node);
        }
        let mut issues = Vec::new();
        let mut found = None;
        for index in candidates {
            match self.step(&types[index], Some(value), way) {
                Ok(_) if found.is_some() => return invalid("Expected exactly one member to match"),
                Ok(step) if one_of => found = Some(step),
                Ok(step) => return Ok(step),
                Err(issue) => issues.extend(issue),
            }
        }
        found.ok_or(issues)
    }

    fn arrays(
        &self,
        elements: &[Element],
        rest: &[Representation],
        items: &[Value],
        way: Way,
    ) -> Result<Parsed, Issue> {
        let (fixed, len) = (elements.len(), items.len());
        let Some((rest_item, post)) = rest.split_first() else {
            let mut out = Items::new(items);
            for (index, element) in elements.iter().enumerate() {
                let parsed = self.parse(&element.ty, items.get(index), way);
                out.push(
                    index,
                    element.is_optional && !self.defaulted(&element.ty),
                    at(|| index_segment(index), parsed)?,
                )?;
            }
            // Effect looks for excess items once the elements are done.
            if len > fixed {
                return at(
                    || index_segment(fixed),
                    invalid("Expected no excess property"),
                );
            }
            return Ok(out.finish());
        };
        // As Effect's parser walks a tuple with a rest: `post` takes the last items.
        let tail = fixed.max(len.saturating_sub(post.len()));
        let end = len.max(fixed + post.len());
        let mut out = Items::new(items);
        for index in 0..end {
            let (item, optional) = match elements.get(index) {
                Some(element) => (
                    &element.ty,
                    element.is_optional && !self.defaulted(&element.ty),
                ),
                None if index >= tail => (&post[index - tail], false),
                None => (rest_item, false),
            };
            let parsed = self.parse(item, items.get(index), way);
            out.push(index, optional, at(|| index_segment(index), parsed)?)?;
        }
        Ok(out.finish())
    }

    fn objects(
        &self,
        properties: &[PropertySignature],
        indexes: &[IndexSignature],
        object: &Map<String, Value>,
        way: Way,
    ) -> Result<Parsed, Issue> {
        // Slots are the properties, then the input's keys by position. `None` drops a key.
        let mut changes: Vec<(usize, Option<Value>)> = Vec::new();
        let mut taken = 0;
        for (slot, property) in properties.iter().enumerate() {
            let key = property.name.as_json_key();
            let item = object.get(key.as_ref());
            taken += usize::from(item.is_some());
            let parsed = at(|| quote(&key), self.parse(&property.ty, item, way))?;
            match (parsed, item) {
                (Parsed::Missing, _) if !property.is_optional || self.defaulted(&property.ty) => {
                    return at(|| quote(&key), invalid("Missing key"));
                }
                (Parsed::Missing, Some(_)) => changes.push((slot, None)),
                (Parsed::Changed(parsed), _) => changes.push((slot, Some(parsed))),
                _ => {}
            }
        }
        let is_property = |key: &str| {
            properties
                .iter()
                .any(|property| property.name.as_json_key() == key)
        };
        // Without index signatures, a key no property took is an excess one. Effect runs every
        // index signature a key matches, a declared key's too, and keeps the last value.
        if !indexes.is_empty() || taken < object.len() {
            for (position, (key, item)) in object.iter().enumerate() {
                let mut kept = None;
                for index in indexes {
                    if self.key_matches(&index.parameter, key) {
                        match at(|| quote(key), self.parse(&index.ty, Some(item), way))? {
                            Parsed::Missing => {}
                            parsed => kept = Some(parsed),
                        }
                    }
                }
                if is_property(key) {
                    continue;
                }
                let slot = properties.len() + position;
                match kept {
                    Some(Parsed::Changed(parsed)) => changes.push((slot, Some(parsed))),
                    Some(_) => {}
                    None => changes.push((slot, None)),
                }
            }
        }
        // Encoding respells values, and keeps every key.
        if way == Way::Encode {
            changes.retain(|(_, change)| change.is_some());
        }
        if changes.is_empty() {
            return Ok(Parsed::Same);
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
            match (change(slot), object.get(key.as_ref())) {
                (Some(Some(parsed)), _) => drop(out.insert(key.into_owned(), parsed)),
                (None, Some(item)) => drop(out.insert(key.into_owned(), item.clone())),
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
        Ok(Parsed::Changed(Value::Object(out)))
    }

    /// Whether an index signature takes `key`: its parameter, checks included, accepts the key.
    fn key_matches(&self, parameter: &Representation, key: &str) -> bool {
        let Ok(parameter) = self.resolve(parameter) else {
            return false;
        };
        match parameter {
            Representation::String { checks, .. } => {
                checks.is_empty() || self.run_checks(checks, &Subject::Text(key)).is_ok()
            }
            Representation::Union { types, checks, .. } if checks.is_empty() => {
                types.iter().any(|member| self.key_matches(member, key))
            }
            _ => self
                .parse(parameter, Some(&Value::from(key)), Way::Decode)
                .is_ok(),
        }
    }

    /// A declaration's JavaScript value: only bytes and JSON values come from a driver.
    fn js_declaration(
        &self,
        node: &Representation,
        id: &str,
        value: &Value,
    ) -> Result<Parsed, Issue> {
        let ok = match id {
            "effect/schema/Uint8Array" => value
                .as_str()
                .is_some_and(|text| super::types::base64_decode(text).is_some()),
            "effect/schema/Json" | "effect/schema/MutableJson" => true,
            _ => false,
        };
        self.same(node, ok)
    }

    fn declaration(
        &self,
        id: &str,
        parameters: &[Representation],
        value: &Value,
        way: Way,
    ) -> Result<Parsed, Issue> {
        let way = match way {
            Way::Encode => Way::Encode,
            _ => Way::DecodeDeclared,
        };
        let parameter = |index: usize| {
            parameters
                .get(index)
                .ok_or_else(|| vec![(Vec::new(), format!("{id} needs a type parameter").into())])
        };
        match id {
            "effect/schema/Option" => {
                let Some(object) = value.as_object() else {
                    return invalid("Expected Option");
                };
                match object.get("_tag").and_then(Value::as_str) {
                    Some("None") if object.len() == 1 || way == Way::Encode => Ok(Parsed::Same),
                    Some("None") => Ok(Parsed::Changed(serde_json::json!({ "_tag": "None" }))),
                    Some("Some") => {
                        let inner = object.get("value");
                        let parsed = self.parse(parameter(0)?, inner, way);
                        match at(|| quote("value"), parsed)? {
                            Parsed::Missing => at(|| quote("value"), invalid("Missing key")),
                            Parsed::Same | Parsed::Undefined
                                if object.len() == 2 || way == Way::Encode =>
                            {
                                Ok(Parsed::Same)
                            }
                            parsed => {
                                let inner = match parsed {
                                    Parsed::Changed(inner) => inner,
                                    _ => inner.cloned().unwrap_or_default(),
                                };
                                Ok(Parsed::Changed(
                                    serde_json::json!({ "_tag": "Some", "value": inner }),
                                ))
                            }
                        }
                    }
                    _ => invalid("Expected Option"),
                }
            }
            "effect/schema/Redacted" => self.parse(parameter(0)?, Some(value), way),
            "effect/schema/Uint8Array" => same(
                value
                    .as_str()
                    .is_some_and(|text| super::types::base64_decode(text).is_some()),
                "Expected a valid Base64 string",
            ),
            "effect/schema/DateTimeUtc" | "effect/schema/Date" => {
                let text = value.as_str();
                let canonical = match way {
                    // chrono spells a year outside 0 to 9999 in a form `Date` cannot read.
                    Way::Encode => text.and_then(|text| {
                        canonical_date(text).or_else(|| {
                            let date = text.parse::<chrono::DateTime<chrono::Utc>>().ok()?;
                            Some(Some(iso(date.timestamp_millis())?))
                        })
                    }),
                    _ => text.and_then(canonical_date),
                };
                match canonical {
                    Some(None) => Ok(Parsed::Same),
                    Some(Some(canonical)) => Ok(Parsed::Changed(canonical)),
                    None => invalid("Expected a valid date string"),
                }
            }
            "effect/schema/Json" | "effect/schema/MutableJson" => Ok(Parsed::Same),
            "effect/schema/ReadonlySet" => {
                let Some(items) = value.as_array() else {
                    return invalid("Expected array");
                };
                let item = parameter(0)?;
                let mut out = Items::new(items);
                for (index, value) in items.iter().enumerate() {
                    let parsed = self.parse(item, Some(value), way);
                    out.push(index, false, at(|| index_segment(index), parsed)?)?;
                }
                Ok(out.finish())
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
                        return at(|| index_segment(index), invalid("Expected [key, value]"));
                    };
                    let mut entry_out = Items::new(pair);
                    for (side, schema) in [key, item].into_iter().enumerate() {
                        let parsed = at(
                            || index_segment(side),
                            self.parse(schema, Some(&pair[side]), way),
                        );
                        let parsed = at(|| index_segment(index), parsed)?;
                        at(|| index_segment(index), entry_out.push(side, false, parsed))?;
                    }
                    out.push(index, false, entry_out.finish())?;
                }
                Ok(out.finish())
            }
            "effect/schema/URL" => {
                same(value.as_str().is_some_and(looks_like_url), "Expected a URL")
            }
            other => invalid(format!("declaration `{other}` has no Rust JSON codec")),
        }
    }

    fn run_checks(&self, checks: &[Check], subject: &Subject<'_>) -> Result<(), Issue> {
        for check in checks {
            match check {
                Check::FilterGroup { checks, .. } => self.run_checks(checks, subject)?,
                Check::Filter {
                    representation: None,
                    ..
                } => return invalid("custom check without a representation"),
                Check::Filter {
                    representation: Some(representation),
                    annotations,
                    ..
                } => {
                    let name = representation
                        .id
                        .strip_prefix("effect/schema/")
                        .unwrap_or(&representation.id);
                    if !self.evaluate(name, &representation.payload, subject) {
                        // Effect's text: the check's `message`, else what it `expected`.
                        let text = |key: &str| {
                            let annotations = annotations.as_ref()?;
                            annotations.get(key).and_then(Value::as_str)
                        };
                        return invalid(match (text("message"), text("expected")) {
                            (Some(message), _) => message.to_string(),
                            (None, Some(expected)) => format!("Expected {expected}"),
                            (None, None) => {
                                format!(
                                    "Expected {}",
                                    describe_check(name, &representation.payload)
                                )
                            }
                        });
                    }
                }
            }
        }
        Ok(())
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
                .get(text("source"))
                .and_then(|flags| flags.get(text("flags")))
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
            // Effect's `Order.Number` puts `NaN` below every number. Bounds are always finite.
            ("isLessThan", Subject::Number(n)) => n.is_nan() || *n < number("exclusiveMaximum"),
            ("isLessThanOrEqualTo", Subject::Number(n)) => n.is_nan() || *n <= number("maximum"),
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

/// Compiles the regexes a document needs, before any value is parsed.
struct Prepare<'a> {
    input: Input,
    references: &'a References,
    patterns: &'a mut HashMap<String, HashMap<String, Regex>>,
    templates: &'a mut HashMap<usize, Regex>,
    unions: &'a mut HashMap<usize, CandidateIndex>,
}

impl Prepare<'_> {
    fn node(&mut self, node: &Representation) -> Result<(), String> {
        for check in node.checks() {
            self.check(check)?;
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
                    self.node(parameter)?;
                }
            }
            Representation::Suspend { thunk, .. } => self.node(thunk)?,
            Representation::TemplateLiteral { parts, .. } => {
                let source = format!("^{}$", template_literal_pattern(parts, self.references)?);
                self.templates
                    .insert(address(node), js_regex::compile(&source, "")?);
            }
            Representation::Arrays { elements, rest, .. } => {
                for element in elements {
                    self.node(&element.ty)?;
                }
                for item in rest {
                    self.node(item)?;
                }
            }
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => {
                for property in property_signatures {
                    self.node(&property.ty)?;
                }
                for index in index_signatures {
                    self.node(&index.parameter)?;
                    self.node(&index.ty)?;
                }
            }
            Representation::Union { types, .. } => {
                for member in types {
                    self.node(member)?;
                }
                self.unions.insert(
                    address(node),
                    CandidateIndex::new(self.references, types, self.input),
                );
            }
            Representation::Symbol(_) | Representation::UniqueSymbol { .. } => {
                return Err("symbols have no JSON form Rust can share".into());
            }
            _ => {}
        }
        Ok(())
    }

    fn check(&mut self, check: &Check) -> Result<(), String> {
        match check {
            Check::FilterGroup { checks, .. } => {
                checks.iter().try_for_each(|check| self.check(check))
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
                    let payload = &representation.payload;
                    let source = payload["source"].as_str().unwrap_or_default();
                    let flags = payload["flags"].as_str().unwrap_or_default();
                    let by_flags = self.patterns.entry(source.to_string()).or_default();
                    if let Entry::Vacant(entry) = by_flags.entry(flags.to_string()) {
                        entry.insert(js_regex::compile(source, flags)?);
                    }
                }
                Ok(())
            }
        }
    }
}

/// A node's identity in a parser's document, whose nodes never move.
fn address(node: &Representation) -> usize {
    node as *const Representation as usize
}

/// Parsed items, copied out of the input only once one of them changes. Takes every item in order.
struct Items<'v> {
    input: &'v [Value],
    out: Option<Vec<Value>>,
    /// An optional element decoded to `missing`: Effect leaves a hole no later item may follow.
    ended: bool,
}

impl<'v> Items<'v> {
    fn new(input: &'v [Value]) -> Self {
        Self {
            input,
            out: None,
            ended: false,
        }
    }

    fn push(&mut self, index: usize, optional: bool, parsed: Parsed) -> Result<(), Issue> {
        let input = self.input;
        match parsed {
            Parsed::Missing if optional => {
                if index < input.len() {
                    self.copied(index);
                }
                self.ended = true;
                return Ok(());
            }
            _ if self.ended => {}
            Parsed::Missing => {}
            Parsed::Same | Parsed::Undefined => {
                if let Some(out) = &mut self.out {
                    out.push(input[index].clone());
                }
                return Ok(());
            }
            Parsed::Changed(value) => {
                self.copied(index).push(value);
                return Ok(());
            }
        }
        at(|| index_segment(index), invalid("Missing key"))
    }

    /// The output, holding the input's items before `index` once something changed.
    fn copied(&mut self, index: usize) -> &mut Vec<Value> {
        let input = self.input;
        self.out
            .get_or_insert_with(|| input[..index.min(input.len())].to_vec())
    }

    fn finish(self) -> Parsed {
        match self.out {
            Some(out) => Parsed::Changed(Value::Array(out)),
            None => Parsed::Same,
        }
    }
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The value a check sees: Effect runs checks on the decoded value of the node they sit on.
enum Subject<'a> {
    Text(&'a str),
    Number(f64),
    BigInt(&'a str),
    Items(&'a [Value]),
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
                Subject::Items(items)
            }
            (Representation::Declaration { representation, .. }, Value::String(text))
                if representation.id == "effect/schema/Uint8Array" =>
            {
                let padding = text.bytes().rev().take_while(|byte| *byte == b'=').count();
                Subject::Bytes(text.len() / 4 * 3 - padding)
            }
            (_, Value::String(text)) => Subject::Text(text),
            (_, Value::Number(number)) => number.as_f64().map_or(Subject::Other, Subject::Number),
            (_, Value::Array(items)) => Subject::Items(items),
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

/// A parse that keeps the value as it is, if `ok`.
fn same(ok: bool, message: &'static str) -> Result<Parsed, Issue> {
    match ok {
        true => Ok(Parsed::Same),
        false => invalid(message),
    }
}

/// `String(BigInt(text))` for a bigint string, when it differs from `text` (`"007"`, `"-0"`).
fn canonical_bigint(text: &str) -> Option<Value> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let trimmed = digits.trim_start_matches('0');
    if text == "0" || trimmed.len() == digits.len() {
        return None;
    }
    Some(Value::String(
        match (trimmed.is_empty(), digits.len() < text.len()) {
            (true, _) => "0".into(),
            (false, true) => format!("-{trimmed}"),
            (false, false) => trimmed.into(),
        },
    ))
}

/// A date string Effect reads: `None` if it reads none, else `Some` of its ISO spelling when that
/// differs from `text`, which is what Effect writes back.
fn canonical_date(text: &str) -> Option<Option<Value>> {
    let millis = date_time::parse_millis(text)?;
    let mut spelled = StackText::default();
    fmt::Write::write_fmt(&mut spelled, format_args!("{}", date_time::Iso(millis))).ok()?;
    Some((spelled.as_str() != text).then(|| Value::String(spelled.as_str().into())))
}

/// Epoch milliseconds as Effect spells them.
fn iso(millis: i64) -> Option<Value> {
    let mut spelled = StackText::default();
    fmt::Write::write_fmt(&mut spelled, format_args!("{}", date_time::Iso(millis))).ok()?;
    Some(Value::String(spelled.as_str().into()))
}

/// Text written without allocating, for the few short strings a parse compares.
#[derive(Default)]
struct StackText {
    bytes: [u8; 32],
    len: usize,
}

impl StackText {
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl fmt::Write for StackText {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len + text.len();
        let slot = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        slot.copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// An index as Effect writes it in a path.
fn index_segment(index: usize) -> String {
    format!("[{index}]")
}

fn quote(key: &str) -> String {
    format!("[{}]", serde_json::to_string(key).unwrap_or_default())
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
        // Effect's JSON codec writes a bigint literal as `String(literal)`, and reads only that.
        (LiteralValue::Bigint(expected), Value::String(actual)) => expected == actual,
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

/// The `expected` text Effect gives the check, as it appears after "Expected " in an issue.
fn describe_check(name: &str, payload: &Value) -> String {
    let number = |key: &str| number_to_string(payload[key].as_f64().unwrap_or(f64::NAN));
    let quoted = |key: &str| Value::String(payload[key].as_str().unwrap_or_default().into());
    let digits = |key: &str| format!("{}n", payload[key].as_str().unwrap_or_default());
    let range = |lower: String, upper: String| {
        let excluded = |key: &str| match payload[key].as_bool() == Some(true) {
            true => " (excluded)",
            false => "",
        };
        format!(
            "a value between {lower}{} and {upper}{}",
            excluded("exclusiveMinimum"),
            excluded("exclusiveMaximum")
        )
    };
    let between = |what: &str| match number("minimum") == number("maximum") {
        true => format!("{what} of {}", number("minimum")),
        false => format!(
            "{what} between {} and {}",
            number("minimum"),
            number("maximum")
        ),
    };
    match name {
        "isMinLength" => format!("a value with a length of at least {}", number("minLength")),
        "isMaxLength" => format!("a value with a length of at most {}", number("maxLength")),
        "isLengthBetween" | "isBetweenLength" => format!("a value with a {}", between("length")),
        "isMinCodePoints" => format!(
            "a string with at least {} code points",
            number("minCodePoints")
        ),
        "isMaxCodePoints" => format!(
            "a string with at most {} code points",
            number("maxCodePoints")
        ),
        "isPattern" => format!(
            "a string matching the RegExp {}",
            payload["source"].as_str().unwrap_or_default()
        ),
        "isTrimmed" => "a string with no leading or trailing whitespace".into(),
        "isUUID" => match payload["version"].as_u64() {
            Some(version) if version != 0 => format!("a UUID v{version}"),
            _ => "a UUID".into(),
        },
        "isGUID" => "a GUID".into(),
        "isULID" => {
            "a string matching the RegExp ^[0-7][0-9A-HJKMNP-TV-Za-hjkmnp-tv-z]{25}$".into()
        }
        "isAscii" => "an ASCII string".into(),
        "isBase64" => "a base64 encoded string".into(),
        "isBase64Url" => "a base64url encoded string".into(),
        "isStartingWith" => format!("a string starting with {}", quoted("startsWith")),
        "isEndingWith" => format!("a string ending with {}", quoted("endsWith")),
        "isIncluding" => format!("a string including {}", quoted("includes")),
        "isUppercased" => "a string with all characters in uppercase".into(),
        "isLowercased" => "a string with all characters in lowercase".into(),
        "isCapitalized" => "a string with the first character in uppercase".into(),
        "isUncapitalized" => "a string with the first character in lowercase".into(),
        "isStringFinite" => "a string representing a finite number".into(),
        "isStringBigInt" => "a string representing a bigint".into(),
        "isFinite" => "a finite number".into(),
        "isInt" => "an integer".into(),
        "isGreaterThan" => format!("a value greater than {}", number("exclusiveMinimum")),
        "isGreaterThanOrEqualTo" => {
            format!("a value greater than or equal to {}", number("minimum"))
        }
        "isLessThan" => format!("a value less than {}", number("exclusiveMaximum")),
        "isLessThanOrEqualTo" => format!("a value less than or equal to {}", number("maximum")),
        "isBetween" => range(number("minimum"), number("maximum")),
        "isMultipleOf" => format!(
            "a value that is a multiple of {}",
            number_to_string(payload["divisor"].as_f64().unwrap_or(f64::NAN).abs())
        ),
        "isUnique" => "an array with unique items".into(),
        "isMinProperties" => match payload["minProperties"].as_u64() {
            Some(1) => "a value with at least 1 entry".into(),
            _ => format!("a value with at least {} entries", number("minProperties")),
        },
        "isMaxProperties" => match payload["maxProperties"].as_u64() {
            Some(1) => "a value with at most 1 entry".into(),
            _ => format!("a value with at most {} entries", number("maxProperties")),
        },
        "isMinSize" => format!("a value with a size of at least {}", number("minSize")),
        "isMaxSize" => format!("a value with a size of at most {}", number("maxSize")),
        "isGreaterThanBigInt" => format!("a value greater than {}", digits("exclusiveMinimum")),
        "isGreaterThanOrEqualToBigInt" => {
            format!("a value greater than or equal to {}", digits("minimum"))
        }
        "isLessThanBigInt" => format!("a value less than {}", digits("exclusiveMaximum")),
        "isLessThanOrEqualToBigInt" => {
            format!("a value less than or equal to {}", digits("maximum"))
        }
        "isBetweenBigInt" => range(digits("minimum"), digits("maximum")),
        _ => match payload {
            Value::Null => name.to_string(),
            payload => format!("{name} {payload}"),
        },
    }
}

fn is_bigint_string(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Compares two decimal integer strings by value.
pub(crate) fn compare_bigint(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn split(text: &str) -> (bool, &str) {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, text),
        };
        let digits = digits.trim_start_matches('0');
        (negative && !digits.is_empty(), digits)
    }
    let (left_negative, left_digits) = split(left);
    let (right_negative, right_digits) = split(right);
    let magnitude = left_digits
        .len()
        .cmp(&right_digits.len())
        .then_with(|| left_digits.cmp(right_digits));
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
