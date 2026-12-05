//! Media pipeline module root.
//!
//! The pipeline is a set of OS threads connected by bounded channels (§4.2):
//!
//! ```text
//! srt-listener -> srt-ingest -> live-decode / audio parser -> arbiter
//!               -> filter -> encode-video / encode-audio -> mux-rtmp -> RTMP
//! offline-source -------------------------------------------^
//! ```
//!
//! Module responsibilities:
//!
//! * [`av`] — the only safe owner of libav `AVFrame`/`AVPacket` allocations;
//!   tagged `VideoFrame`/`AudioFrame`/`EncodedPacket` handles cross threads.
//! * [`ingest_srt`] — SRT listener policy: socket options, the mandatory
//!   stream-ID gate, override tracking, read classification, and session
//!   readiness/mode state (§5.1, §4.2).
//! * [`demux`] — HEVC codec gate, `-map 0:v:0`/`0:a:0` selection, packet
//!   routing, and the `Discard`/`Pipeline` ingest modes (§5.2–§5.3).
//! * [`patpmt`] — the PAT/PMT pre-parse and the 32 KiB AVIO tee/replay that
//!   feeds the demuxer the same bytes libavformat will see (§5.2–§5.3).
//! * [`queues`] — bounded/drop-on-push queues and their policies (§5.14).
//! * [`rebase`] — monotonic 90 kHz output timestamps (§5.13).
//! * [`decode`], [`filter`], [`encode_video`], [`encode_audio`], [`silence`],
//!   [`mux_rtmp`], [`offline`], [`arbiter`] — the remaining pipeline stages,
//!   owned by their respective lanes.
//!
//! `unsafe` is confined to `core/v2/ffi/**` and [`av`] per CONTRACT §1; every
//! other module here is safe Rust over the safe wrappers.

pub mod av;
pub mod queues;
pub mod rebase;

pub mod arbiter;
pub mod decode;
pub mod demux;
pub mod dts_gen;
pub mod encode_audio;
pub mod encode_video;
pub mod filter;
pub mod ingest_srt;
pub mod mux_rtmp;
pub mod offline;
pub mod pacing;
pub mod patpmt;
pub mod session_source;
pub mod silence;
pub mod video_ledger;

pub use av::{AudioFrame, EncodedPacket, SourceId, StreamKind, VideoFrame};
pub use demux::{
    bounded_channels, select_streams, DemuxChannels, DemuxError, DemuxReceivers, DemuxRouter,
    DemuxSource, DemuxStats, DemuxedPacket, IngestMode, PacketKind,
};
pub use ingest_srt::{
    IngressReadiness, IngestSession, ListenerConfig, NotReadyReason, PublisherId,
    PublisherTracker, SrtConfigError,
};
pub use session_source::{
    run_srt_listener, DrainSource, LiveSessionSource, SessionSource,
};
pub use patpmt::{parse_pat_pmt, ProgramInfo, ProbeError, TeeBuffer, TS_PROBE_MAX_BYTES};
