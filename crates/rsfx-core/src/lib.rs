//! Rust Effects (`rsfx`): the parts of Effect that Rust lacks, built on tokio.
//!
//! Mirrors the root `effect` package: [`Exit`] and [`Cause`] with Effect's wire encoding,
//! [`Redacted`], [`Scope`], fibers that wait for their cleanup when interrupted, [`schema`] with
//! Effect's JSON rules, [`json`] written as JavaScript writes it, and [`tracer`] spans.

// The `Schema` derive names `::rsfx`, including inside this crate.
extern crate self as rsfx;

#[cfg(feature = "arbitrary")]
pub mod arbitrary;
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
