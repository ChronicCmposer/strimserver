//! Safe declarations over the CUDA event-timing shim (`ffi/av/gpu_timing.c`).
//!
//! Event handles are opaque `u64` values.  The shim never synchronizes on the
//! media thread: `try_elapsed` queries both events and returns `None` until the
//! GPU has completed them (deferred query).

use core::ffi::c_int;
use core::ffi::c_void;

use crate::ffi::av::AVBufferRef;

unsafe extern "C" {
    fn strim_gpu_available() -> c_int;
    fn strim_gpu_event_create(device_ref: *mut AVBufferRef, out_event: *mut u64) -> c_int;
    fn strim_gpu_event_record(device_ref: *mut AVBufferRef, event: u64) -> c_int;
    fn strim_gpu_event_query(event: u64) -> c_int;
    fn strim_gpu_event_elapsed(start: u64, end: u64, out_ns: *mut u64) -> c_int;
    fn strim_gpu_event_destroy(event: u64);
}

/// Whether libcuda.so.1 and every required symbol are available.
pub fn available() -> bool {
    // SAFETY: no arguments; the shim only reads process state.
    unsafe { strim_gpu_available() == 1 }
}

/// Create and record a start event on `device_ref`'s current stream.
///
/// `device` is the raw `AVBufferRef*` owned by the caller's `HwDevice`; it must
/// stay alive until the event is destroyed.
pub(crate) fn record_event(device: *mut AVBufferRef) -> Option<u64> {
    if device.is_null() {
        return None;
    }
    let mut event = 0u64;
    // SAFETY: `device` is a live CUDA device ref; `event` is a valid out slot.
    let rc = unsafe { strim_gpu_event_create(device, &mut event) };
    if rc != 0 || event == 0 {
        return None;
    }
    // SAFETY: the event was just created and belongs to this caller.
    let rc = unsafe { strim_gpu_event_record(device, event) };
    if rc != 0 {
        // SAFETY: the event is owned here and no longer needed.
        unsafe { strim_gpu_event_destroy(event) };
        return None;
    }
    Some(event)
}

/// Record an existing event again on the device's current stream.
pub(crate) fn record_existing(device: *mut AVBufferRef, event: u64) -> bool {
    if device.is_null() || event == 0 {
        return false;
    }
    // SAFETY: `device` is live and `event` was created by this shim.
    unsafe { strim_gpu_event_record(device, event) == 0 }
}

/// Deferred non-blocking query.  Returns `(enter_ns, exit_ns)` once both events
/// are complete, else `None`.  The two absolute values are GPU timeline
/// nanoseconds (event elapsed), not wall spans.
pub fn try_elapsed(start: u64, end: u64) -> Option<(u64, u64)> {
    if start == 0 || end == 0 {
        return None;
    }
    // SAFETY: both handles were created by the shim; query does not block.
    if unsafe { strim_gpu_event_query(start) } != 0
        || unsafe { strim_gpu_event_query(end) } != 0
    {
        return None;
    }
    let mut ns = 0u64;
    // SAFETY: completed events, valid out slot.
    if unsafe { strim_gpu_event_elapsed(start, end, &mut ns) } != 0 {
        return None;
    }
    Some((0, ns))
}

pub fn destroy(event: u64) {
    if event == 0 {
        return;
    }
    // SAFETY: the handle was created by this shim and is destroyed once.
    unsafe { strim_gpu_event_destroy(event) };
}

/// Destroy any GPU event handles a completed trace still holds.
pub fn destroy_stage_events(trace: &crate::telemetry::FrameTrace) {
    for stage in &trace.stages {
        if stage.gpu_start_event != 0 {
            destroy(stage.gpu_start_event);
        }
        if stage.gpu_end_event != 0 {
            destroy(stage.gpu_end_event);
        }
    }
}

/// Kept so the C ABI type is referenced even on software builds.
#[allow(dead_code)]
pub(crate) type RawBuffer = *mut c_void;
