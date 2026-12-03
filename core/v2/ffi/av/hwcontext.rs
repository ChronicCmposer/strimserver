//! `libavutil/hwcontext` extern surface and buffer-reference ownership.

use core::ffi::{c_char, c_int};

use super::abi::{AVBufferRef, AVDictionary, AVFrame};

pub const AV_HWDEVICE_TYPE_NONE: c_int = 0;
pub const AV_HWDEVICE_TYPE_VDPAU: c_int = 1;
pub const AV_HWDEVICE_TYPE_CUDA: c_int = 2;
pub const AV_HWDEVICE_TYPE_VAAPI: c_int = 3;
pub const AV_HWDEVICE_TYPE_DXVA2: c_int = 4;
pub const AV_HWDEVICE_TYPE_QSV: c_int = 5;
pub const AV_HWDEVICE_TYPE_VIDEOTOOLBOX: c_int = 6;
pub const AV_HWDEVICE_TYPE_D3D11VA: c_int = 7;
pub const AV_HWDEVICE_TYPE_DRM: c_int = 8;
pub const AV_HWDEVICE_TYPE_OPENCL: c_int = 9;
pub const AV_HWDEVICE_TYPE_MEDIACODEC: c_int = 10;
pub const AV_HWDEVICE_TYPE_VULKAN: c_int = 11;
pub const AV_HWDEVICE_TYPE_D3D12VA: c_int = 12;

unsafe extern "C" {
    pub fn av_hwdevice_ctx_create(
        device_ctx: *mut *mut AVBufferRef,
        type_: c_int,
        device: *const c_char,
        opts: *mut AVDictionary,
        flags: c_int,
    ) -> c_int;
    pub fn av_hwdevice_ctx_alloc(type_: c_int) -> *mut AVBufferRef;
    pub fn av_hwframe_ctx_alloc(device_ctx: *mut AVBufferRef) -> *mut AVBufferRef;
    pub fn av_hwframe_ctx_init(ref_: *mut AVBufferRef) -> c_int;
    pub fn av_hwframe_transfer_data(
        dst: *mut AVFrame,
        src: *const AVFrame,
        flags: c_int,
    ) -> c_int;

    pub fn av_buffer_ref(buf: *const AVBufferRef) -> *mut AVBufferRef;
    pub fn av_buffer_unref(buf: *mut *mut AVBufferRef);

    pub fn strim_hwframes_ctx_create(
        device_ref: *mut AVBufferRef,
        format: c_int,
        sw_format: c_int,
        width: c_int,
        height: c_int,
        out: *mut *mut AVBufferRef,
    ) -> c_int;
}
