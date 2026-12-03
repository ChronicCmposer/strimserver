//! WebSocket status stream (design §3.4, §6.1).
//!
//! The HTTP layer parses and authorizes the upgrade first, then hands the raw
//! buffered stream to [`serve`]. A prefix-replaying adapter returns the exact
//! request bytes (headers + body) plus any coalesced trailing bytes, because
//! `tungstenite` parses the HTTP upgrade itself; dropping those bytes would
//! make it wait for a second request until the 5 s read timeout. The handshake
//! callback adds the build headers and echoes the selected `bearer.<token>`
//! subprotocol when auth is enabled.
//!
//! Each subscriber sends one full snapshot on connect and then coalesced
//! updates: a capacity-1 keep-latest slot means a slow client never queues
//! stale frames. On server shutdown the bus drops the senders, the thread sends
//! close 1001, and the connection is torn down.

use std::io::{self, Read, Write};
use std::net::TcpStream;

use super::Update;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::HeaderValue;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::Message;
use tungstenite::Error;

use super::state::StatusSnapshot;
use super::{ControlContext, Subscription, HTTP_IO_TIMEOUT, WEBSOCKET_POLL_INTERVAL};

/// A stream that replays an in-memory prefix before reading the socket.
struct PrefixedStream {
    stream: TcpStream,
    prefix: Vec<u8>,
    offset: usize,
}

impl PrefixedStream {
    fn new(stream: TcpStream, prefix: Vec<u8>) -> Self {
        Self {
            stream,
            prefix,
            offset: 0,
        }
    }

    fn stream_mut(&mut self) -> &mut TcpStream {
        &mut self.stream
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

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn close_frame(code: CloseCode) -> Option<CloseFrame> {
    Some(CloseFrame {
        code,
        reason: "".into(),
    })
}

/// Serve one upgraded WebSocket connection until client close, write failure,
/// or server shutdown.
pub fn serve(
    stream: TcpStream,
    prefix: Vec<u8>,
    context: &ControlContext,
    selected_subprotocol: Option<String>,
) -> io::Result<()> {
    // Handshake and first write are bounded by the HTTP timeout; the steady
    // state read poll is short so queued snapshots flush promptly.
    let _ = stream.set_read_timeout(Some(HTTP_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_IO_TIMEOUT));

    let version = context.version.clone();
    let commit = context.commit.clone();
    let callback = move |_request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
        let headers = response.headers_mut();
        if let Ok(value) = HeaderValue::from_str(&version) {
            headers.insert("X-Strimserver-Version", value);
        }
        if let Ok(value) = HeaderValue::from_str(&commit) {
            headers.insert("X-Strimserver-Commit", value);
        }
        if let Some(protocol) = selected_subprotocol.as_deref() {
            if let Ok(value) = HeaderValue::from_str(protocol) {
                headers.insert("Sec-WebSocket-Protocol", value);
            }
        }
        Ok(response)
    };

    let mut websocket = match tungstenite::accept_hdr(PrefixedStream::new(stream, prefix), callback)
    {
        Ok(websocket) => websocket,
        // The client got an HTTP handshake error from tungstenite; there is no
        // WebSocket to close.
        Err(_) => return Ok(()),
    };

    let _ = websocket
        .get_mut()
        .stream_mut()
        .set_read_timeout(Some(WEBSOCKET_POLL_INTERVAL));

    let (initial, mut updates) = context.control.subscribe();
    if send_snapshot(&mut websocket, &initial).is_err() {
        return Ok(());
    }
    stream_updates(&mut websocket, &mut updates)
}

fn send_snapshot<S: Read + Write>(
    websocket: &mut tungstenite::WebSocket<S>,
    snapshot: &StatusSnapshot,
) -> Result<(), Error> {
    let text = match serde_json::to_string(snapshot) {
        Ok(text) => text,
        Err(error) => {
            log::error!("subscribe serialization failed: {}", error);
            return Err(Error::Utf8(error.to_string()));
        }
    };
    websocket.send(Message::text(text))
}

fn stream_updates<S: Read + Write>(
    websocket: &mut tungstenite::WebSocket<S>,
    updates: &mut Subscription,
) -> io::Result<()> {
    loop {
        loop {
            match updates.try_next() {
                Update::Snapshot(snapshot) => {
                    if send_snapshot(websocket, &snapshot).is_err() {
                        return Ok(());
                    }
                }
                Update::Empty => break,
                Update::Closed => {
                    // Server shutdown: close every subscriber with 1001.
                    let _ = websocket.close(close_frame(CloseCode::Away));
                    return Ok(());
                }
            }
        }

        match websocket.read() {
            Ok(Message::Close(_)) => {
                let _ = websocket.close(None);
                return Ok(());
            }
            // Client text/binary payloads are ignored; pings are answered by
            // tungstenite automatically.
            Ok(_) => {}
            Err(Error::Io(error)) if is_timeout(&error) => continue,
            Err(Error::ConnectionClosed) | Err(Error::AlreadyClosed) => return Ok(()),
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Ok(())
            }
            Err(_) => {
                let _ = websocket.close(close_frame(CloseCode::Error));
                return Ok(());
            }
        }
    }
}
