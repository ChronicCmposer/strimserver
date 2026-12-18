use core::ptr::NonNull;
use std::ffi::CString;

use crate::media::av::AvError;

use super::{
    av_buffer_ref, av_buffer_unref, av_hwdevice_ctx_create, strim_hwframes_ctx_create,
    AVBufferRef, AVDictionary, AV_HWDEVICE_TYPE_CUDA,
};

pub struct HwDevice {
    buffer: NonNull<AVBufferRef>,
}

impl HwDevice {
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

    pub(crate) fn as_ptr(&self) -> *mut AVBufferRef {
        self.buffer.as_ptr()
    }

    pub fn record_gpu_event(&self) -> Option<super::gpu::GpuEvent> {
        super::gpu::record_event(self.buffer.as_ptr())
    }

    pub fn record_gpu_event_again(&self, event: &super::gpu::GpuEvent) -> bool {
        super::gpu::record_existing(self.buffer.as_ptr(), event)
    }

    pub fn create_frames(
        &self,
        format: i32,
        sw_format: i32,
        width: i32,
        height: i32,
    ) -> Result<HwFramesContext, AvError> {
        let mut out: *mut AVBufferRef = core::ptr::null_mut();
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

    pub fn try_clone(&self) -> Result<Self, AvError> {
        let buffer = unsafe { av_buffer_ref(self.buffer.as_ptr()) };
        NonNull::new(buffer)
            .map(|buffer| Self { buffer })
            .ok_or(AvError::new(super::AVERROR_ENOMEM, "av_buffer_ref"))
    }
}

impl Drop for HwDevice {
    fn drop(&mut self) {
        let mut buffer = self.buffer.as_ptr();
        unsafe { av_buffer_unref(&mut buffer) };
    }
}

unsafe impl Send for HwDevice {}

pub struct HwFramesContext {
    buffer: NonNull<AVBufferRef>,
}

impl HwFramesContext {
    #[allow(dead_code)]
    pub(crate) fn from_owned(buffer: NonNull<AVBufferRef>) -> Self {
        Self { buffer }
    }

    pub(crate) fn as_ptr(&self) -> *mut AVBufferRef {
        self.buffer.as_ptr()
    }
}

impl Drop for HwFramesContext {
    fn drop(&mut self) {
        let mut buffer = self.buffer.as_ptr();
        unsafe { av_buffer_unref(&mut buffer) };
    }
}

unsafe impl Send for HwFramesContext {}
