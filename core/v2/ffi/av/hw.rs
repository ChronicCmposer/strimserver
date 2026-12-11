//! Safe ownership of an `AVBufferRef` hardware device context.
//!
//! [`HwDevice`] is the only handle task code sees for a CUDA (or other)
//! device.  It owns exactly one buffer reference and releases it on drop.
//! Codec and filter wrappers borrow the reference; the shim setters add
//! their own reference (CONTRACT §2, design §11.3).

use core::ptr::NonNull;
use std::ffi::CString;

use crate::media::av::AvError;

use super::{
    av_buffer_ref, av_buffer_unref, av_hwdevice_ctx_create, strim_hwframes_ctx_create,
    AVBufferRef, AVDictionary, AV_HWDEVICE_TYPE_CUDA,
};

/// An owned libav hardware-device context (`AVBufferRef`).
pub struct HwDevice {
    buffer: NonNull<AVBufferRef>,
}

impl HwDevice {
    /// Create a CUDA device context.
    ///
    /// `device` selects the card by its decimal index or CUDA name; `None`
    /// lets libav pick the default device.
    pub fn cuda(device: Option<&str>) -> Result<Self, AvError> {
        let device = match device {
            Some(value) => Some(CString::new(value).map_err(|_| {
                AvError::new(super::AVERROR_EINVAL, "av_hwdevice_ctx_create")
            })?),
            None => None,
        };
        let device_ptr = device
            .as_ref()
            .map_or(core::ptr::null(), |value| value.as_ptr());

        let mut buffer: *mut AVBufferRef = core::ptr::null_mut();
        let opts: *mut AVDictionary = core::ptr::null_mut();
        // SAFETY: `buffer` is a writable out-pointer, `device_ptr` is either
        // NULL or a NUL-terminated string that outlives the call, and `opts`
        // is NULL.  On success libav returns an owned buffer reference.
        let rc = unsafe {
            av_hwdevice_ctx_create(
                &mut buffer,
                AV_HWDEVICE_TYPE_CUDA,
                device_ptr,
                opts,
                0,
            )
        };
        if rc < 0 {
            return Err(AvError::new(rc, "av_hwdevice_ctx_create"));
        }
        NonNull::new(buffer)
            .map(|buffer| Self { buffer })
            .ok_or(AvError::new(super::AVERROR_ENOMEM, "av_hwdevice_ctx_create"))
    }

    /// Borrow the device reference for a shim setter.  The pointer is valid
    /// only while `self` is alive.
    pub(crate) fn as_ptr(&self) -> *mut AVBufferRef {
        self.buffer.as_ptr()
    }

    /// Create and record a start event on the device's current CUDA stream.
    pub fn record_gpu_event(&self) -> Option<u64> {
        super::gpu::record_event(self.buffer.as_ptr())
    }

    /// Record an existing event again on the current stream.
    pub fn record_gpu_event_again(&self, event: u64) -> bool {
        super::gpu::record_existing(self.buffer.as_ptr(), event)
    }

    /// Create an initialised CUDA `AVHWFramesContext` on this device.
    ///
    /// `format` is the hardware format (CUDA) and `sw_format` the software
    /// layout the decoded frames use (e.g. P010LE for 10-bit HEVC).
    pub fn create_frames(
        &self,
        format: i32,
        sw_format: i32,
        width: i32,
        height: i32,
    ) -> Result<HwFramesContext, AvError> {
        let mut out: *mut AVBufferRef = core::ptr::null_mut();
        // SAFETY: `out` is a writable out-pointer; the device reference is
        // live and libav returns a new owned frames reference.
        let rc = unsafe {
            strim_hwframes_ctx_create(
                self.buffer.as_ptr(),
                format,
                sw_format,
                width,
                height,
                &mut out,
            )
        };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_hwframes_ctx_create"));
        }
        NonNull::new(out)
            .map(|buffer| HwFramesContext { buffer })
            .ok_or(AvError::new(super::AVERROR_ENOMEM, "strim_hwframes_ctx_create"))
    }

    /// Add a new reference to the same device context.
    ///
    /// Clones share one CUDA context (one `AVHWDeviceContext`), which is what
    /// the decoder, filter, and encoder must do: separate
    /// `av_hwdevice_ctx_create` calls would isolate allocations.
    pub fn try_clone(&self) -> Result<Self, AvError> {
        // SAFETY: `self.buffer` is live; `av_buffer_ref` returns a new owned
        // reference or NULL.
        let buffer = unsafe { av_buffer_ref(self.buffer.as_ptr()) };
        NonNull::new(buffer)
            .map(|buffer| Self { buffer })
            .ok_or(AvError::new(super::AVERROR_ENOMEM, "av_buffer_ref"))
    }
}

impl Drop for HwDevice {
    fn drop(&mut self) {
        let mut buffer = self.buffer.as_ptr();
        // SAFETY: we own the only reference to this allocation.  The local
        // pointer is NULLed by `av_buffer_unref`.
        unsafe { av_buffer_unref(&mut buffer) };
    }
}

// SAFETY: the reference is uniquely owned and may move between threads.
unsafe impl Send for HwDevice {}

/// An owned, initialised `AVHWFramesContext` created from a [`HwDevice`].
pub struct HwFramesContext {
    buffer: NonNull<AVBufferRef>,
}

impl HwFramesContext {
    /// Take ownership of a raw frames reference (FFI-internal/test use).
    #[allow(dead_code)]
    pub(crate) fn from_owned(buffer: NonNull<AVBufferRef>) -> Self {
        Self { buffer }
    }

    /// Borrow the reference for a shim setter (valid while `self` is alive).
    pub(crate) fn as_ptr(&self) -> *mut AVBufferRef {
        self.buffer.as_ptr()
    }
}

impl Drop for HwFramesContext {
    fn drop(&mut self) {
        let mut buffer = self.buffer.as_ptr();
        // SAFETY: we own the only reference to this allocation.
        unsafe { av_buffer_unref(&mut buffer) };
    }
}

// SAFETY: the reference is uniquely owned and may move between threads.
unsafe impl Send for HwFramesContext {}
