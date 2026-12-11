//! A crate laid out as Modrinth's are: public modules, private ones re-exported, and globs.
pub mod diff;
pub mod icons;
mod shared;

pub use diff::*;
pub use icons as pictures;
pub use shared::{ContentType, Error as SharedError};

#[derive(Schema)]
pub struct Root;

#[derive(Schema)]
struct Private;

#[derive(rsfx::schema::Schema)]
pub struct Generic<T>(T);

#[derive(Clone)]
pub struct NotSchema;

mod inline {
    #[derive(Schema)]
    pub struct Inline;

    // Relative to `src/inline/`, as rustc reads a path inside an inline module.
    #[path = "custom.rs"]
    pub mod child;
}
pub use inline::Inline;
pub use inline::child::Custom;

// Off in the build, so its missing file is never read.
#[cfg(feature = "extra")]
pub mod extra;

#[cfg(test)]
mod tests;

// Each finds the other through a glob, and neither holds `Missing`.
pub mod ring_a {
    pub use super::ring_b::*;
    pub use std::path::Path as External;
}
pub mod ring_b {
    pub use super::ring_a::*;
}

pub mod left {
    #[derive(Schema)]
    pub struct Twin;

    #[derive(Schema)]
    pub struct Hidden;
}
pub mod right {
    #[derive(Schema)]
    pub struct Twin;
}
// `Twin` is ambiguous here, and the private `Hidden` shadows the glob's.
pub mod both {
    pub use super::left::*;
    pub use super::right::*;

    struct Hidden;
}

// Its key would be `left_Twin`'s if keys were not checked.
#[allow(non_camel_case_types)]
#[derive(Schema)]
pub struct left_Twin;
