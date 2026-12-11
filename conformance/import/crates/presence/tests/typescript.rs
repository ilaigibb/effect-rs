//! Writes the TypeScript copy of this crate's types, and fails while the committed one is stale.

use presence::{ServerMessage, UserId, UserStatus};
use rsfx::schema::Export;

#[test]
fn typescript() {
    rsfx::testing::typescript(
        "../../contracts/src/presence.ts",
        Export::new()
            .schema::<UserId>("UserId")
            .schema::<UserStatus>("UserStatus")
            .schema::<ServerMessage>("ServerMessage"),
    );
}
