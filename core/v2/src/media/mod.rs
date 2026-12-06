//! Media pipeline module root.
//!
//! Production runs the single-stage monolith in `run_media` (MAJ-06): one
//! thread owns offline/live ingest → demux → decode → filter → encode →
//! `RtmpMuxer`. There is no per-stage OS-thread topology and no arbiter,
//! queue, or offline-runner module.
//!
//! Module responsibilities:
//!
//! * [`av`] — the only safe owner of libav `AVFrame`/`AVPacket` allocations;
//!   tagged `VideoFrame`/`AudioFrame`/`EncodedPacket` handles cross seams.
//! * [`ingest_srt`] — SRT listener policy: socket options, the mandatory
//!   stream-ID gate, override tracking, read classification, and session
//!   readiness/mode state (§5.1, §4.2).
//! * [`demux`] — HEVC codec gate, `-map 0:v:0`/`0:a:0` selection, packet
//!   routing, and the `Discard`/`Pipeline` ingest modes (§5.2–§5.3).
//! * [`patpmt`] — the PAT/PMT pre-parse and the 32 KiB AVIO tee/replay that
//!   feeds the demuxer the same bytes libavformat will see (§5.2–§5.3).
//! * [`rebase`] — monotonic 90 kHz output timestamps (§5.13).
//! * [`decode`], [`filter`], [`encode_video`], [`encode_audio`], [`silence`],
//!   [`mux_rtmp`], [`session_source`] — the remaining single-stage helpers.
//!
//! `unsafe` is confined to `core/v2/ffi/**` and [`av`] per CONTRACT §1; every
//! other module here is safe Rust over the safe wrappers.

pub mod av;
pub mod rebase;

pub mod decode;
pub mod demux;
pub mod dts_gen;
pub mod encode_audio;
pub mod encode_video;
pub mod filter;
pub mod ingest_srt;
pub mod mux_rtmp;
pub mod pacing;
pub mod patpmt;
pub mod session_source;
pub mod silence;
pub mod timer_clock;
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
pub use timer_clock::{
    AnchorPolicy, MediaTimerClock, MediaTimerSnapshot, MediaTimerState, TimerProgram,
    TimerProgramSnapshot, TIMER_TICKS_PER_SECOND,
};
pub use session_source::{
    run_srt_listener, DrainSource, LiveSessionSource, SessionSource,
};
pub use patpmt::{parse_pat_pmt, ProgramInfo, ProbeError, TeeBuffer, TS_PROBE_MAX_BYTES};
