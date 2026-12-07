//! JavaScript's coercions of decoded JSON values, where Effect's messages depend on them.

use rsfx::json::number_to_string;
use serde_json::Value;

/// What a JavaScript template literal prints for a decoded JSON value: `${value}`.
/// `None` is `undefined`.
pub(crate) fn js_display(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(number)) => number
            .as_f64()
            .map(number_to_string)
            .unwrap_or_else(|| number.to_string()),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                item => js_display(Some(item)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JavaScript's `Number(value)`, for the JSON-RPC error code.
pub(crate) fn js_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                0.0
            } else {
                s.parse().unwrap_or(f64::NAN)
            }
        }
        Value::Array(items) if items.is_empty() => 0.0,
        Value::Array(items) if items.len() == 1 => js_number(&items[0]),
        _ => f64::NAN,
    }
}

/// JavaScript truthiness of a decoded JSON value.
pub(crate) fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_literals() {
        assert_eq!(js_display(None), "undefined");
        assert_eq!(
            js_display(Some(&serde_json::json!({"a":1}))),
            "[object Object]"
        );
        assert_eq!(
            js_display(Some(&serde_json::json!([1, null, [2, 3]]))),
            "1,,2,3"
        );
        assert_eq!(js_display(Some(&serde_json::json!(1.0))), "1");
    }
}
