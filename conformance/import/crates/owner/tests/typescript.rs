//! Writes the TypeScript copy of this crate's types, and fails while the committed one is stale.

use rsfx::schema::Export;

#[test]
fn typescript() {
    rsfx::testing::typescript(
        "../../contracts/src/owner.ts",
        Export::new()
            .schema::<owner::a::Id>("AId")
            .schema::<owner::b::Id>("BId"),
    );
}
