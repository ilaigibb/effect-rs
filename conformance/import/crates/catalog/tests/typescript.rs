//! Writes the TypeScript copy of this crate's types, and fails while the committed one is stale.

use catalog::GameVersion;
use rsfx::schema::Export;

#[test]
fn typescript() {
    rsfx::testing::typescript(
        "../../contracts/src/catalog.ts",
        Export::new().schema::<GameVersion>("GameVersion"),
    );
}
