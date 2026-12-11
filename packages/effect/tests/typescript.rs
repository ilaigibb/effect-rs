//! `rsfx::testing::typescript` fails loudly on a missing or stale file, and fixes it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use rsfx::schema::{Export, Schema};
use serde::{Deserialize, Serialize};

#[derive(Schema, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Presence {
    #[schema(check(is_min_length(1)))]
    user_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(optional_key)]
    status: Option<String>,
}

fn write(path: &Path) -> Result<(), String> {
    let export = Export::new().schema::<Presence>("Presence");
    catch_unwind(AssertUnwindSafe(|| rsfx::testing::typescript(path, export)))
        .map_err(|panic| panic.downcast_ref::<String>().cloned().unwrap_or_default())
}

#[test]
fn a_missing_or_stale_file_fails_and_is_rewritten() {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("rsfx-typescript/presence.ts");
    let _ = std::fs::remove_file(&path);

    let missing = write(&path).unwrap_err();
    assert!(missing.contains("was missing"), "{missing}");
    let source = std::fs::read_to_string(&path).unwrap();
    assert!(
        source.contains("export const Presence = Schema.Struct("),
        "{source}"
    );
    assert!(source.contains("Schema.isMinLength(1)"), "{source}");
    assert!(
        source.contains("`cargo test -p rsfx` updates it"),
        "{source}"
    );

    write(&path).unwrap();
    std::fs::write(&path, source.replace('\n', "\r\n")).unwrap();
    write(&path).unwrap();

    std::fs::write(&path, source.replace("isMinLength(1)", "isMinLength(2)")).unwrap();
    let stale = write(&path).unwrap_err();
    assert!(stale.contains("was out of date"), "{stale}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
}
