//! Safe ownership wrappers for the media pipeline's libav frame/packet handles.
//!
//! This module is the only place outside `core/v2/ffi/` where `unsafe` is
//! allowed (CONTRACT §1).  Task code never sees a raw `AVFrame*`/`AVPacket*`:
//! it moves [`Frame`]/[`Packet`] values (or the tagged [`VideoFrame`],
//! [`AudioFrame`], [`EncodedPacket`] views) across channels and drops them.
//!
//! # Ownership invariants
//!
//! * A [`Frame`] / [`Packet`] owns exactly one libav allocation.  It is never
//!   cloned; moving it is the only way to transfer ownership.
//! * A tagged frame/packet is owned by exactly one queue element at a time.
//!   The producer must not touch the value after pushing it; the consumer
//!   takes it out of the queue and is the single owner.
//! * Dropping the value calls `av_frame_free` / `av_packet_free` exactly once.
//!   The queue eviction paths rely on this to release an evicted frame without
//!   a separate unref step.  A value is never both handed to a consumer and
//!   freed by the producer.
//! * The wrappers are `Send` because ownership is exclusive and never shared.
//!   They are deliberately **not** `Sync`: aliasing a live libav handle from
//!   two threads is a data race.  Cross-thread actions on a libav context are
//!   messages to the owning thread (§4.1, §5.12).
//!
//! Pointer accessors are crate-private (`pub(crate)`) precisely so the raw
//! pointer cannot escape to task code through the public API.  Only the FFI
//! owner module uses them, immediately in an `unsafe` call.

use core::ffi::c_int;
use core::fmt;
use core::ptr::NonNull;

use crate::ffi::av::{
    self, AVRational, AVFrame, AVPacket, AV_FRAME_FLAG_KEY, AV_NOPTS_VALUE, AV_SAMPLE_FMT_FLTP,
    AV_SAMPLE_FMT_NONE, AV_SAMPLE_FMT_S16, AV_SAMPLE_FMT_S32, AV_SAMPLE_FMT_U8,
};

// CONTRACT §2 safe FFI wrappers live under `core/v2/ffi/av` (all `unsafe`
// confined there); they are re-exported here as the media pipeline's public
// entry points.  `Frame`/`Packet` below remain the shared owned-handle types
// the wrappers consume.
pub use crate::ffi::av::{
    Decoder, Encoder, FilterGraph, HwDevice, HwFramesContext, InputDemuxer, RtmpMuxer,
    VideoSourceParams,
};

/// Planar/wide sample formats the pipeline can see but the FFI surface only
/// names the subset it directly configures.
const AV_SAMPLE_FMT_FLT: c_int = 3;
const AV_SAMPLE_FMT_DBL: c_int = 4;
const AV_SAMPLE_FMT_U8P: c_int = 5;
const AV_SAMPLE_FMT_S16P: c_int = 6;
const AV_SAMPLE_FMT_S32P: c_int = 7;
const AV_SAMPLE_FMT_DBLP: c_int = 9;
const AV_SAMPLE_FMT_S64: c_int = 10;
const AV_SAMPLE_FMT_S64P: c_int = 11;

/// A libav failure tied to the operation that produced it.
///
/// The message is rendered from `av_strerror` and is safe to log: libav error
/// text never contains the secret key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AvError {
    /// The negative `AVERROR_*` code (or a positive errno) returned by libav.
    pub code: c_int,
    /// The libav operation that failed, e.g. `"av_frame_alloc"`.
    pub operation: &'static str,
}

impl AvError {
    pub const fn new(code: c_int, operation: &'static str) -> Self {
        Self { code, operation }
    }

    /// Render the libav diagnostic text for this code.
    pub fn description(&self) -> String {
        let mut buf = [0 as core::ffi::c_char; 256];
        // SAFETY: `buf` is a valid writable buffer of the length passed.
        let rc = unsafe { av::av_strerror(self.code, buf.as_mut_ptr(), buf.len()) };
        if rc < 0 {
            return format!("error {}", self.code);
        }
        // SAFETY: `av_strerror` NUL-terminates a buffer it reports success for.
        let text = unsafe { core::ffi::CStr::from_ptr(buf.as_ptr()) };
        text.to_string_lossy().into_owned()
    }
}

impl fmt::Debug for AvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AvError {{ operation: {}, code: {}, message: {} }}",
            self.operation,
            self.code,
            self.description()
        )
    }
}

impl fmt::Display for AvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed: {}", self.operation, self.description())
    }
}

impl std::error::Error for AvError {}

/// An owned `AVFrame`.
pub struct Frame(NonNull<AVFrame>);

impl Frame {
    /// Allocate a new, empty frame.
    pub fn new() -> Result<Self, AvError> {
        // SAFETY: `av_frame_alloc` returns either NULL or a new owned frame.
        let ptr = unsafe { av::av_frame_alloc() };
        NonNull::new(ptr)
            .map(Self)
            .ok_or(AvError::new(av::AVERROR_ENOMEM, "av_frame_alloc"))
    }

    /// Take ownership of an existing `AVFrame*`.
    ///
    /// # Safety contract (checked by review, not the type system)
    /// The caller must own the allocation and transfer that ownership here:
    /// the pointer must not be freed or used elsewhere afterwards.  Crate
    /// private because only the decode/filter FFI path creates frames.
    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn from_owned(ptr: NonNull<AVFrame>) -> Self {
        Self(ptr)
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVFrame {
        self.0.as_ptr()
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVFrame {
        self.0.as_ptr()
    }

    pub fn pts(&self) -> i64 {
        // SAFETY: the wrapper owns a live frame for `&self`.
        unsafe { (*self.0.as_ptr()).pts }
    }

    pub fn pkt_dts(&self) -> i64 {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).pkt_dts }
    }

    pub fn duration(&self) -> i64 {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).duration }
    }

    pub fn flags(&self) -> c_int {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).flags }
    }

    pub fn is_key(&self) -> bool {
        self.flags() & AV_FRAME_FLAG_KEY != 0
    }

    pub fn width(&self) -> c_int {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).width }
    }

    pub fn height(&self) -> c_int {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).height }
    }

    pub fn nb_samples(&self) -> c_int {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).nb_samples }
    }

    pub fn sample_rate(&self) -> c_int {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).sample_rate }
    }

    pub fn format(&self) -> c_int {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).format }
    }

    pub fn nb_channels(&self) -> c_int {
        // SAFETY: as above; `ch_layout` is part of the mirrored prefix.
        unsafe { (*self.0.as_ptr()).ch_layout.nb_channels }
    }

    pub fn time_base(&self) -> AVRational {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).time_base }
    }

    /// Override the frame PTS (used to place a decoded frame on the output
    /// rebaser's monotonic clock before encoding).
    pub fn set_pts(&mut self, pts: i64) {
        // SAFETY: the wrapper owns a live frame for `&mut self`.
        unsafe { (*self.0.as_ptr()).pts = pts };
    }

    /// Allocate an audio frame with an owned sample buffer.
    ///
    /// Used by the audio epoch tests to feed the same encoder/filter types the
    /// production pipeline uses without a demuxer.  The buffer is left
    /// untouched; any sample bits are valid PCM.
    pub fn new_audio(
        sample_rate: c_int,
        format: c_int,
        nb_samples: c_int,
        channels: c_int,
        pts: i64,
    ) -> Result<Self, AvError> {
        if sample_rate <= 0 || nb_samples <= 0 || channels <= 0 {
            return Err(AvError::new(av::AVERROR_EINVAL, "audio frame layout"));
        }
        let mut frame = Self::new()?;
        // SAFETY: the wrapper owns a live frame; these are the documented
        // fields `av_frame_get_buffer` reads, and it allocates the buffer.
        unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).format = format;
            (*raw).sample_rate = sample_rate;
            (*raw).nb_samples = nb_samples;
            (*raw).pts = pts;
            av::av_channel_layout_default(&mut (*raw).ch_layout, channels);
            let rc = av::av_frame_get_buffer(raw, 0);
            if rc < 0 {
                return Err(AvError::new(rc, "av_frame_get_buffer"));
            }
        }
        Ok(frame)
    }

    /// Allocate a video frame with an owned pixel buffer.
    ///
    /// Used by software integration tests to drive the real filter/encoder
    /// epoch pipeline without a demuxer or decoder.
    #[cfg(feature = "software")]
    pub fn new_video(
        width: c_int,
        height: c_int,
        format: c_int,
        pts: i64,
    ) -> Result<Self, AvError> {
        if width <= 0 || height <= 0 {
            return Err(AvError::new(av::AVERROR_EINVAL, "video frame layout"));
        }
        let mut frame = Self::new()?;
        // SAFETY: the wrapper owns a live frame; these are the documented
        // fields `av_frame_get_buffer` reads, and it allocates the buffer.
        unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).format = format;
            (*raw).width = width;
            (*raw).height = height;
            (*raw).pts = pts;
            let rc = av::av_frame_get_buffer(raw, 0);
            if rc < 0 {
                return Err(AvError::new(rc, "av_frame_get_buffer"));
            }
        }
        Ok(frame)
    }

    /// Set the frame picture type (e.g. `AV_PICTURE_TYPE_I` to force an IDR).
    pub fn set_picture_type(&mut self, picture_type: c_int) {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).pict_type = picture_type };
    }

    /// Mark the frame as a key frame.
    pub fn set_key(&mut self, key: bool) {
        // SAFETY: as above.
        unsafe {
            if key {
                (*self.0.as_ptr()).flags |= AV_FRAME_FLAG_KEY;
            } else {
                (*self.0.as_ptr()).flags &= !AV_FRAME_FLAG_KEY;
            }
        }
    }

    /// Set the frame colorspace (`AVCOL_SPC_*`), used by buffersrc property
    /// checks (D113).  Production frames get this from the decoder.
    pub fn set_color_space(&mut self, color_space: c_int) {
        // SAFETY: the wrapper owns a live frame for `&mut self`.
        unsafe { (*self.0.as_ptr()).colorspace = color_space };
    }

    /// Set the frame color range (`AVCOL_RANGE_*`), used by buffersrc property
    /// checks (D113).
    pub fn set_color_range(&mut self, color_range: c_int) {
        // SAFETY: the wrapper owns a live frame for `&mut self`.
        unsafe { (*self.0.as_ptr()).color_range = color_range };
    }

    /// Bytes per sample for a single channel of `format`, or 0 if unknown.
    pub fn bytes_per_sample(format: c_int) -> usize {
        match format {
            AV_SAMPLE_FMT_NONE => 0,
            AV_SAMPLE_FMT_U8 | AV_SAMPLE_FMT_U8P => 1,
            AV_SAMPLE_FMT_S16 | AV_SAMPLE_FMT_S16P => 2,
            AV_SAMPLE_FMT_S32 | AV_SAMPLE_FMT_S32P | AV_SAMPLE_FMT_FLT | AV_SAMPLE_FMT_FLTP => 4,
            AV_SAMPLE_FMT_S64 | AV_SAMPLE_FMT_S64P | AV_SAMPLE_FMT_DBL | AV_SAMPLE_FMT_DBLP => 8,
            _ => 0,
        }
    }

    /// Approximate planar buffer size of an audio frame.
    fn audio_byte_len(&self) -> usize {
        let per_sample = Self::bytes_per_sample(self.format());
        let samples = self.nb_samples().max(0) as usize;
        let channels = self.nb_channels().max(0) as usize;
        samples.saturating_mul(channels).saturating_mul(per_sample)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let mut ptr = self.0.as_ptr();
        // SAFETY: we own the allocation exactly once; `av_frame_free` NULLs the
        // local pointer and releases the frame.
        unsafe { av::av_frame_free(&mut ptr) };
    }
}

// SAFETY: ownership is unique; `Frame` is not `Sync`.
unsafe impl Send for Frame {}

/// An owned `AVPacket`.
pub struct Packet(NonNull<AVPacket>);

impl Packet {
    /// Allocate a new, empty packet.
    pub fn new() -> Result<Self, AvError> {
        // SAFETY: `av_packet_alloc` returns either NULL or a new owned packet.
        let ptr = unsafe { av::av_packet_alloc() };
        NonNull::new(ptr)
            .map(Self)
            .ok_or(AvError::new(av::AVERROR_ENOMEM, "av_packet_alloc"))
    }

    /// Take ownership of an existing `AVPacket*`.
    ///
    /// Crate private: only the mux/demux FFI paths transfer packet ownership.
    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn from_owned(ptr: NonNull<AVPacket>) -> Self {
        Self(ptr)
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVPacket {
        self.0.as_ptr()
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVPacket {
        self.0.as_ptr()
    }

    pub fn pts(&self) -> i64 {
        // SAFETY: the wrapper owns a live packet for `&self`.
        unsafe { (*self.0.as_ptr()).pts }
    }

    pub fn dts(&self) -> i64 {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).dts }
    }

    pub fn duration(&self) -> i64 {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).duration }
    }

    pub fn size(&self) -> usize {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).size.max(0) as usize }
    }

    pub fn time_base(&self) -> AVRational {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).time_base }
    }

    /// Override the packet DTS (used to keep the audio timeline monotonic).
    pub fn set_dts(&mut self, dts: i64) {
        // SAFETY: the wrapper owns a live packet for `&mut self`.
        unsafe { (*self.0.as_ptr()).dts = dts };
    }

    /// Override the packet PTS (used to keep the audio timeline monotonic).
    pub fn set_pts(&mut self, pts: i64) {
        // SAFETY: as above.
        unsafe { (*self.0.as_ptr()).pts = pts };
    }
    /// Override the packet time base.
    ///
    /// Demuxed packets carry their stream time base; synthetic packets built
    /// by tests with [`Self::new_with_payload`] need one to exercise the
    /// media-time error window.
    #[doc(hidden)]
    pub fn set_time_base(&mut self, time_base: AVRational) {
        // SAFETY: the wrapper owns a live packet for `&mut self`.
        unsafe { (*self.0.as_ptr()).time_base = time_base };
    }

    /// Whether the packet is flagged as a keyframe.
    pub fn is_key(&self) -> bool {
        const AV_PKT_FLAG_KEY: i32 = 0x0001;
        // SAFETY: the wrapper owns a live packet for `&self`.
        unsafe { (*self.0.as_ptr()).flags & AV_PKT_FLAG_KEY != 0 }
    }
    /// Build a packet with `size` zeroed payload bytes for tests that must
    /// interpose a bogus encoder packet (D92) or drive the muxer's framing
    /// without an encoder (D112).  Not part of the production encode path.
    #[doc(hidden)]
    pub fn new_with_payload(size: usize, pts: i64, dts: i64, key: bool) -> Result<Self, AvError> {
        const AV_PKT_FLAG_KEY: i32 = 0x0001;
        let mut packet = Self::new()?;
        // SAFETY: `packet` owns a live AVPacket; `av_new_packet` allocates its
        // buffer, and the fields below are public AVPacket members.
        let rc = unsafe { av::av_new_packet(packet.as_mut_ptr(), size as i32) };
        if rc < 0 {
            return Err(AvError::new(rc, "av_new_packet"));
        }
        // SAFETY: the packet is live and owned here.
        unsafe {
            (*packet.as_mut_ptr()).pts = pts;
            (*packet.as_mut_ptr()).dts = dts;
            if key {
                (*packet.as_mut_ptr()).flags |= AV_PKT_FLAG_KEY;
            }
        }
        Ok(packet)
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        let mut ptr = self.0.as_ptr();
        // SAFETY: we own the allocation exactly once; `av_packet_free` NULLs
        // the local pointer and releases the packet.
        unsafe { av::av_packet_free(&mut ptr) };
    }
}

// SAFETY: ownership is unique; `Packet` is not `Sync`.
unsafe impl Send for Packet {}

/// Which producer a frame came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceId {
    Live,
    Offline,
}

/// Which elementary stream an encoded packet belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Video,
    Audio,
}

/// A decoded video frame tagged with its arbiter generation.
pub struct VideoFrame {
    frame: Frame,
    source: SourceId,
    generation: u64,
    input_pts_us: i64,
    key: bool,
}

impl VideoFrame {
    pub fn new(
        frame: Frame,
        source: SourceId,
        generation: u64,
        input_pts_us: i64,
        key: bool,
    ) -> Self {
        Self {
            frame,
            source,
            generation,
            input_pts_us,
            key,
        }
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn frame_mut(&mut self) -> &mut Frame {
        &mut self.frame
    }

    pub fn source(&self) -> SourceId {
        self.source
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn input_pts_us(&self) -> i64 {
        self.input_pts_us
    }

    pub fn is_key(&self) -> bool {
        self.key
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVFrame {
        self.frame.as_ptr()
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVFrame {
        self.frame.as_mut_ptr()
    }
}

// SAFETY: the wrapped frame is uniquely owned and may move between threads.
unsafe impl Send for VideoFrame {}

/// A decoded audio frame tagged with its arbiter generation.
pub struct AudioFrame {
    frame: Frame,
    source: SourceId,
    generation: u64,
    input_pts_us: i64,
}

impl AudioFrame {
    pub fn new(frame: Frame, source: SourceId, generation: u64, input_pts_us: i64) -> Self {
        Self {
            frame,
            source,
            generation,
            input_pts_us,
        }
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn frame_mut(&mut self) -> &mut Frame {
        &mut self.frame
    }

    pub fn source(&self) -> SourceId {
        self.source
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn input_pts_us(&self) -> i64 {
        self.input_pts_us
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVFrame {
        self.frame.as_ptr()
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVFrame {
        self.frame.as_mut_ptr()
    }
}

// SAFETY: the wrapped frame is uniquely owned and may move between threads.
unsafe impl Send for AudioFrame {}

/// An encoded packet tagged with its target stream and timestamps.
pub struct EncodedPacket {
    packet: Packet,
    stream: StreamKind,
    dts: i64,
    pts: i64,
    dur: i64,
}

impl EncodedPacket {
    pub fn new(packet: Packet, stream: StreamKind, dts: i64, pts: i64, dur: i64) -> Self {
        Self {
            packet,
            stream,
            dts,
            pts,
            dur,
        }
    }

    pub fn packet(&self) -> &Packet {
        &self.packet
    }

    pub fn packet_mut(&mut self) -> &mut Packet {
        &mut self.packet
    }

    pub fn stream(&self) -> StreamKind {
        self.stream
    }

    pub fn dts(&self) -> i64 {
        self.dts
    }

    pub fn pts(&self) -> i64 {
        self.pts
    }

    pub fn duration(&self) -> i64 {
        self.dur
    }

    /// Override the packet DTS, keeping both views in sync.
    pub fn set_dts(&mut self, dts: i64) {
        self.dts = dts;
        self.packet.set_dts(dts);
    }

    /// Override the packet PTS, keeping both views in sync.
    pub fn set_pts(&mut self, pts: i64) {
        self.pts = pts;
        self.packet.set_pts(pts);
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVPacket {
        self.packet.as_ptr()
    }

    // Consumed by the decode/filter/mux modules wired in wave 3.
    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVPacket {
        self.packet.as_mut_ptr()
    }
}

// SAFETY: the wrapped packet is uniquely owned and may move between threads.
unsafe impl Send for EncodedPacket {}

/// Convert a packet timestamp to microseconds using the packet's own time base.
fn packet_ts_us(ts: i64, tb: AVRational) -> i64 {
    if ts == AV_NOPTS_VALUE {
        return 0;
    }
    if tb.num <= 0 || tb.den <= 0 {
        return ts;
    }
    let target = AVRational {
        num: 1,
        den: 1_000_000,
    };
    // SAFETY: pure arithmetic on plain values; no pointers involved.
    unsafe { av::av_rescale_q(ts, tb, target) }
}

impl super::queues::QueueItem for AudioFrame {
    fn pts_us(&self) -> i64 {
        self.input_pts_us
    }

    fn byte_len(&self) -> usize {
        self.frame.audio_byte_len()
    }
}

impl super::queues::QueueItem for EncodedPacket {
    fn pts_us(&self) -> i64 {
        let ts = if self.pts != AV_NOPTS_VALUE {
            self.pts
        } else {
            self.dts
        };
        packet_ts_us(ts, self.packet.time_base())
    }

    fn byte_len(&self) -> usize {
        self.packet.size()
    }
}

impl super::queues::DropItem for VideoFrame {
    fn is_key(&self) -> bool {
        self.key
    }
}

#[cfg(test)]
mod wrapper_exercise_tests {
    //! Constructive call sites for the CONTRACT §2 safe wrappers.
    //!
    //! These unit tests keep the wrappers out of the "dead code in the rlib"
    //! state D40 found: each test names and drives one wrapper through its
    //! public API.  Paths that need hardware or a live peer assert the
    //! bounded failure instead of pretending the resource exists.

    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn software_hevc_decoder_constructs_and_opens() {
        let mut decoder = Decoder::new("hevc").expect("pinned libav exposes the hevc decoder");
        decoder.set_thread_count(1).expect("thread count is settable");
        decoder.open().expect("hevc decoder opens without a stream");
        decoder.flush();
    }

    #[test]
    fn libfdk_aac_encoder_constructs_configures_and_opens() {
        let mut encoder = Encoder::new("libfdk_aac").expect("pinned libav exposes libfdk_aac");
        encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, 0)
            .expect("audio format is settable");
        encoder
            .set_time_base(AVRational {
                num: 1,
                den: 48_000,
            })
            .expect("encoder time base is settable");
        encoder
            .set_bit_rate(160_000, None, None, None)
            .expect("encoder bit rate is settable");
        encoder.open().expect("libfdk_aac opens with the pinned options");
    }

    #[test]
    fn software_video_filter_graph_parses_links_and_configures() {
        let graph = FilterGraph::video(
            "format=pix_fmts=yuv420p",
            "video_size=16x16:pix_fmt=0:time_base=1/25",
        )
        .expect("the pinned format filter builds");
        assert!(graph.is_configured(), "the graph must be configured");
        assert_eq!(graph.sink_time_base().num > 0, true);
    }

    #[test]
    fn filter_source_creation_failure_is_reported_without_leaking() {
        // D71: an invalid buffer-source argument fails inside create_filter,
        // before the parse/link paths; the graph must be freed on that early
        // return.  The observable contract is a clean error (not a panic).
        let result = FilterGraph::video(
            "format=pix_fmts=yuv420p",
            "video_size=not-a-size:pix_fmt=0:time_base=1/25",
        );
        assert!(result.is_err(), "invalid source args must fail closed");
    }

    #[test]
    fn demuxer_reports_a_missing_input_as_a_bounded_error() {
        let started = Instant::now();
        let result = InputDemuxer::open_url_with_timeout(
            "/nonexistent/strimserver-w6-av-rs-test.ts",
            Duration::from_millis(500),
        );
        assert!(result.is_err(), "a missing input cannot be opened");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the demuxer open path must be bounded"
        );
    }

    #[test]
    fn rtmp_muxer_reports_an_unreachable_peer_as_a_bounded_error() {
        let started = Instant::now();
        let result = RtmpMuxer::open(
            "rtmp://127.0.0.1:1/live/strimserver-w6-av-rs-test",
            std::sync::Arc::new(crate::media::mux_rtmp::WriteDeadline::new()),
        );
        assert!(result.is_err(), "an unreachable RTMP peer cannot be opened");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the RTMP connect path must be bounded"
        );
    }

    #[test]
    fn cuda_device_constructs_or_reports_the_missing_gpu() {
        // The build host may not expose a CUDA device; the wrapper must either
        // own a device or surface a real libav error, never panic.
        match HwDevice::cuda(None) {
            Ok(device) => drop(device),
            Err(error) => assert!(
                error.code < 0,
                "a failed CUDA probe must carry a libav error code"
            ),
        }
    }
}
