//! Hand-written FFI surface for the pinned FFmpeg 8.1 libraries.
//!
//! This module contains every `extern "C"` declaration the v2 media pipeline
//! uses, the partial `repr(C)` mirrors needed to read frame/packet/stream
//! fields, and the C shim declarations that keep mutable
//! `AVCodecContext`/`AVFilterContext`/`AVFilterGraph` layout out of Rust.
//!
//! There is no bindgen and no generated binding crate.  All `unsafe` blocks
//! live under `core/v2/ffi/`; safe wrappers in `src/media/av.rs` are the only
//! entry points for task code.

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
