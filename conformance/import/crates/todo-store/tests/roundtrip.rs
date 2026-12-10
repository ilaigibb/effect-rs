//! Every contract this workspace imports survives Effect to Rust and back.

#[test]
fn contracts_round_trip() {
    rsfx::testing::roundtrip();
}
