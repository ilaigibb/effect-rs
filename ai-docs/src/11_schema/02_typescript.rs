//! @title A Rust crate TypeScript imports
//!
//! Nothing marks the crate for TypeScript: every public type with `#[derive(Schema)]` is in its
//! package, `acme-presence` as `@acme/presence`, and each public module is a subpath.
use rsfx::schema::{DateTimeUtc, Schema};
use serde::{Deserialize, Serialize};

#[derive(Schema, Serialize, Deserialize)]
#[serde(transparent)]
#[schema(check(is_pattern("^[0-9A-Za-z]{8}$")))]
pub struct UserId(pub String);

#[derive(Schema, Serialize, Deserialize)]
pub struct UserStatus {
    pub user_id: UserId,
    // `Schema.NullOr(Schema.String)`, as serde writes `None`.
    pub profile_name: Option<String>,
    pub last_update: DateTimeUtc,
}
