use std::fmt;
use std::io;
use std::path::Path;

use zeroize::Zeroize;

pub struct SecretString {
    bytes: Vec<u8>,
}

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            bytes: value.into().into_bytes(),
        }
    }

    pub fn expose(&self) -> &str {
        std::str::from_utf8(&self.bytes).expect("SecretString is constructed from valid UTF-8")
    }

    pub fn expose_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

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

#[derive(Default)]
pub struct Redactor {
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
        for secret in &mut self.secrets {
            secret.zeroize();
        }
    }
}

impl Redactor {
    pub fn new() -> Self {
        Self {
            secrets: Vec::new(),
        }
    }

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

    pub fn add_secret_string(&mut self, secret: &SecretString) {
        self.add_secret(secret.expose_bytes());
    }

    pub fn is_empty(&self) -> bool {
        self.secrets.is_empty()
    }

    pub fn redact(&self, input: &str) -> String {
        let mut bytes = input.as_bytes().to_vec();
        for secret in &self.secrets {
            bytes = replace_all(&bytes, secret, b"REDACTED");
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn redact_error(&self, input: &str) -> String {
        scrub_rtmp_urls(&self.redact(input))
    }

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
                while end < bytes.len() && !is_url_terminator(bytes[end]) {
                    end += 1;
                }
                out.push_str("/REDACTED");
            }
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

fn is_path_delimiter(byte: u8) -> bool {
    matches!(byte, b'/' | b'?' | b'#')
}

fn is_url_terminator(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'')
}

pub fn warn_passphrase_file_mode(path: &Path) {
    warn_if_group_or_world_readable(path, "SRT publish passphrase file");
}

pub fn warn_env_file_mode(path: &Path) {
    warn_if_group_or_world_readable(path, "strimserver env file");
}

pub fn warn_if_group_or_world_readable(path: &Path, label: &str) {
    match file_mode(path) {
        Ok(Some(mode)) => {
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

pub fn file_mode(path: &Path) -> io::Result<Option<u32>> {
    use std::os::unix::fs::PermissionsExt;

    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.permissions().mode() & 0o777)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
