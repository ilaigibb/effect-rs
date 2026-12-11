//! Types whose home is Rust, as a crate kept close to its upstream holds them. TypeScript imports
//! them from `contracts/src/presence.ts`, which `tests/typescript.rs` writes.

use rsfx::schema::{DateTimeUtc, Schema};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Schema, Serialize, Deserialize)]
#[serde(transparent)]
#[schema(check(is_pattern("^[0-9A-Za-z]{8}$")))]
pub struct UserId(pub String);

#[derive(Clone, Debug, PartialEq, Schema, Serialize, Deserialize)]
pub struct UserStatus {
    pub user_id: UserId,
    pub profile_name: Option<String>,
    pub last_update: DateTimeUtc,
}

#[derive(Clone, Debug, PartialEq, Schema, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    StatusUpdate {
        status: UserStatus,
    },
    UserOffline {
        id: UserId,
    },
    #[serde(rename_all = "camelCase")]
    Notice {
        #[schema(check(is_max_length(280)))]
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(optional_key)]
        expires_in_seconds: Option<u32>,
    },
}
