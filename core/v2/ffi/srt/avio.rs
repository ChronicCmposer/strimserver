use core::ffi::{c_int, c_void};
use core::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::ffi::av::{
    av_free, av_malloc, avio_alloc_context, avio_context_free, AVIOContext, AVERROR_EINVAL,
    AVERROR_EIO, AVERROR_ENOMEM,
};
use crate::ffi::srt::{SrtRead, SrtRecvTiming, SrtSession, SrtStats};
use crate::media::av::AvError;
use crate::media::source::RawTiming;

const AVIO_BUFFER_BYTES: usize = 64 * 1024;

pub struct SrtAvio {
    session: SrtSession,
    cancelled: Arc<AtomicBool>,
    wait_ns: AtomicU64,
    bytes: AtomicU64,
    enter_ns: AtomicU64,
    exit_ns: AtomicU64,
    recv_timing: SrtRecvTiming,
}

impl SrtAvio {
    pub fn new(session: SrtSession, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            session,
            cancelled,
            wait_ns: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            enter_ns: AtomicU64::new(0),
            exit_ns: AtomicU64::new(0),
            recv_timing: SrtRecvTiming::default(),
        }
    }

    pub fn into_avio(self) -> Result<RawAvio, AvError> {
        let mut opaque = Box::new(self);
        let buffer = unsafe { av_malloc(AVIO_BUFFER_BYTES) } as *mut u8;
        if buffer.is_null() {
            return Err(AvError::new(AVERROR_ENOMEM, "av_malloc"));
        }
        let pb = unsafe {
            avio_alloc_context(
                buffer,
                AVIO_BUFFER_BYTES as c_int,
                0,
                (&mut *opaque) as *mut SrtAvio as *mut c_void,
                Some(srt_read_packet),
                None,
                None,
            )
        };
        let Some(avio) = NonNull::new(pb) else {
            unsafe { av_free(buffer.cast()) };
            return Err(AvError::new(AVERROR_ENOMEM, "avio_alloc_context"));
        };
        Ok(RawAvio { avio, opaque })
    }

    fn reset_timing(&mut self) {
        self.wait_ns.store(0, Ordering::Relaxed);
        self.bytes.store(0, Ordering::Relaxed);
        self.enter_ns.store(0, Ordering::Relaxed);
        self.exit_ns.store(0, Ordering::Relaxed);
        self.recv_timing = SrtRecvTiming::default();
    }

    fn snapshot(&self, read_enter_ns: u64, read_exit_ns: u64) -> RawTiming {
        RawTiming {
            srt_enter_ns: self.enter_ns.load(Ordering::Relaxed),
            srt_exit_ns: self.exit_ns.load(Ordering::Relaxed),
            srt_wait_ns: self.wait_ns.load(Ordering::Relaxed),
            srt_bytes: self.bytes.load(Ordering::Relaxed),
            srt_recv: self.recv_timing,
            read_enter_ns,
            read_exit_ns,
        }
    }

    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        self.cancelled = cancelled;
    }
}

pub struct RawAvio {
    avio: NonNull<AVIOContext>,
    opaque: Box<SrtAvio>,
}

impl RawAvio {
    pub(crate) fn as_ptr(&self) -> *mut AVIOContext {
        self.avio.as_ptr()
    }

    pub(crate) fn reset_timing(&mut self) {
        self.opaque.reset_timing();
    }

    pub(crate) fn snapshot(&self, read_enter_ns: u64, read_exit_ns: u64) -> RawTiming {
        self.opaque.snapshot(read_enter_ns, read_exit_ns)
    }

    pub(crate) fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        self.opaque.set_cancel(cancelled);
    }

    pub(crate) fn stats(&self) -> Option<SrtStats> {
        self.opaque.session.stats()
    }
}

impl Drop for RawAvio {
    fn drop(&mut self) {
        unsafe {
            let pb = self.avio.as_ptr();
            if !(*pb).buffer.is_null() {
                av_free((*pb).buffer.cast());
                (*pb).buffer = core::ptr::null_mut();
            }
            let mut owned = pb;
            avio_context_free(&mut owned);
        }
    }
}

unsafe extern "C" fn srt_read_packet(opaque: *mut c_void, buf: *mut u8, size: c_int) -> c_int {
    if opaque.is_null() || buf.is_null() || size <= 0 {
        return AVERROR_EINVAL;
    }
    let io = unsafe { &mut *(opaque as *mut SrtAvio) };
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, size as usize) };
    let enter = now_ns();
    let read = io.session.recv(slice, &io.cancelled);
    let exit = now_ns();
    io.wait_ns.fetch_add(exit.saturating_sub(enter), Ordering::Relaxed);
    let _ = io.enter_ns.compare_exchange(0, enter, Ordering::Relaxed, Ordering::Relaxed);
    io.exit_ns.store(exit, Ordering::Relaxed);
    match read {
        SrtRead::Bytes(n) => {
            if let Some(recv) = io.session.last_recv_timing() {
                io.recv_timing.merge(recv);
            }
            io.bytes.fetch_add(n.max(0) as u64, Ordering::Relaxed);
            n as c_int
        }
        SrtRead::TimedOut | SrtRead::Closed | SrtRead::Cancelled => AVERROR_EIO,
    }
}

fn now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}
