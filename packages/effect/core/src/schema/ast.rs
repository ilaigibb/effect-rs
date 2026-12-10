//! What Effect's `SchemaAST` derives from a node of a `toCodecJson` codec, or of the schema itself
//! for JavaScript input, read off the node's representation: the text an error expects
//! (`getExpected`), and which members of a union an input can be (`getCandidateIndex`), which
//! decides the error a failed union reports.

use std::borrow::Cow;

use serde_json::Value;

use super::parser::Input;
use super::representation::{Check, LiteralValue, References, Representation};

/// Follows references, and suspensions too when `suspend` is set.
fn follow<'n>(
    references: &'n References,
    mut node: &'n Representation,
    suspend: bool,
) -> &'n Representation {
    loop {
        match node {
            Representation::Reference { reference } => match references.get(reference) {
                Some(target) => node = target,
                None => return node,
            },
            Representation::Suspend { thunk, .. } if suspend => node = thunk,
            other => return other,
        }
    }
}

/// Effect's `resolve(ast)`: a checked node's annotations live on its last check.
fn annotation<'n>(node: &'n Representation, key: &str) -> Option<&'n Value> {
    let annotations = match node.checks().last() {
        Some(Check::Filter { annotations, .. } | Check::FilterGroup { annotations, .. }) => {
            annotations.as_ref()
        }
        None => node.annotations(),
    };
    annotations?.get(key)
}

fn has_check(checks: &[Check], id: &str) -> bool {
    checks.iter().any(|check| match check {
        Check::Filter { representation, .. } => representation
            .as_ref()
            .is_some_and(|representation| representation.id == id),
        Check::FilterGroup { checks, .. } => has_check(checks, id),
    })
}

/// A `Schema.Number` whose JSON codec is a plain number: one checked finite. Any other writes
/// non-finite numbers as strings, so its JSON codec is `number | "Infinity" | "-Infinity" | "NaN"`.
pub(super) fn is_plain_number(node: &Representation) -> bool {
    let checks = node.checks();
    has_check(checks, "effect/schema/isFinite") || has_check(checks, "effect/schema/isInt")
}

pub(super) const NON_FINITE: &str = r#""Infinity" | "-Infinity" | "NaN""#;

/// A literal's value in its JSON codec: a bigint literal is its digits as a string.
fn codec_literal(literal: &LiteralValue) -> Value {
    match literal {
        LiteralValue::String(text) => Value::String(text.clone()),
        LiteralValue::Number(number) => {
            serde_json::Number::from_f64(*number).map_or(Value::Null, Value::Number)
        }
        LiteralValue::Boolean(boolean) => Value::Bool(*boolean),
        LiteralValue::Bigint(digits) => Value::String(digits.clone()),
    }
}

/// JavaScript's `===` between a literal and a JSON input.
fn same_literal(literal: &Value, input: &Value) -> bool {
    match (literal, input) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        _ => literal == input,
    }
}

/// `getExpected` of a literal: strings quoted, numbers as JavaScript writes them, and a bigint
/// as its JSON codec's string, or its digits in the schema itself.
fn literal_expected(literal: &LiteralValue, input: Input) -> String {
    match literal {
        LiteralValue::Number(number) => crate::json::number_to_string(*number),
        LiteralValue::Boolean(boolean) => boolean.to_string(),
        LiteralValue::Bigint(digits) if input == Input::Js => digits.clone(),
        LiteralValue::String(text) | LiteralValue::Bigint(text) => {
            serde_json::to_string(text).unwrap_or_default()
        }
    }
}

/// The `expected` annotation Effect gives a declaration, for those declared in Rust without one.
fn declaration_expected(id: &str) -> &str {
    match id {
        "effect/schema/Date" => "a valid Date",
        "effect/schema/DateTimeUtc" => "DateTime.Utc",
        "effect/schema/Json" | "effect/schema/MutableJson" => "JSON value",
        other => other
            .strip_prefix("effect/schema/")
            .unwrap_or("<Declaration>"),
    }
}

/// `getExpected` of the node, as an error says it after "Expected ".
pub(super) fn expected<'n>(
    references: &'n References,
    node: &'n Representation,
    input: Input,
) -> Cow<'n, str> {
    let node = follow(references, node, true);
    let own = |key: &str| annotation(node, key).and_then(Value::as_str);
    if input == Input::Js {
        let text = match node {
            Representation::Number(_) => Some("number"),
            Representation::BigInt(_) => Some("bigint"),
            Representation::Undefined(_) => Some("undefined"),
            Representation::Void(_) => Some("void"),
            Representation::Declaration { representation, .. } => {
                Some(own("expected").unwrap_or(declaration_expected(&representation.id)))
            }
            _ => None,
        };
        if let Some(text) = text {
            return Cow::Borrowed(own("identifier").unwrap_or(text));
        }
    }
    // Nodes whose JSON codec replaces them lose their identifier with them.
    let replaced = input == Input::Json
        && match node {
            Representation::Number(_) => !is_plain_number(node),
            _ => matches!(
                node,
                Representation::BigInt(_)
                    | Representation::Undefined(_)
                    | Representation::Void(_)
                    | Representation::Unknown(_)
                    | Representation::ObjectKeyword(_)
            ),
        };
    if let Some(identifier) = own("identifier").filter(|_| !replaced) {
        return Cow::Borrowed(identifier);
    }
    Cow::Borrowed(match node {
        Representation::Union {
            annotations, types, ..
        } => {
            let expected = annotations.as_ref().and_then(|map| map.get("expected"));
            if let Some(expected) = expected.and_then(Value::as_str) {
                return Cow::Borrowed(expected);
            }
            if types.is_empty() {
                return Cow::Borrowed("never");
            }
            let mut members: Vec<Cow<str>> = Vec::new();
            for (_, member) in codec_order(references, types, input) {
                let member = member_expected(references, member, input);
                if !members.contains(&member) {
                    members.push(member);
                }
            }
            return Cow::Owned(members.join(" | "));
        }
        Representation::Number(_) if is_plain_number(node) => "number",
        Representation::Number(_) => return Cow::Owned(format!("number | {NON_FINITE}")),
        Representation::Null(_) | Representation::Undefined(_) | Representation::Void(_) => "null",
        Representation::Never(_) => "never",
        Representation::Unknown(_) => "unknown",
        Representation::Any(_) => "any",
        Representation::String { .. }
        | Representation::TemplateLiteral { .. }
        | Representation::BigInt(_) => "string",
        Representation::Boolean(_) => "boolean",
        Representation::Symbol(_) | Representation::UniqueSymbol { .. } => "symbol",
        Representation::ObjectKeyword(_) => "array | object",
        Representation::Literal { literal, .. } => {
            return Cow::Owned(literal_expected(literal, input));
        }
        Representation::Enum { enums, .. } => {
            let values: Vec<String> = enums
                .iter()
                .map(|(_, literal)| literal_expected(literal, input))
                .collect();
            return Cow::Owned(values.join(" | "));
        }
        Representation::Arrays { .. } => "array",
        Representation::Objects {
            property_signatures,
            index_signatures,
            ..
        } => match property_signatures.is_empty() && index_signatures.is_empty() {
            true => "object | array",
            false => "object",
        },
        Representation::Declaration { .. } => own("expected").unwrap_or("<Declaration>"),
        Representation::Reference { .. } | Representation::Suspend { .. } => "unknown",
    })
}

/// A union member as the union's `getExpected` writes it: a tuple or struct with literal parts
/// shows them, so tagged members tell apart.
fn member_expected<'n>(
    references: &'n References,
    member: &'n Representation,
    input: Input,
) -> Cow<'n, str> {
    let literal = |node: &'n Representation| match follow(references, node, false) {
        literal @ Representation::Literal { .. } => Some(literal),
        _ => None,
    };
    let optional = |is_optional: bool| if is_optional { "?" } else { "" };
    match follow(references, member, false) {
        Representation::Arrays { elements, .. } => {
            let literals: Vec<String> = elements
                .iter()
                .filter_map(|element| {
                    let node = literal(&element.ty)?;
                    let expected = expected(references, node, input);
                    Some(format!("{expected}{}", optional(element.is_optional)))
                })
                .collect();
            if !literals.is_empty() {
                return Cow::Owned(format!("readonly [ {}, ... ]", literals.join(", ")));
            }
        }
        Representation::Objects {
            property_signatures,
            ..
        } => {
            let literals: Vec<String> = property_signatures
                .iter()
                .filter_map(|property| {
                    let node = literal(&property.ty)?;
                    Some(format!(
                        "{}{}{}: {}",
                        if property.is_mutable { "" } else { "readonly " },
                        serde_json::to_string(&property.name.as_json_key()).unwrap_or_default(),
                        optional(property.is_optional),
                        expected(references, node, input),
                    ))
                })
                .collect();
            if !literals.is_empty() {
                return Cow::Owned(format!("{{ {}, ... }}", literals.join(", ")));
            }
        }
        _ => {}
    }
    expected(references, member, input)
}

/// A union's members in the order its JSON codec tries them: those that decode a string to a
/// bigint come first (`toCodecJson` sorts them so), the rest keep their order. The schema itself
/// keeps them all in order.
fn codec_order<'n>(
    references: &'n References,
    types: &'n [Representation],
    input: Input,
) -> impl Iterator<Item = (usize, &'n Representation)> {
    let first = move |member: &Representation| {
        input == Input::Json
            && matches!(
                follow(references, member, false),
                Representation::BigInt(_)
                    | Representation::Symbol(_)
                    | Representation::UniqueSymbol { .. }
            )
    };
    let members = types.iter().enumerate();
    let bigints = members.clone().filter(move |(_, member)| first(member));
    bigints.chain(members.filter(move |(_, member)| !first(member)))
}

/// JSON's runtime types, as `getCandidateTypes` sorts members by them.
#[derive(Clone, Copy, Debug)]
struct Types(u8);

impl Types {
    const NULL: u8 = 1;
    const STRING: u8 = 2;
    const NUMBER: u8 = 4;
    const BOOLEAN: u8 = 8;
    const OBJECT: u8 = 16;
    const ARRAY: u8 = 32;
    const ALL: Types = Types(63);

    fn of(value: &Value) -> u8 {
        match value {
            Value::Null => Self::NULL,
            Value::String(_) => Self::STRING,
            Value::Number(_) => Self::NUMBER,
            Value::Bool(_) => Self::BOOLEAN,
            Value::Object(_) => Self::OBJECT,
            Value::Array(_) => Self::ARRAY,
        }
    }
}

/// A union member as `getCandidateIndex` sees it: its JSON codec's encoded side, where a
/// suspension or a `catchDecoding` is `unknown`.
enum Candidate<'n> {
    Never,
    Unknown,
    Node(&'n Representation),
}

fn candidate<'n>(references: &'n References, node: &'n Representation) -> Candidate<'n> {
    match follow(references, node, false) {
        Representation::Suspend { .. } => Candidate::Unknown,
        node if node.decoding_fallback().is_some() => Candidate::Unknown,
        Representation::Never(_) => Candidate::Never,
        node => Candidate::Node(node),
    }
}

fn candidate_types(references: &References, member: &Candidate<'_>, input: Input) -> Types {
    let Candidate::Node(node) = member else {
        return Types::ALL;
    };
    if input == Input::Js {
        // JavaScript's own types: no JSON value is a bigint, a symbol or `undefined`.
        match node {
            Representation::Number(_) => return Types(Types::NUMBER),
            Representation::Void(_) => return Types::ALL,
            Representation::BigInt(_)
            | Representation::Undefined(_)
            | Representation::Symbol(_)
            | Representation::UniqueSymbol { .. }
            | Representation::Literal {
                literal: LiteralValue::Bigint(_),
                ..
            } => return Types(0),
            _ => {}
        }
    }
    Types(match node {
        Representation::Null(_) | Representation::Undefined(_) | Representation::Void(_) => {
            Types::NULL
        }
        Representation::String { .. }
        | Representation::TemplateLiteral { .. }
        | Representation::BigInt(_) => Types::STRING,
        Representation::Number(_) if is_plain_number(node) => Types::NUMBER,
        Representation::Number(_) => Types::NUMBER | Types::STRING,
        Representation::Boolean(_) => Types::BOOLEAN,
        Representation::Arrays { .. } => Types::ARRAY,
        Representation::ObjectKeyword(_) => Types::ARRAY | Types::OBJECT,
        Representation::Objects {
            property_signatures,
            index_signatures,
            ..
        } => match property_signatures.is_empty() && index_signatures.is_empty() {
            true => Types::ALL.0 & !Types::NULL,
            false => Types::OBJECT,
        },
        Representation::Literal { literal, .. } => Types::of(&codec_literal(literal)),
        Representation::Enum { enums, .. } => enums.iter().fold(0, |types, (_, literal)| {
            types | Types::of(&codec_literal(literal))
        }),
        Representation::Union { types, .. } => types.iter().fold(0, |all, member| {
            all | candidate_types(references, &candidate(references, member), input).0
        }),
        _ => Types::ALL.0,
    })
}

/// Where a sentinel sits: a property, or a tuple element.
type Sentinel = (String, Value);

/// `collectSentinels`: the required literal parts that tell a member apart.
fn sentinels(references: &References, member: &Candidate<'_>) -> Vec<Sentinel> {
    let Candidate::Node(node) = member else {
        return Vec::new();
    };
    let literal = |node: &Representation| match candidate_literal(references, node) {
        Some(value) => vec![value],
        None => Vec::new(),
    };
    match node {
        Representation::Objects {
            property_signatures,
            ..
        } => property_signatures
            .iter()
            .filter(|property| !property.is_optional)
            .flat_map(|property| {
                let key = property.name.as_json_key().into_owned();
                literal(&property.ty)
                    .into_iter()
                    .map(move |value| (key.clone(), value))
            })
            .collect(),
        Representation::Arrays { elements, .. } => elements
            .iter()
            .enumerate()
            .filter(|(_, element)| !element.is_optional)
            .flat_map(|(index, element)| {
                literal(&element.ty)
                    .into_iter()
                    .map(move |value| (index.to_string(), value))
            })
            .collect(),
        Representation::Union { types, .. } => {
            let mut members = types
                .iter()
                .map(|member| sentinels(references, &candidate(references, member)));
            let Some(first) = members.next() else {
                return Vec::new();
            };
            let rest: Vec<Vec<Sentinel>> = members.collect();
            first
                .into_iter()
                .filter(|sentinel| rest.iter().all(|other| other.contains(sentinel)))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// The value of a node that is a literal as a union candidate.
fn candidate_literal(references: &References, node: &Representation) -> Option<Value> {
    match candidate(references, node) {
        Candidate::Node(Representation::Literal { literal, .. }) => Some(codec_literal(literal)),
        _ => None,
    }
}

/// A sentinel's value in an input, if the input has that key.
fn sentinel_in<'v>(input: &'v Value, key: &str) -> Option<&'v Value> {
    match input {
        Value::Object(object) => object.get(key),
        Value::Array(items) => key.parse::<usize>().ok().and_then(|index| items.get(index)),
        _ => None,
    }
}

/// What `getCandidateIndex` knows of one member.
#[derive(Debug)]
struct Member {
    /// The member's position in the union as written.
    index: usize,
    literal: Option<Value>,
    sentinels: Vec<Sentinel>,
    types: Types,
}

/// `getCandidateIndex` of one union: which members an input can be, in the order the union's JSON
/// codec tries them. Built once per union when a parser compiles its document.
#[derive(Debug)]
pub(super) struct CandidateIndex {
    input: Input,
    members: Vec<Member>,
    only_literals: bool,
    has_literals: bool,
    /// Every sentinel key, in the order members first name it.
    keys: Vec<String>,
    /// The key every discriminated member owns with the most distinct values, if any.
    common: Option<usize>,
}

impl CandidateIndex {
    pub(super) fn new(references: &References, types: &[Representation], input: Input) -> Self {
        let mut members = Vec::new();
        let mut only_literals = true;
        for (index, member) in codec_order(references, types, input) {
            let candidate = candidate(references, member);
            if matches!(candidate, Candidate::Never) {
                continue;
            }
            let literal = candidate_literal(references, member).filter(|_| {
                let bigint = matches!(
                    follow(references, member, false),
                    Representation::Literal {
                        literal: LiteralValue::Bigint(_),
                        ..
                    }
                );
                !(input == Input::Js && bigint)
            });
            only_literals &= literal.is_some();
            members.push(Member {
                index,
                literal,
                sentinels: sentinels(references, &candidate),
                types: candidate_types(references, &candidate, input),
            });
        }
        let mut keys: Vec<String> = Vec::new();
        for (key, _) in members.iter().flat_map(|member| &member.sentinels) {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        let has_literals = members.iter().any(|member| member.literal.is_some());
        let common = common_key(&members, &keys);
        Self {
            input,
            members,
            only_literals,
            has_literals,
            keys,
            common,
        }
    }

    /// The members `input` can be, as indexes into the union as written.
    pub(super) fn candidates(&self, input: &Value) -> Vec<usize> {
        let mut kind = Types::of(input);
        // A JavaScript number JSON can't hold comes as a string.
        if self.input == Input::Js && super::parser::json_number(input).is_some() {
            kind |= Types::NUMBER;
        }
        let discriminated = |member: &Member| !member.sentinels.is_empty();
        // Members without sentinels are picked by the input's runtime type.
        let fallback = |member: &Member| !discriminated(member) && member.types.0 & kind != 0;
        let owns = |member: &Member, key: &str| member.sentinels.iter().any(|(k, _)| k == key);
        let matches = |member: &Member, key: &str, value: &Value| {
            member
                .sentinels
                .iter()
                .any(|(k, literal)| k == key && same_literal(literal, value))
        };
        let pick = |keep: &dyn Fn(&Member) -> bool| {
            self.members
                .iter()
                .filter(|member| keep(member))
                .map(|member| member.index)
                .collect()
        };
        if self.only_literals && self.has_literals {
            return pick(&|member| {
                member
                    .literal
                    .as_ref()
                    .is_some_and(|literal| same_literal(literal, input))
            });
        }
        if self.keys.is_empty() {
            return pick(&|member| {
                fallback(member)
                    && member
                        .literal
                        .as_ref()
                        .is_none_or(|literal| same_literal(literal, input))
            });
        }
        let is_object = matches!(input, Value::Object(_) | Value::Array(_));
        let all_discriminated = self.members.iter().all(discriminated);
        if self.keys.len() == 1 && all_discriminated {
            let key = &self.keys[0];
            return match sentinel_in(input, key) {
                Some(value) if is_object => pick(&|member| matches(member, key, value)),
                _ => Vec::new(),
            };
        }
        if !is_object {
            return pick(&fallback);
        }
        let common = self.common.map(|key| &self.keys[key]);
        let mut selected: Vec<bool> = self.members.iter().map(fallback).collect();
        let mut direct = None;
        if let Some(key) = common
            && let Some(value) = sentinel_in(input, key)
        {
            if !self
                .members
                .iter()
                .any(|member| matches(member, key, value))
            {
                return pick(&fallback);
            }
            for (slot, member) in self.members.iter().enumerate() {
                selected[slot] |= matches(member, key, value);
            }
            direct = Some(key);
        }
        if direct.is_none() {
            for key in &self.keys {
                if let Some(value) = sentinel_in(input, key) {
                    for (slot, member) in self.members.iter().enumerate() {
                        selected[slot] |= matches(member, key, value);
                    }
                }
            }
        }
        // An observed key rules out a selected member that owns it with another value.
        for key in self.keys.iter().filter(|key| Some(*key) != direct) {
            if let Some(value) = sentinel_in(input, key) {
                for (slot, member) in self.members.iter().enumerate() {
                    if owns(member, key) && !matches(member, key, value) {
                        selected[slot] = false;
                    }
                }
            }
        }
        self.members
            .iter()
            .zip(selected)
            .filter(|(_, selected)| *selected)
            .map(|(member, _)| member.index)
            .collect()
    }
}

/// A key every discriminated member owns picks members directly; the one with most values wins.
fn common_key(members: &[Member], keys: &[String]) -> Option<usize> {
    let discriminated = members.iter().filter(|m| !m.sentinels.is_empty()).count();
    let mut common: Option<(usize, usize)> = None;
    for (index, key) in keys.iter().enumerate() {
        let owners = members
            .iter()
            .filter(|member| member.sentinels.iter().any(|(k, _)| k == key))
            .count();
        let mut values: Vec<&Value> = Vec::new();
        for (_, value) in members
            .iter()
            .flat_map(|member| &member.sentinels)
            .filter(|(k, _)| k == key)
        {
            if !values.contains(&value) {
                values.push(value);
            }
        }
        if owners == discriminated && common.is_none_or(|(_, best)| values.len() > best) {
            common = Some((index, values.len()));
        }
    }
    common.map(|(index, _)| index)
}
