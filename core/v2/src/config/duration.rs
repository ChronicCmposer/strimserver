//! Go-compatible duration parsing.
//!
//! The v1 controller is a Go program that reads `time.ParseDuration` values
//! (`5s`, `1h30m`, `250ms`, ...). The env contract keeps that syntax, so v2
//! reproduces the accepted subset exactly: signed sequences of decimal
//! numbers with an optional fractional part and a unit suffix from
//! `ns`, `us`/`µs`/`μs`, `ms`, `s`, `m`, `h`. `"0"` (with no unit) is the
//! only unit-less valid input, matching `time.ParseDuration`.
//!
//! Config fields are never negative, so a parsed negative duration is a
//! parse error. Timer defaults additionally round *up* to whole seconds and
//! are bounded by seven days (`parse_timer_duration`).

use std::fmt;
use std::time::Duration;

const NANOS_PER_SEC: u128 = 1_000_000_000;
const MAX_TIMER_SECS: u128 = 604_800;

/// Error returned by [`parse_go_duration`] and [`parse_timer_duration`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurationError {
    message: String,
}

impl DurationError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for DurationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DurationError {}

/// Parse a Go `time.ParseDuration` string.
///
/// Negative durations are rejected because no configuration field accepts one;
/// `STREAM_TARGET_DURATION`'s negative case is then reported through this same
/// error path.
pub fn parse_go_duration(input: &str) -> Result<Duration, DurationError> {
    let text = input.trim();
    if text.is_empty() {
        return Err(DurationError::new("empty duration"));
    }

    let (negative, rest) = match text.as_bytes()[0] {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    if rest.is_empty() {
        return Err(DurationError::new("missing duration value"));
    }
    if rest == "0" {
        return Ok(Duration::ZERO);
    }

    let bytes = rest.as_bytes();
    let mut index = 0usize;
    let mut total_nanos: i128 = 0;
    let mut elements = 0usize;

    while index < bytes.len() {
        let number_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let int_part = &rest[number_start..index];

        let mut frac_part = "";
        if index < bytes.len() && bytes[index] == b'.' {
            index += 1;
            let frac_start = index;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
            frac_part = &rest[frac_start..index];
        }

        if int_part.is_empty() && frac_part.is_empty() {
            return Err(DurationError::new(format!(
                "invalid duration {text:?}: expected a number"
            )));
        }

        let tail = &rest[index..];
        let (unit_len, multiplier) = unit_multiplier(tail).ok_or_else(|| {
            DurationError::new(format!(
                "invalid duration {text:?}: missing or unknown unit"
            ))
        })?;
        index += unit_len;

        let int_value: i128 = if int_part.is_empty() {
            0
        } else {
            int_part.parse().map_err(|_| {
                DurationError::new(format!("invalid duration {text:?}: number overflow"))
            })?
        };
        let mut value = int_value
            .checked_mul(multiplier)
            .ok_or_else(|| DurationError::new("duration overflow"))?;

        if !frac_part.is_empty() {
            let frac_value: i128 = frac_part
                .parse()
                .map_err(|_| DurationError::new("invalid fractional duration"))?;
            let denominator = 10i128
                .checked_pow(frac_part.len() as u32)
                .ok_or_else(|| DurationError::new("duration overflow"))?;
            let frac_nanos = frac_value
                .checked_mul(multiplier)
                .ok_or_else(|| DurationError::new("duration overflow"))?
                / denominator;
            value = value
                .checked_add(frac_nanos)
                .ok_or_else(|| DurationError::new("duration overflow"))?;
        }

        total_nanos = total_nanos
            .checked_add(value)
            .ok_or_else(|| DurationError::new("duration overflow"))?;
        elements += 1;
    }

    if elements == 0 {
        return Err(DurationError::new(format!("invalid duration {text:?}")));
    }
    if negative || total_nanos < 0 {
        return Err(DurationError::new(format!(
            "negative duration {text:?} is not allowed"
        )));
    }
    if total_nanos > u64::MAX as i128 {
        return Err(DurationError::new("duration overflow"));
    }

    Ok(Duration::from_nanos(total_nanos as u64))
}

/// Parse `STREAM_TARGET_DURATION`: empty or zero disables the timer; positive
/// values round **up** to whole seconds and must not exceed 604800 s (7 days).
pub fn parse_timer_duration(input: &str) -> Result<Duration, DurationError> {
    let text = input.trim();
    if text.is_empty() {
        return Ok(Duration::ZERO);
    }

    let duration = parse_go_duration(text)?;
    let nanos = duration.as_nanos();
    if nanos == 0 {
        return Ok(Duration::ZERO);
    }

    let rounded_secs = (nanos + NANOS_PER_SEC - 1) / NANOS_PER_SEC;
    if rounded_secs > MAX_TIMER_SECS {
        return Err(DurationError::new(format!(
            "must be <= 168h (7 days): {text:?}"
        )));
    }

    Ok(Duration::from_secs(rounded_secs as u64))
}

fn unit_multiplier(tail: &str) -> Option<(usize, i128)> {
    // Order matters: longer and shared-prefix units are matched first.
    if tail.starts_with("ns") {
        Some((2, 1))
    } else if tail.starts_with("us") {
        Some((2, 1_000))
    } else if tail.starts_with("µs") {
        Some((3, 1_000))
    } else if tail.starts_with("μs") {
        Some((3, 1_000))
    } else if tail.starts_with("ms") {
        Some((2, 1_000_000))
    } else if tail.starts_with('s') {
        Some((1, 1_000_000_000))
    } else if tail.starts_with('m') {
        Some((1, 60_000_000_000))
    } else if tail.starts_with('h') {
        Some((1, 3_600_000_000_000))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_units() {
        assert_eq!(parse_go_duration("5s").unwrap(), Duration::from_secs(5));
        assert_eq!(
            parse_go_duration("1h30m").unwrap(),
            Duration::from_secs(5400)
        );
        assert_eq!(
            parse_go_duration("250ms").unwrap(),
            Duration::from_millis(250)
        );
        assert_eq!(
            parse_go_duration("1.5s").unwrap(),
            Duration::from_millis(1500)
        );
    }

    #[test]
    fn zero_and_negative() {
        assert_eq!(parse_go_duration("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_go_duration("0s").unwrap(), Duration::ZERO);
        assert!(parse_go_duration("-1s").is_err());
    }

    #[test]
    fn rejects_missing_units_and_junk() {
        assert!(parse_go_duration("5").is_err());
        assert!(parse_go_duration("").is_err());
        assert!(parse_go_duration("5x").is_err());
    }

    #[test]
    fn timer_rounds_up_and_caps() {
        assert_eq!(parse_timer_duration("1.2s").unwrap(), Duration::from_secs(2));
        assert_eq!(parse_timer_duration("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_timer_duration("").unwrap(), Duration::ZERO);
        assert!(parse_timer_duration("604801s").is_err());
        assert!(parse_timer_duration("-1s").is_err());
        assert_eq!(
            parse_timer_duration("604800s").unwrap(),
            Duration::from_secs(604_800)
        );
    }
}
