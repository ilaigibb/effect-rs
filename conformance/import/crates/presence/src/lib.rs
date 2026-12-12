//! Types whose home is Rust, as a crate kept close to its upstream holds them. TypeScript imports
//! the crate as the package `presence`, which `rsfx-codegen rust` writes.

pub mod status;

use rsfx::schema::Schema;
use serde::{Deserialize, Serialize};

pub use status::{UserId, UserStatus};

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
