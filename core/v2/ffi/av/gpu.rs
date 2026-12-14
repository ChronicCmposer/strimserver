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

pub fn available() -> bool {
    unsafe { strim_gpu_available() == 1 }
}

pub(crate) fn record_event(device: *mut AVBufferRef) -> Option<u64> {
    if device.is_null() {
        return None;
    }
    let mut event = 0u64;
    let rc = unsafe { strim_gpu_event_create(device, &mut event) };
    if rc != 0 || event == 0 {
        return None;
    }
    let rc = unsafe { strim_gpu_event_record(device, event) };
    if rc != 0 {
        unsafe { strim_gpu_event_destroy(event) };
        return None;
    }
    Some(event)
}

pub(crate) fn record_existing(device: *mut AVBufferRef, event: u64) -> bool {
    if device.is_null() || event == 0 {
        return false;
    }
    unsafe { strim_gpu_event_record(device, event) == 0 }
}

pub fn try_elapsed(start: u64, end: u64) -> Option<(u64, u64)> {
    if start == 0 || end == 0 {
        return None;
    }
    if unsafe { strim_gpu_event_query(start) } != 0
        || unsafe { strim_gpu_event_query(end) } != 0
    {
        return None;
    }
    let mut ns = 0u64;
    if unsafe { strim_gpu_event_elapsed(start, end, &mut ns) } != 0 {
        return None;
    }
    Some((0, ns))
}

pub fn destroy(event: u64) {
    if event == 0 {
        return;
    }
    unsafe { strim_gpu_event_destroy(event) };
}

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

#[allow(dead_code)]
pub(crate) type RawBuffer = *mut c_void;
