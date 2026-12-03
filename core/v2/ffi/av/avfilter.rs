//! `libavfilter` extern surface plus the filter-device shims.
//!
//! GPU binding goes through `av_shim.c`: Rust never reads
//! `AVFilterContext.hw_device_ctx` or `AVFilterGraph` layout.

use core::ffi::{c_char, c_int, c_uint, c_void};

use super::abi::{
    AVBufferRef, AVFilter, AVFilterContext, AVFilterGraph, AVFilterInOut, AVFrame, AVRational,
};

pub const AV_BUFFERSRC_FLAG_KEEP_REF: c_int = 8;
pub const AVFILTER_FLAG_HWDEVICE: c_int = 1 << 4;

unsafe extern "C" {
    pub fn avfilter_graph_alloc() -> *mut AVFilterGraph;
    pub fn avfilter_graph_free(graph: *mut *mut AVFilterGraph);
    pub fn avfilter_get_by_name(name: *const c_char) -> *const AVFilter;

    pub fn avfilter_graph_create_filter(
        filt_ctx: *mut *mut AVFilterContext,
        filt: *const AVFilter,
        name: *const c_char,
        args: *const c_char,
        opaque: *mut c_void,
        graph_ctx: *mut AVFilterGraph,
    ) -> c_int;

    pub fn avfilter_graph_parse2(
        graph: *mut AVFilterGraph,
        filters: *const c_char,
        inputs: *mut *mut AVFilterInOut,
        outputs: *mut *mut AVFilterInOut,
    ) -> c_int;
    pub fn avfilter_graph_parse_ptr(
        graph: *mut AVFilterGraph,
        filters: *const c_char,
        inputs: *mut *mut AVFilterInOut,
        outputs: *mut *mut AVFilterInOut,
        log_ctx: *mut c_void,
    ) -> c_int;
    pub fn avfilter_graph_config(graphctx: *mut AVFilterGraph, log_ctx: *mut c_void) -> c_int;

    pub fn avfilter_link(
        src: *mut AVFilterContext,
        srcpad: c_uint,
        dst: *mut AVFilterContext,
        dstpad: c_uint,
    ) -> c_int;
    pub fn avfilter_inout_free(inout: *mut *mut AVFilterInOut);

    pub fn av_buffersrc_add_frame_flags(
        buffer_src: *mut AVFilterContext,
        frame: *mut AVFrame,
        flags: c_int,
    ) -> c_int;
    pub fn av_buffersink_get_frame(
        ctx: *mut AVFilterContext,
        frame: *mut AVFrame,
    ) -> c_int;
    pub fn av_buffersink_get_frame_flags(
        ctx: *mut AVFilterContext,
        frame: *mut AVFrame,
        flags: c_int,
    ) -> c_int;
    pub fn av_buffersink_get_time_base(ctx: *const AVFilterContext) -> AVRational;
    pub fn av_buffersink_set_frame_size(ctx: *mut AVFilterContext, frame_size: c_uint);
    pub fn av_buffersink_get_hw_frames_ctx(ctx: *const AVFilterContext) -> *mut AVBufferRef;

    // Layout-confined filter device binding.  Buffer setters take a borrowed
    // reference and add their own; NULL clears.
    pub fn strim_filtergraph_set_filter_hw_device(
        graph: *mut AVFilterGraph,
        ref_: *mut AVBufferRef,
    ) -> c_int;
    pub fn strim_filter_set_hw_device_ctx(
        filter: *mut AVFilterContext,
        ref_: *mut AVBufferRef,
    ) -> c_int;
    pub fn strim_buffersink_get_hw_frames_ctx(sink: *mut AVFilterContext) -> *mut AVBufferRef;
    pub fn strim_buffersrc_create_with_params(
        graph: *mut AVFilterGraph,
        name: *const c_char,
        format: c_int,
        time_base: AVRational,
        width: c_int,
        height: c_int,
        color_space: c_int,
        color_range: c_int,
        frames: *mut AVBufferRef,
        out: *mut *mut AVFilterContext,
    ) -> c_int;
    pub fn strim_hwframes_ctx_set_params(
        frames: *mut AVBufferRef,
        format: c_int,
        sw_format: c_int,
        width: c_int,
        height: c_int,
    ) -> c_int;
    pub fn strim_buffersrc_set_hw_frames(
        source: *mut AVFilterContext,
        frames: *mut AVBufferRef,
    ) -> c_int;
    pub fn strim_buffersink_get_w(sink: *mut AVFilterContext) -> c_int;
    pub fn strim_buffersink_get_h(sink: *mut AVFilterContext) -> c_int;
    pub fn strim_channel_layout_describe(
        layout: *const super::abi::AVChannelLayout,
        buf: *mut c_char,
        bufsize: usize,
    ) -> c_int;

    pub fn strim_filterinout_filter(io: *mut AVFilterInOut) -> *mut AVFilterContext;
    pub fn strim_filterinout_pad_idx(io: *mut AVFilterInOut) -> c_int;
    pub fn strim_filterinout_next(io: *mut AVFilterInOut) -> *mut AVFilterInOut;
}
