//! Hand-written `repr(C)` mirrors of the small public libav structs whose
//! fields the Rust side reads directly.
//!
//! Everything else is opaque.  The mirrors are compiled against the pinned
//! FFmpeg 8.1 public headers (commit 1a748fe); `abi_probe.c` prints the same
//! sizes and offsets, and the const assertions below fail the build if the
//! pinned headers and these mirrors ever drift apart.
//!
//! Field order and types are copied from the real headers, not from the
//! abbreviated field lists in the design.  FFmpeg's public structs may grow
//! only by appending fields, so mirroring the prefix through the last field we
//! use is ABI-stable.

use core::ffi::{c_char, c_int, c_uint, c_ulong, c_void};

pub const AV_NUM_DATA_POINTERS: usize = 8;

/// Opaque libav types: Rust may only hold pointers to these.
macro_rules! opaque {
    ($($name:ident),* $(,)?) => {
        $(
            #[repr(C)]
            pub struct $name {
                _private: [u8; 0],
            }
        )*
    };
}

opaque!(
    AVClass,
    AVBuffer,
    AVBufferRef,
    AVDictionary,
    AVPacketSideData,
    AVFrameSideData,
    AVStreamGroup,
    AVChapter,
    AVProgram,
    AVInputFormat,
    AVOutputFormat,
    AVCodec,
    AVCodecContext,
    AVFilter,
    AVFilterContext,
    AVFilterGraph,
    AVFilterInOut,
    AVChannelCustom,
    AVHWFramesContext,
);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AVRational {
    pub num: c_int,
    pub den: c_int,
}

#[repr(C)]
pub union AVChannelLayoutUnion {
    pub mask: u64,
    pub map: *mut AVChannelCustom,
}

#[repr(C)]
pub struct AVChannelLayout {
    pub order: c_int,
    pub nb_channels: c_int,
    pub u: AVChannelLayoutUnion,
    pub opaque: *mut c_void,
}

pub type AVIOInterruptCb =
    Option<unsafe extern "C" fn(opaque: *mut c_void) -> c_int>;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AVIOInterruptCB {
    pub callback: AVIOInterruptCb,
    pub opaque: *mut c_void,
}

pub type AVFormatControlMessage = Option<
    unsafe extern "C" fn(
        s: *mut AVFormatContext,
        kind: c_int,
        data: *mut c_void,
        data_size: usize,
    ) -> c_int,
>;

pub type AVIOpenCallback = Option<
    unsafe extern "C" fn(
        s: *mut AVFormatContext,
        pb: *mut *mut AVIOContext,
        url: *const c_char,
        flags: c_int,
        options: *mut *mut AVDictionary,
    ) -> c_int,
>;

pub type AVIOCloseCallback =
    Option<unsafe extern "C" fn(s: *mut AVFormatContext, pb: *mut AVIOContext) -> c_int>;

pub type AVIOReadPacket =
    Option<unsafe extern "C" fn(opaque: *mut c_void, buf: *mut u8, buf_size: c_int) -> c_int>;
pub type AVIOWritePacket = Option<
    unsafe extern "C" fn(opaque: *mut c_void, buf: *const u8, buf_size: c_int) -> c_int,
>;
pub type AVIOSeek =
    Option<unsafe extern "C" fn(opaque: *mut c_void, offset: i64, whence: c_int) -> i64>;
pub type AVIOUpdateChecksum = Option<
    unsafe extern "C" fn(checksum: c_ulong, buf: *const u8, size: c_uint) -> c_ulong,
>;
pub type AVIOReadPause = Option<unsafe extern "C" fn(opaque: *mut c_void, pause: c_int) -> c_int>;
pub type AVIOReadSeek = Option<
    unsafe extern "C" fn(
        opaque: *mut c_void,
        stream_index: c_int,
        timestamp: i64,
        flags: c_int,
    ) -> i64,
>;
pub type AVIOWriteDataType = Option<
    unsafe extern "C" fn(
        opaque: *mut c_void,
        buf: *const u8,
        buf_size: c_int,
        kind: c_int,
        time: i64,
    ) -> c_int,
>;

#[repr(C)]
pub struct AVFrame {
    pub data: [*mut u8; AV_NUM_DATA_POINTERS],
    pub linesize: [c_int; AV_NUM_DATA_POINTERS],
    pub extended_data: *mut *mut u8,
    pub width: c_int,
    pub height: c_int,
    pub nb_samples: c_int,
    pub format: c_int,
    pub pict_type: c_int,
    pub sample_aspect_ratio: AVRational,
    pub pts: i64,
    pub pkt_dts: i64,
    pub time_base: AVRational,
    pub quality: c_int,
    pub opaque: *mut c_void,
    pub repeat_pict: c_int,
    pub sample_rate: c_int,
    pub buf: [*mut AVBufferRef; AV_NUM_DATA_POINTERS],
    pub extended_buf: *mut *mut AVBufferRef,
    pub nb_extended_buf: c_int,
    pub side_data: *mut *mut AVFrameSideData,
    pub nb_side_data: c_int,
    pub flags: c_int,
    pub color_range: c_int,
    pub color_primaries: c_int,
    pub color_trc: c_int,
    pub colorspace: c_int,
    pub chroma_location: c_int,
    pub best_effort_timestamp: i64,
    pub metadata: *mut AVDictionary,
    pub decode_error_flags: c_int,
    pub hw_frames_ctx: *mut AVBufferRef,
    pub opaque_ref: *mut AVBufferRef,
    pub crop_top: usize,
    pub crop_bottom: usize,
    pub crop_left: usize,
    pub crop_right: usize,
    pub private_ref: *mut c_void,
    pub ch_layout: AVChannelLayout,
    pub duration: i64,
    pub alpha_mode: c_int,
}

#[repr(C)]
pub struct AVPacket {
    pub buf: *mut AVBufferRef,
    pub pts: i64,
    pub dts: i64,
    pub data: *mut u8,
    pub size: c_int,
    pub stream_index: c_int,
    pub flags: c_int,
    pub side_data: *mut AVPacketSideData,
    pub side_data_elems: c_int,
    pub duration: i64,
    pub pos: i64,
    pub opaque: *mut c_void,
    pub opaque_ref: *mut AVBufferRef,
    pub time_base: AVRational,
}

#[repr(C)]
pub struct AVCodecParameters {
    pub codec_type: c_int,
    pub codec_id: c_int,
    pub codec_tag: u32,
    pub extradata: *mut u8,
    pub extradata_size: c_int,
    pub coded_side_data: *mut AVPacketSideData,
    pub nb_coded_side_data: c_int,
    pub format: c_int,
    pub bit_rate: i64,
    pub bits_per_coded_sample: c_int,
    pub bits_per_raw_sample: c_int,
    pub profile: c_int,
    pub level: c_int,
    pub width: c_int,
    pub height: c_int,
    pub sample_aspect_ratio: AVRational,
    pub framerate: AVRational,
    pub field_order: c_int,
    pub color_range: c_int,
    pub color_primaries: c_int,
    pub color_trc: c_int,
    pub color_space: c_int,
    pub chroma_location: c_int,
    pub video_delay: c_int,
    pub ch_layout: AVChannelLayout,
    pub sample_rate: c_int,
    pub block_align: c_int,
    pub frame_size: c_int,
    pub initial_padding: c_int,
    pub trailing_padding: c_int,
    pub seek_preroll: c_int,
    pub alpha_mode: c_int,
}

#[repr(C)]
pub struct AVStream {
    pub av_class: *const AVClass,
    pub index: c_int,
    pub id: c_int,
    pub codecpar: *mut AVCodecParameters,
    pub priv_data: *mut c_void,
    pub time_base: AVRational,
    pub start_time: i64,
    pub duration: i64,
    pub nb_frames: i64,
    pub disposition: c_int,
    pub discard: c_int,
    pub sample_aspect_ratio: AVRational,
    pub metadata: *mut AVDictionary,
    pub avg_frame_rate: AVRational,
    pub attached_pic: AVPacket,
    pub event_flags: c_int,
    pub r_frame_rate: AVRational,
    pub pts_wrap_bits: c_int,
}

#[repr(C)]
pub struct AVFormatContext {
    pub av_class: *const AVClass,
    pub iformat: *const AVInputFormat,
    pub oformat: *const AVOutputFormat,
    pub priv_data: *mut c_void,
    pub pb: *mut AVIOContext,
    pub ctx_flags: c_int,
    pub nb_streams: c_uint,
    pub streams: *mut *mut AVStream,
    pub nb_stream_groups: c_uint,
    pub stream_groups: *mut *mut AVStreamGroup,
    pub nb_chapters: c_uint,
    pub chapters: *mut *mut AVChapter,
    pub url: *mut c_char,
    pub start_time: i64,
    pub duration: i64,
    pub bit_rate: i64,
    pub packet_size: c_uint,
    pub max_delay: c_int,
    pub flags: c_int,
    pub probesize: i64,
    pub max_analyze_duration: i64,
    pub key: *const u8,
    pub keylen: c_int,
    pub nb_programs: c_uint,
    pub programs: *mut *mut AVProgram,
    pub video_codec_id: c_int,
    pub audio_codec_id: c_int,
    pub subtitle_codec_id: c_int,
    pub data_codec_id: c_int,
    pub metadata: *mut AVDictionary,
    pub start_time_realtime: i64,
    pub fps_probe_size: c_int,
    pub error_recognition: c_int,
    pub interrupt_callback: AVIOInterruptCB,
    pub debug: c_int,
    pub max_streams: c_int,
    pub max_index_size: c_uint,
    pub max_picture_buffer: c_uint,
    pub max_interleave_delta: i64,
    pub max_ts_probe: c_int,
    pub max_chunk_duration: c_int,
    pub max_chunk_size: c_int,
    pub max_probe_packets: c_int,
    pub strict_std_compliance: c_int,
    pub event_flags: c_int,
    pub avoid_negative_ts: c_int,
    pub audio_preload: c_int,
    pub use_wallclock_as_timestamps: c_int,
    pub skip_estimate_duration_from_pts: c_int,
    pub avio_flags: c_int,
    pub duration_estimation_method: c_int,
    pub skip_initial_bytes: i64,
    pub correct_ts_overflow: c_uint,
    pub seek2any: c_int,
    pub flush_packets: c_int,
    pub probe_score: c_int,
    pub format_probesize: c_int,
    pub codec_whitelist: *mut c_char,
    pub format_whitelist: *mut c_char,
    pub protocol_whitelist: *mut c_char,
    pub protocol_blacklist: *mut c_char,
    pub io_repositioned: c_int,
    pub video_codec: *const AVCodec,
    pub audio_codec: *const AVCodec,
    pub subtitle_codec: *const AVCodec,
    pub data_codec: *const AVCodec,
    pub metadata_header_padding: c_int,
    pub opaque: *mut c_void,
    pub control_message_cb: AVFormatControlMessage,
    pub output_ts_offset: i64,
    pub dump_separator: *mut u8,
    pub io_open: AVIOpenCallback,
    pub io_close2: AVIOCloseCallback,
    pub duration_probesize: i64,
    pub name: *mut c_char,
}

#[repr(C)]
pub struct AVIOContext {
    pub av_class: *const AVClass,
    pub buffer: *mut u8,
    pub buffer_size: c_int,
    pub buf_ptr: *mut u8,
    pub buf_end: *mut u8,
    pub opaque: *mut c_void,
    pub read_packet: AVIOReadPacket,
    pub write_packet: AVIOWritePacket,
    pub seek: AVIOSeek,
    pub pos: i64,
    pub eof_reached: c_int,
    pub error: c_int,
    pub write_flag: c_int,
    pub max_packet_size: c_int,
    pub min_packet_size: c_int,
    pub checksum: c_ulong,
    pub checksum_ptr: *mut u8,
    pub update_checksum: AVIOUpdateChecksum,
    pub read_pause: AVIOReadPause,
    pub read_seek: AVIOReadSeek,
    pub seekable: c_int,
    pub direct: c_int,
    pub protocol_whitelist: *const c_char,
    pub protocol_blacklist: *const c_char,
    pub write_data_type: AVIOWriteDataType,
    pub ignore_boundary_point: c_int,
    pub buf_ptr_max: *mut u8,
    pub bytes_read: i64,
    pub bytes_written: i64,
}

// Expected values are the 64-bit (LP64) layout of the pinned FFmpeg 8.1
// headers; abi_probe.c prints the same numbers.  Both build targets are
// 64-bit, so there is one set.
#[cfg(target_pointer_width = "64")]
mod layout_assertions {
    use super::*;
    use core::mem::{offset_of, size_of};

    const _: () = {
        assert!(size_of::<AVRational>() == 8);
        assert!(size_of::<AVIOInterruptCB>() == 16);
        assert!(size_of::<AVChannelLayout>() == 24);
    };

    const _: () = {
        assert!(size_of::<AVFrame>() == 424);
        assert!(offset_of!(AVFrame, data) == 0);
        assert!(offset_of!(AVFrame, linesize) == 64);
        assert!(offset_of!(AVFrame, extended_data) == 96);
        assert!(offset_of!(AVFrame, width) == 104);
        assert!(offset_of!(AVFrame, height) == 108);
        assert!(offset_of!(AVFrame, nb_samples) == 112);
        assert!(offset_of!(AVFrame, format) == 116);
        assert!(offset_of!(AVFrame, pict_type) == 120);
        assert!(offset_of!(AVFrame, sample_aspect_ratio) == 124);
        assert!(offset_of!(AVFrame, pts) == 136);
        assert!(offset_of!(AVFrame, pkt_dts) == 144);
        assert!(offset_of!(AVFrame, time_base) == 152);
        assert!(offset_of!(AVFrame, quality) == 160);
        assert!(offset_of!(AVFrame, opaque) == 168);
        assert!(offset_of!(AVFrame, repeat_pict) == 176);
        assert!(offset_of!(AVFrame, sample_rate) == 180);
        assert!(offset_of!(AVFrame, buf) == 184);
        assert!(offset_of!(AVFrame, extended_buf) == 248);
        assert!(offset_of!(AVFrame, nb_extended_buf) == 256);
        assert!(offset_of!(AVFrame, side_data) == 264);
        assert!(offset_of!(AVFrame, nb_side_data) == 272);
        assert!(offset_of!(AVFrame, flags) == 276);
        assert!(offset_of!(AVFrame, best_effort_timestamp) == 304);
        assert!(offset_of!(AVFrame, metadata) == 312);
        assert!(offset_of!(AVFrame, decode_error_flags) == 320);
        assert!(offset_of!(AVFrame, hw_frames_ctx) == 328);
        assert!(offset_of!(AVFrame, ch_layout) == 384);
        assert!(offset_of!(AVFrame, duration) == 408);
    };

    const _: () = {
        assert!(size_of::<AVPacket>() == 104);
        assert!(offset_of!(AVPacket, buf) == 0);
        assert!(offset_of!(AVPacket, pts) == 8);
        assert!(offset_of!(AVPacket, dts) == 16);
        assert!(offset_of!(AVPacket, data) == 24);
        assert!(offset_of!(AVPacket, size) == 32);
        assert!(offset_of!(AVPacket, stream_index) == 36);
        assert!(offset_of!(AVPacket, flags) == 40);
        assert!(offset_of!(AVPacket, side_data) == 48);
        assert!(offset_of!(AVPacket, side_data_elems) == 56);
        assert!(offset_of!(AVPacket, duration) == 64);
        assert!(offset_of!(AVPacket, pos) == 72);
        assert!(offset_of!(AVPacket, opaque) == 80);
        assert!(offset_of!(AVPacket, opaque_ref) == 88);
        assert!(offset_of!(AVPacket, time_base) == 96);
    };

    const _: () = {
        assert!(size_of::<AVCodecParameters>() == 184);
        assert!(offset_of!(AVCodecParameters, codec_type) == 0);
        assert!(offset_of!(AVCodecParameters, codec_id) == 4);
        assert!(offset_of!(AVCodecParameters, codec_tag) == 8);
        assert!(offset_of!(AVCodecParameters, extradata) == 16);
        assert!(offset_of!(AVCodecParameters, extradata_size) == 24);
        assert!(offset_of!(AVCodecParameters, coded_side_data) == 32);
        assert!(offset_of!(AVCodecParameters, nb_coded_side_data) == 40);
        assert!(offset_of!(AVCodecParameters, format) == 44);
        assert!(offset_of!(AVCodecParameters, bit_rate) == 48);
        assert!(offset_of!(AVCodecParameters, width) == 72);
        assert!(offset_of!(AVCodecParameters, height) == 76);
        assert!(offset_of!(AVCodecParameters, sample_aspect_ratio) == 80);
        assert!(offset_of!(AVCodecParameters, framerate) == 88);
        assert!(offset_of!(AVCodecParameters, ch_layout) == 128);
        assert!(offset_of!(AVCodecParameters, sample_rate) == 152);
        assert!(offset_of!(AVCodecParameters, frame_size) == 160);
    };

    const _: () = {
        assert!(size_of::<AVStream>() == 216);
        assert!(offset_of!(AVStream, av_class) == 0);
        assert!(offset_of!(AVStream, index) == 8);
        assert!(offset_of!(AVStream, id) == 12);
        assert!(offset_of!(AVStream, codecpar) == 16);
        assert!(offset_of!(AVStream, priv_data) == 24);
        assert!(offset_of!(AVStream, time_base) == 32);
        assert!(offset_of!(AVStream, start_time) == 40);
        assert!(offset_of!(AVStream, duration) == 48);
        assert!(offset_of!(AVStream, nb_frames) == 56);
        assert!(offset_of!(AVStream, disposition) == 64);
        assert!(offset_of!(AVStream, discard) == 68);
        assert!(offset_of!(AVStream, sample_aspect_ratio) == 72);
        assert!(offset_of!(AVStream, metadata) == 80);
        assert!(offset_of!(AVStream, avg_frame_rate) == 88);
        assert!(offset_of!(AVStream, attached_pic) == 96);
        assert!(offset_of!(AVStream, event_flags) == 200);
        assert!(offset_of!(AVStream, r_frame_rate) == 204);
        assert!(offset_of!(AVStream, pts_wrap_bits) == 212);
    };

    const _: () = {
        assert!(size_of::<AVFormatContext>() == 480);
        assert!(offset_of!(AVFormatContext, av_class) == 0);
        assert!(offset_of!(AVFormatContext, iformat) == 8);
        assert!(offset_of!(AVFormatContext, oformat) == 16);
        assert!(offset_of!(AVFormatContext, priv_data) == 24);
        assert!(offset_of!(AVFormatContext, pb) == 32);
        assert!(offset_of!(AVFormatContext, ctx_flags) == 40);
        assert!(offset_of!(AVFormatContext, nb_streams) == 44);
        assert!(offset_of!(AVFormatContext, streams) == 48);
        assert!(offset_of!(AVFormatContext, nb_stream_groups) == 56);
        assert!(offset_of!(AVFormatContext, stream_groups) == 64);
        assert!(offset_of!(AVFormatContext, nb_chapters) == 72);
        assert!(offset_of!(AVFormatContext, chapters) == 80);
        assert!(offset_of!(AVFormatContext, url) == 88);
        assert!(offset_of!(AVFormatContext, start_time) == 96);
        assert!(offset_of!(AVFormatContext, duration) == 104);
        assert!(offset_of!(AVFormatContext, bit_rate) == 112);
        assert!(offset_of!(AVFormatContext, packet_size) == 120);
        assert!(offset_of!(AVFormatContext, max_delay) == 124);
        assert!(offset_of!(AVFormatContext, flags) == 128);
        assert!(offset_of!(AVFormatContext, probesize) == 136);
        assert!(offset_of!(AVFormatContext, max_analyze_duration) == 144);
        assert!(offset_of!(AVFormatContext, key) == 152);
        assert!(offset_of!(AVFormatContext, keylen) == 160);
        assert!(offset_of!(AVFormatContext, nb_programs) == 164);
        assert!(offset_of!(AVFormatContext, programs) == 168);
        assert!(offset_of!(AVFormatContext, video_codec_id) == 176);
        assert!(offset_of!(AVFormatContext, audio_codec_id) == 180);
        assert!(offset_of!(AVFormatContext, subtitle_codec_id) == 184);
        assert!(offset_of!(AVFormatContext, data_codec_id) == 188);
        assert!(offset_of!(AVFormatContext, metadata) == 192);
        assert!(offset_of!(AVFormatContext, start_time_realtime) == 200);
        assert!(offset_of!(AVFormatContext, fps_probe_size) == 208);
        assert!(offset_of!(AVFormatContext, error_recognition) == 212);
        assert!(offset_of!(AVFormatContext, interrupt_callback) == 216);
    };

    const _: () = {
        assert!(size_of::<AVIOContext>() == 208);
        assert!(offset_of!(AVIOContext, buffer) == 8);
        assert!(offset_of!(AVIOContext, buffer_size) == 16);
        assert!(offset_of!(AVIOContext, buf_ptr) == 24);
        assert!(offset_of!(AVIOContext, buf_end) == 32);
        assert!(offset_of!(AVIOContext, opaque) == 40);
        assert!(offset_of!(AVIOContext, read_packet) == 48);
        assert!(offset_of!(AVIOContext, write_packet) == 56);
        assert!(offset_of!(AVIOContext, seek) == 64);
        assert!(offset_of!(AVIOContext, pos) == 72);
    };
}
