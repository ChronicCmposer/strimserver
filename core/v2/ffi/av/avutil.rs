//! `libavutil` extern surface used by the v2 media pipeline.
//!
//! Declarations are hand-written against the pinned FFmpeg 8.1 headers; there
//! is no bindgen.  Constants are ABI values from those headers and are checked
//! by `abi_probe.c` where the probe reports them.

use core::ffi::{c_char, c_int, c_void};

use super::abi::{AVChannelLayout, AVDictionary, AVFrame, AVRational};

pub const AV_TIME_BASE: i64 = 1_000_000;
pub const AV_NOPTS_VALUE: i64 = i64::MIN;

pub const AVERROR_EIO: c_int = -5;
pub const AVERROR_EAGAIN: c_int = -11;
pub const AVERROR_ENOMEM: c_int = -12;
pub const AVERROR_EINVAL: c_int = -22;
pub const AVERROR_INVALIDDATA: c_int = -1_094_995_529;
pub const AVERROR_EOF: c_int = -541_478_725;

pub const AV_LOG_QUIET: c_int = -8;
pub const AV_LOG_PANIC: c_int = 0;
pub const AV_LOG_FATAL: c_int = 8;
pub const AV_LOG_ERROR: c_int = 16;
pub const AV_LOG_WARNING: c_int = 24;
pub const AV_LOG_INFO: c_int = 32;
pub const AV_LOG_VERBOSE: c_int = 40;
pub const AV_LOG_DEBUG: c_int = 48;

pub const AVMEDIA_TYPE_UNKNOWN: c_int = -1;
pub const AVMEDIA_TYPE_VIDEO: c_int = 0;
pub const AVMEDIA_TYPE_AUDIO: c_int = 1;

pub const AV_PICTURE_TYPE_NONE: c_int = 0;
pub const AV_PICTURE_TYPE_I: c_int = 1;
pub const AV_PICTURE_TYPE_P: c_int = 2;
pub const AV_PICTURE_TYPE_B: c_int = 3;

pub const AV_FRAME_FLAG_CORRUPT: c_int = 1 << 0;
pub const AV_FRAME_FLAG_KEY: c_int = 1 << 1;

pub const AV_CHANNEL_ORDER_UNSPEC: c_int = 0;
pub const AV_CHANNEL_ORDER_NATIVE: c_int = 1;
pub const AV_CH_LAYOUT_STEREO: u64 = 3;

pub const AV_PIX_FMT_NONE: c_int = -1;
pub const AV_PIX_FMT_YUV420P: c_int = 0;
pub const AV_PIX_FMT_NV12: c_int = 23;
pub const AV_PIX_FMT_YUV420P10LE: c_int = 62;
pub const AV_PIX_FMT_YUV422P10LE: c_int = 64;
pub const AV_PIX_FMT_CUDA: c_int = 117;
pub const AV_PIX_FMT_P010LE: c_int = 158;
pub const AV_PIX_FMT_P210LE: c_int = 198;

// Color space / range (`enum AVColorSpace` / `enum AVColorRange`), used by
// the filter buffer source so it matches decoded frames (D113).
pub const AVCOL_SPC_BT709: c_int = 1;
pub const AVCOL_SPC_UNSPECIFIED: c_int = 2;
pub const AVCOL_RANGE_UNSPECIFIED: c_int = 0;
pub const AVCOL_RANGE_MPEG: c_int = 1;
pub const AVCOL_RANGE_JPEG: c_int = 2;

pub const AV_SAMPLE_FMT_NONE: c_int = -1;
pub const AV_SAMPLE_FMT_U8: c_int = 0;
pub const AV_SAMPLE_FMT_S16: c_int = 1;
pub const AV_SAMPLE_FMT_S32: c_int = 2;
pub const AV_SAMPLE_FMT_FLT: c_int = 3;
pub const AV_SAMPLE_FMT_FLTP: c_int = 8;

pub const AV_ROUND_ZERO: c_int = 0;
pub const AV_ROUND_INF: c_int = 1;
pub const AV_ROUND_DOWN: c_int = 2;
pub const AV_ROUND_UP: c_int = 3;
pub const AV_ROUND_NEAR_INF: c_int = 5;

pub const AV_OPT_SEARCH_CHILDREN: c_int = 1 << 0;


/// `va_list` is passed as an opaque pointer: both supported LP64 targets pass
/// libc's `va_list` as a pointer-sized value to variadic callbacks.  The
/// callback is installed by the logging layer, never constructed in Rust.
pub type AVLogCallback = Option<
    unsafe extern "C" fn(
        avcl: *mut c_void,
        level: c_int,
        fmt: *const c_char,
        vl: *mut c_void,
    ),
>;

#[allow(dead_code)]
pub const fn averror(errno: c_int) -> c_int {
    -errno
}

unsafe extern "C" {
    pub fn av_frame_alloc() -> *mut AVFrame;
    pub fn av_frame_free(frame: *mut *mut AVFrame);
    pub fn av_frame_unref(frame: *mut AVFrame);
    pub fn av_frame_ref(dst: *mut AVFrame, src: *const AVFrame) -> c_int;
    pub fn av_frame_get_buffer(frame: *mut AVFrame, align: c_int) -> c_int;

    pub fn av_dict_set(
        pm: *mut *mut AVDictionary,
        key: *const c_char,
        value: *const c_char,
        flags: c_int,
    ) -> c_int;
    pub fn av_dict_free(m: *mut *mut AVDictionary);

    pub fn av_opt_set(
        obj: *mut c_void,
        name: *const c_char,
        val: *const c_char,
        search_flags: c_int,
    ) -> c_int;
    pub fn av_opt_set_int(
        obj: *mut c_void,
        name: *const c_char,
        val: i64,
        search_flags: c_int,
    ) -> c_int;
    pub fn av_opt_set_dict(obj: *mut c_void, options: *mut *mut AVDictionary) -> c_int;

    pub fn av_log_set_level(level: c_int);
    pub fn av_log_get_level() -> c_int;
    pub fn av_log_set_callback(callback: AVLogCallback);

    pub fn av_strerror(errnum: c_int, errbuf: *mut c_char, errbuf_size: usize) -> c_int;
    pub fn av_get_pix_fmt_name(pix_fmt: c_int) -> *const c_char;
    pub fn av_get_sample_fmt_name(sample_fmt: c_int) -> *const c_char;

    pub fn av_channel_layout_default(ch_layout: *mut AVChannelLayout, nb_channels: c_int);

    pub fn av_rescale_q(a: i64, bq: AVRational, cq: AVRational) -> i64;
    pub fn av_rescale_q_rnd(a: i64, bq: AVRational, cq: AVRational, rnd: c_int) -> i64;

    pub fn av_malloc(size: usize) -> *mut c_void;
    pub fn av_free(ptr: *mut c_void);
}
