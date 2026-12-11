//! A contract TypeScript imports from Rust comes back to Rust through `import!`, as a type of its
//! own that holds the same values to the same rules.

use rsfx::import;
use rsfx::schema;
use serde_json::{Value, json};

import!({ ServerMessage as Imported } from "@acme/contracts/presence");

fn through_both(value: Value) -> (Result<Value, String>, Result<Value, String>) {
    let home = schema::decode::<presence::ServerMessage>(value.clone())
        .and_then(|message| schema::encode(&message));
    let imported = schema::decode::<Imported>(value).and_then(|message| schema::encode(&message));
    (
        home.map_err(|error| error.to_string()),
        imported.map_err(|error| error.to_string()),
    )
}

#[test]
fn the_imported_copy_keeps_the_rust_rules() {
    // Millisecond precision, where chrono's spelling and Effect's agree.
    let status = json!({
        "type": "status_update",
        "status": { "user_id": "a1B2c3D4", "profile_name": null, "last_update": "2026-12-11T10:00:00.250Z" },
    });
    let notice = json!({ "type": "notice", "text": "back soon", "expiresInSeconds": 60 });
    for value in [status, notice] {
        let (home, imported) = through_both(value.clone());
        assert_eq!(home, Ok(value.clone()));
        assert_eq!(imported, Ok(value));
    }

    let bad_id = json!({ "type": "user_offline", "id": "short" });
    let (home, imported) = through_both(bad_id);
    assert!(home.is_err());
    assert_eq!(home, imported);
}
