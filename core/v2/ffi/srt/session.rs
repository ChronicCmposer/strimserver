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
    srt_listen, srt_msgctrl_init, srt_recvmsg2, srt_setsockflag, srt_startup, sockaddr_in,
    SRT_ECONNLOST, SRT_EASYNCRCV, SRT_EPOLL_IN, SRT_ESCLOSED, SRT_ETIMEOUT, SRT_INVALID_SOCK,
    SRTSOCKET, SRTO_STREAMID, SRT_MSGCTRL, SrtRecvTiming,
};

#[derive(Clone, PartialEq, Eq)]
pub struct SrtError {
    pub operation: &'static str,
    pub code: c_int,
    pub message: String,
}

impl SrtError {
    fn current(operation: &'static str) -> Self {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SrtRead {
    Bytes(usize),
    TimedOut,
    Closed,
    Cancelled,
}

pub struct SrtSession {
    socket: SRTSOCKET,
    epoll: c_int,
    last_recv: Option<SrtRecvTiming>,
    _not_sync: PhantomData<Cell<()>>,
}

impl SrtSession {
    fn new(socket: SRTSOCKET) -> Result<Self, SrtError> {
        let epoll = unsafe { srt_epoll_create() };
        if epoll < 0 {
            unsafe { srt_close(socket) };
            return Err(SrtError::current("srt_epoll_create"));
        }
        let events: c_int = SRT_EPOLL_IN;
        let rc = unsafe { srt_epoll_add_usock(epoll, socket, &events) };
        if rc < 0 {
            unsafe {
                srt_epoll_release(epoll);
                srt_close(socket);
            }
            return Err(SrtError::current("srt_epoll_add_usock"));
        }
        Ok(Self {
            socket,
            epoll,
            last_recv: None,
            _not_sync: PhantomData,
        })
    }

    pub fn last_recv_timing(&self) -> Option<SrtRecvTiming> {
        self.last_recv
    }

    pub fn stats(&self) -> Option<super::SrtStats> {
        let mut stats = super::SrtStats::default();
        let rc = unsafe { super::strim_srt_stats(self.socket, &mut stats) };
        (rc == 0).then_some(stats)
    }

    pub fn recv(&mut self, buf: &mut [u8], cancelled: &AtomicBool) -> SrtRead {
        let timeout = Duration::from_millis(RECV_TIMEOUT_MS as u64);
        self.recv_with_timeout(buf, cancelled, timeout)
    }

    pub fn recv_with_timeout(
        &mut self,
        buf: &mut [u8],
        cancelled: &AtomicBool,
        timeout: Duration,
    ) -> SrtRead {
        self.last_recv = None;
        let deadline = Instant::now() + timeout;
        loop {
            if cancelled.load(Ordering::Acquire) {
                return SrtRead::Cancelled;
            }
            if Instant::now() >= deadline {
                return SrtRead::TimedOut;
            }

            let mut readfd: SRTSOCKET = SRT_INVALID_SOCK;
            let mut readnum: c_int = 1;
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

            let mut mctrl = SRT_MSGCTRL::default();
            unsafe { srt_msgctrl_init(&mut mctrl) };
            let recv_start_ns = crate::ffi::av::monotonic_ns();
            let received = unsafe {
                srt_recvmsg2(
                    self.socket,
                    buf.as_mut_ptr().cast(),
                    buf.len().min(i32::MAX as usize) as c_int,
                    &mut mctrl,
                )
            };
            let recv_end_ns = crate::ffi::av::monotonic_ns();
            if received >= 0 {
                self.last_recv = Some(SrtRecvTiming::single(
                    recv_start_ns,
                    recv_end_ns,
                    mctrl.srctime,
                    mctrl.pktseq,
                    mctrl.msgno,
                ));
                return SrtRead::Bytes(received as usize);
            }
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
        unsafe {
            srt_epoll_release(self.epoll);
            srt_close(self.socket);
        }
    }
}

pub enum SrtAccept {
    Publisher(SrtSession),
    Pending,
    Rejected,
}

pub struct SrtListener {
    socket: SRTSOCKET,
    epoll: c_int,
    _not_sync: PhantomData<Cell<()>>,
}

impl SrtListener {
    pub fn bind(config: &ListenerConfig) -> Result<Self, SrtError> {
        let rc = unsafe { srt_startup() };
        if rc < 0 {
            return Err(SrtError::current("srt_startup"));
        }

        let socket = unsafe { srt_create_socket() };
        if socket == SRT_INVALID_SOCK {
            return Err(SrtError::current("srt_create_socket"));
        }

        if let Err(error) = apply_options(socket, config) {
            unsafe { srt_close(socket) };
            return Err(error);
        }

        let addr = sockaddr_in::from_socket_addr(config.bind_addr());
        let rc = unsafe {
            srt_bind(
                socket,
                (&addr as *const sockaddr_in).cast(),
                size_of::<sockaddr_in>() as c_int,
            )
        };
        if rc < 0 {
            let error = SrtError::current("srt_bind");
            unsafe { srt_close(socket) };
            return Err(error);
        }

        let rc = unsafe { srt_listen(socket, 2) };
        if rc < 0 {
            let error = SrtError::current("srt_listen");
            unsafe { srt_close(socket) };
            return Err(error);
        }

        let epoll = unsafe { srt_epoll_create() };
        if epoll < 0 {
            let error = SrtError::current("srt_epoll_create");
            unsafe { srt_close(socket) };
            return Err(error);
        }
        let events: c_int = SRT_EPOLL_IN;
        let rc = unsafe { srt_epoll_add_usock(epoll, socket, &events) };
        if rc < 0 {
            let error = SrtError::current("srt_epoll_add_usock");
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

    pub fn accept(&self, cancelled: &AtomicBool) -> Result<SrtAccept, SrtError> {
        if cancelled.load(Ordering::Acquire) {
            return Ok(SrtAccept::Pending);
        }
        let mut readfd: SRTSOCKET = SRT_INVALID_SOCK;
        let mut readnum: c_int = 1;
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
            let err = unsafe { srt_getlasterror(core::ptr::null_mut()) };
            return match err {
                SRT_ETIMEOUT | SRT_EASYNCRCV => Ok(SrtAccept::Pending),
                _ => Err(SrtError::current("srt_epoll_wait")),
            };
        }
        if readnum <= 0 {
            return Ok(SrtAccept::Pending);
        }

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
            unsafe { srt_close(accepted) };
            return Ok(SrtAccept::Rejected);
        }

        Ok(SrtAccept::Publisher(SrtSession::new(accepted)?))
    }
}

impl Drop for SrtListener {
    fn drop(&mut self) {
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
