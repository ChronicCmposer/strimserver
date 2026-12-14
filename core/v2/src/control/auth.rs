use std::fmt;

use zeroize::Zeroize;

pub const WWW_AUTHENTICATE: &str = "Bearer";
pub const UNAUTHORIZED_BODY: &str = "unauthorized\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyToken;

impl fmt::Display for EmptyToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CONTROLLER_AUTH_TOKEN must not be empty or whitespace-only")
    }
}

impl std::error::Error for EmptyToken {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unauthorized;

impl fmt::Display for Unauthorized {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unauthorized")
    }
}

impl std::error::Error for Unauthorized {}

pub fn challenge() -> (&'static str, &'static str) {
    (WWW_AUTHENTICATE, UNAUTHORIZED_BODY)
}

struct AuthToken {
    bytes: Vec<u8>,
}

impl AuthToken {
    fn new(value: &str) -> Self {
        Self {
            bytes: value.as_bytes().to_vec(),
        }
    }

    fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthToken(REDACTED)")
    }
}

impl Drop for AuthToken {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

pub struct Auth {
    token: Option<AuthToken>,
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auth")
            .field("enabled", &self.is_enabled())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsDecision {
    pub selected_subprotocol: Option<String>,
}

impl Auth {
    pub fn from_token(value: Option<&str>) -> Result<Self, EmptyToken> {
        match value {
            None => Ok(Self { token: None }),
            Some(text) if text.trim().is_empty() => Err(EmptyToken),
            Some(text) => Ok(Self {
                token: Some(AuthToken::new(text.trim())),
            }),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.token.is_some()
    }

    pub fn check_bearer(&self, authorization: Option<&str>) -> Result<(), Unauthorized> {
        let Some(token) = self.token.as_ref() else {
            return Ok(());
        };
        match bearer_token(authorization) {
            Some(candidate) if constant_time_eq(candidate, token.bytes()) => Ok(()),
            _ => Err(Unauthorized),
        }
    }

    pub fn check_ws(
        &self,
        query_token: Option<&str>,
        offered_subprotocols: &[&str],
        authorization: Option<&str>,
    ) -> Result<WsDecision, Unauthorized> {
        let Some(token) = self.token.as_ref() else {
            return Ok(WsDecision {
                selected_subprotocol: None,
            });
        };

        let subprotocol_match = offered_subprotocols
            .iter()
            .find(|protocol| subprotocol_matches(protocol, token.bytes()))
            .map(|protocol| (*protocol).to_owned());

        if let Some(candidate) = query_token {
            if constant_time_eq(candidate.as_bytes(), token.bytes()) {
                return Ok(WsDecision {
                    selected_subprotocol: subprotocol_match,
                });
            }
        }

        if let Some(candidate) = bearer_token(authorization) {
            if constant_time_eq(candidate, token.bytes()) {
                return Ok(WsDecision {
                    selected_subprotocol: subprotocol_match,
                });
            }
        }

        match subprotocol_match {
            Some(selected) => Ok(WsDecision {
                selected_subprotocol: Some(selected),
            }),
            None => Err(Unauthorized),
        }
    }
}

pub fn query_token(query: Option<&str>) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let (key, value) = match pair.split_once('=') {
            Some(parts) => parts,
            None => continue,
        };
        if key == "token" {
            return Some(percent_decode(value));
        }
    }
    None
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hi = hex_value(bytes[index + 1]);
                let lo = hex_value(bytes[index + 2]);
                match (hi, lo) {
                    (Some(hi), Some(lo)) => {
                        out.push(hi << 4 | lo);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    let max = left.len().max(right.len());
    for index in 0..max {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        difference |= usize::from(a ^ b);
    }
    difference == 0
}

fn bearer_token(authorization: Option<&str>) -> Option<&[u8]> {
    let value = authorization?.trim();
    let mut parts = value.splitn(2, |character: char| character.is_ascii_whitespace());
    let scheme = parts.next()?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = parts.next()?.trim();
    if token.is_empty() {
        return None;
    }
    Some(token.as_bytes())
}

fn subprotocol_matches(protocol: &str, token: &[u8]) -> bool {
    match protocol.strip_prefix("bearer.") {
        Some(candidate) => constant_time_eq(candidate.as_bytes(), token),
        None => false,
    }
}
