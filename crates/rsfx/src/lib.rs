//! Rust Effects (`rsfx`): the parts of Effect that Rust lacks, built on tokio.
//!
//! Mirrors the root `effect` package: [`Exit`] and [`Cause`] with Effect's wire encoding,
//! [`Redacted`], [`Scope`], fibers that wait for their cleanup when interrupted, [`schema`] with
//! Effect's JSON rules, [`json`] written as JavaScript writes it, and [`tracer`] spans.

// The `Schema` derive names `::rsfx`, including inside this crate.
extern crate self as rsfx;

mod cause;
#[cfg(feature = "codegen")]
pub mod codegen;
mod defect;
mod exit;
mod fiber;
pub mod json;
mod redacted;
mod runtime;
pub mod schema;
mod scope;
pub mod testing;
pub mod tracer;

pub use cause::{Cause, Reason};
pub use defect::{Defect, die};
pub use exit::{Exit, Never};
pub use fiber::{
    Ensuring, Fiber, FiberId, InterruptHandle, Uninterruptible, ensuring, fiber_id, new_fiber_id,
    uninterruptible,
};
pub use redacted::Redacted;
#[cfg(feature = "derive")]
#[doc(hidden)]
pub use rsfx_macros::__import_request;
/// Imports TypeScript contracts: `use rsfx::import;`, then
/// `import!({ Todo } from "@acme/contracts/todos")`. See the `rsfx-ts` crate.
#[cfg(feature = "derive")]
pub use rsfx_macros::import;
pub use runtime::shutdown_signal;
pub use scope::Scope;
