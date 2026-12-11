//! A contract TypeScript imports from Rust comes back to Rust through `import!` as the Rust type
//! itself, not a copy.

use rsfx::import;
use rsfx::schema;
use serde_json::json;

import!({ ServerMessage as Imported, UserStatus } from "@acme/contracts/presence");

#[test]
fn import_gives_back_the_rust_type() {
    let message: Imported = presence::ServerMessage::UserOffline {
        id: presence::UserId("a1B2c3D4".into()),
    };
    let _: fn(UserStatus) -> presence::UserStatus = |status| status;
    let encoded = schema::encode(&message).expect("encodes");
    assert_eq!(encoded, json!({ "type": "user_offline", "id": "a1B2c3D4" }));
    assert_eq!(schema::decode::<Imported>(encoded), Ok(message));
}
