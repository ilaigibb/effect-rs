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

// `first` binds `X` privately, so its glob of `lone` brings none, while `X` in `second` is
// ambiguous: neither exports `X`, though both read `lone`.
mod lone {
    #[derive(Schema)]
    pub struct X;
}
mod also {
    #[derive(Schema)]
    pub struct X;
}
pub mod first {
    use super::also::X;
    pub use super::lone::*;
}
pub mod second {
    pub use super::lone::*;
    pub use super::also::*;
}
pub use first::*;
pub use second::*;

// TypeScript keys keep only ASCII, so both would be `Caf` if keys were not checked there.
#[derive(Schema)]
pub struct Café;
#[derive(Schema)]
pub struct Caf;

// Its key would be `left_Twin`'s if keys were not checked.
#[allow(non_camel_case_types)]
#[derive(Schema)]
pub struct left_Twin;
