//! `effect/Arbitrary`: random values of a contract type, for property tests.
//!
//! Like Effect's, it reads the type's schema: checks narrow what it makes, unions pick any member,
//! optional keys come and go. Each value is built as JSON and decoded through the type's own
//! schema, so it is one Effect would accept. The same seed makes the same values. There is no
//! shrinking.
//!
//! ```
//! # extern crate rsfx_core as rsfx;
//! use rsfx::schema::Schema;
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Schema, Serialize, Deserialize, Debug)]
//! struct User {
//!     #[schema(check(is_min_length(1)))]
//!     name: String,
//! }
//!
//! for user in rsfx::arbitrary::sample::<User>(42, 100) {
//!     assert!(!user.name.is_empty());
//! }
//! ```

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::schema::representation::{Element, LiteralValue};
use crate::schema::{self, Check, Document, Representation, Schema};

/// `count` random values of `T`, the same ones for the same `seed`.
///
/// Panics when `T`'s schema asks for something this cannot make, such as a string matching a
/// regular expression, naming the part.
pub fn sample<T: Schema + DeserializeOwned + 'static>(seed: u64, count: usize) -> Vec<T> {
    let document = schema::document::<T>();
    let mut maker = Maker {
        random: Random(seed),
        document: &document,
    };
    (0..count).map(|_| maker.valid::<T>()).collect()
}

/// Attempts at one value before giving up: a check the generator does not aim for, such as
/// `isUnique`, is met by trying again.
const ATTEMPTS: usize = 100;
/// Past this depth, collections are empty and optional keys absent, so recursive types end.
const SHALLOW: usize = 4;
/// Past this depth a branch gives up, so a union picks a member that ends.
const DEEPEST: usize = 12;

struct Maker<'a> {
    random: Random,
    document: &'a Document,
}

impl Maker<'_> {
    fn valid<T: Schema + DeserializeOwned + 'static>(&mut self) -> T {
        let name = std::any::type_name::<T>();
        let mut last = String::new();
        for _ in 0..ATTEMPTS {
            let json = self
                .value(&self.document.representation.clone(), 0)
                .unwrap_or_else(|reason| panic!("rsfx::arbitrary cannot make a {name}: {reason}"));
            match schema::decode::<T>(json.clone()) {
                Ok(value) => return value,
                Err(error) => last = format!("{json} failed: {error}"),
            }
        }
        panic!("rsfx::arbitrary made no valid {name} in {ATTEMPTS} attempts. The last, {last}")
    }

    fn resolve<'b>(&'b self, mut node: &'b Representation) -> Result<&'b Representation, String> {
        loop {
            node = match node {
                Representation::Reference { reference } => self
                    .document
                    .references
                    .get(reference)
                    .ok_or_else(|| format!("missing reference `{reference}`"))?,
                Representation::Suspend { thunk, .. } => thunk,
                other => return Ok(other),
            };
        }
    }

    /// The JSON of a value of `node`, or why there is none.
    fn value(&mut self, node: &Representation, depth: usize) -> Result<Value, String> {
        if depth > DEEPEST {
            return Err("it nests too deep".into());
        }
        let node = self.resolve(node)?.clone();
        let shallow = depth >= SHALLOW;
        let constraints = Constraints::of(node.checks());
        Ok(match &node {
            Representation::Reference { .. } | Representation::Suspend { .. } => {
                unreachable!("resolved")
            }
            Representation::Null(_) | Representation::Undefined(_) | Representation::Void(_) => {
                Value::Null
            }
            Representation::Never(_) => return Err("`Never` has no values".into()),
            Representation::Symbol(_) | Representation::UniqueSymbol { .. } => {
                return Err("a symbol has no JSON form".into());
            }
            Representation::Unknown(_) | Representation::Any(_) => self.json(depth),
            Representation::ObjectKeyword(_) => json!({}),
            Representation::Boolean(_) => Value::Bool(self.random.chance(2)),
            Representation::String { .. } => Value::String(self.string(&constraints)?),
            Representation::Number(_) => self.number(&constraints),
            Representation::BigInt(_) => Value::String(self.bigint(&constraints).to_string()),
            Representation::Literal { literal, .. } => literal_json(literal),
            Representation::Enum { enums, .. } => match enums.as_slice() {
                [] => return Err("an empty enum has no values".into()),
                enums => literal_json(&enums[self.random.below(enums.len())].1),
            },
            Representation::TemplateLiteral { parts, .. } => {
                let mut text = String::new();
                for part in parts {
                    text.push_str(&self.template_part(part)?);
                }
                Value::String(text)
            }
            Representation::Arrays { elements, rest, .. } => {
                Value::Array(self.items(elements, rest, &constraints, depth)?)
            }
            Representation::Objects {
                property_signatures,
                index_signatures,
                ..
            } => {
                let mut object = Map::new();
                for property in property_signatures {
                    if property.is_optional && (shallow || self.random.chance(2)) {
                        continue;
                    }
                    match self.value(&property.ty, depth + 1) {
                        Ok(value) => {
                            object.insert(property.name.as_json_key().into_owned(), value);
                        }
                        Err(_) if property.is_optional => {}
                        Err(reason) => return Err(reason),
                    }
                }
                for index in index_signatures {
                    let count = if shallow { 0 } else { self.random.below(4) };
                    for _ in 0..count {
                        let key = self.key(&index.parameter)?;
                        if let Ok(value) = self.value(&index.ty, depth + 1) {
                            object.entry(key).or_insert(value);
                        }
                    }
                }
                Value::Object(object)
            }
            Representation::Union { types, .. } => {
                if types.is_empty() {
                    return Err("an empty union has no values".into());
                }
                let start = self.random.below(types.len());
                let mut last = String::new();
                for offset in 0..types.len() {
                    match self.value(&types[(start + offset) % types.len()], depth + 1) {
                        Ok(value) => return Ok(value),
                        Err(reason) => last = reason,
                    }
                }
                return Err(last);
            }
            Representation::Declaration {
                representation,
                type_parameters,
                ..
            } => self.declaration(&representation.id, type_parameters, depth)?,
        })
    }

    fn declaration(
        &mut self,
        id: &str,
        parameters: &[Representation],
        depth: usize,
    ) -> Result<Value, String> {
        let parameter = |index: usize| {
            parameters
                .get(index)
                .cloned()
                .ok_or_else(|| format!("{id} needs a type parameter"))
        };
        let count = |maker: &mut Self| match depth >= SHALLOW {
            true => 0,
            false => maker.random.below(4),
        };
        Ok(match id {
            "effect/schema/Option" => match self.random.chance(3) {
                true => json!({ "_tag": "None" }),
                false => json!({ "_tag": "Some", "value": self.value(&parameter(0)?, depth + 1)? }),
            },
            "effect/schema/Redacted" => self.value(&parameter(0)?, depth + 1)?,
            "effect/schema/Uint8Array" => {
                let bytes: Vec<u8> = (0..self.random.below(12))
                    .map(|_| self.random.next() as u8)
                    .collect();
                Value::String(base64(&bytes, false))
            }
            "effect/schema/DateTimeUtc" | "effect/schema/Date" => {
                // Years 1970 to about 2100, whole milliseconds, as `toISOString` writes them.
                let millis = self.random.below(4_102_444_800_000) as i64;
                Value::String(iso_string(millis))
            }
            "effect/schema/Json" | "effect/schema/MutableJson" => self.json(depth),
            "effect/schema/ReadonlySet" => {
                let item = parameter(0)?;
                let items = (0..count(self))
                    .map(|_| self.value(&item, depth + 1))
                    .collect::<Result<Vec<_>, _>>()?;
                Value::Array(items)
            }
            "effect/schema/ReadonlyMap" => {
                let (key, item) = (parameter(0)?, parameter(1)?);
                let entries = (0..count(self))
                    .map(|_| {
                        Ok(json!([
                            self.value(&key, depth + 1)?,
                            self.value(&item, depth + 1)?
                        ]))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Value::Array(entries)
            }
            "effect/schema/URL" => {
                Value::String(format!("https://example.com/{}", self.alphanumeric(0, 8)))
            }
            other => return Err(format!("declaration `{other}` has no Rust JSON codec")),
        })
    }

    fn items(
        &mut self,
        elements: &[Element],
        rest: &[Representation],
        constraints: &Constraints,
        depth: usize,
    ) -> Result<Vec<Value>, String> {
        let mut items = Vec::new();
        let mut omitting = false;
        for element in elements {
            omitting |= element.is_optional && (depth >= SHALLOW || self.random.chance(2));
            if omitting {
                break;
            }
            items.push(self.value(&element.ty, depth + 1)?);
        }
        let Some((item, post)) = rest.split_first() else {
            return Ok(items);
        };
        let fixed = items.len() + post.len();
        let least = constraints.min_length.unwrap_or(0).saturating_sub(fixed);
        let most = constraints
            .max_length
            .map_or(least + 4, |max| max.saturating_sub(fixed))
            .max(least);
        let count = match depth >= SHALLOW {
            true => least,
            false => least + self.random.below(most - least + 1),
        };
        for made in 0..count {
            match self.value(item, depth + 1) {
                Ok(value) => items.push(value),
                // `Array(Never)` holds only the empty array.
                Err(_) if made >= least => break,
                Err(reason) => return Err(reason),
            }
        }
        for post in post {
            items.push(self.value(post, depth + 1)?);
        }
        Ok(items)
    }

    /// A record key, as `parameter` describes it.
    fn key(&mut self, parameter: &Representation) -> Result<String, String> {
        Ok(match self.value(parameter, DEEPEST)? {
            Value::String(text) => text,
            Value::Number(number) => number.to_string(),
            other => return Err(format!("a record key cannot be {other}")),
        })
    }

    fn template_part(&mut self, part: &Representation) -> Result<String, String> {
        Ok(match self.resolve(part)?.clone() {
            Representation::Literal { literal, .. } => match literal {
                LiteralValue::String(text) | LiteralValue::Bigint(text) => text,
                LiteralValue::Number(number) => js_number(number),
                LiteralValue::Boolean(boolean) => boolean.to_string(),
            },
            Representation::String { .. } => self.alphanumeric(0, 6),
            Representation::Number(_) => (self.random.below(2000) as i64 - 1000).to_string(),
            Representation::BigInt(_) => self.random.next().to_string(),
            Representation::Boolean(_) => self.random.chance(2).to_string(),
            Representation::Union { types, .. } if !types.is_empty() => {
                let member = types[self.random.below(types.len())].clone();
                self.template_part(&member)?
            }
            Representation::TemplateLiteral { parts, .. } => {
                let mut text = String::new();
                for part in &parts {
                    text.push_str(&self.template_part(part)?);
                }
                text
            }
            other => return Err(format!("a template literal part cannot be {other:?}")),
        })
    }

    fn string(&mut self, constraints: &Constraints) -> Result<String, String> {
        if let Some(source) = &constraints.pattern {
            return Err(format!(
                "it cannot make strings matching /{source}/ yet; make this value by hand"
            ));
        }
        let mut text = match constraints.format {
            Some(Format::Uuid | Format::Guid) => self.uuid(),
            Some(Format::Ulid) => self.ulid(),
            Some(Format::Finite) => js_number(self.random.float() * 2000.0 - 1000.0),
            Some(Format::BigInt) => self.bigint(&Constraints::default()).to_string(),
            Some(Format::Base64 { url }) => {
                let bytes: Vec<u8> = (0..self.random.below(12))
                    .map(|_| self.random.next() as u8)
                    .collect();
                base64(&bytes, url)
            }
            None => {
                let least = constraints.min_length.unwrap_or(0);
                let most = constraints.max_length.unwrap_or(least + 12).max(least);
                let length = least + self.random.below(most - least + 1);
                // A length is in UTF-16 units, so one character is one unit then.
                let single_units =
                    constraints.min_length.is_some() || constraints.max_length.is_some();
                let mut text = String::new();
                while text.encode_utf16().count() < length {
                    text.push_str(self.character(constraints.ascii || single_units));
                }
                text
            }
        };
        if constraints.trimmed {
            text = text.trim().to_string();
        }
        match constraints.case {
            Some(Case::Upper) => text = text.to_ascii_uppercase(),
            Some(Case::Lower) => text = text.to_ascii_lowercase(),
            Some(Case::Capitalized) => text = change_first(&text, char::to_ascii_uppercase),
            Some(Case::Uncapitalized) => text = change_first(&text, char::to_ascii_lowercase),
            None => {}
        }
        Ok(format!(
            "{}{text}{}{}",
            constraints.starts_with, constraints.includes, constraints.ends_with
        ))
    }

    /// One character, mostly letters, sometimes what trips up encoders.
    fn character(&mut self, ascii: bool) -> &'static str {
        const PLAIN: &[&str] = &[
            "a", "b", "c", "x", "y", "z", "A", "Q", "Z", "0", "1", "9", " ", "-", "_", ".",
        ];
        const ODD_ASCII: &[&str] = &[
            "\"", "\\", "/", "\n", "\t", "\u{0}", "\u{7f}", "'", "<", "&",
        ];
        const ODD: &[&str] = &["é", "ß", "日", "\u{2028}", "\u{feff}", "😀", "🇺🇸"];
        match self.random.below(10) {
            0 => ODD_ASCII[self.random.below(ODD_ASCII.len())],
            1 if !ascii => ODD[self.random.below(ODD.len())],
            _ => PLAIN[self.random.below(PLAIN.len())],
        }
    }

    fn alphanumeric(&mut self, least: usize, most: usize) -> String {
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
        let length = least + self.random.below(most - least + 1);
        (0..length)
            .map(|_| CHARS[self.random.below(CHARS.len())] as char)
            .collect()
    }

    fn uuid(&mut self) -> String {
        let (high, low) = (self.random.next(), self.random.next());
        let hex = format!("{high:016x}{low:016x}");
        // Version 4, variant 10.
        let variant = ["8", "9", "a", "b"][(low >> 62) as usize];
        format!(
            "{}-{}-4{}-{variant}{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[13..16],
            &hex[17..20],
            &hex[20..32]
        )
    }

    fn ulid(&mut self) -> String {
        const CROCKFORD: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
        // The first character stays at 7 or below, so the timestamp fits 48 bits.
        let first = CROCKFORD[self.random.below(8)] as char;
        std::iter::once(first)
            .chain((0..25).map(|_| CROCKFORD[self.random.below(32)] as char))
            .collect()
    }

    fn number(&mut self, constraints: &Constraints) -> Value {
        let bounded = constraints.minimum.is_some() || constraints.maximum.is_some();
        if !constraints.finite && !constraints.int && !bounded && self.random.below(12) == 0 {
            return json!(["NaN", "Infinity", "-Infinity"][self.random.below(3)]);
        }
        let scale = if self.random.chance(2) { 1_000.0 } else { 1e9 };
        let (mut low, mut high) = match (constraints.minimum, constraints.maximum) {
            (Some(low), Some(high)) => (low, high),
            (Some(low), None) => (low, low + scale),
            (None, Some(high)) => (high - scale, high),
            (None, None) => (-scale, scale),
        };
        if constraints.int {
            (low, high) = (low.ceil(), high.floor());
        }
        if let Some(divisor) = constraints.multiple_of.filter(|divisor| *divisor > 0.0) {
            let (first, last) = ((low / divisor).ceil(), (high / divisor).floor());
            let steps = (last - first).max(0.0) as u64;
            let step = first + self.random.below_u64(steps + 1) as f64;
            return json!(step * divisor);
        }
        let value = match self.random.below(6) {
            0 => low,
            1 => high,
            2 if low <= 0.0 && high >= 0.0 => 0.0,
            _ => low + self.random.float() * (high - low),
        };
        let value = if constraints.int {
            value.round().clamp(low, high)
        } else {
            value
        };
        json!(value)
    }

    fn bigint(&mut self, constraints: &Constraints) -> i128 {
        let low = constraints.big_minimum.unwrap_or(-(1 << 70));
        let high = constraints.big_maximum.unwrap_or(1 << 70).max(low);
        let span = (high - low) as u128;
        let offset = ((self.random.next() as u128) << 64 | self.random.next() as u128) % (span + 1);
        low + offset as i128
    }

    /// Any JSON, small.
    fn json(&mut self, depth: usize) -> Value {
        match self.random.below(if depth >= SHALLOW { 4 } else { 6 }) {
            0 => Value::Null,
            1 => Value::Bool(self.random.chance(2)),
            2 => json!((self.random.below(2000) as i64) - 1000),
            3 => Value::String(self.alphanumeric(0, 6)),
            4 => Value::Array(
                (0..self.random.below(3))
                    .map(|_| self.json(depth + 1))
                    .collect(),
            ),
            _ => Value::Object(
                (0..self.random.below(3))
                    .map(|_| (self.alphanumeric(1, 4), self.json(depth + 1)))
                    .collect(),
            ),
        }
    }
}

/// What a node's checks ask of its values, as far as the generator aims for it. Whatever else they
/// ask is met by trying again.
#[derive(Default)]
struct Constraints {
    min_length: Option<usize>,
    max_length: Option<usize>,
    minimum: Option<f64>,
    maximum: Option<f64>,
    big_minimum: Option<i128>,
    big_maximum: Option<i128>,
    int: bool,
    finite: bool,
    multiple_of: Option<f64>,
    format: Option<Format>,
    pattern: Option<String>,
    trimmed: bool,
    ascii: bool,
    case: Option<Case>,
    starts_with: String,
    ends_with: String,
    includes: String,
}

#[derive(Clone, Copy)]
enum Format {
    Uuid,
    Guid,
    Ulid,
    Finite,
    BigInt,
    Base64 { url: bool },
}

#[derive(Clone, Copy)]
enum Case {
    Upper,
    Lower,
    Capitalized,
    Uncapitalized,
}

impl Constraints {
    fn of(checks: &[Check]) -> Self {
        let mut constraints = Self::default();
        for check in checks {
            constraints.add(check);
        }
        constraints
    }

    fn add(&mut self, check: &Check) {
        let representation = match check {
            Check::FilterGroup { checks, .. } => {
                for check in checks {
                    self.add(check);
                }
                return;
            }
            Check::Filter {
                representation: Some(representation),
                ..
            } => representation,
            Check::Filter { .. } => return,
        };
        let payload = &representation.payload;
        let number = |key: &str| payload[key].as_f64();
        let count = |key: &str| number(key).map(|value| value.max(0.0) as usize);
        let text = |key: &str| payload[key].as_str().unwrap_or_default().to_string();
        let big = |key: &str| {
            payload[key]
                .as_str()
                .and_then(|text| text.parse::<i128>().ok())
        };
        let name = representation
            .id
            .strip_prefix("effect/schema/")
            .unwrap_or(&representation.id);
        let raise = |bound: &mut Option<usize>, value: Option<usize>, keep_max: bool| {
            if let Some(value) = value {
                *bound = Some(match (*bound, keep_max) {
                    (Some(old), true) => old.max(value),
                    (Some(old), false) => old.min(value),
                    (None, _) => value,
                });
            }
        };
        match name {
            "isMinLength" | "isMinSize" | "isMinCodePoints" => raise(
                &mut self.min_length,
                count("minLength")
                    .or(count("minSize"))
                    .or(count("minCodePoints")),
                true,
            ),
            "isMaxLength" | "isMaxSize" | "isMaxCodePoints" => raise(
                &mut self.max_length,
                count("maxLength")
                    .or(count("maxSize"))
                    .or(count("maxCodePoints")),
                false,
            ),
            "isLengthBetween" | "isBetweenLength" => {
                raise(&mut self.min_length, count("minimum"), true);
                raise(&mut self.max_length, count("maximum"), false);
            }
            "isFinite" => self.finite = true,
            "isInt" => {
                self.int = true;
                self.finite = true;
            }
            "isGreaterThan" => self.minimum = number("exclusiveMinimum"),
            "isGreaterThanOrEqualTo" => self.minimum = number("minimum"),
            "isLessThan" => self.maximum = number("exclusiveMaximum"),
            "isLessThanOrEqualTo" => self.maximum = number("maximum"),
            "isBetween" => {
                self.minimum = number("minimum");
                self.maximum = number("maximum");
            }
            "isMultipleOf" => self.multiple_of = number("divisor").map(f64::abs),
            "isGreaterThanBigInt" => self.big_minimum = big("exclusiveMinimum").map(|n| n + 1),
            "isGreaterThanOrEqualToBigInt" => self.big_minimum = big("minimum"),
            "isLessThanBigInt" => self.big_maximum = big("exclusiveMaximum").map(|n| n - 1),
            "isLessThanOrEqualToBigInt" => self.big_maximum = big("maximum"),
            "isBetweenBigInt" => {
                self.big_minimum = big("minimum");
                self.big_maximum = big("maximum");
            }
            "isUUID" => self.format = Some(Format::Uuid),
            "isGUID" => self.format = Some(Format::Guid),
            "isULID" => self.format = Some(Format::Ulid),
            "isStringFinite" => self.format = Some(Format::Finite),
            "isStringBigInt" => self.format = Some(Format::BigInt),
            "isBase64" => self.format = Some(Format::Base64 { url: false }),
            "isBase64Url" => self.format = Some(Format::Base64 { url: true }),
            "isPattern" => self.pattern = Some(text("source")),
            "isTrimmed" => self.trimmed = true,
            "isAscii" => self.ascii = true,
            "isUppercased" => self.case = Some(Case::Upper),
            "isLowercased" => self.case = Some(Case::Lower),
            "isCapitalized" => self.case = Some(Case::Capitalized),
            "isUncapitalized" => self.case = Some(Case::Uncapitalized),
            "isStartingWith" => self.starts_with = text("startsWith"),
            "isEndingWith" => self.ends_with = text("endsWith"),
            "isIncluding" => self.includes = text("includes"),
            _ => {}
        }
    }
}

fn literal_json(literal: &LiteralValue) -> Value {
    match literal {
        LiteralValue::String(text) | LiteralValue::Bigint(text) => Value::String(text.clone()),
        LiteralValue::Number(number) if number.is_finite() => json!(number),
        LiteralValue::Number(number) => Value::String(js_number(*number)),
        LiteralValue::Boolean(boolean) => Value::Bool(*boolean),
    }
}

/// A number as JavaScript's `String(n)` writes it.
fn js_number(number: f64) -> String {
    crate::json::number_to_string(number)
}

fn change_first(text: &str, change: fn(&char) -> char) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => std::iter::once(change(&first)).chain(chars).collect(),
        None => String::new(),
    }
}

fn base64(bytes: &[u8], url: bool) -> String {
    let alphabet: &[u8; 64] = match url {
        true => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
        false => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
    };
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let triple = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..=chunk.len() {
            text.push(alphabet[(triple >> (18 - 6 * index) & 63) as usize] as char);
        }
        if !url {
            text.push_str(&"=".repeat(3 - chunk.len()));
        }
    }
    text
}

/// `Date.prototype.toISOString` for a time from 1970 on.
fn iso_string(millis: i64) -> String {
    let days = millis.div_euclid(86_400_000);
    let of_day = millis.rem_euclid(86_400_000);
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    )
}

/// SplitMix64: small, fast, and the same everywhere for a seed.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Below `bound`, which is above 0.
    fn below(&mut self, bound: usize) -> usize {
        self.below_u64(bound as u64) as usize
    }

    fn below_u64(&mut self, bound: u64) -> u64 {
        self.next() % bound.max(1)
    }

    /// True one time in `odds`.
    fn chance(&mut self, odds: usize) -> bool {
        self.below(odds) == 0
    }

    /// In `[0, 1)`.
    fn float(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_strings_match_javascript() {
        assert_eq!(iso_string(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_string(1_767_225_600_000), "2026-01-01T00:00:00.000Z");
        assert_eq!(iso_string(951_782_400_123), "2000-02-29T00:00:00.123Z");
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b"", false), "");
        assert_eq!(base64(b"f", false), "Zg==");
        assert_eq!(base64(b"fo", false), "Zm8=");
        assert_eq!(base64(b"foo", false), "Zm9v");
        assert_eq!(base64(&[0xfb, 0xff], true), "-_8");
    }

    #[test]
    fn the_same_seed_makes_the_same_values() {
        assert_eq!(sample::<Vec<String>>(7, 20), sample::<Vec<String>>(7, 20));
        assert_ne!(sample::<Vec<String>>(7, 20), sample::<Vec<String>>(8, 20));
    }
}
