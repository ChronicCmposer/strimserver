//! WebSocket transport helpers for the epoll control loop (MAJ-15).
//!
//! The epoll thread owns the handshake/read/write state machine; this module
//! keeps the small reusable pieces: a prefix-replaying stream (the HTTP request
//! was already parsed), a handshake callback that adds the build headers and
//! echo subprotocol, the bounded [`WebSocketConfig`], and close frames.

use std::io::{self, Read, Write};
use std::net::TcpStream;

use tungstenite::handshake::server::{Request, Response};
use tungstenite::http::HeaderValue;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::Error;

/// Per-frame/per-message cap for client WebSocket payloads (MAJ-12).
pub const WEB_SOCKET_LIMIT_BYTES: usize = 64 * 1024;
/// Maximum queued outbound bytes before a slow client is closed (MAJ-15).
pub const WEB_SOCKET_WRITE_BUFFER_BYTES: usize = 1024 * 1024;

/// The bounded WebSocket configuration shared by handshakes.
pub fn websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_frame_size(Some(WEB_SOCKET_LIMIT_BYTES))
        .max_message_size(Some(WEB_SOCKET_LIMIT_BYTES))
        .max_write_buffer_size(WEB_SOCKET_WRITE_BUFFER_BYTES)
}

/// A stream that replays an in-memory prefix before reading the socket.
pub(crate) struct PrefixedStream {
    stream: TcpStream,
    prefix: Vec<u8>,
    offset: usize,
}

impl PrefixedStream {
    pub(crate) fn new(stream: TcpStream, prefix: Vec<u8>) -> Self {
        Self {
            stream,
            prefix,
            offset: 0,
        }
    }
}

impl Read for PrefixedStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.offset < self.prefix.len() {
            let remaining = &self.prefix[self.offset..];
            let count = remaining.len().min(buffer.len());
            buffer[..count].copy_from_slice(&remaining[..count]);
            self.offset += count;
            return Ok(count);
        }
        self.stream.read(buffer)
    }
}

impl Write for PrefixedStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Handshake callback adding build headers and the selected subprotocol.
pub(crate) struct NamedCallback {
    pub version: String,
    pub commit: String,
    pub selected_subprotocol: Option<String>,
}

impl tungstenite::handshake::server::Callback for NamedCallback {
    fn on_request(
        self,
        _request: &Request,
        mut response: Response,
    ) -> Result<Response, tungstenite::handshake::server::ErrorResponse> {
        let headers = response.headers_mut();
        if let Ok(value) = HeaderValue::from_str(&self.version) {
            headers.insert("X-Strimserver-Version", value);
        }
        if let Ok(value) = HeaderValue::from_str(&self.commit) {
            headers.insert("X-Strimserver-Commit", value);
        }
        if let Some(protocol) = self.selected_subprotocol.as_deref() {
            if let Ok(value) = HeaderValue::from_str(protocol) {
                headers.insert("Sec-WebSocket-Protocol", value);
            }
        }
        Ok(response)
    }
}

pub(crate) fn close_frame(code: CloseCode) -> Option<CloseFrame> {
    Some(CloseFrame {
        code,
        reason: "".into(),
    })
}

pub(crate) fn is_would_block(error: &Error) -> bool {
    matches!(error, Error::Io(io_error) if io_error.kind() == io::ErrorKind::WouldBlock)
}

pub(crate) fn serialize_snapshot<T: serde::Serialize>(snapshot: &T) -> Option<String> {
    match serde_json::to_string(snapshot) {
        Ok(text) => Some(text),
        Err(error) => {
            log::error!("subscribe serialization failed: {}", error);
            None
        }
    }
}
