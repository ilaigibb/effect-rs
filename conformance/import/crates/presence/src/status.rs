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
