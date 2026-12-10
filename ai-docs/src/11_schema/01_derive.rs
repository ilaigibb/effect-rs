//! @title Decoding a settings file through a derived schema
//!
//! `#[derive(Schema)]` next to serde's derives gives a Rust type the schema Effect would write
//! for it, read from serde's attributes. `schema::decode` then holds JSON to Effect's rules:
//! checks run, unknown keys are dropped, and errors read as Effect's.
use rsfx::schema::{self, Schema};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// A setting the app reads from a file a user can edit, so it is checked as Effect checks.
#[derive(Debug, Schema, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncSettings {
    // `Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(64))`
    #[schema(check(is_min_length(1), is_max_length(64)))]
    device_name: String,
    // `i64` crosses as a string unless marked safe: `Schema.Int` with a safe-integer check.
    #[schema(safe_int)]
    interval_seconds: i64,
    // `Schema.optionalKey(Schema.String)`: the key may be missing, but not `null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    proxy: Option<String>,
    mode: SyncMode,
}

/// A union of string literals: `Schema.Literals(["manual", "automatic"])`.
#[derive(Debug, Schema, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SyncMode {
    Manual,
    Automatic,
}

/// A tagged error, as `Schema.TaggedError` encodes one.
#[derive(Debug, Schema, Serialize, Deserialize)]
#[serde(tag = "_tag")]
struct SettingsInvalid {
    message: String,
}

fn load(text: &str) -> Result<SyncSettings, SettingsInvalid> {
    schema::decode_str(text).map_err(|error| SettingsInvalid {
        message: error.to_string(),
    })
}

fn main() {
    let settings = load(r#"{ "deviceName": "laptop", "intervalSeconds": 60, "mode": "manual" }"#);
    println!("{settings:?}");

    // Fails as Effect fails: `Expected a value with a length of at least 1 at ["deviceName"]`.
    let empty = json!({ "deviceName": "", "intervalSeconds": 60, "mode": "manual" });
    println!("{:?}", load(&empty.to_string()));

    // The schema document, as Effect's `SchemaRepresentation` writes it.
    println!(
        "{}",
        schema::Export::new()
            .schema::<SyncSettings>("SyncSettings")
            .to_json()
    );
}
