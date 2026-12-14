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
