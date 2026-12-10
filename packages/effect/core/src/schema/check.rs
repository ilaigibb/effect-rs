//! Effect's built-in checks (`Schema.isMinLength`, `Schema.isPattern`, ...), named after their
//! Effect counterparts. Each one persists with the same id and payload Effect uses, so a check
//! written in Rust revives as the real Effect check on the TypeScript side.
//!
//! Use them in `#[schema(check(...))]`: `#[schema(check(is_min_length(1), is_pattern("^a+$")))]`.

use serde_json::{Value, json};

use super::representation::{Check, CheckRepresentation};

impl Check {
    /// A check identified by its Effect representation id and payload. The parser enforces every
    /// id listed in [`super::parser::SUPPORTED_CHECKS`]; other ids are rejected when a parser is built.
    pub fn filter(id: &str, payload: Value) -> Self {
        Check::Filter {
            representation: Some(CheckRepresentation {
                id: id.into(),
                payload,
                schemas: None,
            }),
            annotations: None,
            aborted: false,
        }
    }

    /// The Effect id of a leaf check, if it has one.
    pub fn id(&self) -> Option<&str> {
        match self {
            Check::Filter { representation, .. } | Check::FilterGroup { representation, .. } => {
                representation
                    .as_ref()
                    .map(|representation| representation.id.as_str())
            }
        }
    }
}

fn effect(name: &str, payload: Value) -> Check {
    Check::filter(&format!("effect/schema/{name}"), payload)
}

pub fn is_min_length(min_length: usize) -> Check {
    effect("isMinLength", json!({ "minLength": min_length }))
}
pub fn is_max_length(max_length: usize) -> Check {
    effect("isMaxLength", json!({ "maxLength": max_length }))
}
pub fn is_min_code_points(min: usize) -> Check {
    effect("isMinCodePoints", json!({ "minCodePoints": min }))
}
pub fn is_max_code_points(max: usize) -> Check {
    effect("isMaxCodePoints", json!({ "maxCodePoints": max }))
}
/// A JavaScript regular expression source, checked with JavaScript semantics.
pub fn is_pattern(source: &str) -> Check {
    effect("isPattern", json!({ "source": source, "flags": "" }))
}
pub fn is_pattern_with_flags(source: &str, flags: &str) -> Check {
    effect("isPattern", json!({ "source": source, "flags": flags }))
}
pub fn is_trimmed() -> Check {
    effect("isTrimmed", Value::Null)
}
pub fn is_uuid() -> Check {
    effect("isUUID", json!({ "version": null }))
}
pub fn is_uuid_version(version: u8) -> Check {
    effect("isUUID", json!({ "version": version }))
}
pub fn is_guid() -> Check {
    effect("isGUID", Value::Null)
}
pub fn is_ulid() -> Check {
    effect("isULID", Value::Null)
}
pub fn is_ascii() -> Check {
    effect("isAscii", Value::Null)
}
pub fn is_base64() -> Check {
    effect("isBase64", Value::Null)
}
pub fn is_base64_url() -> Check {
    effect("isBase64Url", Value::Null)
}
pub fn is_starting_with(prefix: &str) -> Check {
    effect("isStartingWith", json!({ "startsWith": prefix }))
}
pub fn is_ending_with(suffix: &str) -> Check {
    effect("isEndingWith", json!({ "endsWith": suffix }))
}
pub fn is_including(part: &str) -> Check {
    effect("isIncluding", json!({ "includes": part }))
}
pub fn is_uppercased() -> Check {
    effect("isUppercased", Value::Null)
}
pub fn is_lowercased() -> Check {
    effect("isLowercased", Value::Null)
}
pub fn is_capitalized() -> Check {
    effect("isCapitalized", Value::Null)
}
pub fn is_uncapitalized() -> Check {
    effect("isUncapitalized", Value::Null)
}
pub fn is_string_finite() -> Check {
    effect("isStringFinite", Value::Null)
}
pub fn is_string_big_int() -> Check {
    effect("isStringBigInt", Value::Null)
}
pub fn is_finite() -> Check {
    effect("isFinite", Value::Null)
}
/// A safe integer (`Number.isSafeInteger`), like Effect's `isInt`.
pub fn is_int() -> Check {
    effect("isInt", Value::Null)
}
pub fn is_greater_than(exclusive_minimum: f64) -> Check {
    effect(
        "isGreaterThan",
        json!({ "exclusiveMinimum": exclusive_minimum }),
    )
}
pub fn is_greater_than_or_equal_to(minimum: f64) -> Check {
    effect("isGreaterThanOrEqualTo", json!({ "minimum": minimum }))
}
pub fn is_less_than(exclusive_maximum: f64) -> Check {
    effect(
        "isLessThan",
        json!({ "exclusiveMaximum": exclusive_maximum }),
    )
}
pub fn is_less_than_or_equal_to(maximum: f64) -> Check {
    effect("isLessThanOrEqualTo", json!({ "maximum": maximum }))
}
pub fn is_between(minimum: f64, maximum: f64) -> Check {
    effect(
        "isBetween",
        json!({ "minimum": minimum, "maximum": maximum }),
    )
}
pub fn is_multiple_of(divisor: f64) -> Check {
    effect("isMultipleOf", json!({ "divisor": divisor }))
}
pub fn is_unique() -> Check {
    effect("isUnique", Value::Null)
}
pub fn is_min_properties(min: usize) -> Check {
    effect("isMinProperties", json!({ "minProperties": min }))
}
pub fn is_max_properties(max: usize) -> Check {
    effect("isMaxProperties", json!({ "maxProperties": max }))
}
pub fn is_min_size(min: usize) -> Check {
    effect("isMinSize", json!({ "minSize": min }))
}
pub fn is_max_size(max: usize) -> Check {
    effect("isMaxSize", json!({ "maxSize": max }))
}
/// Bounds for a bigint, in decimal form (Effect persists bigints as strings).
pub fn is_between_big_int(minimum: impl ToString, maximum: impl ToString) -> Check {
    effect(
        "isBetweenBigInt",
        json!({ "minimum": minimum.to_string(), "maximum": maximum.to_string() }),
    )
}
pub fn is_greater_than_or_equal_to_big_int(minimum: impl ToString) -> Check {
    effect(
        "isGreaterThanOrEqualToBigInt",
        json!({ "minimum": minimum.to_string() }),
    )
}

/// Parses a JSON payload, for generated code that spells a check by id.
pub fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("generated check payloads are valid JSON")
}
