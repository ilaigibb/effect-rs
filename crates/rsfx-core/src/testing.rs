//! `effect/testing` for Rust: how a program behaves while a TypeScript test drives it.
//!
//! `rsfx/testing`'s `RustProgram` starts a program with `RSFX_TEST=1`, which turns test mode on.
//! The program then tells the test where it listens, and stops when the test closes its stdin
//! (see [`shutdown_signal`](crate::shutdown_signal)).
//!
//! With the `testing` feature the test also drives the program's [clock](crate::clock) and can
//! wait until it is idle. Both ride the connection the test's RPC clients use, as frames whose tag
//! starts with `Rsfx`; rsfx's RPC server hands them to this module.

use std::net::SocketAddr;
use std::sync::OnceLock;

#[cfg(feature = "testing")]
mod settle;
#[cfg(feature = "testing")]
pub(crate) mod test_clock;

#[cfg(feature = "testing")]
pub use settle::{Held, Hold, Tracked, held, track};

/// Whether a test started this program, with `RSFX_TEST=1`.
pub fn is_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RSFX_TEST").is_some_and(|value| value == "1"))
}

/// In test mode, tells the test that a server listens on `address`, as one line on stdout, and
/// whether it takes the test's frames. rsfx's `HttpServer` calls it; a server of another kind
/// calls it once it is bound.
pub fn listening(address: SocketAddr) {
    if is_enabled() {
        let frames = cfg!(feature = "testing");
        println!("{{\"rsfx\":\"listening\",\"address\":\"{address}\",\"frames\":{frames}}}");
    }
}

/// Sends a frame back on the connection a frame came from.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub type Outlet = std::sync::Arc<dyn Fn(serde_json::Value) + Send + Sync>;

/// Handles a frame from `rsfx/testing` that arrived on `connection`. rsfx's RPC server calls it in
/// test mode for each message whose tag starts with `Rsfx`.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub fn receive(message: &serde_json::Value, connection: u64, send: Outlet) {
    use serde_json::{Value, json};

    test_clock::attach(connection, &send);
    let id = message.get("id").and_then(Value::as_u64);
    match (message.get("_tag").and_then(Value::as_str), id) {
        (Some("RsfxNow"), _) => match message.get("now").and_then(Value::as_f64) {
            Some(now) => test_clock::set_now(now),
            None => tracing::warn!(%message, "RsfxNow without a time"),
        },
        (Some("RsfxWake"), Some(id)) => test_clock::wake(id),
        // Sent once idle, so it follows every message the work before it sent.
        (Some("RsfxSettle"), Some(id)) => {
            tokio::spawn(async move {
                settle::settled().await;
                send(json!({ "_tag": "RsfxSettled", "id": id }));
            });
        }
        _ => tracing::warn!(%message, "Unknown rsfx/testing frame"),
    }
}
