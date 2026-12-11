//! Test mode reads `RSFX_TEST` once per process, so these tests get a binary of their own.
#![cfg(feature = "testing")]

extern crate rsfx_core as rsfx;

use rsfx::schema::DateTimeUtc;

/// As Effect's `DateTime.now` reads its `Clock`, which stands at 0 until a test moves it.
#[test]
fn date_time_now_follows_the_test_clock() {
    // SAFETY: nothing else in this binary reads the environment yet.
    unsafe { std::env::set_var("RSFX_TEST", "1") };
    assert_eq!(DateTimeUtc::from(rsfx::clock::now()).timestamp_millis(), 0);
}
