//! A second crate of types whose home is Rust, as Amberite's engine names types of both
//! `modrinth_content_management` and `minecraft_meta_manifest`. TypeScript imports them from
//! `contracts/src/catalog.ts`, which `tests/typescript.rs` writes.

use rsfx::schema::Schema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Schema, Serialize, Deserialize)]
pub struct GameVersion {
    pub id: String,
    pub stable: bool,
}
