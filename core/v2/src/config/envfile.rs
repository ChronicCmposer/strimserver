//! Parsing for the v1 `KEY="value"` env file with `set -a; . file; set +a`
//! subset semantics.
//!
//! v1 sources `/strimserver.env` from its entrypoint shell. v2 is PID 1 and
//! has no shell, so this module reproduces the subset the repository actually
//! uses: comments, blank lines, an optional `export ` prefix, `KEY=VALUE`,
//! surrounding single/double quote stripping, and backslash line
//! continuation. No command substitution, arithmetic or parameter expansion
//! is performed — values are taken literally.
//!
//! A malformed line is a fatal config error carrying the physical line number;
//! the value is never echoed (it may be a secret).
//!
//! File entries are returned in source order. A later duplicate key wins when
//! the caller folds them into a map, matching shell assignment order.

use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// A fatal env-file parse or read error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFileError {
    line: Option<usize>,
    message: String,
}

impl EnvFileError {
    fn at_line(line: usize, message: impl Into<String>) -> Self {
        Self {
            line: Some(line),
            message: message.into(),
        }
    }

    fn general(message: impl Into<String>) -> Self {
        Self {
            line: None,
            message: message.into(),
        }
    }

    /// Physical line number (1-based) when the error is tied to a line.
    pub fn line(&self) -> Option<usize> {
        self.line
    }
}

impl fmt::Display for EnvFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "env file line {line}: {}", self.message),
            None => write!(f, "env file: {}", self.message),
        }
    }
}

impl std::error::Error for EnvFileError {}

/// Parse env-file contents into ordered `(key, value)` pairs.
pub fn parse_env_file(contents: &str) -> Result<Vec<(String, String)>, EnvFileError> {
    let mut entries = Vec::new();
    let lines: Vec<&str> = contents.split('\n').collect();
    let mut index = 0usize;

    while index < lines.len() {
        let line_number = index + 1;
        let mut logical = strip_carriage_return(lines[index]).to_string();
        index += 1;

        // Backslash continuation: a trailing `\` (ignoring trailing spaces)
        // joins the next physical line to this one.
        loop {
            let trimmed = logical.trim_end();
            if !trimmed.ends_with('\\') {
                break;
            }
            let keep = trimmed.len() - 1;
            logical.truncate(keep);
            if index >= lines.len() {
                break;
            }
            logical.push_str(strip_carriage_return(lines[index]));
            index += 1;
        }

        if let Some(entry) = parse_line(&logical, line_number)? {
            entries.push(entry);
        }
    }

    Ok(entries)
}

/// Read and parse `path`. A missing file is not an error: process environment
/// alone is a valid configuration source, so `Ok(None)` is returned.
pub fn load_env_file(path: &Path) -> Result<Option<Vec<(String, String)>>, EnvFileError> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(Some(parse_env_file(&contents)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(EnvFileError::general(format!(
            "could not read {}: {error}",
            path.display()
        ))),
    }
}

fn strip_carriage_return(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn parse_line(line: &str, line_number: usize) -> Result<Option<(String, String)>, EnvFileError> {
    let mut rest = line.trim_start_matches(is_blank);
    if rest.is_empty() || rest.starts_with('#') {
        return Ok(None);
    }

    if let Some(stripped) = rest
        .strip_prefix("export ")
        .or_else(|| rest.strip_prefix("export\t"))
    {
        rest = stripped.trim_start_matches(is_blank);
    }

    let Some(separator) = rest.find('=') else {
        return Err(EnvFileError::at_line(
            line_number,
            "malformed line: expected KEY=VALUE (value <redacted>)",
        ));
    };

    let key = rest[..separator].trim_end_matches(is_blank);
    if key.is_empty() || !is_valid_key(key) {
        return Err(EnvFileError::at_line(
            line_number,
            "malformed line: invalid variable name (value <redacted>)",
        ));
    }

    let value = parse_value(&rest[separator + 1..]).map_err(|message| {
        EnvFileError::at_line(
            line_number,
            format!("{message} (value <redacted>)"),
        )
    })?;

    Ok(Some((key.to_string(), value)))
}

fn parse_value(raw: &str) -> Result<String, &'static str> {
    let value = raw.trim();
    if value.is_empty() {
        return Ok(String::new());
    }

    let bytes = value.as_bytes();
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    let quoted = (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'');
    if quoted && value.len() >= 2 {
        return Ok(value[1..value.len() - 1].to_string());
    }
    if first == b'"' || first == b'\'' {
        return Err("malformed line: unterminated quote");
    }

    Ok(value.to_string())
}

fn is_valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn is_blank(ch: char) -> bool {
    ch == ' ' || ch == '\t'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(contents: &str) -> Vec<(String, String)> {
        parse_env_file(contents).unwrap()
    }

    #[test]
    fn skips_comments_and_blanks() {
        let parsed = pairs("# comment\n\n  \nKEY=value\n");
        assert_eq!(parsed, vec![("KEY".into(), "value".into())]);
    }

    #[test]
    fn strips_export_and_quotes() {
        let parsed = pairs("export FOO=\"bar baz\"\nQUX='single'\n");
        assert_eq!(
            parsed,
            vec![
                ("FOO".into(), "bar baz".into()),
                ("QUX".into(), "single".into())
            ]
        );
    }

    #[test]
    fn joins_backslash_continuations() {
        let parsed = pairs("FOO=\"one\\\ntwo\"\n");
        assert_eq!(parsed, vec![("FOO".into(), "onetwo".into())]);
    }

    #[test]
    fn reports_malformed_line_number_without_value() {
        let error = parse_env_file("OK=1\nNOPE\n").unwrap_err();
        assert_eq!(error.line(), Some(2));
        assert!(!format!("{error}").contains("NOPE"));
    }

    #[test]
    fn rejects_unterminated_quote() {
        assert!(parse_env_file("FOO=\"oops\n").is_err());
    }
}
