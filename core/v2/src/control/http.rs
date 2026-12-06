//! Minimal HTTP/1.1 request reader and response writer (design §6.1).
//!
//! One request per connection, `Connection: close`, except the `/subscribe`
//! upgrade which is handed to [`super::ws`]. Header parsing is `httparse`;
//! bodies are read with a 1 MiB cap and no chunked transfer support. Every
//! response carries the two build headers.
//!
//! Header/URI overflow is not conflated (R28): a request target that alone
//! cannot fit the 32 KiB header buffer is 414; any other header overflow is
//! 431.

use std::io::{self, Read, Write};
use std::net::TcpStream;

use crate::control::auth;
use crate::control::routes::Route;
use crate::control::ControlContext;

/// 32 KiB header buffer ceiling (design §6.1).
pub const MAX_HEADER_BYTES: usize = 32 * 1024;
/// 1 MiB request body ceiling (design §6.1).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

const HEADER_COUNT: usize = 64;

/// Why a request could not be read. Each variant maps to one status code.
#[derive(Debug)]
pub enum RequestError {
    Io(io::Error),
    Malformed,
    TooLargeHeaders,
    UriTooLong,
    TooLargeBody,
    ChunkedUnsupported,
}

impl RequestError {
    pub fn status(&self) -> u16 {
        match self {
            Self::Malformed | Self::ChunkedUnsupported => 400,
            Self::TooLargeBody => 413,
            Self::UriTooLong => 414,
            Self::TooLargeHeaders => 431,
            Self::Io(_) => 400,
        }
    }

    pub fn body(&self) -> &'static str {
        match self {
            Self::Malformed => "bad request\n",
            Self::TooLargeHeaders => "request header fields too large\n",
            Self::UriTooLong => "request target too long\n",
            Self::TooLargeBody => "request body too large\n",
            Self::ChunkedUnsupported => "chunked request body not supported\n",
            Self::Io(_) => "bad request\n",
        }
    }
}

impl From<io::Error> for RequestError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A parsed request plus any bytes read past the body (WS early frames).
#[derive(Debug)]
pub struct ParsedRequest {
    pub request: Request,
    /// Bytes after the request body (e.g. WebSocket frames coalesced with the
    /// upgrade request).
    pub leftover: Vec<u8>,
    /// The exact request bytes (headers + body) consumed from the socket. The
    /// WebSocket handshake must replay these because `tungstenite` parses the
    /// HTTP upgrade itself.
    pub replay: Vec<u8>,
}

impl ParsedRequest {
    /// Request bytes plus any coalesced trailing bytes, ready to replay into a
    /// downstream WebSocket handshake.
    pub fn replay_bytes(&self) -> Vec<u8> {
        let mut bytes = self.replay.clone();
        bytes.extend_from_slice(&self.leftover);
        bytes
    }
}

#[derive(Debug)]
pub struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    pub fn method(&self) -> &str {
        &self.method
    }

    /// The raw request target, including any `?query`.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The path portion of the target (no query).
    pub fn path(&self) -> &str {
        match self.target.split_once('?') {
            Some((path, _)) => path,
            None => &self.target,
        }
    }

    pub fn query(&self) -> Option<&str> {
        self.target.split_once('?').map(|(_, query)| query)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

enum HeaderParse {
    Complete {
        len: usize,
        method: String,
        target: String,
        headers: Vec<(String, String)>,
    },
    Partial,
    TooManyHeaders,
    Malformed,
}

fn parse_header(buffer: &[u8]) -> HeaderParse {
    let mut headers = [httparse::EMPTY_HEADER; HEADER_COUNT];
    let mut request = httparse::Request::new(&mut headers);
    match request.parse(buffer) {
        Ok(httparse::Status::Complete(len)) => {
            let method = request.method.unwrap_or_default().to_owned();
            let target = request.path.unwrap_or_default().to_owned();
            let headers = request
                .headers
                .iter()
                .map(|header| {
                    (
                        header.name.to_ascii_lowercase(),
                        String::from_utf8_lossy(header.value).into_owned(),
                    )
                })
                .collect();
            HeaderParse::Complete {
                len,
                method,
                target,
                headers,
            }
        }
        Ok(httparse::Status::Partial) => HeaderParse::Partial,
        Err(httparse::Error::TooManyHeaders) => HeaderParse::TooManyHeaders,
        // A non-retryable syntax error is a 400, not a request that will ever
        // complete (MIN-08).
        Err(_) => HeaderParse::Malformed,
    }
}

/// Read exactly one request from `stream`, bounded by the caller's timeouts.
pub fn read_request(stream: &mut TcpStream) -> Result<ParsedRequest, RequestError> {
    let mut buffer = Vec::with_capacity(1024);
    let mut scratch = [0u8; 8192];
    let (method, target, headers, header_len) = loop {
        match parse_header(&buffer) {
            HeaderParse::Complete {
                len,
                method,
                target,
                headers,
            } => {
                if len > MAX_HEADER_BYTES {
                    return Err(classify_header_overflow(&buffer[..len]));
                }
                break (method, target, headers, len);
            }
            HeaderParse::TooManyHeaders => return Err(RequestError::TooLargeHeaders),
            HeaderParse::Malformed => return Err(RequestError::Malformed),
            HeaderParse::Partial => {}
        }
        if buffer.len() >= MAX_HEADER_BYTES {
            return Err(classify_header_overflow(&buffer));
        }
        let read = stream.read(&mut scratch)?;
        if read == 0 {
            return Err(RequestError::Malformed);
        }
        buffer.extend_from_slice(&scratch[..read]);
    };

    let mut leftover = buffer[header_len..].to_vec();
    let mut replay = buffer[..header_len].to_vec();
    let content_length = content_length(&headers)?;
    if headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
    }) {
        return Err(RequestError::ChunkedUnsupported);
    }

    let body = if content_length == 0 {
        Vec::new()
    } else if leftover.len() >= content_length {
        let body = leftover[..content_length].to_vec();
        leftover.drain(..content_length);
        body
    } else {
        let mut body = std::mem::take(&mut leftover);
        let missing = content_length - body.len();
        let mut rest = Vec::with_capacity(missing);
        let mut limited = std::io::Read::take(&mut *stream, missing as u64);
        limited.read_to_end(&mut rest)?;
        if rest.len() != missing {
            return Err(RequestError::Malformed);
        }
        body.extend_from_slice(&rest);
        body
    };
    replay.extend_from_slice(&body);

    Ok(ParsedRequest {
        request: Request {
            method,
            target,
            headers,
            body,
        },
        leftover,
        replay,
    })
}

/// Incrementally parse a buffered request without blocking.
///
/// Returns `Ok(None)` when more bytes are needed, `Ok(Some(request))` once the
/// headers and the declared body are complete, or a mapped error. The caller
/// owns the read buffer and `MAX_HEADER_BYTES`/`MAX_BODY_BYTES` caps.
pub fn parse_buffered(buffer: &[u8]) -> Result<Option<ParsedRequest>, RequestError> {
    let (method, target, headers, header_len) = match parse_header(buffer) {
        HeaderParse::Complete {
            len,
            method,
            target,
            headers,
        } => {
            if len > MAX_HEADER_BYTES {
                return Err(classify_header_overflow(&buffer[..len]));
            }
            (method, target, headers, len)
        }
        HeaderParse::TooManyHeaders => return Err(RequestError::TooLargeHeaders),
        HeaderParse::Malformed => return Err(RequestError::Malformed),
        HeaderParse::Partial => return Ok(None),
    };
    let content_length = content_length(&headers)?;
    if headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
    }) {
        return Err(RequestError::ChunkedUnsupported);
    }
    let body_end = header_len + content_length;
    if buffer.len() < body_end {
        return Ok(None);
    }
    let body = buffer[header_len..body_end].to_vec();
    let leftover = buffer[body_end..].to_vec();
    let replay = buffer[..body_end].to_vec();
    Ok(Some(ParsedRequest {
        request: Request {
            method,
            target,
            headers,
            body,
        },
        leftover,
        replay,
    }))
}

fn content_length(headers: &[(String, String)]) -> Result<usize, RequestError> {
    let Some(value) = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value)
    else {
        return Ok(0);
    };
    let length: usize = value
        .trim()
        .parse()
        .map_err(|_| RequestError::Malformed)?;
    if length > MAX_BODY_BYTES {
        return Err(RequestError::TooLargeBody);
    }
    Ok(length)
}

/// If the header buffer filled without completing, decide 414 vs 431.
fn classify_header_overflow(buffer: &[u8]) -> RequestError {
    let first_line_end = buffer
        .iter()
        .position(|byte| *byte == b'\n')
        .unwrap_or(buffer.len());
    if first_line_end >= MAX_HEADER_BYTES || first_line_end == buffer.len() {
        RequestError::UriTooLong
    } else {
        RequestError::TooLargeHeaders
    }
}

/// The reason phrase for the statuses this server emits.
pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// Build one complete response with the build headers and `Connection: close`.
pub fn build_response(
    context: &ControlContext,
    status: u16,
    content_type: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut head = String::with_capacity(256 + body.len());
    head.push_str("HTTP/1.1 ");
    head.push_str(&status.to_string());
    head.push(' ');
    head.push_str(reason(status));
    head.push_str("\r\n");
    head.push_str("X-Strimserver-Version: ");
    head.push_str(&context.version);
    head.push_str("\r\n");
    head.push_str("X-Strimserver-Commit: ");
    head.push_str(&context.commit);
    head.push_str("\r\n");
    if let Some(content_type) = content_type {
        head.push_str("Content-Type: ");
        head.push_str(content_type);
        head.push_str("\r\n");
    }
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("Content-Length: ");
    head.push_str(&body.len().to_string());
    head.push_str("\r\nConnection: close\r\n\r\n");

    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// Write one complete response with the build headers and `Connection: close`.
pub fn write_response(
    stream: &mut TcpStream,
    context: &ControlContext,
    status: u16,
    content_type: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let bytes = build_response(context, status, content_type, extra_headers, body);
    stream.write_all(&bytes)?;
    stream.flush()
}

/// Authentication result for the route; `/subscribe` may carry a negotiated
/// subprotocol to echo in the 101 response.
pub(crate) enum AuthOutcome {
    Allowed {
        selected_subprotocol: Option<String>,
    },
}

pub(crate) fn authorize(
    route: Route,
    request: &Request,
    context: &ControlContext,
) -> Result<AuthOutcome, ()> {
    if route == Route::Healthz {
        return Ok(AuthOutcome::Allowed {
            selected_subprotocol: None,
        });
    }
    if route == Route::Subscribe {
        let offered_header = request.header("sec-websocket-protocol").unwrap_or("");
        let offered: Vec<&str> = offered_header
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        let query = auth::query_token(request.query());
        let authorization = request.header("authorization");
        return context
            .auth
            .check_ws(query, &offered, authorization)
            .map(|decision| AuthOutcome::Allowed {
                selected_subprotocol: decision.selected_subprotocol,
            })
            .map_err(|_| ());
    }
    context
        .auth
        .check_bearer(request.header("authorization"))
        .map(|()| AuthOutcome::Allowed {
            selected_subprotocol: None,
        })
        .map_err(|_| ())
}
