//! `libavcodec` extern surface and the `AVCodecContext` field shims.
//!
//! `AVCodecContext` and `AVCodec` stay opaque in Rust; every mutable field the
//! pipeline relies on is read or written through `av_shim.c`.

use core::ffi::{c_char, c_int};

use super::abi::{
    AVBufferRef, AVCodec, AVCodecContext, AVCodecParameters, AVDictionary, AVFrame, AVPacket,
    AVRational,
};

pub const AV_CODEC_ID_H264: c_int = 27;
pub const AV_CODEC_ID_HEVC: c_int = 173;
pub const AV_CODEC_ID_AAC: c_int = 86_018;

pub const AV_CODEC_FLAG_OUTPUT_CORRUPT: c_int = 1 << 3;
pub const AV_CODEC_FLAG_LOW_DELAY: c_int = 1 << 19;
pub const AV_CODEC_FLAG_GLOBAL_HEADER: c_int = 1 << 22;
pub const AV_CODEC_FLAG2_SHOW_ALL: c_int = 1 << 22;

/// The encoder can be flushed with a `send_frame(NULL)` + drain cycle.
pub const AV_CODEC_CAP_ENCODER_FLUSH: c_int = 1 << 21;

pub const AV_EF_IGNORE_ERR: c_int = 1 << 15;

pub const AV_PROFILE_UNKNOWN: c_int = -99;
pub const AV_PROFILE_H264_HIGH: c_int = 100;

unsafe extern "C" {
    pub fn avcodec_find_decoder_by_name(name: *const c_char) -> *const AVCodec;
    pub fn avcodec_find_encoder_by_name(name: *const c_char) -> *const AVCodec;

    pub fn avcodec_alloc_context3(codec: *const AVCodec) -> *mut AVCodecContext;
    pub fn avcodec_free_context(avctx: *mut *mut AVCodecContext);
    pub fn avcodec_open2(
        avctx: *mut AVCodecContext,
        codec: *const AVCodec,
        options: *mut *mut AVDictionary,
    ) -> c_int;
    pub fn avcodec_close(avctx: *mut AVCodecContext) -> c_int;

    pub fn avcodec_parameters_to_context(
        codec: *mut AVCodecContext,
        par: *const AVCodecParameters,
    ) -> c_int;
    pub fn avcodec_parameters_from_context(
        par: *mut AVCodecParameters,
        codec: *const AVCodecContext,
    ) -> c_int;

    pub fn avcodec_send_packet(avctx: *mut AVCodecContext, avpkt: *const AVPacket) -> c_int;
    pub fn avcodec_receive_frame(avctx: *mut AVCodecContext, frame: *mut AVFrame) -> c_int;
    pub fn avcodec_send_frame(avctx: *mut AVCodecContext, frame: *const AVFrame) -> c_int;
    pub fn avcodec_receive_packet(avctx: *mut AVCodecContext, avpkt: *mut AVPacket) -> c_int;
    pub fn avcodec_flush_buffers(avctx: *mut AVCodecContext);

    pub fn av_packet_alloc() -> *mut AVPacket;
    pub fn av_new_packet(pkt: *mut AVPacket, size: c_int) -> c_int;
    pub fn av_packet_free(pkt: *mut *mut AVPacket);
    pub fn av_packet_unref(pkt: *mut AVPacket);
    pub fn av_packet_ref(dst: *mut AVPacket, src: *const AVPacket) -> c_int;
    pub fn av_packet_rescale_ts(pkt: *mut AVPacket, tb_src: AVRational, tb_dst: AVRational);

    pub fn avcodec_get_name(id: c_int) -> *const c_char;

    pub fn avcodec_parameters_alloc() -> *mut AVCodecParameters;
    pub fn avcodec_parameters_free(par: *mut *mut AVCodecParameters);

    // Layout-confined AVCodecContext access.  Buffer setters take a borrowed
    // reference and add their own; NULL clears.
    pub fn strim_avctx_set_hw_frames_ctx(
        ctx: *mut AVCodecContext,
        ref_: *mut AVBufferRef,
    ) -> c_int;
    pub fn strim_avctx_get_hw_frames_ctx(ctx: *mut AVCodecContext) -> *mut AVBufferRef;
    pub fn strim_avctx_set_hw_device_ctx(
        ctx: *mut AVCodecContext,
        ref_: *mut AVBufferRef,
    ) -> c_int;
    pub fn strim_avctx_attach_hw_frames(
        ctx: *mut AVCodecContext,
        device_ref: *mut AVBufferRef,
        format: c_int,
        sw_format: c_int,
        width: c_int,
        height: c_int,
    ) -> c_int;
    pub fn strim_avctx_set_global_header(ctx: *mut AVCodecContext) -> c_int;
    pub fn strim_avctx_get_flags(ctx: *mut AVCodecContext) -> c_int;
    pub fn strim_avctx_has_b_frames(ctx: *mut AVCodecContext) -> c_int;
    pub fn strim_avctx_codec_reorder_capable(ctx: *mut AVCodecContext) -> c_int;
    pub fn strim_avctx_codec_caps(ctx: *mut AVCodecContext) -> c_int;
    pub fn strim_avcodec_opt_get_int(
        ctx: *mut AVCodecContext,
        name: *const c_char,
        out: *mut i64,
    ) -> c_int;
    pub fn strim_avctx_set_thread_count(ctx: *mut AVCodecContext, n: c_int) -> c_int;
    pub fn strim_avctx_get_thread_count(ctx: *mut AVCodecContext) -> c_int;
    pub fn strim_avctx_priv_data(ctx: *mut AVCodecContext) -> *mut core::ffi::c_void;
    pub fn strim_avctx_set_time_base(ctx: *mut AVCodecContext, tb: AVRational) -> c_int;
    pub fn strim_avctx_set_pkt_timebase(ctx: *mut AVCodecContext, tb: AVRational) -> c_int;
    pub fn strim_avctx_set_framerate(ctx: *mut AVCodecContext, fr: AVRational) -> c_int;
    pub fn strim_avctx_set_pix_fmt(ctx: *mut AVCodecContext, fmt: c_int) -> c_int;

    pub fn strim_avctx_set_width(ctx: *mut AVCodecContext, width: c_int) -> c_int;
    pub fn strim_avctx_set_height(ctx: *mut AVCodecContext, height: c_int) -> c_int;
    pub fn strim_avctx_set_bit_rate(ctx: *mut AVCodecContext, bit_rate: i64) -> c_int;
    pub fn strim_avctx_set_rc_max_rate(ctx: *mut AVCodecContext, rate: i64) -> c_int;
    pub fn strim_avctx_set_rc_min_rate(ctx: *mut AVCodecContext, rate: i64) -> c_int;
    pub fn strim_avctx_set_rc_buffer_size(ctx: *mut AVCodecContext, size: c_int) -> c_int;
    pub fn strim_avctx_set_gop_size(ctx: *mut AVCodecContext, gop: c_int) -> c_int;
    pub fn strim_avctx_set_max_b_frames(ctx: *mut AVCodecContext, frames: c_int) -> c_int;
    pub fn strim_avctx_set_profile(ctx: *mut AVCodecContext, profile: c_int) -> c_int;
    pub fn strim_avctx_set_flags(ctx: *mut AVCodecContext, flags: c_int) -> c_int;
    pub fn strim_avctx_set_flags2(ctx: *mut AVCodecContext, flags: c_int) -> c_int;
    pub fn strim_avctx_set_err_recognition(ctx: *mut AVCodecContext, flags: c_int) -> c_int;
    pub fn strim_avctx_get_flags2(ctx: *mut AVCodecContext) -> c_int;
    pub fn strim_avctx_get_err_recognition(ctx: *mut AVCodecContext) -> c_int;
    pub fn strim_avctx_set_sample_rate(ctx: *mut AVCodecContext, rate: c_int) -> c_int;
    pub fn strim_avctx_set_sample_fmt(ctx: *mut AVCodecContext, fmt: c_int) -> c_int;
    pub fn strim_avctx_set_frame_size(ctx: *mut AVCodecContext, size: c_int) -> c_int;
    pub fn strim_avctx_set_channel_layout(
        ctx: *mut AVCodecContext,
        mask: u64,
        nb_channels: c_int,
    ) -> c_int;
}

/// `AV_CODEC_ID_AC3` (audio codec id used by the codec-gate tests).
pub const AV_CODEC_ID_AC3: c_int = 86_019;
/// `AV_CODEC_ID_MP2` (audio codec id used by the codec-gate tests).
pub const AV_CODEC_ID_MP2: c_int = 86_016;
