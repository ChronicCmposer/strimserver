use core::ffi::c_int;
use core::ffi::c_void;
use std::sync::{Arc, OnceLock};

use crate::ffi::av::AVBufferRef;

unsafe extern "C" {
    fn strim_gpu_available() -> c_int;
    fn strim_gpu_event_create(device_ref: *mut AVBufferRef, out_event: *mut u64) -> c_int;
    fn strim_gpu_event_record(device_ref: *mut AVBufferRef, event: u64) -> c_int;
    fn strim_gpu_event_query(event: u64) -> c_int;
    fn strim_gpu_event_elapsed(start: u64, end: u64, out_ns: *mut u64) -> c_int;
    fn strim_gpu_event_destroy(event: u64);
}

pub fn available() -> bool {
    unsafe { strim_gpu_available() == 1 }
}

/// Result of a non-blocking GPU event query. Production maps the C shim's
/// `0 = complete`, `1 = not ready`, negative = CUDA error onto these variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuQuery {
    Complete,
    NotReady,
    Error(i32),
}

impl GpuQuery {
    fn from_rc(rc: i32) -> Self {
        if rc == 0 {
            Self::Complete
        } else if rc == 1 {
            Self::NotReady
        } else {
            Self::Error(rc)
        }
    }
}

/// Testable seam over the CUDA event shim. The real implementation delegates
/// directly to the non-blocking C shim; tests can substitute a deterministic
/// fake without libcuda. This trait deliberately has no synchronize operation.
pub trait GpuTimingBackend: Send + Sync {
    fn create(&self, device_ref: *mut AVBufferRef) -> Option<u64>;
    fn record(&self, device_ref: *mut AVBufferRef, event: u64) -> bool;
    fn query(&self, event: u64) -> GpuQuery;
    fn elapsed(&self, start: u64, end: u64) -> Result<u64, i32>;
    fn destroy(&self, event: u64);
}

struct CudaGpuTimingBackend;

impl GpuTimingBackend for CudaGpuTimingBackend {
    fn create(&self, device_ref: *mut AVBufferRef) -> Option<u64> {
        let mut event = 0u64;
        let rc = unsafe { strim_gpu_event_create(device_ref, &mut event) };
        (rc == 0 && event != 0).then_some(event)
    }

    fn record(&self, device_ref: *mut AVBufferRef, event: u64) -> bool {
        unsafe { strim_gpu_event_record(device_ref, event) == 0 }
    }

    fn query(&self, event: u64) -> GpuQuery {
        GpuQuery::from_rc(unsafe { strim_gpu_event_query(event) })
    }

    fn elapsed(&self, start: u64, end: u64) -> Result<u64, i32> {
        let mut ns = 0u64;
        let rc = unsafe { strim_gpu_event_elapsed(start, end, &mut ns) };
        if rc == 0 { Ok(ns) } else { Err(rc) }
    }

    fn destroy(&self, event: u64) {
        unsafe { strim_gpu_event_destroy(event) };
    }
}

fn real_backend() -> Arc<dyn GpuTimingBackend> {
    static BACKEND: OnceLock<Arc<dyn GpuTimingBackend>> = OnceLock::new();
    BACKEND
        .get_or_init(|| Arc::new(CudaGpuTimingBackend) as Arc<dyn GpuTimingBackend>)
        .clone()
}

/// Owned GPU timing event. The opaque handle owns a cloned CUDA device
/// context in the C shim; this wrapper destroys it exactly once on drop via
/// its backend. Deliberately non-Copy and non-Clone so it cannot be duplicated
/// into a Copy trace struct.
pub struct GpuEvent {
    backend: Arc<dyn GpuTimingBackend>,
    handle: u64,
}

impl GpuEvent {
    /// Create an event handle owned by `backend`. Does not record it.
    pub fn create(backend: Arc<dyn GpuTimingBackend>, device: *mut AVBufferRef) -> Option<Self> {
        let handle = backend.create(device)?;
        if handle == 0 {
            return None;
        }
        Some(Self { backend, handle })
    }

    /// Record this event on `device`'s current stream.
    pub fn record(&self, device: *mut AVBufferRef) -> bool {
        if self.handle == 0 || device.is_null() {
            return false;
        }
        self.backend.record(device, self.handle)
    }

    /// Non-blocking query of event completion.
    pub fn query(&self) -> GpuQuery {
        if self.handle == 0 {
            return GpuQuery::Error(-1);
        }
        self.backend.query(self.handle)
    }

    /// Non-blocking elapsed nanoseconds between two completed events.
    pub fn elapsed_since(&self, end: &GpuEvent) -> Result<u64, i32> {
        if self.handle == 0 || end.handle == 0 {
            return Err(-1);
        }
        if !Arc::ptr_eq(&self.backend, &end.backend) {
            return Err(-1);
        }
        self.backend.elapsed(self.handle, end.handle)
    }

    #[allow(dead_code)]
    pub(crate) fn handle(&self) -> u64 {
        self.handle
    }
}

impl Drop for GpuEvent {
    fn drop(&mut self) {
        let handle = self.handle;
        self.handle = 0;
        if handle != 0 {
            self.backend.destroy(handle);
        }
    }
}

pub(crate) fn record_event(device: *mut AVBufferRef) -> Option<GpuEvent> {
    if device.is_null() {
        return None;
    }
    let event = GpuEvent::create(real_backend(), device)?;
    // Wrap before recording so a failed record follows the same Drop path.
    if !event.record(device) {
        return None;
    }
    Some(event)
}

pub(crate) fn record_existing(device: *mut AVBufferRef, event: &GpuEvent) -> bool {
    event.record(device)
}

pub fn elapsed(start: &GpuEvent, end: &GpuEvent) -> Option<(u64, u64)> {
    if start.query() != GpuQuery::Complete || end.query() != GpuQuery::Complete {
        return None;
    }
    start.elapsed_since(end).ok().map(|ns| (0, ns))
}

#[allow(dead_code)]
pub(crate) type RawBuffer = *mut c_void;

#[cfg(test)]
#[path = "gpu_test.rs"]
mod tests;
