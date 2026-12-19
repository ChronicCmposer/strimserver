use std::env;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use super::{Tool, ToolResult, empty_parameters, require_object};

#[derive(Serialize)]
struct TimeResult {
    iso: String,
    epoch_ms: i64,
    timezone: String,
    utc_offset: String,
    weekday: String,
}

pub struct CurrentTimeTool;

impl CurrentTimeTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for CurrentTimeTool {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for CurrentTimeTool {
    fn name(&self) -> &'static str {
        "current_time"
    }

    fn description(&self) -> &'static str {
        "Return the current system date and time with timezone offset. Use this whenever you need the present moment instead of guessing."
    }

    fn parameters(&self) -> Value {
        empty_parameters()
    }

    fn execute(&self, arguments: &Value) -> ToolResult {
        if let Err(result) = require_object(self.name(), arguments) {
            return result;
        }
        ToolResult::new(self.name(), format_time(SystemTime::now()))
    }
}

pub fn format_now() -> String {
    format_time(SystemTime::now())
}

pub fn format_time(now: SystemTime) -> String {
    let epoch_ms = system_time_millis(now);
    let seconds = epoch_ms.div_euclid(1000) as libc::time_t;
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    let pointer = unsafe { libc::localtime_r(&seconds, &mut local) };

    let (tm, timezone, offset_minutes) = if pointer.is_null() {
        let mut utc: libc::tm = unsafe { std::mem::zeroed() };
        let utc_pointer = unsafe { libc::gmtime_r(&seconds, &mut utc) };
        if utc_pointer.is_null() {
            (local, "UTC".to_owned(), 0)
        } else {
            (utc, "UTC".to_owned(), 0)
        }
    } else {
        let offset = offset_minutes(&local);
        (local, resolve_timezone_label(), offset)
    };

    let utc_offset = format_offset(offset_minutes);
    let result = TimeResult {
        iso: format_iso(&tm, &utc_offset),
        epoch_ms,
        timezone,
        utc_offset,
        weekday: weekday_name(tm.tm_wday).to_owned(),
    };
    serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_owned())
}

fn system_time_millis(now: SystemTime) -> i64 {
    match now.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
        Err(error) => {
            let millis = i64::try_from(error.duration().as_millis()).unwrap_or(i64::MAX);
            -millis
        }
    }
}

fn offset_minutes(tm: &libc::tm) -> i64 {
    let seconds = tm.tm_gmtoff as i64;
    let sign = if seconds < 0 { -1 } else { 1 };
    let absolute = seconds.abs();
    sign * ((absolute + 30) / 60)
}

fn format_offset(offset_minutes: i64) -> String {
    let sign = if offset_minutes < 0 { "-" } else { "+" };
    let absolute = offset_minutes.abs();
    format!("{sign}{:02}:{:02}", absolute / 60, absolute % 60)
}

fn format_iso(tm: &libc::tm, utc_offset: &str) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{utc_offset}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn weekday_name(wday: libc::c_int) -> &'static str {
    match wday {
        0 => "Sunday",
        1 => "Monday",
        2 => "Tuesday",
        3 => "Wednesday",
        4 => "Thursday",
        5 => "Friday",
        6 => "Saturday",
        _ => "Sunday",
    }
}

fn resolve_timezone_label() -> String {
    if let Ok(tz) = env::var("TZ") {
        if !tz.is_empty() {
            let stripped = tz.strip_prefix(':').unwrap_or(&tz);
            if stripped.is_empty() {
                return "local".to_owned();
            }
            if stripped.starts_with('/') {
                if let Some(label) = zoneinfo_label(stripped) {
                    return label.to_owned();
                }
                if let Ok(target) = fs::read_link(stripped) {
                    if let Some(label) = zoneinfo_label(&target.to_string_lossy()) {
                        return label.to_owned();
                    }
                }
                return "local".to_owned();
            }
            return stripped.to_owned();
        }
    }

    if let Ok(target) = fs::read_link("/etc/localtime") {
        if let Some(label) = zoneinfo_label(&target.to_string_lossy()) {
            return label.to_owned();
        }
    }

    if let Ok(contents) = fs::read_to_string("/etc/timezone") {
        let trimmed = contents.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }

    "local".to_owned()
}

fn zoneinfo_label(path: &str) -> Option<&str> {
    path.split("zoneinfo/")
        .nth(1)
        .filter(|label| !label.is_empty())
}
