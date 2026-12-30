//! Random values that only need to be unlikely to repeat, so the seeds of std's hasher are enough.
//! Never use them for a secret.

use std::cell::Cell;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) fn next_u64() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.finish()
}

thread_local! {
    static SEEDED: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Runs `f` with [`next`] giving the same numbers each time for the same `seed`.
#[cfg(feature = "workflow")]
pub(crate) fn seeded<T>(seed: &str, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<u64>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SEEDED.set(self.0);
        }
    }
    // FNV-1a, which stays the same across builds, as std's hasher need not.
    let state = seed.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    let _restore = Restore(SEEDED.replace(Some(state)));
    f()
}

/// SplitMix64.
fn split_mix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mixed = (*state ^ (*state >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^ (mixed >> 31)
}

/// `Random.next`: from 0, up to but not 1.
pub(crate) fn next() -> f64 {
    let bits = match SEEDED.get() {
        Some(mut state) => {
            let bits = split_mix(&mut state);
            SEEDED.set(Some(state));
            bits
        }
        None => next_u64(),
    };
    // The 53 bits an `f64` holds exactly.
    (bits >> 11) as f64 / (1_u64 << 53) as f64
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
