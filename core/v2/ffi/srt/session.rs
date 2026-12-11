//! Safe libsrt listener/session owner for the live contribution feed (D61).
//!
//! The pinned libav build has `CONFIG_LIBSRT_PROTOCOL=0`, so the `srt://`
//! protocol is not available through libavformat.  This module therefore owns
//! the real libsrt socket loop: listener options, bind/listen, the
//! `SRTO_STREAMID` gate, and bounded `srt_recvmsg2` reads.  A custom AVIO
//! callback in `ffi/av/demuxer.rs` feeds the bytes to libavformat.
//!
//! All raw SRT calls stay here because `unsafe` is confined to `core/v2/ffi`.

use core::cell::Cell;
use core::ffi::c_int;
use core::marker::PhantomData;
use core::mem::size_of;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::media::ingest_srt::{
    c_string_bytes, live_socket_options, stream_id_allowed, ListenerConfig, SockOptValue,
    EPOLL_WAIT_SLICE_MS, RECV_TIMEOUT_MS,
};

use super::{
    srt_accept, srt_bind, srt_close, srt_create_socket, srt_epoll_add_usock, srt_epoll_create,
    srt_epoll_release, srt_epoll_wait, srt_getlasterror, srt_getsockflag, srt_getlasterror_str,
    srt_listen, srt_recvmsg2, srt_setsockflag, srt_startup, sockaddr_in, SRT_ECONNLOST,
    SRT_EASYNCRCV, SRT_EPOLL_IN, SRT_ESCLOSED, SRT_ETIMEOUT, SRT_INVALID_SOCK, SRTSOCKET,
    SRTO_STREAMID,
};

/// A listener/session failure carrying the SRT last-error text.
#[derive(Clone, PartialEq, Eq)]
pub struct SrtError {
    pub operation: &'static str,
    pub code: c_int,
    pub message: String,
}

impl SrtError {
    fn current(operation: &'static str) -> Self {
        // SAFETY: both calls read process-global SRT error state; the returned
        // string is a NUL-terminated static owned by libsrt.
        let code = unsafe { srt_getlasterror(core::ptr::null_mut()) };
        let message = unsafe {
            let ptr = srt_getlasterror_str();
            if ptr.is_null() {
                format!("SRT error {code}")
            } else {
                core::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        };
        Self {
            operation,
            code,
            message,
        }
    }

}

impl fmt::Debug for SrtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SrtError {{ operation: {}, code: {}, message: {} }}",
            self.operation, self.code, self.message
        )
    }
}

impl fmt::Display for SrtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} failed (SRT error {}): {}",
            self.operation, self.code, self.message
        )
    }
}

impl std::error::Error for SrtError {}

/// Result of one bounded session read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SrtRead {
    /// `n` payload bytes were written into the caller's buffer.
    Bytes(usize),
    /// No packet arrived within `SRTO_RCVTIMEO`.
    TimedOut,
    /// The peer closed or the connection was lost.
    Closed,
    /// The caller asked to stop.
    Cancelled,
}

/// An accepted publisher session.
pub struct SrtSession {
    socket: SRTSOCKET,
    epoll: c_int,
    /// The libsrt handle is owned by one thread at a time. `Cell<()>` makes
    /// the type structurally `!Sync` so a shared reference cannot be used to
    /// call `recv` from two threads concurrently.
    _not_sync: PhantomData<Cell<()>>,
}

impl SrtSession {
    fn new(socket: SRTSOCKET) -> Result<Self, SrtError> {
        // SAFETY: no pointers involved; the epoll id is owned by this session.
        let epoll = unsafe { srt_epoll_create() };
        if epoll < 0 {
            // SAFETY: `socket` is owned here and not used afterwards.
            unsafe { srt_close(socket) };
            return Err(SrtError::current("srt_epoll_create"));
        }
        let events: c_int = SRT_EPOLL_IN;
        // SAFETY: `events` outlives the call; `socket` is a live SRT socket.
        let rc = unsafe { srt_epoll_add_usock(epoll, socket, &events) };
        if rc < 0 {
            // SAFETY: both handles are owned here.
            unsafe {
                srt_epoll_release(epoll);
                srt_close(socket);
            }
            return Err(SrtError::current("srt_epoll_add_usock"));
        }
        Ok(Self {
            socket,
            epoll,
            _not_sync: PhantomData,
        })
    }

    /// Poll the compact receiver statistics (clear=0).  Never blocks.
    pub fn stats(&self) -> Option<super::SrtStats> {
        let mut stats = super::SrtStats::default();
        // SAFETY: `socket` is live and owned by this session; `stats` is a
        // valid writable out-struct with the exact shim layout.
        let rc = unsafe { super::strim_srt_stats(self.socket, &mut stats) };
        (rc == 0).then_some(stats)
    }

    /// Receive one SRT message into `buf`, bounded by `SRTO_RCVTIMEO` and the
    /// cancellation flag.  The wait is sliced so cancellation is observed
    /// without waiting for the full timeout.
    pub fn recv(&mut self, buf: &mut [u8], cancelled: &AtomicBool) -> SrtRead {
        let deadline = Instant::now() + Duration::from_millis(RECV_TIMEOUT_MS as u64);
        loop {
            if cancelled.load(Ordering::Acquire) {
                return SrtRead::Cancelled;
            }
            if Instant::now() >= deadline {
                return SrtRead::TimedOut;
            }

            let mut readfd: SRTSOCKET = SRT_INVALID_SOCK;
            let mut readnum: c_int = 1;
            // SAFETY: all output pointers point to live locals; the timeout is
            // a bounded slice; the syscall/group arrays are NULL.
            let rc = unsafe {
                srt_epoll_wait(
                    self.epoll,
                    &mut readfd,
                    &mut readnum,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    EPOLL_WAIT_SLICE_MS,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )
            };
            if rc < 0 {
                // SAFETY: reads the process-global SRT error.
                let err = unsafe { srt_getlasterror(core::ptr::null_mut()) };
                match err {
                    SRT_ETIMEOUT | SRT_EASYNCRCV | SRT_ECONNLOST | SRT_ESCLOSED => {
                        if err == SRT_ECONNLOST || err == SRT_ESCLOSED {
                            return SrtRead::Closed;
                        }
                        continue;
                    }
                    _ => return SrtRead::Closed,
                }
            }
            if readnum <= 0 {
                continue;
            }

            // SAFETY: `buf` is writable for its whole length; NULL mctrl uses
            // the default receive attributes.
            let received = unsafe {
                srt_recvmsg2(
                    self.socket,
                    buf.as_mut_ptr().cast(),
                    buf.len().min(i32::MAX as usize) as c_int,
                    core::ptr::null_mut(),
                )
            };
            if received >= 0 {
                return SrtRead::Bytes(received as usize);
            }
            // SAFETY: reads the process-global SRT error.
            let err = unsafe { srt_getlasterror(core::ptr::null_mut()) };
            match err {
                SRT_ETIMEOUT | SRT_EASYNCRCV => return SrtRead::TimedOut,
                _ => return SrtRead::Closed,
            }
        }
    }
}

impl Drop for SrtSession {
    fn drop(&mut self) {
        // SAFETY: this session owns both handles; drop runs once.
        unsafe {
            srt_epoll_release(self.epoll);
            srt_close(self.socket);
        }
    }
}

/// Result of one listener poll.
pub enum SrtAccept {
    /// A publisher passed the stream-ID gate.
    Publisher(SrtSession),
    /// No connection became ready during the poll slice.
    Pending,
    /// A connection was accepted but rejected (wrong stream ID).
    Rejected,
}

/// A bound SRT listener.  Binding is the startup fail-fast step (CONTRACT §3).
///
/// The handle is deliberately `!Sync` (via `PhantomData<Cell<()>>`): libsrt
/// requires one owning thread at a time, so sharing `&SrtListener` across
/// threads must fail to compile.
///
/// ```compile_fail
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<strimserver_v2::ffi::srt::session::SrtListener>();
/// ```
pub struct SrtListener {
    socket: SRTSOCKET,
    epoll: c_int,
    /// Same one-owner-thread rule as [`SrtSession`]: structurally `!Sync`.
    _not_sync: PhantomData<Cell<()>>,
}

impl SrtListener {
    /// Start libsrt, create the listener socket, apply the v1 options, bind,
    /// and listen.  Any failure is returned so startup can exit nonzero.
    pub fn bind(config: &ListenerConfig) -> Result<Self, SrtError> {
        // SAFETY: process-global init; calling it more than once is allowed.
        let rc = unsafe { srt_startup() };
        if rc < 0 {
            return Err(SrtError::current("srt_startup"));
        }

        // SAFETY: returns a new socket or SRT_INVALID_SOCK.
        let socket = unsafe { srt_create_socket() };
        if socket == SRT_INVALID_SOCK {
            return Err(SrtError::current("srt_create_socket"));
        }

        if let Err(error) = apply_options(socket, config) {
            // SAFETY: `socket` is owned here.
            unsafe { srt_close(socket) };
            return Err(error);
        }

        let addr = sockaddr_in::from_socket_addr(config.bind_addr());
        // SAFETY: `addr` is a fully initialized sockaddr_in; the length is its
        // real size.
        let rc = unsafe {
            srt_bind(
                socket,
                (&addr as *const sockaddr_in).cast(),
                size_of::<sockaddr_in>() as c_int,
            )
        };
        if rc < 0 {
            let error = SrtError::current("srt_bind");
            // SAFETY: `socket` is owned here.
            unsafe { srt_close(socket) };
            return Err(error);
        }

        // SAFETY: the socket is bound; backlog 2 matches the v1 listener.
        let rc = unsafe { srt_listen(socket, 2) };
        if rc < 0 {
            let error = SrtError::current("srt_listen");
            // SAFETY: `socket` is owned here.
            unsafe { srt_close(socket) };
            return Err(error);
        }

        // SAFETY: no pointers; the epoll id is owned by the listener.
        let epoll = unsafe { srt_epoll_create() };
        if epoll < 0 {
            let error = SrtError::current("srt_epoll_create");
            // SAFETY: `socket` is owned here.
            unsafe { srt_close(socket) };
            return Err(error);
        }
        let events: c_int = SRT_EPOLL_IN;
        // SAFETY: `events` outlives the call and `socket` is live.
        let rc = unsafe { srt_epoll_add_usock(epoll, socket, &events) };
        if rc < 0 {
            let error = SrtError::current("srt_epoll_add_usock");
            // SAFETY: both handles are owned here.
            unsafe {
                srt_epoll_release(epoll);
                srt_close(socket);
            }
            return Err(error);
        }

        Ok(Self {
            socket,
            epoll,
            _not_sync: PhantomData,
        })
    }

    /// Poll up to one slice for a publisher.  A wrong/missing stream ID is
    /// closed and reported as [`SrtAccept::Rejected`], never accepted.
    pub fn accept(&self, cancelled: &AtomicBool) -> Result<SrtAccept, SrtError> {
        if cancelled.load(Ordering::Acquire) {
            return Ok(SrtAccept::Pending);
        }
        let mut readfd: SRTSOCKET = SRT_INVALID_SOCK;
        let mut readnum: c_int = 1;
        // SAFETY: live locals; bounded slice; NULL group/syscall arrays.
        let rc = unsafe {
            srt_epoll_wait(
                self.epoll,
                &mut readfd,
                &mut readnum,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                EPOLL_WAIT_SLICE_MS,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )
        };
        if rc < 0 {
            // SAFETY: reads process-global SRT error state.
            let err = unsafe { srt_getlasterror(core::ptr::null_mut()) };
            return match err {
                SRT_ETIMEOUT | SRT_EASYNCRCV => Ok(SrtAccept::Pending),
                _ => Err(SrtError::current("srt_epoll_wait")),
            };
        }
        if readnum <= 0 {
            return Ok(SrtAccept::Pending);
        }

        // SAFETY: a connection is ready on the live listener socket; NULL
        // address output is allowed.
        let accepted = unsafe {
            srt_accept(
                self.socket,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )
        };
        if accepted == SRT_INVALID_SOCK {
            return Err(SrtError::current("srt_accept"));
        }

        if !stream_id_allowed_for(accepted) {
            // SAFETY: `accepted` is owned here and rejected.
            unsafe { srt_close(accepted) };
            return Ok(SrtAccept::Rejected);
        }

        Ok(SrtAccept::Publisher(SrtSession::new(accepted)?))
    }
}

impl Drop for SrtListener {
    fn drop(&mut self) {
        // SAFETY: the listener owns both handles; drop runs once.
        unsafe {
            srt_epoll_release(self.epoll);
            srt_close(self.socket);
        }
    }
}

fn apply_options(socket: SRTSOCKET, config: &ListenerConfig) -> Result<(), SrtError> {
    for option in live_socket_options(config) {
        let option_name = option.name;
        let rc = match option.value {
            SockOptValue::Int(value) => {
                // SAFETY: `value` is a live i32 outliving the call.
                unsafe {
                    srt_setsockflag(
                        socket,
                        option.option,
                        (&value as *const i32).cast(),
                        size_of::<i32>() as c_int,
                    )
                }
            }
            SockOptValue::Str(value) => {
                // SAFETY: the string bytes outlive the call; SRT copies them.
                unsafe {
                    srt_setsockflag(
                        socket,
                        option.option,
                        value.as_ptr().cast(),
                        value.len() as c_int,
                    )
                }
            }
        };
        if rc < 0 {
            return Err(SrtError::current(option_name));
        }
    }
    Ok(())
}

fn stream_id_allowed_for(socket: SRTSOCKET) -> bool {
    let mut buffer = [0u8; 512];
    let mut size = buffer.len() as c_int;
    // SAFETY: `buffer` is writable and `size` is its length; libsrt writes at
    // most `size` bytes and updates `size`.
    let rc = unsafe {
        srt_getsockflag(
            socket,
            SRTO_STREAMID,
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if rc < 0 {
        return false;
    }
    stream_id_allowed(c_string_bytes(&buffer))
}
