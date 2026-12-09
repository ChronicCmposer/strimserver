//! Secret handling: in-memory-only secret strings and output redaction.
//!
//! Contract: `secret::SecretString` renders as `REDACTED` in `Debug` and
//! zeroizes its bytes on drop; `logging::Redactor` (re-exported from this
//! module) removes installed secrets from log lines, error strings, and the
//! libav log callback. Binding semantics are design §9:
//!
//! - secrets come from process env, the env file, `SRT_PUBLISH_PASSPHRASE_FILE`
//!   and `CONTROLLER_AUTH_TOKEN`;
//! - they are never placed in argv, process titles, logs, `/status`, or
//!   `/metrics`;
//! - a stream key and the user/path component of an `rtmp://` URL are scrubbed
//!   from error strings before they become observable;
//! - an environment file or passphrase file that is group/world readable is
//!   warned about, never treated as fatal.
//!
//! No `Clone` is provided for [`SecretString`]: use sites borrow it through
//! [`SecretString::expose`] while building a short-lived URL/SRT option buffer.

use std::fmt;
use std::io;
use std::path::Path;

use zeroize::Zeroize;

/// An in-memory secret whose contents are erased on drop.
///
/// Construction is limited to UTF-8 values because every current use site
/// (URL, SRT option, HTTP bearer token) is textual. `expose` is the only way to
/// read the value; it is intentionally not `Deref` and the type is deliberately
/// not `Clone`, so copies cannot silently outlive the owner.
pub struct SecretString {
    bytes: Vec<u8>,
}

impl SecretString {
    /// Take ownership of a textual secret.
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            bytes: value.into().into_bytes(),
        }
    }

    /// Borrow the secret at a use site (URL/SRT option construction).
    ///
    /// The value is guaranteed UTF-8 by every constructor, so this fails only
    /// if the invariant was broken internally.
    pub fn expose(&self) -> &str {
        std::str::from_utf8(&self.bytes).expect("SecretString is constructed from valid UTF-8")
    }

    /// Borrow the secret as bytes for the redactor, without copying it into a
    /// string buffer.
    pub fn expose_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether the secret is empty. An empty secret cannot be meaningfully
    /// redacted and is ignored by [`Redactor`].
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Length in bytes of the secret.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("REDACTED")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("REDACTED")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

/// A collection of secret byte sequences removed from observable text.
///
/// The redactor is installed globally by [`Redactor::install`] so the `log`
/// backend, the libav log callback, and [`Redactor::redact_error`] all share
/// one secret set. Individual secrets are inserted as bytes so the redactor
/// never needs to copy a [`SecretString`] as a `String`.
///
/// `Debug` is deliberately hand-written and reports only the number of
/// installed secrets: deriving it would print the secret bytes.
#[derive(Default)]
pub struct Redactor {
    /// Longest-first so a secret that contains another is replaced whole.
    secrets: Vec<Vec<u8>>,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redactor")
            .field("secrets", &format_args!("<{} redacted>", self.secrets.len()))
            .finish()
    }
}

impl Drop for Redactor {
    fn drop(&mut self) {
        // Erase every stored secret when the redactor is replaced (through
        // `install_redactor`) or the process tears down.
        for secret in &mut self.secrets {
            secret.zeroize();
        }
    }
}

impl Redactor {
    /// Create an empty redactor.
    pub fn new() -> Self {
        Self {
            secrets: Vec::new(),
        }
    }

    /// Register one secret. Empty secrets are ignored; duplicates are folded.
    pub fn add_secret(&mut self, secret: impl AsRef<[u8]>) {
        let secret = secret.as_ref();
        if secret.is_empty() {
            return;
        }
        if self.secrets.iter().any(|known| known == secret) {
            return;
        }
        self.secrets.push(secret.to_vec());
        self.secrets.sort_by_key(|known| std::cmp::Reverse(known.len()));
    }

    /// Register a [`SecretString`] without taking ownership of it.
    pub fn add_secret_string(&mut self, secret: &SecretString) {
        self.add_secret(secret.expose_bytes());
    }

    /// Whether any secret is installed.
    pub fn is_empty(&self) -> bool {
        self.secrets.is_empty()
    }

    /// Replace every installed secret in `input` with `REDACTED`.
    pub fn redact(&self, input: &str) -> String {
        let mut bytes = input.as_bytes().to_vec();
        for secret in &self.secrets {
            bytes = replace_all(&bytes, secret, b"REDACTED");
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Redact secrets and any `rtmp://` user/path component in an error string.
    ///
    /// This is the only transformation applied to `lastError`, HTTP error
    /// bodies, and startup failure details (design §9, §12.3). The scheme and
    /// host survive; userinfo, application path, and stream key do not.
    pub fn redact_error(&self, input: &str) -> String {
        scrub_rtmp_urls(&self.redact(input))
    }

    /// Install this redactor into the global log backend and libav callback.
    ///
    /// Safe to call before or after logging is initialized; later secrets can
    /// also be added through [`crate::logging::add_secret`].
    pub fn install(self) {
        crate::logging::install_redactor(self);
        crate::logging::install_av_log_from_env();
    }
}

fn replace_all(haystack: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
    if needle.is_empty() {
        return haystack.to_vec();
    }
    let mut out = Vec::with_capacity(haystack.len());
    let mut start = 0;
    while let Some(offset) = find_subslice(&haystack[start..], needle) {
        let hit = start + offset;
        out.extend_from_slice(&haystack[start..hit]);
        out.extend_from_slice(replacement);
        start = hit + needle.len();
    }
    out.extend_from_slice(&haystack[start..]);
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Remove the userinfo and path/query/fragment from every `rtmp(s)://` URL.
///
/// The scan is byte-oriented and ASCII-case-insensitive on the scheme; the
/// remainder of the message (spaces, quotes, punctuation after the URL) is
/// preserved. A URL with only an authority (with or without userinfo) becomes
/// `rtmp://host`; one with a path/query/fragment suffix becomes
/// `rtmp://host/REDACTED`.
fn scrub_rtmp_urls(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    let mut index = 0;
    while index < bytes.len() {
        let Some(scheme_len) = rtmp_scheme_len(&bytes[index..]) else {
            index += 1;
            continue;
        };
        out.push_str(&input[cursor..index]);
        let authority_start = index + scheme_len;
        let authority_end = authority_start
            + bytes[authority_start..]
                .iter()
                .position(|byte| is_url_delimiter(*byte))
                .unwrap_or(bytes.len() - authority_start);
        let authority = &input[authority_start..authority_end];
        let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
        out.push_str(&input[index..authority_start]);
        out.push_str(host);

        let mut end = authority_end;
        if authority_end < bytes.len() {
            if is_path_delimiter(bytes[authority_end]) {
                // A path/query/fragment delimiter means the URL continued past
                // the authority: consume it and replace the suffix.
                while end < bytes.len() && !is_url_terminator(bytes[end]) {
                    end += 1;
                }
                out.push_str("/REDACTED");
            }
            // Otherwise the byte after the authority is a message terminator
            // (space/quote/newline): an authority-only URL stays
            // `rtmp://host` and the terminator is preserved by the outer scan.
        }
        cursor = end;
        index = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn rtmp_scheme_len(input: &[u8]) -> Option<usize> {
    const RTMPS: &[u8] = b"rtmps://";
    const RTMP: &[u8] = b"rtmp://";
    if input.len() >= RTMPS.len() && input[..RTMPS.len()].eq_ignore_ascii_case(RTMPS) {
        Some(RTMPS.len())
    } else if input.len() >= RTMP.len() && input[..RTMP.len()].eq_ignore_ascii_case(RTMP) {
        Some(RTMP.len())
    } else {
        None
    }
}

fn is_url_delimiter(byte: u8) -> bool {
    is_path_delimiter(byte) || is_url_terminator(byte)
}

/// Bytes that continue a URL past its authority (path, query, fragment).
fn is_path_delimiter(byte: u8) -> bool {
    matches!(byte, b'/' | b'?' | b'#')
}

fn is_url_terminator(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'')
}

/// Warn (never fail) when a passphrase file is readable by group or world.
///
/// `SRT_PUBLISH_PASSPHRASE_FILE` is mounted read-only from `/mnt/nvme` by the
/// deploy path with mode 0600 (EF1); an unexpected permissive mode is surfaced
/// at startup without changing behaviour.
pub fn warn_passphrase_file_mode(path: &Path) {
    warn_if_group_or_world_readable(path, "SRT publish passphrase file");
}

/// Warn (never fail) when the env file is readable by group or world.
///
/// The env file can contain `TWITCH_STREAM_KEY`; a permissive mode is reported
/// alongside the passphrase-file warning.
pub fn warn_env_file_mode(path: &Path) {
    warn_if_group_or_world_readable(path, "strimserver env file");
}

/// Shared implementation for the two file-mode warnings above.
pub fn warn_if_group_or_world_readable(path: &Path, label: &str) {
    match file_mode(path) {
        Ok(Some(mode)) => {
            // D5: any group/world permission on a secret file is too wide;
            // 0600 is the EF1 target, so check all of 0o077, not just read.
            const GROUP_OR_WORLD_PERMISSIONS: u32 = 0o077;
            if mode & GROUP_OR_WORLD_PERMISSIONS != 0 {
                log::warn!(
                    target: "supervisor",
                    "{label} {} has mode {:04o}; expected 0600 (group/world-accessible secret)",
                    path.display(),
                    mode & 0o777,
                );
            }
        }
        Ok(None) => {}
        Err(error) => {
            log::warn!(
                target: "supervisor",
                "{label} {} could not be stat'ed for its file mode: {error}",
                path.display(),
            );
        }
    }
}

/// Read a file's Unix permission bits, returning `None` when it does not exist.
pub fn file_mode(path: &Path) -> io::Result<Option<u32>> {
    use std::os::unix::fs::PermissionsExt;

    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.permissions().mode() & 0o777)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
