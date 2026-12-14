pub mod abi;
pub mod avcodec;
pub mod avfilter;
pub mod avformat;
pub mod avutil;
pub mod decoder;
pub mod demuxer;
pub mod encoder;
pub mod filter_graph;
pub mod gpu;
pub mod hw;
pub mod hwcontext;
pub mod log_bridge;
pub mod muxer;

pub use abi::*;
pub use avcodec::*;
pub use avfilter::*;
pub use avformat::*;
pub use avutil::*;
pub use decoder::Decoder;
pub use demuxer::InputDemuxer;
pub use encoder::Encoder;
pub use filter_graph::{FilterGraph, VideoSourceParams};
pub use hw::{HwDevice, HwFramesContext};
pub use hwcontext::*;
pub use muxer::RtmpMuxer;

pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}
