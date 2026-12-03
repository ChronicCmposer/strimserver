//! Bitrate parsing for the `EGRESS_*` / `NORMALIZED_*` env family.
//!
//! v1 passes these strings straight to ffmpeg, which accepts a decimal number
//! with an optional `k`, `M` or `G` suffix (`2500k`, `4M`, `1G`). v2 parses
//! them at the config boundary so an invalid value is a startup error instead
//! of an ffmpeg failure later. Suffixes are decimal (1 k = 1000), matching the
//! ffmpeg/CLI convention the repo already uses.

use std::fmt;

/// Error returned by [`parse_bitrate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitrateError {
    message: String,
}

impl BitrateError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for BitrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BitrateError {}

/// Parse a bitrate such as `"2500k"`, `"160k"` or `"1M"` into bits per second.
pub fn parse_bitrate(input: &str) -> Result<u64, BitrateError> {
    let text = input.trim();
    if text.is_empty() {
        return Err(BitrateError::new("empty bitrate"));
    }

    let split = text
        .char_indices()
        .find(|(_, ch)| !ch.is_ascii_digit())
        .map(|(index, _)| index)
        .unwrap_or(text.len());

    if split == 0 {
        return Err(BitrateError::new(format!(
            "invalid bitrate {text:?}: missing numeric value"
        )));
    }

    let (number, suffix) = text.split_at(split);
    let multiplier: u64 = match suffix {
        "" => 1,
        "k" | "K" => 1_000,
        "m" | "M" => 1_000_000,
        "g" | "G" => 1_000_000_000,
        _ => {
            return Err(BitrateError::new(format!(
                "invalid bitrate {text:?}: expected an integer with an optional k/M/G suffix"
            )))
        }
    };

    let value: u64 = number.parse().map_err(|_| {
        BitrateError::new(format!("invalid bitrate {text:?}: not a whole number of bits"))
    })?;

    value
        .checked_mul(multiplier)
        .ok_or_else(|| BitrateError::new(format!("invalid bitrate {text:?}: overflow")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_suffixes() {
        assert_eq!(parse_bitrate("2500k").unwrap(), 2_500_000);
        assert_eq!(parse_bitrate("160K").unwrap(), 160_000);
        assert_eq!(parse_bitrate("4M").unwrap(), 4_000_000);
        assert_eq!(parse_bitrate("1G").unwrap(), 1_000_000_000);
        assert_eq!(parse_bitrate("9000").unwrap(), 9_000);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(parse_bitrate("").is_err());
        assert!(parse_bitrate("k").is_err());
        assert!(parse_bitrate("12mb").is_err());
        assert!(parse_bitrate("1.5M").is_err());
        assert!(parse_bitrate("-1k").is_err());
    }
}
