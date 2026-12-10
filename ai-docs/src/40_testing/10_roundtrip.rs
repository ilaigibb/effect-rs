//! @title Checking that every contract means the same in both languages
//!
//! Effect's `Arbitrary` makes random values of every type the workspace imports, Rust decodes
//! and encodes each, and the test fails on the first that comes back different. Turn on rsfx's
//! `roundtrip` feature in `[dev-dependencies]`. The seed is fixed, so a failure repeats; set
//! `RSFX_ROUNDTRIP_SEED` to try other values.

#[test]
fn contracts_round_trip() {
    rsfx::testing::roundtrip();
}
