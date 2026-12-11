//! `libavformat` extern surface: input/output contexts, streams, AVIO, and the
//! interrupt callback.

use core::ffi::{c_char, c_int};

use super::abi::{
    AVCodec, AVDictionary, AVFormatContext, AVIOContext, AVIOInterruptCB, AVIOReadPacket, AVIOSeek,
    AVIOWritePacket, AVInputFormat, AVOutputFormat, AVPacket, AVStream,
};

pub const AVIO_FLAG_READ: c_int = 1;
pub const AVIO_FLAG_WRITE: c_int = 2;
pub const AVIO_FLAG_READ_WRITE: c_int = 3;
pub const AVIO_FLAG_DIRECT: c_int = 0x8000;

pub const AVSEEK_FLAG_BACKWARD: c_int = 1;
pub const AVSEEK_FLAG_BYTE: c_int = 2;
pub const AVSEEK_FLAG_ANY: c_int = 4;
pub const AVSEEK_FLAG_FRAME: c_int = 8;

pub const AVFMT_FLAG_GENPTS: c_int = 0x0001;
pub const AVFMT_FLAG_NOBUFFER: c_int = 0x0040;
pub const AVFMT_FLAG_CUSTOM_IO: c_int = 0x0080;
pub const AVFMT_FLAG_DISCARD_CORRUPT: c_int = 0x0100;
pub const AVFMT_FLAG_FLUSH_PACKETS: c_int = 0x0200;

unsafe extern "C" {
    pub fn avformat_alloc_context() -> *mut AVFormatContext;
    pub fn avformat_free_context(s: *mut AVFormatContext);
    pub fn avformat_open_input(
        ps: *mut *mut AVFormatContext,
        url: *const c_char,
        fmt: *const AVInputFormat,
        options: *mut *mut AVDictionary,
    ) -> c_int;
    pub fn avformat_find_stream_info(
        ic: *mut AVFormatContext,
        options: *mut *mut AVDictionary,
    ) -> c_int;
    pub fn avformat_close_input(s: *mut *mut AVFormatContext);

    pub fn av_read_frame(s: *mut AVFormatContext, pkt: *mut AVPacket) -> c_int;
    pub fn av_seek_frame(
        s: *mut AVFormatContext,
        stream_index: c_int,
        timestamp: i64,
        flags: c_int,
    ) -> c_int;

    pub fn av_find_input_format(short_name: *const c_char) -> *const AVInputFormat;
    pub fn av_guess_format(
        short_name: *const c_char,
        filename: *const c_char,
        mime_type: *const c_char,
    ) -> *const AVOutputFormat;

    pub fn avformat_alloc_output_context2(
        ctx: *mut *mut AVFormatContext,
        oformat: *const AVOutputFormat,
        format_name: *const c_char,
        filename: *const c_char,
    ) -> c_int;
    pub fn avformat_new_stream(s: *mut AVFormatContext, c: *const AVCodec) -> *mut AVStream;
    pub fn avformat_write_header(
        s: *mut AVFormatContext,
        options: *mut *mut AVDictionary,
    ) -> c_int;
    pub fn av_interleaved_write_frame(s: *mut AVFormatContext, pkt: *mut AVPacket) -> c_int;
    pub fn av_write_trailer(s: *mut AVFormatContext) -> c_int;

    pub fn avio_alloc_context(
        buffer: *mut u8,
        buffer_size: c_int,
        write_flag: c_int,
        opaque: *mut core::ffi::c_void,
        read_packet: AVIOReadPacket,
        write_packet: AVIOWritePacket,
        seek: AVIOSeek,
    ) -> *mut AVIOContext;
    pub fn avio_context_free(s: *mut *mut AVIOContext);
    pub fn avio_open2(
        s: *mut *mut AVIOContext,
        url: *const c_char,
        flags: c_int,
        int_cb: *const AVIOInterruptCB,
        options: *mut *mut AVDictionary,
    ) -> c_int;
    pub fn avio_closep(s: *mut *mut AVIOContext) -> c_int;

    pub fn strim_avformat_get_avio_flags(ctx: *mut AVFormatContext) -> c_int;
    pub fn strim_avformat_get_flush_packets(ctx: *mut AVFormatContext) -> c_int;
    pub fn strim_avformat_get_flags(ctx: *mut AVFormatContext) -> c_int;
    pub fn strim_avformat_get_pb_direct(ctx: *mut AVFormatContext) -> c_int;
    pub fn strim_avformat_get_flv_flags(ctx: *mut AVFormatContext) -> c_int;
    pub fn strim_avformat_get_tcp_info(
        ctx: *mut AVFormatContext,
        out: *mut TcpInfo,
    ) -> c_int;
}

/// Mirrors `struct strim_tcp_info` in `ffi/av_shim.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TcpInfo {
    pub rtt_us: u64,
    pub rttvar_us: u64,
    pub min_rtt_us: u64,
    pub snd_cwnd: u64,
    pub snd_ssthresh: u64,
    pub unacked: u64,
    pub retransmits: u64,
    pub total_retrans: u64,
    pub sndbuf: u64,
    pub notsent_bytes: u64,
    pub rcv_space: u64,
    pub segs_out: u64,
    pub bytes_acked: u64,
    pub delivery_rate: u64,
    pub valid: i32,
}
