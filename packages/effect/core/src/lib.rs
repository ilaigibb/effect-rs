//! Rust Effects (`rsfx`): the parts of Effect that Rust lacks, built on tokio. Use it through the
//! `rsfx` crate.
//!
//! Mirrors the `effect` package. The root holds [`Exit`] and [`Cause`] with Effect's wire
//! encoding, [`Redacted`], [`Scope`], fibers that wait for their cleanup when interrupted,
//! [`schema`] with Effect's JSON rules, [`json`] written as JavaScript writes it, and [`tracer`]
//! spans. Each subpath is a module behind a feature: `rpc`, `socket`, `http`, `http_api`, `sql`.

// Macros name `::rsfx`, including inside this crate.
extern crate self as rsfx;

// What `#[derive(Schema)]` expands next to each type. The `rsfx` crate's imports replace it with
// the generated code that names the type's crate's Rust types, which only that crate can hold.
#[doc(hidden)]
#[macro_export]
macro_rules! __home {
    ($($input:tt)*) => {};
}

mod cause;
pub mod clock;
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
mod subscription_ref;
pub mod testing;
pub mod tracer;

// Modules keep Effect's file names, so `rpc/rpc.rs` is `Rpc.ts`.
#[cfg(any(feature = "http", feature = "rpc"))]
pub mod http;
#[cfg(feature = "http-api")]
#[allow(clippy::module_inception)]
pub mod http_api;
#[cfg(feature = "rpc")]
#[allow(clippy::module_inception)]
pub mod rpc;
#[cfg(feature = "socket")]
#[allow(clippy::module_inception)]
pub mod socket;
#[cfg(feature = "sql")]
pub mod sql;

pub use cause::{Cause, Reason};
pub use defect::{Defect, die};
pub use exit::{Exit, Never};
pub use fiber::{
    Ensuring, Fiber, FiberId, InterruptHandle, Uninterruptible, ensuring, fiber_id, new_fiber_id,
    uninterruptible,
};
pub use redacted::Redacted;
pub use runtime::shutdown_signal;
pub use scope::Scope;
pub use subscription_ref::{Changes, SubscriptionRef};
