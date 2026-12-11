//! Rust types whose schemas `@rsfx/codegen`'s tests check against real Effect.
//!
//! `schema_fixtures export` prints their document; `schema_fixtures roundtrip` reads
//! `{ "name", "json" }` lines and answers with Rust's decode-then-encode of each value.
//! `schema_fixtures parse` reads `{ "document", "json", "encode" }` lines and answers whether
//! Rust's parser takes the value, as a decoded input or as a value Rust sends, and the JSON it
//! hands serde, or why it rejects it. conformance/schema/differential.test.ts uses it too.

// Users name this crate `rsfx` through the facade, and derive output does too.
extern crate rsfx_core as rsfx;

use std::collections::BTreeMap;
use std::io::BufRead;

use rsfx::Redacted;
use rsfx::schema::{
    self, BigInt, DateTimeUtc, Export, Schema, StringInt, TaggedOption, Uint8Array, Uuid,
};
use serde::{Deserialize, Serialize};

#[derive(Schema, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    #[schema(check(is_min_length(1), is_max_length(20)))]
    display_name: String,
    #[schema(safe_int)]
    age: i64,
    level: u8,
    score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nickname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    team: Option<String>,
    manager: Option<String>,
    tags: Vec<Slug>,
}

#[derive(Schema, Serialize, Deserialize)]
#[serde(transparent)]
#[schema(check(is_pattern("^[a-z][a-z0-9-]*$")))]
struct Slug(String);

#[derive(Schema, Serialize, Deserialize)]
#[serde(tag = "_tag")]
enum Shape {
    Circle { radius: f64 },
    Square { side: f64 },
}

#[derive(Schema, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    ReadOnly,
    ReadWrite,
}

#[derive(Schema, Serialize, Deserialize)]
enum Event {
    Ping,
    Message(String),
}

#[derive(Schema, Serialize, Deserialize)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    Count(u32),
    Name(String),
}

#[derive(Schema, Serialize, Deserialize)]
#[serde(tag = "_tag")]
struct NotFound {
    id: String,
}

#[derive(Schema, Serialize, Deserialize)]
struct Tree {
    value: f64,
    children: Vec<Tree>,
}

#[derive(Schema, Serialize, Deserialize)]
struct Wire {
    when: DateTimeUtc,
    id: Uuid,
    bytes: Uint8Array,
    big: BigInt,
    wide: StringInt<i64>,
    maybe: TaggedOption<String>,
    secret: Redacted<String>,
    scores: BTreeMap<String, f64>,
    pair: (String, u8),
}

fn roundtrip<T: Schema + Serialize + serde::de::DeserializeOwned + 'static>(
    text: &str,
) -> Result<String, String> {
    let value: T = schema::decode_str(text).map_err(|error| error.to_string())?;
    schema::encode(&value)
        .map(|json| json.to_string())
        .map_err(|error| error.to_string())
}

fn main() {
    let export = Export::new()
        .schema::<User>("User")
        .schema::<Shape>("Shape")
        .schema::<Mode>("Mode")
        .schema::<Event>("Event")
        .schema::<Adjacent>("Adjacent")
        .schema::<NotFound>("NotFound")
        .schema::<Tree>("Tree")
        .schema::<Wire>("Wire");
    match std::env::args().nth(1).as_deref() {
        Some("export") => export.print(),
        Some("roundtrip") => {
            for line in std::io::stdin().lock().lines() {
                let request: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
                let text = request["json"].as_str().unwrap();
                let result = match request["name"].as_str().unwrap() {
                    "User" => roundtrip::<User>(text),
                    "Shape" => roundtrip::<Shape>(text),
                    "Mode" => roundtrip::<Mode>(text),
                    "Event" => roundtrip::<Event>(text),
                    "Adjacent" => roundtrip::<Adjacent>(text),
                    "NotFound" => roundtrip::<NotFound>(text),
                    "Tree" => roundtrip::<Tree>(text),
                    "Wire" => roundtrip::<Wire>(text),
                    other => Err(format!("unknown fixture {other}")),
                };
                let response = match result {
                    Ok(json) => serde_json::json!({ "ok": json }),
                    Err(error) => serde_json::json!({ "error": error }),
                };
                println!("{response}");
            }
        }
        Some("parse") => {
            for line in std::io::stdin().lock().lines() {
                let request: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
                let document: schema::Document =
                    serde_json::from_value(request["document"].clone()).unwrap();
                let value: serde_json::Value =
                    serde_json::from_str(request["json"].as_str().unwrap()).unwrap();
                let response = match schema::Parser::new(document) {
                    Err(error) => serde_json::json!({ "unsupported": error.to_string() }),
                    Ok(parser) => {
                        let result = match request["encode"].as_bool() == Some(true) {
                            true => parser.validate(&value).map(|()| value),
                            false => parser.decode(value),
                        };
                        match result {
                            Ok(value) => serde_json::json!({ "ok": true, "value": value }),
                            Err(error) => serde_json::json!({ "error": error.to_string() }),
                        }
                    }
                };
                println!("{response}");
            }
        }
        _ => eprintln!("usage: schema_fixtures <export|roundtrip|parse>"),
    }
}
