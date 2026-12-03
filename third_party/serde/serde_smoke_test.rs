// Smoke test: proves the vendored serde derive macro and both Rust rlibs build
// and link together. A small struct derives Serialize/Deserialize, round-trips
// through serde_json::to_string/from_str, and compares equal. This is the
// end-to-end check that the skipped build scripts (private.rs overlay +
// include! patches) reproduce enough of the crate to derive and serialize.
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Point {
    x: i32,
    y: i32,
    label: String,
}

#[test]
fn round_trips_through_json() {
    let point = Point {
        x: 3,
        y: -7,
        label: "origin-ish".to_owned(),
    };

    let encoded = serde_json::to_string(&point).expect("serialize Point");
    let decoded: Point = serde_json::from_str(&encoded).expect("deserialize Point");

    assert_eq!(decoded, point);
}
