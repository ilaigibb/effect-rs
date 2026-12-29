//! Random values that only need to be unlikely to repeat, so the seeds of std's hasher are enough.
//! Never use them for a secret.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) fn next_u64() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.finish()
}

/// `Random.next`: from 0, up to but not 1.
pub(crate) fn next() -> f64 {
    // The 53 bits an `f64` holds exactly.
    (next_u64() >> 11) as f64 / (1_u64 << 53) as f64
}

/// `length` lowercase hex characters.
pub(crate) fn hex(length: usize) -> String {
    let mut out = String::with_capacity(length + 16);
    while out.len() < length {
        out.push_str(&format!("{:016x}", next_u64()));
    }
    out.truncate(length);
    out
}
