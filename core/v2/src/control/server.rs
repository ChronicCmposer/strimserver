use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, TryRecvError};
use tungstenite::handshake::server::ServerHandshake;
use tungstenite::handshake::{HandshakeError, MidHandshake};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::Message;
use tungstenite::{Error as WsError, WebSocket};

use strimserver_openssl::TlsStatus;

use super::http::{self, AuthOutcome, ParsedRequest};
use super::routes::{self, Resolution, Route};
use super::state::StatusSnapshot;
use super::tls::{PeerIdentity, TlsStream, TlsWants};
use super::ws::{self, close_frame, is_would_block, PrefixedStream};
use super::{CommandResult, ControlContext, CONTROLLER_SHUTDOWN_TIMEOUT, HTTP_IO_TIMEOUT};
use crate::supervisor::lifecycle::{BoundedJoin, DrainOutcome};

pub const MAX_CONNECTIONS: usize = 64;

const TOKEN_LISTENER: u64 = 1;
const TOKEN_STATUS: u64 = 2;
const TOKEN_TIMER: u64 = 3;
const TOKEN_WAKE: u64 = 4;
const TOKEN_TELEMETRY: u64 = 5;
const FIRST_CONNECTION_TOKEN: u64 = 16;

const TELEMETRY_DRAIN_BUDGET_BYTES: usize = 64 * 1024;
const SSE_PENDING_CAP_BYTES: usize = 1024 * 1024;
const SSE_WRITE_BUDGET_BYTES: usize = 64 * 1024;

type ServerHs = ServerHandshake<PrefixedStream, ws::NamedCallback>;

enum Phase {
    TlsHandshake,
    HttpRead,
    HttpWrite { bytes: Vec<u8>, offset: usize },
    PendingCommand { reply: Receiver<CommandResult> },
    WsHandshake { handshake: Option<MidHandshake<ServerHs>> },
    Ws {
        socket: WebSocket<PrefixedStream>,
        pending: Option<String>,
        close_after_flush: bool,
        need_flush: bool,
    },
    Sse {
        pending: Vec<u8>,
        offset: usize,
    },
    Closed,
}

struct Connection {
    fd: RawFd,
    io: Option<TlsStream>,
    peer: Option<PeerIdentity>,
    read_buf: Vec<u8>,
    phase: Phase,
    tls_wants: TlsWants,
    deadline: Option<Instant>,
    ws_blocked_since: Option<Instant>,
    closing: bool,
    fd_closed: bool,
}

enum Decision {
    Respond(Vec<u8>),
    Command(Receiver<CommandResult>),
    Upgrade {
        selected_subprotocol: Option<String>,
        replay: Vec<u8>,
    },
    StreamHead(Vec<u8>),
}

pub struct ControlServer {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    wake: Arc<crate::ffi::epoll::EventFd>,
    loop_handle: Option<JoinHandle<()>>,
}

impl ControlServer {
    pub fn start(addr: SocketAddr, context: Arc<ControlContext>) -> io::Result<Self> {
        Self::start_with_send_buffer(addr, context, None)
    }

    #[doc(hidden)]
    pub fn start_with_send_buffer(
        addr: SocketAddr,
        context: Arc<ControlContext>,
        send_buffer_bytes: Option<usize>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let epoll = crate::ffi::epoll::Epoll::new()?;
        epoll.add(listener.as_raw_fd(), TOKEN_LISTENER, true, false)?;
        let status_fd = Arc::new(crate::ffi::epoll::EventFd::new()?);
        epoll.add(status_fd.as_raw_fd(), TOKEN_STATUS, true, false)?;
        let timer = crate::ffi::epoll::TimerFd::new()?;
        epoll.add(timer.as_raw_fd(), TOKEN_TIMER, true, false)?;
        let wake = Arc::new(crate::ffi::epoll::EventFd::new()?);
        epoll.add(wake.as_raw_fd(), TOKEN_WAKE, true, false)?;
        let telemetry_fd = Arc::new(crate::ffi::epoll::EventFd::new()?);
        epoll.add(telemetry_fd.as_raw_fd(), TOKEN_TELEMETRY, true, false)?;

        context.control.set_status_notifier(status_fd.clone());
        context.telemetry.set_notifier(telemetry_fd.clone());

        let shutdown = Arc::new(AtomicBool::new(false));
        let loop_handle = {
            let shutdown = shutdown.clone();
            let wake = wake.clone();
            let context = context.clone();
            thread::Builder::new()
                .name("control-epoll".to_owned())
                .spawn(move || {
                    run_loop(
                        listener,
                        epoll,
                        timer,
                        status_fd,
                        wake,
                        telemetry_fd,
                        context,
                        shutdown,
                        send_buffer_bytes,
                    );
                })?
        };

        Ok(Self {
            local_addr,
            shutdown,
            wake,
            loop_handle: Some(loop_handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    pub fn shutdown(&mut self) {
        if self.shutdown.swap(true, Ordering::SeqCst) {
            return;
        }
        self.wake.notify();
        if let Some(handle) = self.loop_handle.take() {
            let outcome = BoundedJoin::with_budget(CONTROLLER_SHUTDOWN_TIMEOUT)
                .join_thread(handle);
            if outcome != DrainOutcome::Joined {
                log::warn!(
                    target: "control",
                    "epoll loop stop ended with {outcome:?}; detached at the shutdown bound"
                );
            }
        }
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_loop(
    listener: TcpListener,
    epoll: crate::ffi::epoll::Epoll,
    timer: crate::ffi::epoll::TimerFd,
    status_fd: Arc<crate::ffi::epoll::EventFd>,
    wake: Arc<crate::ffi::epoll::EventFd>,
    telemetry_fd: Arc<crate::ffi::epoll::EventFd>,
    context: Arc<ControlContext>,
    shutdown: Arc<AtomicBool>,
    send_buffer_bytes: Option<usize>,
) {
    let mut connections: HashMap<u64, Connection> = HashMap::new();
    let mut next_token = FIRST_CONNECTION_TOKEN;
    let mut events = [crate::ffi::epoll::EpollEvent {
        token: 0,
        readable: false,
        writable: false,
        error: false,
        hangup: false,
    }; MAX_CONNECTIONS + 8];

    loop {
        if shutdown.load(Ordering::SeqCst) {
            close_all_websockets(&mut connections, CloseCode::Away, &context);
            for conn in connections.values_mut() {
                shutdown_tls(conn);
            }
            break;
        }

        match epoll.wait(&mut events, Some(Duration::from_millis(25))) {
            Ok(count) => {
                for event in &events[..count] {
                    match event.token {
                        TOKEN_LISTENER => accept_all(
                            &listener,
                            &epoll,
                            &context,
                            &mut connections,
                            &mut next_token,
                            send_buffer_bytes,
                        ),
                        TOKEN_STATUS => {
                            let _ = status_fd.drain();
                            let snapshot = context.control.status_snapshot();
                            fan_out(&mut connections, &snapshot);
                        }
                        TOKEN_TIMER => {
                            let _ = drain_fd(&timer);
                        }
                        TOKEN_WAKE => {
                            let _ = wake.drain();
                        }
                        TOKEN_TELEMETRY => {
                            let _ = telemetry_fd.drain();
                        }
                        token => {
                            if let Some(conn) = connections.get_mut(&token) {
                                service_connection(conn, event.readable, event.writable, event.error || event.hangup, &context);
                            }
                        }
                    }
                }
            }
            Err(error) => {
                log::warn!(target: "control", "epoll_wait: {error}");
                thread::sleep(Duration::from_millis(10));
            }
        }

        poll_pending_commands(&mut connections, &context);
        drain_telemetry(&mut connections, &context);
        expire_deadlines(&mut connections, &context);
        refresh_interests(&epoll, &mut connections);

        let closed: Vec<u64> = connections
            .iter()
            .filter(|(_, conn)| conn.closing || conn.fd_closed)
            .map(|(token, _)| *token)
            .collect();
        for token in closed {
            let was_sse = connections
                .get(&token)
                .is_some_and(|conn| matches!(conn.phase, Phase::Sse { .. }));
            if let Some(mut conn) = connections.remove(&token) {
                if was_sse && !conn.fd_closed {
                    context.telemetry.release_client();
                }
                if !conn.fd_closed {
                    shutdown_tls(&mut conn);
                    let _ = epoll.delete(conn.fd);
                }
                drop(conn);
            }
        }

        rearm_timer(&timer, &connections);
    }
}

fn accept_all(
    listener: &TcpListener,
    epoll: &crate::ffi::epoll::Epoll,
    context: &ControlContext,
    connections: &mut HashMap<u64, Connection>,
    next_token: &mut u64,
    send_buffer_bytes: Option<usize>,
) {
    loop {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let _ = stream.set_nodelay(true);
                if let Some(bytes) = send_buffer_bytes {
                    let _ = crate::ffi::net::set_send_buffer(&stream, bytes);
                }
                if connections.len() >= MAX_CONNECTIONS {
                    log::debug!(target: "control", "control connection capacity reached");
                    continue;
                }
                if stream.set_nonblocking(true).is_err() {
                    continue;
                }
                let tls_stream = match TlsStream::new(&context.tls, stream) {
                    Ok(tls_stream) => tls_stream,
                    Err(error) => {
                        log::debug!(target: "control", "control TLS session setup failed: {error}");
                        continue;
                    }
                };
                let fd = tls_stream.raw_fd();
                let token = *next_token;
                *next_token = next_token.wrapping_add(1).max(FIRST_CONNECTION_TOKEN);
                if epoll.add(fd, token, true, false).is_err() {
                    continue;
                }
                connections.insert(
                    token,
                    Connection {
                        fd,
                        io: Some(tls_stream),
                        peer: None,
                        read_buf: Vec::with_capacity(1024),
                        phase: Phase::TlsHandshake,
                        tls_wants: TlsWants {
                            read: true,
                            write: false,
                        },
                        deadline: Some(Instant::now() + HTTP_IO_TIMEOUT),
                        ws_blocked_since: None,
                        closing: false,
                        fd_closed: false,
                    },
                );
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => {
                log::warn!(target: "control", "accept: {error}");
                break;
            }
        }
    }
}

fn service_connection(
    conn: &mut Connection,
    readable: bool,
    writable: bool,
    broken: bool,
    context: &ControlContext,
) {
    if conn.closing || conn.fd_closed {
        return;
    }
    if broken {
        conn.closing = true;
        return;
    }
    if matches!(conn.phase, Phase::TlsHandshake) {
        drive_tls_handshake(conn, context);
        return;
    }
    if matches!(conn.phase, Phase::HttpRead) {
        if readable || writable {
            read_http(conn, context);
        }
        return;
    }
    if matches!(conn.phase, Phase::HttpWrite { .. }) {
        if readable || writable {
            write_http(conn);
        }
        return;
    }
    if matches!(conn.phase, Phase::WsHandshake { .. }) {
        drive_handshake(conn, context);
        return;
    }
    if matches!(conn.phase, Phase::Ws { .. }) {
        if readable {
            drive_ws_read(conn);
            drive_ws_write(conn);
        } else if writable {
            drive_ws_write(conn);
        }
        return;
    }
    if matches!(conn.phase, Phase::Sse { .. })
        && (writable || (readable && conn.tls_wants.read))
    {
        flush_sse(conn);
    }
}

fn drive_tls_handshake(conn: &mut Connection, context: &ControlContext) {
    let Some(io) = conn.io.as_mut() else {
        conn.closing = true;
        conn.fd_closed = true;
        return;
    };
    match io.handshake() {
        Ok(TlsStatus::Complete) => match io.peer_verified() {
            Ok(true) => {}
            Ok(false) => {
                log::debug!(target: "control", "control client certificate not verified");
                conn.closing = true;
                conn.fd_closed = true;
                return;
            }
            Err(error) => {
                log::debug!(target: "control", "control client certificate check failed: {error}");
                conn.closing = true;
                conn.fd_closed = true;
                return;
            }
        },
        Ok(TlsStatus::WantRead) | Ok(TlsStatus::WantWrite) => {
            conn.tls_wants = io.wants();
            return;
        }
        Ok(TlsStatus::Closed) => {
            conn.closing = true;
            conn.fd_closed = true;
            return;
        }
        Err(error) => {
            log::debug!(target: "control", "control TLS handshake rejected: {error}");
            conn.closing = true;
            conn.fd_closed = true;
            return;
        }
    }
    match io.peer_common_name() {
        Ok(common_name) => {
            conn.peer = Some(PeerIdentity { common_name });
        }
        Err(error) => {
            log::debug!(target: "control", "control client common name unavailable: {error}");
            conn.closing = true;
            conn.fd_closed = true;
            return;
        }
    }
    conn.tls_wants = io.wants();
    conn.phase = Phase::HttpRead;
    conn.deadline = Some(Instant::now() + HTTP_IO_TIMEOUT);
    read_http(conn, context);
}

fn shutdown_tls(conn: &mut Connection) {
    if conn.peer.is_none() {
        return;
    }
    if let Some(io) = conn.io.as_mut() {
        io.shutdown();
    }
    match &mut conn.phase {
        Phase::WsHandshake { handshake } => {
            if let Some(mid) = handshake.as_mut() {
                mid.get_mut().get_mut().shutdown_tls();
            }
        }
        Phase::Ws { socket, .. } => socket.get_mut().shutdown_tls(),
        _ => {}
    }
}

fn flush_sse(conn: &mut Connection) {
    let phase = std::mem::replace(&mut conn.phase, Phase::Closed);
    let Phase::Sse {
        mut pending,
        mut offset,
    } = phase
    else {
        conn.phase = phase;
        return;
    };
    let Some(stream) = conn.io.as_mut() else {
        conn.phase = Phase::Sse { pending, offset };
        conn.closing = true;
        return;
    };
    let mut written = 0usize;
    let mut blocked = false;
    let mut wants = conn.tls_wants;
    while offset < pending.len() && written < SSE_WRITE_BUDGET_BYTES {
        let end = pending.len().min(offset + (SSE_WRITE_BUDGET_BYTES - written));
        match stream.write(&pending[offset..end]) {
            Ok(0) => {
                conn.tls_wants = stream.wants();
                conn.phase = Phase::Sse { pending, offset };
                conn.closing = true;
                return;
            }
            Ok(count) => {
                offset += count;
                written += count;
                wants = stream.wants();
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wants = stream.wants();
                blocked = true;
                break;
            }
            Err(_) => {
                conn.tls_wants = TlsWants::default();
                conn.phase = Phase::Sse { pending, offset };
                conn.closing = true;
                return;
            }
        }
    }
    if offset >= pending.len() {
        pending.clear();
        offset = 0;
    }
    conn.tls_wants = wants;
    conn.phase = Phase::Sse { pending, offset };
    if blocked {
        mark_ws_blocked(conn);
    } else if offset == 0 {
        conn.ws_blocked_since = None;
        conn.deadline = None;
    }
}

fn drain_telemetry(connections: &mut HashMap<u64, Connection>, context: &ControlContext) {
    let mut budget = TELEMETRY_DRAIN_BUDGET_BYTES;
    while budget > 0 {
        let Some(event) = context.telemetry.try_recv() else {
            break;
        };
        let size = event.len();
        for conn in connections.values_mut() {
            if conn.closing || conn.fd_closed {
                continue;
            }
            let Phase::Sse { pending, offset } = &mut conn.phase else {
                continue;
            };
            if *offset == pending.len() {
                pending.clear();
                *offset = 0;
            }
            if pending.len().saturating_add(size) > SSE_PENDING_CAP_BYTES {
                conn.closing = true;
                continue;
            }
            pending.extend_from_slice(&event);
        }
        budget = budget.saturating_sub(size.max(1));
    }
    context
        .metrics
        .set_telemetry_sse_events_dropped(context.telemetry.dropped());
    context.telemetry.notify_pending();
}

fn read_http(conn: &mut Connection, context: &ControlContext) {
    let Some(stream) = conn.io.as_mut() else {
        conn.closing = true;
        return;
    };
    let mut scratch = [0u8; 8192];
    loop {
        match stream.read(&mut scratch) {
            Ok(0) => {
                conn.tls_wants = stream.wants();
                if let Ok(Some(parsed)) = http::parse_buffered(&conn.read_buf) {
                    finish_request(conn, parsed, context);
                } else {
                    conn.closing = true;
                }
                return;
            }
            Ok(read) => {
                conn.read_buf.extend_from_slice(&scratch[..read]);
                if conn.read_buf.len() > http::MAX_HEADER_BYTES + http::MAX_BODY_BYTES {
                    let error = http::RequestError::TooLargeBody;
                    start_write(conn, error_response(context, &error));
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                conn.tls_wants = stream.wants();
                break;
            }
            Err(_) => {
                conn.closing = true;
                return;
            }
        }
    }
    match http::parse_buffered(&conn.read_buf) {
        Ok(None) => {}
        Ok(Some(parsed)) => finish_request(conn, parsed, context),
        Err(error) => start_write(conn, error_response(context, &error)),
    }
}

fn finish_request(conn: &mut Connection, parsed: ParsedRequest, context: &ControlContext) {
    let decision = decide(&parsed, conn.peer.as_ref(), context);
    match decision {
        Decision::Respond(bytes) => start_write(conn, bytes),
        Decision::Command(reply) => {
            conn.phase = Phase::PendingCommand { reply };
            conn.deadline = Some(Instant::now() + super::COMMAND_TIMEOUT);
        }
        Decision::StreamHead(head) => {
            if !context.telemetry.try_acquire_client() {
                start_write(conn, error_status(context, 503));
                return;
            }
            conn.phase = Phase::Sse {
                pending: head,
                offset: 0,
            };
            conn.deadline = Some(Instant::now() + HTTP_IO_TIMEOUT);
            conn.ws_blocked_since = None;
            flush_sse(conn);
        }
        Decision::Upgrade {
            selected_subprotocol,
            replay,
        } => {
            let Some(stream) = conn.io.take() else {
                conn.closing = true;
                return;
            };
            let callback = ws::NamedCallback {
                version: context.version.clone(),
                commit: context.commit.clone(),
                selected_subprotocol,
            };
            let handshake = ServerHandshake::start(
                PrefixedStream::new(stream, replay),
                callback,
                Some(ws::websocket_config()),
            );
            conn.phase = Phase::WsHandshake {
                handshake: Some(handshake),
            };
            conn.deadline = Some(Instant::now() + HTTP_IO_TIMEOUT);
            drive_handshake(conn, context);
        }
    }
}

fn decide(
    parsed: &ParsedRequest,
    peer: Option<&PeerIdentity>,
    context: &ControlContext,
) -> Decision {
    let request = &parsed.request;
    let route = match routes::resolve(request.method(), request.path()) {
        Resolution::Route(route) => route,
        Resolution::MethodNotAllowed => {
            return Decision::Respond(error_status(context, 405));
        }
        Resolution::NotFound => {
            return Decision::Respond(http::build_response(
                context,
                404,
                Some("text/plain; charset=utf-8"),
                &[],
                b"404 page not found\n",
            ));
        }
    };

    let ws_decision = match http::authorize(route, request, context) {
        Ok(decision) => decision,
        Err(()) => {
            let (scheme, body) = super::auth::challenge();
            return Decision::Respond(http::build_response(
                context,
                401,
                Some("text/plain; charset=utf-8"),
                &[("WWW-Authenticate", scheme)],
                body.as_bytes(),
            ));
        }
    };

    match route {
        Route::Status => match serde_json::to_vec(&context.control.status_snapshot()) {
            Ok(body) => Decision::Respond(http::build_response(
                context,
                200,
                Some("application/json"),
                &[],
                &body,
            )),
            Err(error) => {
                log::error!("status serialization failed: {}", error);
                Decision::Respond(error_status(context, 500))
            }
        },
        Route::Metrics => Decision::Respond(http::build_response(
            context,
            200,
            Some(super::metrics::CONTENT_TYPE),
            &[],
            context.metrics.render().as_bytes(),
        )),
        Route::Healthz => {
            let health = context
                .health
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let status = health.http_status();
            let content_type = if status == 200 {
                "text/plain; charset=utf-8"
            } else {
                "application/json"
            };
            Decision::Respond(http::build_response(
                context,
                status,
                Some(content_type),
                &[],
                health.healthz_body().as_bytes(),
            ))
        }
        Route::Control => match routes::decode_control(request.body()) {
            Err(error) => Decision::Respond(command_error_response(context, &error)),
            Ok(action) => match context.control.try_submit(action) {
                Ok(reply) => Decision::Command(reply),
                Err(error) => Decision::Respond(command_error_response(context, &error)),
            },
        },
        Route::Event => match routes::decode_event(request.body()) {
            Err(error) => Decision::Respond(command_error_response(context, &error)),
            Ok(event) => {
                log::info!("path event path={} status={}", event.path, event.status);
                Decision::Respond(http::build_response(
                    context,
                    200,
                    Some("application/json"),
                    &[],
                    b"{\"accepted\":true}",
                ))
            }
        },
        Route::Telemetry => Decision::StreamHead(http::build_stream_head(context)),
        Route::IngestCredentials => {
            let Some(peer) = peer else {
                return Decision::Respond(ingest_error_response(
                    context,
                    &super::ingest::IngestError::Forbidden,
                ));
            };
            if !context.ingest.client_allowed(&peer.common_name) {
                return Decision::Respond(ingest_error_response(
                    context,
                    &super::ingest::IngestError::Forbidden,
                ));
            }
            match super::ingest::evaluate(request.body(), &context.ingest) {
                Ok(body) => Decision::Respond(http::build_response(
                    context,
                    200,
                    Some("application/json"),
                    &[("Cache-Control", "no-store")],
                    &body,
                )),
                Err(error) => Decision::Respond(ingest_error_response(context, &error)),
            }
        }
        Route::Subscribe => {
            let AuthOutcome::Allowed {
                selected_subprotocol,
            } = ws_decision;
            Decision::Upgrade {
                selected_subprotocol,
                replay: parsed.replay_bytes(),
            }
        }
    }
}

fn start_write(conn: &mut Connection, bytes: Vec<u8>) {
    conn.phase = Phase::HttpWrite { bytes, offset: 0 };
    conn.deadline = Some(Instant::now() + HTTP_IO_TIMEOUT);
}

enum WriteOutcome {
    Complete,
    Blocked,
    Failed,
}

fn write_http(conn: &mut Connection) {
    let phase = std::mem::replace(&mut conn.phase, Phase::Closed);
    let Phase::HttpWrite { bytes, mut offset } = phase else {
        return;
    };
    let mut wants = conn.tls_wants;
    let outcome = match conn.io.as_mut() {
        None => WriteOutcome::Failed,
        Some(stream) => loop {
            match stream.write(&bytes[offset..]) {
                Ok(0) => break WriteOutcome::Failed,
                Ok(written) => {
                    offset += written;
                    wants = stream.wants();
                    if offset >= bytes.len() {
                        let _ = stream.flush();
                        break WriteOutcome::Complete;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    wants = stream.wants();
                    break WriteOutcome::Blocked;
                }
                Err(_) => {
                    wants = TlsWants::default();
                    break WriteOutcome::Failed;
                }
            }
        },
    };
    conn.tls_wants = wants;
    match outcome {
        WriteOutcome::Complete => {
            conn.deadline = None;
            conn.phase = Phase::Closed;
            conn.closing = true;
        }
        WriteOutcome::Blocked => {
            conn.phase = Phase::HttpWrite { bytes, offset };
        }
        WriteOutcome::Failed => {
            conn.phase = Phase::Closed;
            conn.closing = true;
        }
    }
}

fn poll_pending_commands(connections: &mut HashMap<u64, Connection>, context: &ControlContext) {
    for conn in connections.values_mut() {
        if conn.closing || conn.fd_closed {
            continue;
        }
        let received = match &conn.phase {
            Phase::PendingCommand { reply } => Some(reply.try_recv()),
            _ => None,
        };
        match received {
            Some(Ok(result)) => {
                let bytes = match result {
                    Ok(()) => http::build_response(context, 204, None, &[], b""),
                    Err(error) => command_error_response(context, &error),
                };
                start_write(conn, bytes);
            }
            Some(Err(TryRecvError::Empty)) | None => {}
            Some(Err(TryRecvError::Disconnected)) => {
                start_write(conn, error_status(context, 500));
            }
        }
    }
}

fn drive_handshake(conn: &mut Connection, context: &ControlContext) {
    let mid = match &mut conn.phase {
        Phase::WsHandshake { handshake } => handshake.take(),
        _ => None,
    };
    let Some(mid) = mid else {
        return;
    };
    match mid.handshake() {
        Ok(socket) => {
            let wants = socket.get_ref().wants();
            conn.deadline = None;
            conn.ws_blocked_since = None;
            conn.tls_wants = wants;
            let initial = ws::serialize_snapshot(&context.control.status_snapshot());
            conn.phase = Phase::Ws {
                socket,
                pending: initial,
                close_after_flush: false,
                need_flush: false,
            };
        }
        Err(HandshakeError::Interrupted(mid)) => {
            let wants = mid.get_ref().get_ref().wants();
            if let Phase::WsHandshake { handshake } = &mut conn.phase {
                *handshake = Some(mid);
            }
            conn.tls_wants = wants;
        }
        Err(HandshakeError::Failure(error)) => {
            log::debug!(target: "control", "websocket handshake failed: {error}");
            conn.tls_wants = TlsWants::default();
            conn.phase = Phase::Closed;
            conn.fd_closed = true;
            conn.closing = true;
        }
    }
}

fn drive_ws_read(conn: &mut Connection) {
    let phase = std::mem::replace(&mut conn.phase, Phase::Closed);
    let Phase::Ws {
        mut socket,
        pending,
        mut close_after_flush,
        mut need_flush,
    } = phase
    else {
        conn.phase = phase;
        return;
    };
    let mut close_code: Option<CloseCode> = None;
    loop {
        match socket.read() {
            Ok(Message::Close(_)) => {
                let _ = socket.close(None);
                close_after_flush = true;
                need_flush = true;
                conn.deadline = Some(Instant::now() + HTTP_IO_TIMEOUT);
                break;
            }
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {
                need_flush = true;
                continue;
            }
            Ok(_) => continue,
            Err(error) if is_would_block(&error) => break,
            Err(WsError::ConnectionClosed) | Err(WsError::AlreadyClosed) => {
                conn.phase = Phase::Ws {
                    socket,
                    pending,
                    close_after_flush,
                    need_flush,
                };
                conn.closing = true;
                return;
            }
            Err(WsError::Capacity(_)) => {
                close_code = Some(CloseCode::Policy);
                break;
            }
            Err(_) => {
                conn.phase = Phase::Ws {
                    socket,
                    pending,
                    close_after_flush,
                    need_flush,
                };
                conn.closing = true;
                return;
            }
        }
    }
    if let Some(code) = close_code {
        let _ = socket.close(close_frame(code));
        close_after_flush = true;
        need_flush = true;
        conn.deadline = Some(Instant::now() + HTTP_IO_TIMEOUT);
    }
    let wants = socket.get_ref().wants();
    conn.tls_wants = wants;
    conn.phase = Phase::Ws {
        socket,
        pending,
        close_after_flush,
        need_flush,
    };
}

fn drive_ws_write(conn: &mut Connection) {
    let phase = std::mem::replace(&mut conn.phase, Phase::Closed);
    let Phase::Ws {
        mut socket,
        mut pending,
        close_after_flush,
        mut need_flush,
    } = phase
    else {
        conn.phase = phase;
        return;
    };
    let mut blocked = false;
    let mut failed = false;

    if let Some(text) = pending.take() {
        match socket.write(Message::text(text)) {
            Ok(()) => need_flush = true,
            Err(error) if is_would_block(&error) => {
                blocked = true;
                need_flush = true;
            }
            Err(WsError::WriteBufferFull(_)) | Err(_) => {
                failed = true;
            }
        }
    }
    if !failed && !blocked {
        match socket.flush() {
            Ok(()) => {
                need_flush = false;
                conn.ws_blocked_since = None;
                conn.deadline = None;
            }
            Err(error) if is_would_block(&error) => {
                blocked = true;
                need_flush = true;
            }
            Err(WsError::WriteBufferFull(_)) | Err(_) => failed = true,
        }
    }
    if failed {
        conn.phase = Phase::Ws {
            socket,
            pending,
            close_after_flush,
            need_flush,
        };
        conn.closing = true;
        return;
    }
    if close_after_flush && pending.is_none() && !blocked && !need_flush {
        let _ = socket.close(None);
        conn.phase = Phase::Ws {
            socket,
            pending,
            close_after_flush,
            need_flush,
        };
        conn.closing = true;
        return;
    }
    let wants = socket.get_ref().wants();
    conn.tls_wants = wants;
    conn.phase = Phase::Ws {
        socket,
        pending,
        close_after_flush,
        need_flush,
    };
    if blocked {
        mark_ws_blocked(conn);
    }
}

fn mark_ws_blocked(conn: &mut Connection) {
    let now = Instant::now();
    let since = *conn.ws_blocked_since.get_or_insert(now);
    conn.deadline = Some(since + HTTP_IO_TIMEOUT);
}

fn close_ws(conn: &mut Connection, code: CloseCode) {
    let mut is_ws = false;
    if let Phase::Ws {
        socket,
        close_after_flush,
        need_flush,
        ..
    } = &mut conn.phase
    {
        let _ = socket.close(close_frame(code));
        *close_after_flush = true;
        *need_flush = true;
        is_ws = true;
    }
    if is_ws {
        conn.deadline = Some(Instant::now() + HTTP_IO_TIMEOUT);
    } else {
        conn.closing = true;
    }
}

fn fan_out(connections: &mut HashMap<u64, Connection>, snapshot: &StatusSnapshot) {
    let Some(text) = ws::serialize_snapshot(snapshot) else {
        return;
    };
    for conn in connections.values_mut() {
        if conn.closing || conn.fd_closed {
            continue;
        }
        if let Phase::Ws { pending, .. } = &mut conn.phase {
            *pending = Some(text.clone());
        }
    }
}

fn expire_deadlines(
    connections: &mut HashMap<u64, Connection>,
    context: &ControlContext,
) {
    let now = Instant::now();
    for conn in connections.values_mut() {
        if conn.closing || conn.fd_closed {
            continue;
        }
        let expired = conn.deadline.is_some_and(|deadline| now >= deadline);
        if !expired {
            continue;
        }
        if matches!(conn.phase, Phase::PendingCommand { .. }) {
            start_write(conn, error_status(context, 500));
        } else if matches!(conn.phase, Phase::Ws { .. }) {
            close_ws(conn, CloseCode::Policy);
            conn.closing = true;
        } else if matches!(conn.phase, Phase::Sse { .. }) {
            conn.closing = true;
        } else {
            conn.closing = true;
        }
    }
}

fn refresh_interests(
    epoll: &crate::ffi::epoll::Epoll,
    connections: &mut HashMap<u64, Connection>,
) {
    for (token, conn) in connections.iter() {
        if conn.closing || conn.fd_closed {
            continue;
        }
        let (readable, writable) = match &conn.phase {
            Phase::TlsHandshake => (conn.tls_wants.read, conn.tls_wants.write),
            Phase::HttpRead => (true, conn.tls_wants.write),
            Phase::HttpWrite { .. } => (conn.tls_wants.read, true),
            Phase::PendingCommand { .. } => (false, false),
            Phase::WsHandshake { .. } => (conn.tls_wants.read, conn.tls_wants.write),
            Phase::Ws {
                pending,
                need_flush,
                close_after_flush,
                ..
            } => (
                true,
                pending.is_some() || *need_flush || *close_after_flush || conn.tls_wants.write,
            ),
            Phase::Sse { pending, offset, .. } => (
                conn.tls_wants.read,
                pending.len() > *offset || conn.tls_wants.write,
            ),
            Phase::Closed => (false, false),
        };
        let _ = epoll.modify(conn.fd, *token, readable, writable);
    }
}

fn rearm_timer(
    timer: &crate::ffi::epoll::TimerFd,
    connections: &HashMap<u64, Connection>,
) {
    let now = Instant::now();
    let earliest = connections
        .values()
        .filter_map(|conn| conn.deadline)
        .min();
    match earliest {
        Some(deadline) => {
            let _ = timer.arm(deadline.saturating_duration_since(now));
        }
        None => {
            let _ = timer.disarm();
        }
    }
}

fn close_all_websockets(
    connections: &mut HashMap<u64, Connection>,
    code: CloseCode,
    context: &ControlContext,
) {
    for conn in connections.values_mut() {
        match &mut conn.phase {
            Phase::Ws { socket, .. } => {
                let _ = socket.close(close_frame(code));
                let _ = socket.flush();
                socket.get_mut().shutdown_tls();
            }
            Phase::Sse { .. } => {
                context.telemetry.release_client();
                conn.closing = true;
            }
            _ => {}
        }
        conn.phase = Phase::Closed;
    }
}

fn drain_fd(timer: &crate::ffi::epoll::TimerFd) {
    let _ = timer.drain();
}

fn error_response(context: &ControlContext, error: &http::RequestError) -> Vec<u8> {
    http::build_response(
        context,
        error.status(),
        Some("text/plain; charset=utf-8"),
        &[],
        error.body().as_bytes(),
    )
}

fn error_status(context: &ControlContext, status: u16) -> Vec<u8> {
    http::build_response(
        context,
        status,
        Some("text/plain; charset=utf-8"),
        &[],
        format!("{}\n", http::reason(status).to_ascii_lowercase()).as_bytes(),
    )
}

fn command_error_response(
    context: &ControlContext,
    error: &super::CommandError,
) -> Vec<u8> {
    http::build_response(
        context,
        error.status(),
        Some("text/plain; charset=utf-8"),
        &[],
        error.body().as_bytes(),
    )
}

fn ingest_error_response(
    context: &ControlContext,
    error: &super::ingest::IngestError,
) -> Vec<u8> {
    http::build_response(
        context,
        error.status(),
        Some("text/plain; charset=utf-8"),
        &[],
        error.body().as_bytes(),
    )
}
