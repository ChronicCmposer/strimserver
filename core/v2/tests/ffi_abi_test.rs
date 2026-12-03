//! FFI ABI/const guardrails (D20/EF7).
//!
//! The C probes (`ffi/av/abi_probe.c`, `ffi/srt/consts_probe.c`) are built as
//! `//core/v2:abi_probe_test` / `//core/v2:consts_probe_test` against the real
//! linked FFmpeg/libsrt headers, so a renamed/removed mirrored field or
//! constant fails their compile. This Rust side pins the hand-written mirrors
//! to the same LP64 values; numeric header drift is the EF7 canary's job.
//!
//! Run by its own `//core/v2:ffi_abi_test` target (D45); the layout/constant
//! mirrors are linked against `:v2_lib`, whose raw FFI mirrors the headers.
//!
//! Test-side `unsafe` is limited to constant/ABI probing and is permitted by
//! CONTRACT Amendment 2 under `core/v2/tests/**`.

use std::mem::{offset_of, size_of};

use strimserver_v2::ffi::av::{
    AVCodecParameters, AVFormatContext, AVFrame, AVIOContext, AVPacket, AVStream,
};
use strimserver_v2::ffi::srt::{
    SRT_EASYNCRCV, SRT_EASYNCSND, SRT_ECONNLOST, SRT_ESCLOSED, SRT_ETIMEOUT, SRTO_LATENCY,
    SRTO_PASSPHRASE, SRTO_PBKEYLEN, SRTO_RCVTIMEO, SRTO_REUSEADDR, SRTO_SNDTIMEO,
    SRTO_STREAMID, SRTO_TRANSTYPE, SRTT_LIVE,
};

#[cfg(target_pointer_width = "64")]
#[test]
fn ffmpeg_struct_mirrors_match_the_pinned_lp64_layout() {
    assert_eq!(size_of::<AVFrame>(), 424);
    assert_eq!(offset_of!(AVFrame, data), 0);
    assert_eq!(offset_of!(AVFrame, width), 104);
    assert_eq!(offset_of!(AVFrame, height), 108);
    assert_eq!(offset_of!(AVFrame, format), 116);
    assert_eq!(offset_of!(AVFrame, pts), 136);
    assert_eq!(offset_of!(AVFrame, ch_layout), 384);
    assert_eq!(offset_of!(AVFrame, duration), 408);

    assert_eq!(size_of::<AVPacket>(), 104);
    assert_eq!(offset_of!(AVPacket, buf), 0);
    assert_eq!(offset_of!(AVPacket, data), 24);
    assert_eq!(offset_of!(AVPacket, size), 32);
    assert_eq!(offset_of!(AVPacket, stream_index), 36);
    assert_eq!(offset_of!(AVPacket, flags), 40);
    assert_eq!(offset_of!(AVPacket, time_base), 96);

    assert_eq!(size_of::<AVCodecParameters>(), 184);
    assert_eq!(offset_of!(AVCodecParameters, codec_type), 0);
    assert_eq!(offset_of!(AVCodecParameters, codec_id), 4);
    assert_eq!(offset_of!(AVCodecParameters, format), 44);
    assert_eq!(offset_of!(AVCodecParameters, width), 72);
    assert_eq!(offset_of!(AVCodecParameters, height), 76);
    assert_eq!(offset_of!(AVCodecParameters, framerate), 88);
    assert_eq!(offset_of!(AVCodecParameters, ch_layout), 128);
    assert_eq!(offset_of!(AVCodecParameters, sample_rate), 152);
    assert_eq!(offset_of!(AVCodecParameters, frame_size), 160);

    assert_eq!(size_of::<AVStream>(), 216);
    assert_eq!(offset_of!(AVStream, codecpar), 16);
    assert_eq!(offset_of!(AVStream, time_base), 32);
    assert_eq!(offset_of!(AVStream, avg_frame_rate), 88);
    assert_eq!(offset_of!(AVStream, pts_wrap_bits), 212);

    assert_eq!(size_of::<AVFormatContext>(), 480);
    assert_eq!(offset_of!(AVFormatContext, oformat), 16);
    assert_eq!(offset_of!(AVFormatContext, nb_streams), 44);
    assert_eq!(offset_of!(AVFormatContext, streams), 48);
    assert_eq!(offset_of!(AVFormatContext, probesize), 136);
    assert_eq!(offset_of!(AVFormatContext, interrupt_callback), 216);

    assert_eq!(size_of::<AVIOContext>(), 208);
    assert_eq!(offset_of!(AVIOContext, buffer), 8);
    assert_eq!(offset_of!(AVIOContext, buf_ptr), 24);
    assert_eq!(offset_of!(AVIOContext, pos), 72);
}

#[test]
fn srt_constants_match_the_probe_header_set() {
    // The C probe prints each of these from the real libsrt headers; a value
    // mismatch here or a missing probe constant is an ABI drift.
    assert_eq!(SRTO_SNDTIMEO, 13);
    assert_eq!(SRTO_RCVTIMEO, 14);
    assert_eq!(SRTO_REUSEADDR, 15);
    assert_eq!(SRTO_LATENCY, 23);
    assert_eq!(SRTO_PASSPHRASE, 26);
    assert_eq!(SRTO_PBKEYLEN, 27);
    assert_eq!(SRTO_STREAMID, 46);
    assert_eq!(SRTO_TRANSTYPE, 50);
    assert_eq!(SRTT_LIVE, 0);
    // Error codes are `1000 * MJ + MN` per `srt.h` (`SRT_EMJ`/`SRT_EMN`):
    // MJ_AGAIN=6 with MN_WRAVAIL=1, MN_RDAVAIL=2, MN_XMTIMEOUT=3, and
    // MJ_CONNECTION=2 with MN_CONNLOST=1. Values are the real libsrt header
    // values, not the stale legacy literals that previously drifted here.
    assert_eq!(SRT_ETIMEOUT, 6003);
    assert_eq!(SRT_EASYNCSND, 6001);
    assert_eq!(SRT_EASYNCRCV, 6002);
    assert_eq!(SRT_ECONNLOST, 2001);
    assert_eq!(SRT_ESCLOSED, 1005);
}
