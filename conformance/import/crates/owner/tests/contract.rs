//! A contract that holds one of two same-named Rust types comes back holding that one.

rsfx::import!({ OwnerBadge } from "@acme/contracts");

use rsfx::schema;
use serde_json::json;

#[test]
fn a_contract_holds_the_same_named_type_it_names() {
    let badge = OwnerBadge {
        id: owner::b::Id(7),
        label: "first".into(),
    };
    let encoded = schema::encode(&badge).expect("encodes");
    assert_eq!(encoded, json!({ "id": 7, "label": "first" }));
    assert_eq!(schema::decode::<OwnerBadge>(encoded), Ok(badge));
}
