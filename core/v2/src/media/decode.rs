//! HEVC decode policy: CUVID configuration, timestamp capture, and the
//! tolerated-error restart rule (§5.4).
//!
//! The production path reproduces `-hwaccel cuda -hwaccel_output_format cuda
//! -c:v hevc_cuvid`; the `software` build uses the plain `hevc` decoder for
//! dev/test.  Output frames are CUDA hardware frames and go straight to the
//! filter graph without a CPU transfer.
//!
//! The stage loop is written against the [`VideoDecoder`] trait so this
//! module stays free of `unsafe`: the concrete libav-backed implementation
//! lives in the safe codec wrapper layer (`ffi/**` / `media/av.rs`, CONTRACT
//! §1).  Everything here — flags, decoder selection, timestamp math, and the
//! >2 s error window — is the decode stage's policy.

use core::ffi::c_int;

use crate::ffi::av::{
    AVERROR_EAGAIN, AVERROR_EOF, AV_CODEC_FLAG2_SHOW_ALL, AV_CODEC_FLAG_LOW_DELAY,
    AV_CODEC_FLAG_OUTPUT_CORRUPT, AV_EF_IGNORE_ERR, AV_NOPTS_VALUE, AV_PIX_FMT_CUDA,
    AV_PIX_FMT_YUV420P, AVRational,
};
use crate::media::av::{AvError, Frame, Packet, SourceId, VideoFrame};

/// CUVID decoder name for the production path.
pub const CUVID_DECODER_NAME: &str = "hevc_cuvid";
/// Software decoder name used only by the `software` feature.
pub const SOFTWARE_DECODER_NAME: &str = "hevc";
/// Input stream time base is 90 kHz (§5.4).
pub const INPUT_TIME_BASE: AVRational = AVRational { num: 1, den: 90_000 };
/// Media-time window after which repeated decode errors are restartable.
pub const DECODE_ERROR_WINDOW_US: i64 = 2_000_000;

/// Which decoder backend a config describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecoderKind {
    Cuvid,
    Software,
}

/// Validated decoder configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecoderConfig {
    kind: DecoderKind,
    pixel_format: c_int,
    thread_count: c_int,
    low_delay: bool,
    output_corrupt: bool,
    show_all: bool,
    ignore_errors: bool,
}

impl DecoderConfig {
    /// Production `hevc_cuvid` on the shared CUDA device.
    pub const fn production() -> Self {
        Self {
            kind: DecoderKind::Cuvid,
            pixel_format: AV_PIX_FMT_CUDA,
            thread_count: 0,
            low_delay: true,
            output_corrupt: true,
            show_all: true,
            ignore_errors: true,
        }
    }

    /// Software-safe `hevc` decoder for the `software` feature.
    pub const fn software() -> Self {
        Self {
            kind: DecoderKind::Software,
            pixel_format: AV_PIX_FMT_YUV420P,
            thread_count: 1,
            low_delay: true,
            output_corrupt: true,
            show_all: true,
            ignore_errors: true,
        }
    }

    pub fn kind(&self) -> DecoderKind {
        self.kind
    }

    pub fn decoder_name(&self) -> &'static str {
        match self.kind {
            DecoderKind::Cuvid => CUVID_DECODER_NAME,
            DecoderKind::Software => SOFTWARE_DECODER_NAME,
        }
    }

    pub fn pixel_format(&self) -> c_int {
        self.pixel_format
    }

    pub fn thread_count(&self) -> c_int {
        self.thread_count
    }

    /// Whether this config consumes the shared CUDA device.
    pub fn uses_cuda(&self) -> bool {
        self.pixel_format == AV_PIX_FMT_CUDA
    }

    /// The `AV_CODEC_FLAG_*` bits to OR into `AVCodecContext.flags`.
    pub fn codec_flags(&self) -> c_int {
        let mut flags = 0;
        if self.low_delay {
            flags |= AV_CODEC_FLAG_LOW_DELAY;
        }
        if self.output_corrupt {
            flags |= AV_CODEC_FLAG_OUTPUT_CORRUPT;
        }
        flags
    }

    /// The `AV_CODEC_FLAG2_*` bits to OR into `AVCodecContext.flags2`.
    pub fn codec_flags2(&self) -> c_int {
        if self.show_all {
            AV_CODEC_FLAG2_SHOW_ALL
        } else {
            0
        }
    }

    /// The `err_recognition` mask.
    pub fn error_recognition(&self) -> c_int {
        if self.ignore_errors {
            AV_EF_IGNORE_ERR
        } else {
            0
        }
    }
}

/// What the decode loop should do after a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeAction {
    /// Keep decoding; the error (if any) was tolerated.
    Continue,
    /// The task exceeded the tolerated-error window and is restartable.
    Restart,
}

/// Tracks decode errors against *media* time, not wall time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeErrorTracker {
    window_start_us: Option<i64>,
    last_error_us: Option<i64>,
    error_count: u64,
    /// Monotonic lifetime count of recorded errors; never reset by a new burst
    /// or a decoder restart, so drop metrics count every error (D-18).
    total_errors: u64,
    success_count: u64,
}

impl DecodeErrorTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a decode error at `media_time_us`.
    pub fn record_error(&mut self, media_time_us: i64) -> DecodeAction {
        let now = media_time_us.max(0);
        let start = match (self.window_start_us, self.last_error_us) {
            (Some(start), Some(last))
                if now >= start && now.saturating_sub(last) <= DECODE_ERROR_WINDOW_US =>
            {
                start
            }
            // A first error, a backward jump, or a quiet gap longer than the
            // window starts a fresh burst.
            _ => {
                self.window_start_us = Some(now);
                self.error_count = 0;
                now
            }
        };
        self.last_error_us = Some(now);
        self.error_count = self.error_count.saturating_add(1);
        self.total_errors = self.total_errors.saturating_add(1);
        if self.error_count >= 2 && now.saturating_sub(start) > DECODE_ERROR_WINDOW_US {
            return DecodeAction::Restart;
        }
        DecodeAction::Continue
    }

    /// Record a successfully decoded frame.
    pub fn record_success(&mut self) {
        self.success_count = self.success_count.saturating_add(1);
    }

    /// Forget the current error window, e.g. after a decoder restart.
    pub fn reset(&mut self) {
        self.window_start_us = None;
        self.last_error_us = None;
        self.error_count = 0;
    }

    pub fn errors(&self) -> u64 {
        self.error_count
    }

    /// Lifetime error count, unaffected by burst resets and [`Self::reset`].
    pub fn total_errors(&self) -> u64 {
        self.total_errors
    }

    pub fn successes(&self) -> u64 {
        self.success_count
    }
}

/// Convert a stream timestamp to microseconds, or `None` for `AV_NOPTS_VALUE`.
pub fn timestamp_us(ts: i64, time_base: AVRational) -> Option<i64> {
    if ts == AV_NOPTS_VALUE || time_base.num <= 0 || time_base.den <= 0 {
        return None;
    }
    let numerator = (ts as i128) * (time_base.num as i128) * 1_000_000;
    let denominator = time_base.den as i128;
    Some((numerator / denominator).clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

/// Input timestamp for a decoded frame.
///
/// The design asks for `best_effort_timestamp` with a `pts` fallback.  The
/// safe `Frame` surface exposes `pts`/`pkt_dts`; use `pts` first and
/// `pkt_dts` only when `pts` is unset, matching the fallback intent without
/// reading raw struct layout.
pub fn frame_input_pts_us(frame: &Frame) -> i64 {
    let ts = if frame.pts() != AV_NOPTS_VALUE {
        frame.pts()
    } else {
        frame.pkt_dts()
    };
    timestamp_us(ts, frame.time_base()).unwrap_or(0)
}

/// Packet media time used to age decode errors.
pub fn packet_media_time_us(packet: &Packet) -> i64 {
    let ts = if packet.pts() != AV_NOPTS_VALUE {
        packet.pts()
    } else {
        packet.dts()
    };
    timestamp_us(ts, packet.time_base()).unwrap_or(0)
}

/// The decoder operations the stage loop needs.
///
/// Implemented by the safe codec wrapper; all libav calls stay behind it.
pub trait VideoDecoder {
    /// Submit one demuxed packet. `Err` carries the libav failure.
    fn send_packet(&mut self, packet: &Packet) -> Result<(), AvError>;
    /// Pull one decoded frame, or `Ok(None)` on `EAGAIN`/`EOF`.
    fn receive_frame(&mut self) -> Result<Option<Frame>, AvError>;
    /// Flush buffered frames (`avcodec_flush_buffers`).
    fn flush(&mut self);
}

/// Split timing for one `decode_packet` call.
///
/// `send_*` covers `send_packet`; the receive fields cover every
/// `receive_frame` call made by the drain.  The decode stage span is
/// `send_enter_ns -> receive_exit_ns`, and [`Self::wait_ns`] is the total time
/// spent blocked in `receive_frame`, kept separate from submit time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeTiming {
    pub send_enter_ns: u64,
    pub send_exit_ns: u64,
    pub receive_enter_ns: u64,
    pub receive_exit_ns: u64,
    pub receive_wait_ns: u64,
    pub frames: u64,
}

impl DecodeTiming {
    /// Stage enter: the first `send_packet` call.
    pub fn decode_enter_ns(&self) -> u64 {
        self.send_enter_ns
    }

    /// Stage exit: the last `receive_frame` exit, or the send exit when the
    /// decoder produced no receive calls (error/EAGAIN-only path).
    pub fn decode_exit_ns(&self) -> u64 {
        if self.receive_exit_ns != 0 {
            self.receive_exit_ns
        } else {
            self.send_exit_ns
        }
    }

    /// Total time blocked inside `receive_frame`.
    pub fn wait_ns(&self) -> u64 {
        self.receive_wait_ns
    }
}

/// Send one packet and drain every frame it produces into `out`.
///
/// A per-packet error is tolerated and counted; when the error span exceeds
/// [`DECODE_ERROR_WINDOW_US`] the caller should restart the decode task.
pub fn decode_packet<D: VideoDecoder + ?Sized>(
    decoder: &mut D,
    packet: &Packet,
    source: SourceId,
    generation: u64,
    tracker: &mut DecodeErrorTracker,
    out: &mut Vec<VideoFrame>,
) -> DecodeAction {
    let mut timing = DecodeTiming::default();
    decode_packet_timed(
        decoder,
        packet,
        source,
        generation,
        tracker,
        out,
        &mut timing,
        &mut crate::telemetry::monotonic_ns,
    )
}

/// [`decode_packet`] with split send/receive timing and an injectable clock.
pub fn decode_packet_timed<D: VideoDecoder + ?Sized, F: FnMut() -> u64 + ?Sized>(
    decoder: &mut D,
    packet: &Packet,
    source: SourceId,
    generation: u64,
    tracker: &mut DecodeErrorTracker,
    out: &mut Vec<VideoFrame>,
    timing: &mut DecodeTiming,
    now: &mut F,
) -> DecodeAction {
    *timing = DecodeTiming::default();
    let media_time_us = packet_media_time_us(packet);

    timing.send_enter_ns = now();
    let first = decoder.send_packet(packet);
    timing.send_exit_ns = now();
    if let Err(err) = first {
        if err.code != AVERROR_EAGAIN {
            return tracker.record_error(media_time_us);
        }
        let drained = drain_frames(
            decoder,
            source,
            generation,
            tracker,
            out,
            media_time_us,
            timing,
            now,
        );
        if drained == DecodeAction::Restart {
            return drained;
        }
        let retry = decoder.send_packet(packet);
        timing.send_exit_ns = now();
        if let Err(retry) = retry {
            if retry.code != AVERROR_EAGAIN {
                return tracker.record_error(media_time_us);
            }
        }
    }
    drain_frames(
        decoder,
        source,
        generation,
        tracker,
        out,
        media_time_us,
        timing,
        now,
    )
}

#[allow(clippy::too_many_arguments)]
fn drain_frames<D: VideoDecoder + ?Sized, F: FnMut() -> u64 + ?Sized>(
    decoder: &mut D,
    source: SourceId,
    generation: u64,
    tracker: &mut DecodeErrorTracker,
    out: &mut Vec<VideoFrame>,
    media_time_us: i64,
    timing: &mut DecodeTiming,
    now: &mut F,
) -> DecodeAction {
    loop {
        let receive_enter = now();
        let received = decoder.receive_frame();
        let receive_exit = now();
        if timing.receive_enter_ns == 0 {
            timing.receive_enter_ns = receive_enter;
        }
        timing.receive_exit_ns = receive_exit;
        timing.receive_wait_ns = timing
            .receive_wait_ns
            .saturating_add(receive_exit.saturating_sub(receive_enter));
        match received {
            Ok(Some(frame)) => {
                timing.frames += 1;
                tracker.record_success();
                let input_pts_us = frame_input_pts_us(&frame);
                let key = frame.is_key();
                out.push(VideoFrame::new(
                    frame,
                    source,
                    generation,
                    input_pts_us,
                    key,
                ));
            }
            Ok(None) => return DecodeAction::Continue,
            Err(err) if err.code == AVERROR_EAGAIN || err.code == AVERROR_EOF => {
                return DecodeAction::Continue;
            }
            Err(_) => return tracker.record_error(media_time_us),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ScriptedDecoder {
        receives: usize,
    }

    impl VideoDecoder for ScriptedDecoder {
        fn send_packet(&mut self, _packet: &Packet) -> Result<(), AvError> {
            Ok(())
        }

        fn receive_frame(&mut self) -> Result<Option<Frame>, AvError> {
            self.receives += 1;
            Ok(None)
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn decode_timing_splits_send_from_each_receive_block() {
        use std::collections::VecDeque;

        let mut clock = VecDeque::from([10u64, 20, 30, 40]);
        let mut now = move || clock.pop_front().expect("scripted tick");
        let mut decoder = ScriptedDecoder { receives: 0 };
        let mut tracker = DecodeErrorTracker::new();
        let mut out = Vec::new();
        let packet = Packet::new_with_payload(16, 9000, 9000, true).expect("packet");
        let mut timing = DecodeTiming::default();

        let action = decode_packet_timed(
            &mut decoder,
            &packet,
            SourceId::Live,
            1,
            &mut tracker,
            &mut out,
            &mut timing,
            &mut now,
        );

        assert_eq!(action, DecodeAction::Continue);
        assert_eq!(decoder.receives, 1);
        assert_eq!(timing.send_enter_ns, 10);
        assert_eq!(timing.send_exit_ns, 20);
        assert_eq!(timing.receive_enter_ns, 30);
        assert_eq!(timing.receive_exit_ns, 40);
        assert_eq!(timing.receive_wait_ns, 10, "one 10 ns receive block");
        assert_eq!(timing.decode_enter_ns(), 10);
        assert_eq!(timing.decode_exit_ns(), 40);
    }

    /// D-18: a new error burst resets the windowed `errors()` count but the
    /// lifetime total keeps counting, so drop metrics never lose the first
    /// error of a burst.
    #[test]
    fn total_errors_spans_burst_resets_and_decoder_restarts() {
        let mut tracker = DecodeErrorTracker::new();
        assert_eq!(tracker.record_error(0), DecodeAction::Continue);
        assert_eq!(tracker.errors(), 1);
        assert_eq!(tracker.total_errors(), 1);

        // A quiet gap longer than the window starts a fresh burst.
        assert_eq!(
            tracker.record_error(DECODE_ERROR_WINDOW_US + 1_000_000),
            DecodeAction::Continue
        );
        assert_eq!(tracker.errors(), 1, "the burst count restarts");
        assert_eq!(tracker.total_errors(), 2, "the total keeps both errors");

        tracker.reset();
        assert_eq!(tracker.errors(), 0);
        assert_eq!(
            tracker.total_errors(),
            2,
            "a decoder restart must not erase the lifetime total"
        );
    }
}
