//! Rust Effects (`rsfx`): the parts of Effect that Rust lacks, built on tokio. Use it through the
//! `rsfx` crate.
//!
//! Mirrors the `effect` package. The root holds [`Exit`] and [`Cause`] with Effect's wire
//! encoding, [`Redacted`], [`Scope`], fibers that wait for their cleanup when interrupted,
//! [`FiberMap`], [`FiberSet`] and [`FiberHandle`], which own them,
//! [`schema`] with Effect's JSON rules, [`json`] written as JavaScript writes it, and [`tracer`]
//! spans, [`persistence`]'s stores and [`request_resolver::persisted`], [`reactivity`]'s invalidation,
//! [`SubscriptionRef`], which publishes its changes, [`PubSub`], [`Queue`], [`Deferred`],
//! [`Latch`], [`cron`], and [`glob`], [`path_filter`], [`ignore_file`] and [`path`] for paths.
//! Each subpath that needs more crates is a module behind a feature: `rpc`, `socket`, `http`,
//! `http_api`, `process`, `sql`, `workflow`.

// Macros name `::rsfx`, including inside this crate.
extern crate self as rsfx;

/// Whether `module_path!()` is a crate's root: `import!` checks it holds a crate's hosted code there.
#[doc(hidden)]
pub const fn __is_root(module_path: &str) -> bool {
    let bytes = module_path.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b':' {
            return false;
        }
        index += 1;
    }
    true
}

mod cause;
pub mod clock;
#[cfg(feature = "codegen")]
pub mod codegen;
pub mod cron;
mod defect;
mod deferred;
mod exit;
mod fiber;
pub mod fiber_handle;
pub mod fiber_map;
pub mod fiber_set;
pub mod file_system;
pub mod glob;
pub mod ignore_file;
pub mod json;
mod latch;
mod partitioned_semaphore;
pub mod path;
pub mod path_filter;
pub mod persistence;
pub mod platform_error;
mod pub_sub;
mod queue;
mod random;
pub mod rc_map;
pub mod reactivity;
mod redacted;
pub mod request_resolver;
mod runtime;
pub mod schedule;
pub mod schema;
mod scope;
mod semaphore;
mod subscription_ref;
pub mod testing;
pub mod tracer;

// Modules keep Effect's file names, so `rpc/rpc.rs` is `Rpc.ts`.
#[cfg(any(feature = "http", feature = "rpc"))]
pub mod http;
#[cfg(feature = "http-api")]
#[allow(clippy::module_inception)]
pub mod http_api;
#[cfg(feature = "process")]
pub mod process;
#[cfg(feature = "rpc")]
#[allow(clippy::module_inception)]
pub mod rpc;
#[cfg(feature = "socket")]
#[allow(clippy::module_inception)]
pub mod socket;
#[cfg(feature = "sql")]
pub mod sql;
#[cfg(feature = "workflow")]
pub mod workflow;

/// `import!`'s `Workflow.make`: the payload type's `workflow::Workflow`, when `workflow` is on.
#[doc(hidden)]
#[cfg(feature = "workflow")]
#[macro_export]
macro_rules! __workflow {
    ($payload:ty, $tag:literal, $success:ty, $error:ty, [$(($key:literal, $value:literal)),*]) => {
        impl $crate::workflow::Workflow for $payload {
            const TAG: &'static str = $tag;
            type Success = $success;
            type Error = $error;
            const ANNOTATIONS: &'static [(&'static str, &'static str)] = &[$(($key, $value)),*];

            fn encode_success(
                value: &Self::Success,
            ) -> ::std::result::Result<$crate::schema::codec::Value, $crate::schema::SchemaError> {
                $crate::schema::encode(value)
            }

            fn decode_success(
                json: $crate::schema::codec::Value,
            ) -> ::std::result::Result<Self::Success, $crate::schema::SchemaError> {
                $crate::schema::decode(json)
            }

            fn encode_error(
                error: &Self::Error,
            ) -> ::std::result::Result<$crate::schema::codec::Value, $crate::schema::SchemaError> {
                $crate::schema::encode(error)
            }

            fn decode_error(
                json: $crate::schema::codec::Value,
            ) -> ::std::result::Result<Self::Error, $crate::schema::SchemaError> {
                $crate::schema::decode(json)
            }
        }
    };
}

#[doc(hidden)]
#[cfg(not(feature = "workflow"))]
#[macro_export]
macro_rules! __workflow {
    ($($workflow:tt)*) => {};
}

/// `import!`'s `HttpApi`: its module and struct, when `http-api` is on.
#[doc(hidden)]
#[cfg(feature = "http-api")]
#[macro_export]
macro_rules! __http_api {
    ($name:ident $module:ident { $($item:item)* }) => { $($item)* };
}

#[doc(hidden)]
#[cfg(not(feature = "http-api"))]
#[macro_export]
macro_rules! __http_api {
    ($name:ident $module:ident { $($item:item)* }) => {
        #[allow(non_camel_case_types)]
        pub struct $name(pub ())
        where
            for<'a> &'a (): $crate::HttpApiFeature;
        pub mod $module {}
    };
}

/// Holds only with `http-api`, so an imported `HttpApi` without it fails where it is used.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "an imported HttpApi needs rsfx's `http-api` feature",
    label = "used here",
    note = "fix: turn on the `http-api` feature of `rsfx`"
)]
pub trait HttpApiFeature {}

pub use cause::{Cause, Reason};
pub use defect::{Defect, die};
pub use deferred::Deferred;
pub use exit::{Exit, Never};
pub use fiber::{
    Ensuring, Fiber, FiberId, InterruptHandle, Uninterruptible, ensuring, fiber_id, interrupt,
    new_fiber_id, uninterruptible,
};
pub use fiber_handle::FiberHandle;
pub use fiber_map::FiberMap;
pub use fiber_set::FiberSet;
pub use latch::Latch;
pub use partitioned_semaphore::{PartitionedSemaphore, TakePartitioned};
pub use platform_error::{PlatformError, SystemErrorTag};
pub use pub_sub::{Capacity, PubSub, Subscription};
pub use queue::{Queue, QueueStream};
pub use rc_map::RcMap;
pub use redacted::Redacted;
pub use runtime::shutdown_signal;
pub use schedule::{delay, repeat, repeat_or_else, retry, retry_or_else, schedule};
pub use scope::{Scope, scoped};
pub use semaphore::{Semaphore, Take};
pub use subscription_ref::{Changes, SubscriptionRef};
