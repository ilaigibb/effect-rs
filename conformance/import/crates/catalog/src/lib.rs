//! A second crate of types whose home is Rust, as Amberite's engine names types of both
//! `modrinth_content_management` and `minecraft_meta_manifest`. TypeScript imports it as the
//! package `catalog`. Like Modrinth's crates, it defines its types in a private module and
//! re-exports them, so code that names one must use the public path.

mod model;

pub use model::GameVersion;
