//! Safe encoder wrapper (`Encoder`, CONTRACT §2).
//!
//! Owns one `AVCodecContext`, exposes the trimmed-down configuration the
//! pipeline uses, and never lets a raw pointer escape.  Named options go
//! through `av_opt_set` with `AV_OPT_SEARCH_CHILDREN` (NVENC private options);
//! fields without a stable option name go through `av_shim.c` setters.

use core::ptr::NonNull;
use std::ffi::CString;

use crate::media::av::{AvError, Frame, Packet};
use crate::media::dts_gen::VideoDtsGen;
use crate::media::video_ledger::{LedgerDecision, VideoLedgerCounters, VideoPacketLedger};

use super::{
    av_opt_set, av_rescale_q, avcodec_alloc_context3, avcodec_find_encoder_by_name,
    avcodec_free_context,
    avcodec_open2, avcodec_receive_packet, avcodec_send_frame, avcodec_flush_buffers,
    strim_avctx_attach_hw_frames, strim_avctx_set_bit_rate, strim_avctx_set_channel_layout,
    strim_avctx_set_err_recognition, strim_avctx_set_flags, strim_avctx_set_flags2,
    strim_avctx_set_frame_size, strim_avctx_set_framerate, strim_avctx_set_global_header,
    strim_avctx_codec_caps, strim_avctx_codec_reorder_capable, strim_avctx_has_b_frames,
    strim_avctx_set_gop_size, strim_avctx_set_height, strim_avctx_set_max_b_frames,
    strim_avctx_set_pix_fmt, strim_avctx_set_profile, strim_avctx_set_rc_buffer_size,
    strim_avctx_set_rc_max_rate, strim_avctx_set_rc_min_rate, strim_avctx_set_sample_fmt,
    strim_avctx_set_sample_rate, strim_avctx_set_time_base, strim_avctx_set_width, AVCodec,
    AVCodecContext, AVDictionary, AVERROR_EAGAIN, AVERROR_EOF, AVERROR_EINVAL, AVERROR_ENOMEM,
    AV_CODEC_CAP_ENCODER_FLUSH, AV_OPT_SEARCH_CHILDREN, AVRational, AV_NOPTS_VALUE,
};

use super::hw::HwDevice;

/// An opened libav encoder.
pub struct Encoder {
    ctx: NonNull<AVCodecContext>,
    codec: *const AVCodec,
    pub(crate) time_base: Option<AVRational>,
    frame_rate: Option<AVRational>,
    /// Per-session decode-order DTS generator, enabled for video only (D90).
    ///
    /// This lives for the whole encoder/media session.  It must not be reset
    /// when libav buffers are flushed at an epoch boundary; see
    /// [`Encoder::flush`] and [`Encoder::reset_video_dts`] (D91).
    video_dts: Option<VideoDtsGen>,
    /// App-authoritative submitted/accepted PTS ledger for video packets (D92).
    video_ledger: Option<VideoPacketLedger>,
    /// Whether the one-shot non-increasing input PTS error has been logged.
    video_dts_input_warned: bool,
    opened: bool,
}

impl Encoder {
    /// Find `name` (e.g. `h264_nvenc`, `libfdk_aac`) and allocate a context.
    pub fn new(name: &str) -> Result<Self, AvError> {
        let name = CString::new(name)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "avcodec_find_encoder_by_name"))?;
        // SAFETY: `name` is a live NUL-terminated string; libav returns a
        // borrowed codec descriptor or NULL.
        let codec = unsafe { avcodec_find_encoder_by_name(name.as_ptr()) };
        if codec.is_null() {
            return Err(AvError::new(
                AVERROR_EINVAL,
                "avcodec_find_encoder_by_name",
            ));
        }
        // SAFETY: `codec` is live; the new context is owned here.
        let ctx = unsafe { avcodec_alloc_context3(codec) };
        let ctx = NonNull::new(ctx)
            .ok_or(AvError::new(AVERROR_ENOMEM, "avcodec_alloc_context3"))?;
        Ok(Self {
            ctx,
            codec,
            time_base: None,
            frame_rate: None,
            video_dts: None,
            video_ledger: None,
            video_dts_input_warned: false,
            opened: false,
        })
    }

    /// Bind a hardware device reference (encoders that need one).
    pub fn attach_hw(&mut self, hw: &HwDevice) -> Result<(), AvError> {
        // SAFETY: both pointers are live; the shim adds its own reference.
        let rc = unsafe { super::strim_avctx_set_hw_device_ctx(self.ctx.as_ptr(), hw.as_ptr()) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_hw_device_ctx"));
        }
        Ok(())
    }

    /// Allocate a CUDA frames context from `hw` and attach it to the encoder.
    ///
    /// NVENC rejects an `AV_PIX_FMT_CUDA` input when only `hw_device_ctx` is
    /// set; it also requires a matching `AVHWFramesContext`.
    pub fn attach_hw_frames(
        &mut self,
        hw: &HwDevice,
        format: i32,
        sw_format: i32,
        width: i32,
        height: i32,
    ) -> Result<(), AvError> {
        // SAFETY: all pointers are live; the shim allocates its own frames
        // context and attaches a reference to the codec context.
        let rc = unsafe {
            strim_avctx_attach_hw_frames(
                self.ctx.as_ptr(),
                hw.as_ptr(),
                format,
                sw_format,
                width,
                height,
            )
        };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_attach_hw_frames"));
        }
        Ok(())
    }

    /// Request `AV_CODEC_FLAG_GLOBAL_HEADER` so FLV receives avcC/ASC.
    pub fn set_global_header(&mut self) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_global_header(self.ctx.as_ptr()) };
        self.setter(rc, "strim_avctx_set_global_header")
    }

    /// Whether the global-header flag is set (regression check for D66).
    pub fn has_global_header(&self) -> bool {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let flags = unsafe { super::strim_avctx_get_flags(self.ctx.as_ptr()) };
        flags & super::AV_CODEC_FLAG_GLOBAL_HEADER != 0
    }

    /// Read an integer private option from the encoder (regression checks).
    pub fn option_int(&self, key: &str) -> Result<i64, AvError> {
        let key = CString::new(key)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "av_opt_get_int"))?;
        let mut value: i64 = 0;
        // SAFETY: `key` outlives the call, `value` is writable, and `self.ctx`
        // is live.
        let rc = unsafe {
            super::strim_avcodec_opt_get_int(self.ctx.as_ptr(), key.as_ptr(), &mut value)
        };
        if rc < 0 {
            return Err(AvError::new(rc, "av_opt_get_int"));
        }
        Ok(value)
    }

    /// Whether an `AVHWFramesContext` is attached (regression check for D60).
    pub fn has_hw_frames_ctx(&self) -> bool {
        // SAFETY: `self.ctx` is live; the shim borrows the field.
        unsafe { !super::strim_avctx_get_hw_frames_ctx(self.ctx.as_ptr()).is_null() }
    }

    /// Set a named codec option before [`Encoder::open`].
    pub fn set_option(&mut self, key: &str, value: &str) -> Result<(), AvError> {
        let key = CString::new(key)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "av_opt_set"))?;
        let value = CString::new(value)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "av_opt_set"))?;
        // SAFETY: `self.ctx` is a live AVClass; the strings outlive the call.
        let rc = unsafe {
            av_opt_set(
                self.ctx.as_ptr().cast(),
                key.as_ptr(),
                value.as_ptr(),
                AV_OPT_SEARCH_CHILDREN,
            )
        };
        if rc < 0 {
            return Err(AvError::new(rc, "av_opt_set"));
        }
        Ok(())
    }

    fn setter(
        &mut self,
        rc: i32,
        operation: &'static str,
    ) -> Result<(), AvError> {
        if rc < 0 {
            Err(AvError::new(rc, operation))
        } else {
            Ok(())
        }
    }

    /// Set the encoder time base (also remembered for stream setup).
    pub fn set_time_base(&mut self, time_base: AVRational) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_time_base(self.ctx.as_ptr(), time_base) };
        self.setter(rc, "strim_avctx_set_time_base")?;
        self.time_base = Some(time_base);
        Ok(())
    }

    /// Set the encoder frame rate.
    pub fn set_frame_rate(&mut self, frame_rate: AVRational) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_framerate(self.ctx.as_ptr(), frame_rate) };
        self.setter(rc, "strim_avctx_set_framerate")?;
        self.frame_rate = Some(frame_rate);
        Ok(())
    }

    /// Set the input pixel format.
    pub fn set_pixel_format(&mut self, format: i32) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_pix_fmt(self.ctx.as_ptr(), format) };
        self.setter(rc, "strim_avctx_set_pix_fmt")
    }

    /// Set the coded frame dimensions.
    pub fn set_dimensions(&mut self, width: i32, height: i32) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_width(self.ctx.as_ptr(), width) };
        self.setter(rc, "strim_avctx_set_width")?;
        // SAFETY: as above.
        let rc = unsafe { strim_avctx_set_height(self.ctx.as_ptr(), height) };
        self.setter(rc, "strim_avctx_set_height")
    }

    /// Set the target bit rate and optional rate-control envelope.
    pub fn set_bit_rate(
        &mut self,
        bit_rate: i64,
        max_rate: Option<i64>,
        min_rate: Option<i64>,
        buffer_size: Option<i32>,
    ) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_bit_rate(self.ctx.as_ptr(), bit_rate) };
        self.setter(rc, "strim_avctx_set_bit_rate")?;
        if let Some(rate) = max_rate {
            // SAFETY: as above.
            let rc = unsafe { strim_avctx_set_rc_max_rate(self.ctx.as_ptr(), rate) };
            self.setter(rc, "strim_avctx_set_rc_max_rate")?;
        }
        if let Some(rate) = min_rate {
            // SAFETY: as above.
            let rc = unsafe { strim_avctx_set_rc_min_rate(self.ctx.as_ptr(), rate) };
            self.setter(rc, "strim_avctx_set_rc_min_rate")?;
        }
        if let Some(size) = buffer_size {
            // SAFETY: as above.
            let rc = unsafe { strim_avctx_set_rc_buffer_size(self.ctx.as_ptr(), size) };
            self.setter(rc, "strim_avctx_set_rc_buffer_size")?;
        }
        Ok(())
    }

    /// Set the GOP size and maximum B-frames.
    pub fn set_gop(&mut self, gop_size: i32, max_b_frames: i32) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_gop_size(self.ctx.as_ptr(), gop_size) };
        self.setter(rc, "strim_avctx_set_gop_size")?;
        // SAFETY: as above.
        let rc = unsafe { strim_avctx_set_max_b_frames(self.ctx.as_ptr(), max_b_frames) };
        self.setter(rc, "strim_avctx_set_max_b_frames")
    }

    /// Set the codec profile, flags, flags2 and error recognition.
    pub fn set_codec_flags(
        &mut self,
        profile: i32,
        flags: i32,
        flags2: i32,
        error_recognition: i32,
    ) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_profile(self.ctx.as_ptr(), profile) };
        self.setter(rc, "strim_avctx_set_profile")?;
        // SAFETY: as above.
        let rc = unsafe { strim_avctx_set_flags(self.ctx.as_ptr(), flags) };
        self.setter(rc, "strim_avctx_set_flags")?;
        // SAFETY: as above.
        let rc = unsafe { strim_avctx_set_flags2(self.ctx.as_ptr(), flags2) };
        self.setter(rc, "strim_avctx_set_flags2")?;
        // SAFETY: as above.
        let rc = unsafe { strim_avctx_set_err_recognition(self.ctx.as_ptr(), error_recognition) };
        self.setter(rc, "strim_avctx_set_err_recognition")
    }

    /// Set audio sample rate, sample format, frame size and channel layout.
    pub fn set_audio_format(
        &mut self,
        sample_rate: i32,
        sample_format: i32,
        frame_size: i32,
        channels: i32,
        channel_mask: u64,
    ) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_sample_rate(self.ctx.as_ptr(), sample_rate) };
        self.setter(rc, "strim_avctx_set_sample_rate")?;
        // SAFETY: as above.
        let rc = unsafe { strim_avctx_set_sample_fmt(self.ctx.as_ptr(), sample_format) };
        self.setter(rc, "strim_avctx_set_sample_fmt")?;
        // SAFETY: as above.
        let rc = unsafe { strim_avctx_set_frame_size(self.ctx.as_ptr(), frame_size) };
        self.setter(rc, "strim_avctx_set_frame_size")?;
        // SAFETY: as above.
        let rc =
            unsafe { strim_avctx_set_channel_layout(self.ctx.as_ptr(), channel_mask, channels) };
        self.setter(rc, "strim_avctx_set_channel_layout")
    }

    /// Open the codec.  Calling it twice is a no-op.
    pub fn open(&mut self) -> Result<(), AvError> {
        if self.opened {
            return Ok(());
        }
        let options: *mut *mut AVDictionary = core::ptr::null_mut();
        // SAFETY: context and codec are live; NULL options uses configured
        // fields and options already applied via `set_option`.
        let rc = unsafe { avcodec_open2(self.ctx.as_ptr(), self.codec, options) };
        if rc < 0 {
            return Err(AvError::new(rc, "avcodec_open2"));
        }
        self.opened = true;
        Ok(())
    }

    /// The encoder's declared `avctx->has_b_frames` after `avcodec_open2`.
    ///
    /// This is only a lower-bound reorder hint, not the real depth.  Pinned
    /// NVENC hard-codes it to 2 for any `frameIntervalP > 1` (the real depth is
    /// `frameIntervalP - 1 = max_b_frames`), and libx264 reports 1 or 2
    /// regardless of its B-frame count.  Callers must combine it with the
    /// configured B-frame depth rather than treat it as authoritative (D90).
    pub fn declared_reorder_depth(&self) -> i32 {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        unsafe { strim_avctx_has_b_frames(self.ctx.as_ptr()) }
    }

    /// Whether the codec descriptor advertises `AV_CODEC_PROP_REORDER`.
    pub fn codec_reorders(&self) -> bool {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        unsafe { strim_avctx_codec_reorder_capable(self.ctx.as_ptr()) != 0 }
    }

    /// Enable per-session DTS generation (video encoders only, D90).
    ///
    /// `delay` is the resolved reorder depth in `0..=16`; a non-reordering
    /// codec is forced to zero by [`VideoDtsGen::new`].  Call once after
    /// [`Encoder::open`].
    pub fn enable_video_dts(&mut self, delay: i32) -> Result<(), AvError> {
        let generator = VideoDtsGen::new(delay, self.codec_reorders())
            .map_err(|_| AvError::new(AVERROR_EINVAL, "VideoDtsGen::new"))?;
        self.video_dts = Some(generator);
        self.video_ledger = Some(VideoPacketLedger::new());
        Ok(())
    }

    /// Generate the DTS for one video packet, or `None` when DTS generation is
    /// not enabled for this encoder.
    pub fn fill_video_dts(&mut self, pts: i64) -> Option<i64> {
        let fallback_step = self.fallback_step();
        self.video_dts
            .as_mut()
            .map(|generator| generator.fill_pkt(pts, fallback_step))
    }

    /// Whether the session-global generator logged the non-increasing-DTS
    /// warning (regression checks for D90/D91).
    ///
    /// Test-only surface: production reads the generator's warning through its
    /// own `warned` field, never through the encoder.  The `software` arm is
    /// what the main integration test links against.
    #[cfg(any(test, feature = "software"))]
    #[doc(hidden)]
    pub fn video_dts_warned(&self) -> bool {
        self.video_dts
            .as_ref()
            .map_or(false, VideoDtsGen::warned)
    }

    /// The generator's most recently recorded input PTS, if any.
    ///
    /// Software-test diagnostic: a session-global generator keeps this value
    /// across an epoch-boundary `flush`, which is what D91 pins.
    #[cfg(feature = "software")]
    #[doc(hidden)]
    pub fn video_dts_last_input_pts(&self) -> Option<i64> {
        self.video_dts
            .as_ref()
            .and_then(VideoDtsGen::last_input_pts)
    }

    /// Record an input frame PTS on the generator's display-order timeline.
    ///
    /// `OutputRebaser` is the monotonic-clock authority, so this sequence must
    /// never decrease across an epoch boundary.  A decrease would mean the
    /// generator is being fed a per-epoch clock again (the D91 failure shape):
    /// `debug_assert!` catches it in tests and the one-shot `error!` makes it
    /// visible in release without changing the DTS output or restarting.
    fn record_pts(&mut self, pts: i64) {
        let Some(generator) = self.video_dts.as_mut() else {
            return;
        };
        if pts == AV_NOPTS_VALUE {
            return;
        }
        if let Some(previous) = generator.last_input_pts() {
            if pts < previous {
                debug_assert!(
                    pts >= previous,
                    "video input pts {pts} decreased from {previous}: the session-global \
                     generator must consume a monotonic rebased timeline"
                );
                if !self.video_dts_input_warned {
                    self.video_dts_input_warned = true;
                    log::error!(
                        target: "media",
                        "video input pts {pts} decreased from {previous}; the DTS generator \
                         expects the rebaser's globally monotonic timeline"
                    );
                }
            }
        }
        generator.record_pts(pts);
    }

    /// Submit one frame; `None` sends a flush frame.
    pub fn send_frame(&mut self, frame: Option<&Frame>) -> Result<(), AvError> {
        let frame_ptr = frame.map_or(core::ptr::null(), |frame| frame.as_ptr());
        // SAFETY: `frame_ptr` is either NULL (flush) or a live borrowed frame;
        // the encoder copies what it needs before returning.
        let rc = unsafe { avcodec_send_frame(self.ctx.as_ptr(), frame_ptr) };
        if rc < 0 {
            // The frame was not accepted (e.g. EAGAIN): commit nothing, so the
            // PTS generator and packet ledger stay in step with the encoder.
            return Err(AvError::new(rc, "avcodec_send_frame"));
        }
        if let Some(frame) = frame {
            self.record_pts(frame.pts());
            if let Some(ledger) = self.video_ledger.as_mut() {
                ledger.submit(frame.pts());
            }
        }
        Ok(())
    }

    /// The encoder time-base tick for one frame, matching `dts_gen_step`:
    /// `av_rescale_q(1, framerate, time_base)`, or 1 when unknown.
    fn fallback_step(&self) -> i64 {
        let (Some(frame_rate), Some(time_base)) = (self.frame_rate, self.time_base) else {
            return 1;
        };
        if frame_rate.num <= 0
            || frame_rate.den <= 0
            || time_base.num <= 0
            || time_base.den <= 0
        {
            return 1;
        }
        // Match `dts_gen_step`: `av_rescale_q(1, {framerate.den, framerate.num},
        // time_base)` with near-infinite rounding, not integer truncation.
        let frame_duration = AVRational {
            num: frame_rate.den,
            den: frame_rate.num,
        };
        // SAFETY: `av_rescale_q` is pure arithmetic over value-type rationals.
        let step = unsafe { av_rescale_q(1, frame_duration, time_base) };
        if step > 0 {
            step
        } else {
            1
        }
    }

    /// Pull one encoded packet, or `None` on `EAGAIN`/`EOF`.
    pub fn receive_packet(&mut self) -> Result<Option<Packet>, AvError> {
        let mut packet = Packet::new()?;
        // SAFETY: `packet` owns a live AVPacket and `self.ctx` is open.
        let rc = unsafe { avcodec_receive_packet(self.ctx.as_ptr(), packet.as_mut_ptr()) };
        if rc == 0 {
            return Ok(Some(packet));
        }
        if rc == AVERROR_EAGAIN || rc == AVERROR_EOF {
            return Ok(None);
        }
        Err(AvError::new(rc, "avcodec_receive_packet"))
    }

    /// Drop buffered packets and frames (`avcodec_flush_buffers`).
    ///
    /// The video DTS generator is intentionally **not** reset here.  It lives
    /// for the whole encoder/media session and consumes the `OutputRebaser`'s
    /// globally monotonic PTS across epoch boundaries; resetting it reseeds the
    /// window from a mid-epoch packet PTS and reintroduces non-monotonic DTS
    /// (D91).  This diverges from upstream's `ff_dts_gen_reset`-on-flush
    /// lifecycle; use [`Encoder::reset_video_dts`] for a deliberate true-clock
    /// restart.
    pub fn flush(&mut self) {
        // A wrapper that was never opened has no codec state to flush; calling
        // into libav here would be a use of an unopened context.
        if !self.opened {
            return;
        }
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        unsafe { avcodec_flush_buffers(self.ctx.as_ptr()) };
    }

    /// Drop the video DTS generator's recorded timeline, keeping its delay.
    ///
    /// The session-global contract (D91) requires one generator for the
    /// encoder/media-session lifetime.  Production calls this exactly once per
    /// media run, from `begin_media_run` at the start of `run_media`, because
    /// each run owns a fresh `OutputRebaser`/mux session whose clock restarts at
    /// zero even though the encoder is reused across supervisor restarts.  It
    /// must **not** be called from [`Encoder::flush`] or `reset_epoch`; the
    /// in-run epoch boundaries keep the same monotonic clock.
    pub fn reset_video_dts(&mut self) {
        if let Some(generator) = self.video_dts.as_mut() {
            generator.reset();
        }
        self.video_dts_input_warned = false;
    }

    /// Classify one encoded video packet against the submitted timeline (D92).
    pub fn classify_video_packet(
        &mut self,
        pts: i64,
        size: usize,
        is_key: bool,
    ) -> LedgerDecision {
        self.video_ledger
            .as_mut()
            .map_or(LedgerDecision::Accept, |ledger| {
                ledger.classify(pts, size, is_key)
            })
    }

    /// Borrow the video packet ledger for diagnostics/invariant checks.
    pub fn video_ledger(&self) -> Option<&VideoPacketLedger> {
        self.video_ledger.as_ref()
    }

    pub fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger> {
        self.video_ledger.as_mut()
    }

    /// Snapshot the ledger counters for the stop log.
    pub fn video_ledger_counters(&self) -> VideoLedgerCounters {
        self.video_ledger
            .as_ref()
            .map_or_else(VideoLedgerCounters::default, VideoPacketLedger::counters)
    }

    /// Drop the recorded video packet timeline.  Called only by the run-start
    /// function together with [`Encoder::reset_video_dts`] (D92).
    pub fn reset_video_ledger(&mut self) {
        if let Some(ledger) = self.video_ledger.as_mut() {
            ledger.reset();
        }
    }

    /// Whether this codec advertises `AV_CODEC_CAP_ENCODER_FLUSH`.
    ///
    /// Only such an encoder may be sent EOS for a tail drain; a codec without
    /// the capability is reused across runs and could never be restarted after
    /// EOS (D95).
    pub fn advertises_encoder_flush(&self) -> bool {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let capabilities = unsafe { strim_avctx_codec_caps(self.ctx.as_ptr()) };
        capabilities & AV_CODEC_CAP_ENCODER_FLUSH != 0
    }

    /// Drop any packet queued by a previous run before the next mux session.
    ///
    /// Only codecs advertising `AV_CODEC_CAP_ENCODER_FLUSH` can be flushed
    /// with `send_frame(NULL)`; for the pinned NVENC the flush also resets its
    /// timestamp list but leaves already-encoded surfaces queued, so the
    /// receive loop must run until it drains before `avcodec_flush_buffers`.
    /// Codecs without the capability (the software `mpeg4` test vehicle) are
    /// left untouched; the run-start ledger reset then drops any packet with a
    /// previous run's PTS as a second line of defense.
    pub fn discard_pending(&mut self) {
        // Never drive an unopened codec: `avcodec_send_frame(NULL)` on a
        // context that was not successfully opened is undefined.
        if !self.opened {
            return;
        }
        if !self.advertises_encoder_flush() {
            return;
        }
        // A previous run may have ended with a graceful-stop EOS, leaving the
        // codec in its draining/EOF state.  `avcodec_send_frame(NULL)` can then
        // return `AVERROR_EOF`; the result is deliberately ignored here and
        // `avcodec_flush_buffers` below returns the codec to a usable state
        // (D95).
        // SAFETY: a NULL frame is libav's documented flush sentinel.
        unsafe { avcodec_send_frame(self.ctx.as_ptr(), core::ptr::null()) };
        loop {
            let Ok(mut packet) = Packet::new() else {
                break;
            };
            // SAFETY: `packet` owns a live AVPacket and `self.ctx` is open.
            let rc =
                unsafe { avcodec_receive_packet(self.ctx.as_ptr(), packet.as_mut_ptr()) };
            if rc != 0 {
                break;
            }
            // Dropped: we never look at its PTS.
        }
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        unsafe { avcodec_flush_buffers(self.ctx.as_ptr()) };
    }

    /// Borrow the context for the muxer's `AVCodecParameters` copy.
    pub(crate) fn context(&self) -> *mut AVCodecContext {
        self.ctx.as_ptr()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let mut ctx = self.ctx.as_ptr();
        // SAFETY: we own the context exactly once; `avcodec_free_context`
        // NULLs the local pointer.
        unsafe { avcodec_free_context(&mut ctx) };
        self.opened = false;
    }
}

// SAFETY: the context is uniquely owned and may move between threads.
unsafe impl Send for Encoder {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::av::{av_frame_get_buffer, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P};

    /// D90 wiring: `send_frame` records each input frame's display-order PTS
    /// and `fill_video_dts` generates the decode-order DTS from that timeline.
    /// D91 updated the post-flush half: the generator is session-global, so a
    /// flush must **not** reseed the timeline.
    #[test]
    fn d90_encoder_records_input_pts_and_generates_decode_order_dts() {
        let mut encoder = Encoder::new("mpeg4").expect("mpeg4 is linked");
        encoder
            .set_pixel_format(AV_PIX_FMT_YUV420P)
            .expect("mpeg4 accepts yuv420p");
        encoder.set_dimensions(64, 64).expect("dimensions");
        encoder
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("time base");
        encoder
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        encoder
            .set_bit_rate(500_000, None, None, None)
            .expect("bit rate");
        encoder.set_gop(12, 0).expect("gop");
        encoder.open().expect("mpeg4 opens");
        encoder
            .enable_video_dts(2)
            .expect("reorder depth 2 is valid");

        let mut generated = Vec::new();
        for pts in 0..5 {
            let mut frame = Frame::new().expect("frame alloc");
            let rc = unsafe {
                let raw = frame.as_mut_ptr();
                (*raw).format = AV_PIX_FMT_YUV420P;
                (*raw).width = 64;
                (*raw).height = 64;
                (*raw).pts = pts;
                (*raw).pict_type = AV_PICTURE_TYPE_I;
                av_frame_get_buffer(raw, 0)
            };
            assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
            encoder.send_frame(Some(&frame)).expect("frame accepted");
            while let Some(packet) = encoder.receive_packet().expect("receive packet") {
                let dts = encoder
                    .fill_video_dts(packet.pts())
                    .expect("DTS generation is enabled");
                generated.push(dts);
            }
        }
        assert_eq!(
            generated,
            vec![-2, -1, 0, 1, 2],
            "the encoder must record input PTS and fill the exact decode DTS"
        );

        encoder.send_frame(None).expect("flush frame accepted");
        // Drain (and discard) any flush packet so the generator's window below
        // reflects only the five recorded/output PTS values above.
        while encoder.receive_packet().expect("receive packet").is_some() {}
        encoder.flush();
        // D91 session-global contract: the flush dropped libav buffers but kept
        // the generator's decode-order window (`[2, 3, 4]` after the five PTS
        // above).  The next fill therefore continues at 3, not the 8 a reset
        // would produce by reseeding around PTS 10.
        assert_eq!(encoder.fill_video_dts(10), Some(3));
        assert_eq!(encoder.fill_video_dts(11), Some(4));
    }

    /// D91 structural regression: `Encoder::flush` must not reset the video DTS
    /// generator.  A reset would reseed the window from the post-flush packet
    /// PTS (8), while the session-global timeline continues from the existing
    /// window (1).
    #[test]
    fn encoder_flush_does_not_reset_the_session_global_video_dts_generator() {
        let mut encoder = Encoder::new("mpeg4").expect("mpeg4 is linked");
        encoder
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("time base");
        encoder
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        encoder
            .enable_video_dts(2)
            .expect("reorder depth 2 is valid");

        // Build a deterministic delay-2 window from PTS 0,1,2 -> DTS -2,-1,0.
        assert_eq!(encoder.fill_video_dts(0), Some(-2));
        assert_eq!(encoder.fill_video_dts(1), Some(-1));
        assert_eq!(encoder.fill_video_dts(2), Some(0));

        encoder.flush();

        // Continued window `[0, 1, 2]` with PTS 10 bubbles to 1.  Under the old
        // reset-on-flush contract the generator would reseed around PTS 10 and
        // return 8, which is the D91 reseed shape.
        assert_eq!(encoder.fill_video_dts(10), Some(1));
        assert_eq!(encoder.fill_video_dts(11), Some(2));
        assert!(
            !encoder.video_dts_warned(),
            "a continuing session-global timeline must not warn"
        );
    }

    /// The true-IDR NVENC path stays canary-owned (no GPU here).  This test
    /// proves the software `mpeg4` encoder emits a real encoded keyframe for
    /// a forced I frame, so `apply_forced_idr`/`drain_encoded` are not vacuous
    /// (D78).
    #[test]
    fn d78_mpeg4_emits_a_real_encoded_keyframe_for_a_forced_i_frame() {
        const AV_PKT_FLAG_KEY: i32 = 0x0001;

        let mut encoder = Encoder::new("mpeg4").expect("mpeg4 is linked");
        encoder
            .set_pixel_format(AV_PIX_FMT_YUV420P)
            .expect("mpeg4 accepts yuv420p");
        encoder.set_dimensions(64, 64).expect("dimensions");
        encoder
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("time base");
        encoder
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        encoder
            .set_bit_rate(500_000, None, None, None)
            .expect("bit rate");
        encoder.set_gop(12, 0).expect("gop");
        encoder.open().expect("mpeg4 opens");

        let mut frame = Frame::new().expect("frame alloc");
        // SAFETY: `frame` owns a live AVFrame; setting its public fields and
        // asking libav to allocate the pixel buffer is the normal encode setup.
        let rc = unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).format = AV_PIX_FMT_YUV420P;
            (*raw).width = 64;
            (*raw).height = 64;
            (*raw).pts = 0;
            (*raw).pict_type = AV_PICTURE_TYPE_I;
            av_frame_get_buffer(raw, 0)
        };
        assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
        frame.set_picture_type(AV_PICTURE_TYPE_I);
        frame.set_key(true);

        encoder
            .send_frame(Some(&frame))
            .expect("mpeg4 accepts the I frame");
        encoder.send_frame(None).expect("flush frame");

        let mut encoded = None;
        for _ in 0..8 {
            if let Some(packet) = encoder.receive_packet().expect("receive packet") {
                encoded = Some(packet);
                break;
            }
        }
        let packet = encoded.expect("mpeg4 emits a packet for the I frame");
        assert!(packet.size() > 0, "the encoded packet must carry data");
        // SAFETY: `packet` owns a live AVPacket; this is a read-only field read.
        let flags = unsafe { (*packet.as_ptr()).flags };
        assert_ne!(
            flags & AV_PKT_FLAG_KEY,
            0,
            "the encoded packet must be flagged as a key frame"
        );
    }
}
