//! JSON written the way JavaScript's `JSON.stringify` writes it, so a frame from Rust is
//! byte-for-byte the frame Effect would send. serde_json differs only in how it prints floats
//! (`1.0` where JavaScript prints `1`, `1e21` where it prints `1e+21`).

use std::io;

use serde::Serialize;
use serde_json::Value;

/// Serializes `value` exactly as `JSON.stringify` would.
pub fn to_string<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<String> {
    let mut out = Vec::with_capacity(128);
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, JsFormatter);
    value.serialize(&mut serializer)?;
    // serde_json only writes valid UTF-8.
    Ok(String::from_utf8(out).expect("serde_json wrote invalid UTF-8"))
}

struct JsFormatter;

impl serde_json::ser::Formatter for JsFormatter {
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(number_to_string(value).as_bytes())
    }

    fn write_f32<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f32) -> io::Result<()> {
        self.write_f64(writer, f64::from(value))
    }
}

/// JavaScript's `Number.prototype.toString()`, with `JSON.stringify`'s `null` for non-finite.
pub fn number_to_string(value: f64) -> String {
    if !value.is_finite() {
        return "null".into();
    }
    if value == 0.0 {
        return "0".into();
    }
    let mut buffer = ryu::Buffer::new();
    let (digits, exponent) = shortest_digits(buffer.format_finite(value.abs()));
    let sign = if value < 0.0 { "-" } else { "" };
    // ECMAScript Number::toString: value = 0.digits * 10^exponent.
    let k = digits.len() as i32;
    let n = exponent;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let e_sign = if e < 0 { "-" } else { "+" };
        if k == 1 {
            format!("{digits}e{e_sign}{}", e.abs())
        } else {
            format!("{}.{}e{e_sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    format!("{sign}{body}")
}

/// Splits ryu's shortest output into its significant digits and the exponent `n` such that the
/// value is `0.d1d2... * 10^n`.
fn shortest_digits(formatted: &str) -> (String, i32) {
    let (mantissa, exp) = match formatted.split_once(['e', 'E']) {
        Some((mantissa, exp)) => (mantissa, exp.parse::<i32>().expect("ryu exponent")),
        None => (formatted, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let leading = all.len() - all.trim_start_matches('0').len();
    let digits = all.trim_start_matches('0').trim_end_matches('0').to_owned();
    let n = int.len() as i32 - leading as i32 + exp;
    (digits, n)
}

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

    // Expected strings are what Node 24 prints for `String(n)`.
    #[test]
    fn numbers_print_like_javascript() {
        for (value, js) in [
            (1.0, "1"),
            (-1.5, "-1.5"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (123456789012345680000.0, "123456789012345680000"),
            (1e-7, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (0.000001, "0.000001"),
            (-0.0, "0"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (f64::NAN, "null"),
            (100.0, "100"),
            (0.5, "0.5"),
        ] {
            assert_eq!(number_to_string(value), js, "{value:e}");
        }
    }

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
