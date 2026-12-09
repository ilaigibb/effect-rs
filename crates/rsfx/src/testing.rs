//! `effect/testing` for Rust: how a program behaves while a TypeScript test drives it.
//!
//! `@rsfx/testing`'s `RustProgram` starts a program with `RSFX_TEST=1`, which turns test mode on.
//! The program then tells the test where it listens, and stops when the test closes its stdin
//! (see [`shutdown_signal`](crate::shutdown_signal)).

use std::net::SocketAddr;
use std::sync::OnceLock;

/// Whether a test started this program, with `RSFX_TEST=1`.
pub fn is_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RSFX_TEST").is_some_and(|value| value == "1"))
}

/// In test mode, tells the test that a server listens on `address`, as one line on stdout. rsfx's
/// `HttpServer` calls it; a server of another kind calls it once it is bound.
pub fn listening(address: SocketAddr) {
    if is_enabled() {
        println!("{{\"rsfx\":\"listening\",\"address\":\"{address}\"}}");
    }
}
