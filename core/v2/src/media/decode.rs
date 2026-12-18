use core::ffi::c_int;

use crate::ffi::av::{
    AVERROR_EAGAIN, AVERROR_EOF, AV_CODEC_FLAG2_SHOW_ALL, AV_CODEC_FLAG_LOW_DELAY,
    AV_CODEC_FLAG_OUTPUT_CORRUPT, AV_EF_IGNORE_ERR, AV_NOPTS_VALUE, AV_PIX_FMT_CUDA,
    AV_PIX_FMT_YUV420P, AVRational,
};
use crate::media::av::{AvError, Frame, Packet, SourceId, VideoFrame};

pub const CUVID_DECODER_NAME: &str = "hevc_cuvid";
pub const SOFTWARE_DECODER_NAME: &str = "hevc";
pub const INPUT_TIME_BASE: AVRational = AVRational { num: 1, den: 90_000 };
pub const DECODE_ERROR_WINDOW_US: i64 = 2_000_000;

pub const AUDIO_LIVENESS_WINDOW_US: i64 = DECODE_ERROR_WINDOW_US;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Stalled { silent_for_us: i64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioLivenessTracker {
    reference_us: Option<i64>,
    stalled: bool,
}

impl AudioLivenessTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn note_frame(&mut self, media_time_us: i64) {
        self.reference_us = Some(media_time_us.max(0));
        self.stalled = false;
    }

    pub fn observe_media(&mut self, media_time_us: i64) -> Liveness {
        let Some(reference) = self.reference_us else {
            self.reference_us = Some(media_time_us.max(0));
            return Liveness::Alive;
        };
        let now = media_time_us.max(0);
        if now < reference {
            self.reference_us = Some(now);
            self.stalled = false;
            return Liveness::Alive;
        }
        let silent_for_us = now.saturating_sub(reference);
        if silent_for_us > AUDIO_LIVENESS_WINDOW_US && !self.stalled {
            self.stalled = true;
            return Liveness::Stalled { silent_for_us };
        }
        Liveness::Alive
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecoderKind {
    Cuvid,
    Software,
}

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

    pub fn uses_cuda(&self) -> bool {
        self.pixel_format == AV_PIX_FMT_CUDA
    }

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

    pub fn codec_flags2(&self) -> c_int {
        if self.show_all {
            AV_CODEC_FLAG2_SHOW_ALL
        } else {
            0
        }
    }

    pub fn error_recognition(&self) -> c_int {
        if self.ignore_errors {
            AV_EF_IGNORE_ERR
        } else {
            0
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeAction {
    Continue,
    Restart,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeErrorTracker {
    window_start_us: Option<i64>,
    last_error_us: Option<i64>,
    error_count: u64,
    total_errors: u64,
    success_count: u64,
}

impl DecodeErrorTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_error(&mut self, media_time_us: i64) -> DecodeAction {
        let now = media_time_us.max(0);
        let start = match (self.window_start_us, self.last_error_us) {
            (Some(start), Some(last))
                if now >= start && now.saturating_sub(last) <= DECODE_ERROR_WINDOW_US =>
            {
                start
            }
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

    pub fn record_success(&mut self) {
        self.success_count = self.success_count.saturating_add(1);
    }

    pub fn reset(&mut self) {
        self.window_start_us = None;
        self.last_error_us = None;
        self.error_count = 0;
    }

    pub fn errors(&self) -> u64 {
        self.error_count
    }

    pub fn total_errors(&self) -> u64 {
        self.total_errors
    }

    pub fn successes(&self) -> u64 {
        self.success_count
    }
}

pub fn timestamp_us(ts: i64, time_base: AVRational) -> Option<i64> {
    if ts == AV_NOPTS_VALUE || time_base.num <= 0 || time_base.den <= 0 {
        return None;
    }
    let numerator = (ts as i128) * (time_base.num as i128) * 1_000_000;
    let denominator = time_base.den as i128;
    Some((numerator / denominator).clamp(i64::MIN as i128, i64::MAX as i128) as i64)
}

pub fn frame_input_pts_us(frame: &Frame) -> i64 {
    let ts = if frame.pts() != AV_NOPTS_VALUE {
        frame.pts()
    } else {
        frame.pkt_dts()
    };
    timestamp_us(ts, frame.time_base()).unwrap_or(0)
}

pub fn packet_media_time_us(packet: &Packet) -> i64 {
    let ts = if packet.pts() != AV_NOPTS_VALUE {
        packet.pts()
    } else {
        packet.dts()
    };
    timestamp_us(ts, packet.time_base()).unwrap_or(0)
}

pub trait VideoDecoder {
    fn send_packet(&mut self, packet: &Packet) -> Result<(), AvError>;
    fn receive_frame(&mut self) -> Result<Option<Frame>, AvError>;
    fn flush(&mut self);
}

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
    pub fn decode_enter_ns(&self) -> u64 {
        self.send_enter_ns
    }

    pub fn decode_exit_ns(&self) -> u64 {
        if self.receive_exit_ns != 0 {
            self.receive_exit_ns
        } else {
            self.send_exit_ns
        }
    }

    pub fn wait_ns(&self) -> u64 {
        self.receive_wait_ns
    }
}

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
#[path = "decode_test.rs"]
mod tests;
