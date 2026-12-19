use std::ffi::OsString;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use strimserver_cli::tools::Tool;
use strimserver_cli::tools::current_time::{CurrentTimeTool, format_time};

static ENV_LOCK: Mutex<()> = Mutex::new(());

unsafe extern "C" {
    fn tzset();
}

struct TzGuard {
    previous: Option<OsString>,
}

impl TzGuard {
    fn set(tz: &str) -> Self {
        let previous = std::env::var_os("TZ");
        unsafe {
            std::env::set_var("TZ", tz);
            tzset();
        }
        Self { previous }
    }
}

impl Drop for TzGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => unsafe {
                std::env::set_var("TZ", value);
            },
            None => unsafe {
                std::env::remove_var("TZ");
            },
        }
        unsafe {
            tzset();
        }
    }
}

fn fixed_time() -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(1_768_435_200_000)
}

fn parse_time(time: SystemTime) -> Value {
    serde_json::from_str(&format_time(time)).expect("json")
}

#[test]
fn utc_time_matches_expected_fields() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let _guard = TzGuard::set("UTC");
    let value = parse_time(fixed_time());
    assert_eq!(value["iso"], "2026-01-15T00:00:00+00:00");
    assert_eq!(value["epoch_ms"].as_i64(), Some(1_768_435_200_000));
    assert_eq!(value["timezone"], "UTC");
    assert_eq!(value["utc_offset"], "+00:00");
    assert_eq!(value["weekday"], "Thursday");
    assert_eq!(value.as_object().map(serde_json::Map::len), Some(5));
}

#[test]
fn positive_offset_zone_converts_local_wall_clock() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let _guard = TzGuard::set("Asia/Kolkata");
    let value = parse_time(fixed_time());
    assert_eq!(value["iso"], "2026-01-15T05:30:00+05:30");
    assert_eq!(value["epoch_ms"].as_i64(), Some(1_768_435_200_000));
    assert_eq!(value["timezone"], "Asia/Kolkata");
    assert_eq!(value["utc_offset"], "+05:30");
    assert_eq!(value["weekday"], "Thursday");
}

#[test]
fn negative_offset_zone_converts_date_and_weekday() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let _guard = TzGuard::set("America/New_York");
    let value = parse_time(fixed_time());
    assert_eq!(value["iso"], "2026-01-14T19:00:00-05:00");
    assert_eq!(value["utc_offset"], "-05:00");
    assert_eq!(value["timezone"], "America/New_York");
    assert_eq!(value["weekday"], "Wednesday");
}

#[test]
fn colon_prefixed_tz_resolves_label() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let _guard = TzGuard::set(":America/New_York");
    let value = parse_time(fixed_time());
    assert_eq!(value["timezone"], "America/New_York");
    assert_eq!(value["utc_offset"], "-05:00");
}

#[test]
fn current_time_tool_emits_json_with_exact_field_order() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let _guard = TzGuard::set("UTC");
    let tool = CurrentTimeTool::new();
    assert_eq!(tool.name(), "current_time");
    assert_eq!(
        tool.description(),
        "Return the current system date and time with timezone offset. Use this whenever you need the present moment instead of guessing."
    );
    let result = tool.execute(&json!({}));
    assert_eq!(result.title, "current_time");
    let iso = result.output.find("\"iso\":").expect("iso");
    let epoch = result.output.find("\"epoch_ms\":").expect("epoch_ms");
    let timezone = result.output.find("\"timezone\":").expect("timezone");
    let offset = result.output.find("\"utc_offset\":").expect("utc_offset");
    let weekday = result.output.find("\"weekday\":").expect("weekday");
    assert!(iso < epoch && epoch < timezone && timezone < offset && offset < weekday);
    let parsed: Value = serde_json::from_str(&result.output).expect("json");
    assert_eq!(parsed["utc_offset"], "+00:00");
    assert!(parsed["epoch_ms"].as_i64().is_some_and(|value| value > 0));
}

#[test]
fn current_time_rejects_non_object_arguments_without_panicking() {
    let tool = CurrentTimeTool::new();
    let result = tool.execute(&json!([]));
    assert_eq!(
        result.output,
        "current_time: arguments must be a JSON object"
    );
}
