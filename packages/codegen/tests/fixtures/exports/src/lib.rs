//! A crate laid out as Modrinth's are: public modules, private ones re-exported, and globs.
pub mod diff;
pub mod icons;
mod shared;

pub use diff::*;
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
}
pub use inline::Inline;

#[cfg(test)]
mod tests;
