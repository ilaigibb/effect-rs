//! @title Letting TypeScript import a Rust type
//!
//! The crate that owns the types lists the ones TypeScript imports, in one test. It writes their
//! Effect schemas to a TypeScript file the contracts package imports. Commit the file; the test
//! fails while it is stale.
use rsfx::schema::{DateTimeUtc, Export, Schema};
use serde::{Deserialize, Serialize};

// In a real crate these live in `src/`, and the test imports them.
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

#[test]
fn typescript() {
    rsfx::testing::typescript(
        // Relative to the crate: here, a folder of the contracts package beside it.
        "src/11_schema/fixtures/presence.ts",
        Export::new()
            .schema::<UserId>("UserId")
            .schema::<UserStatus>("UserStatus"),
    );
}
