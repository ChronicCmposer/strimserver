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

pub struct Encoder {
    ctx: NonNull<AVCodecContext>,
    codec: *const AVCodec,
    pub(crate) time_base: Option<AVRational>,
    frame_rate: Option<AVRational>,
    video_dts: Option<VideoDtsGen>,
    video_ledger: Option<VideoPacketLedger>,
    video_dts_input_warned: bool,
    opened: bool,
}

impl Encoder {
    pub fn new(name: &str) -> Result<Self, AvError> {
        let name = CString::new(name)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "avcodec_find_encoder_by_name"))?;
        let codec = unsafe { avcodec_find_encoder_by_name(name.as_ptr()) };
        if codec.is_null() {
            return Err(AvError::new(
                AVERROR_EINVAL,
                "avcodec_find_encoder_by_name",
            ));
        }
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

    pub fn attach_hw(&mut self, hw: &HwDevice) -> Result<(), AvError> {
        let rc = unsafe { super::strim_avctx_set_hw_device_ctx(self.ctx.as_ptr(), hw.as_ptr()) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_hw_device_ctx"));
        }
        Ok(())
    }

    pub fn attach_hw_frames(
        &mut self,
        hw: &HwDevice,
        format: i32,
        sw_format: i32,
        width: i32,
        height: i32,
    ) -> Result<(), AvError> {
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

    pub fn set_global_header(&mut self) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_global_header(self.ctx.as_ptr()) };
        self.setter(rc, "strim_avctx_set_global_header")
    }

    pub fn has_global_header(&self) -> bool {
        let flags = unsafe { super::strim_avctx_get_flags(self.ctx.as_ptr()) };
        flags & super::AV_CODEC_FLAG_GLOBAL_HEADER != 0
    }

    pub fn option_int(&self, key: &str) -> Result<i64, AvError> {
        let key = CString::new(key)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "av_opt_get_int"))?;
        let mut value: i64 = 0;
        let rc = unsafe {
            super::strim_avcodec_opt_get_int(self.ctx.as_ptr(), key.as_ptr(), &mut value)
        };
        if rc < 0 {
            return Err(AvError::new(rc, "av_opt_get_int"));
        }
        Ok(value)
    }

    pub fn has_hw_frames_ctx(&self) -> bool {
        unsafe { !super::strim_avctx_get_hw_frames_ctx(self.ctx.as_ptr()).is_null() }
    }

    pub fn set_option(&mut self, key: &str, value: &str) -> Result<(), AvError> {
        let key = CString::new(key)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "av_opt_set"))?;
        let value = CString::new(value)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "av_opt_set"))?;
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

    pub fn set_time_base(&mut self, time_base: AVRational) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_time_base(self.ctx.as_ptr(), time_base) };
        self.setter(rc, "strim_avctx_set_time_base")?;
        self.time_base = Some(time_base);
        Ok(())
    }

    pub fn set_frame_rate(&mut self, frame_rate: AVRational) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_framerate(self.ctx.as_ptr(), frame_rate) };
        self.setter(rc, "strim_avctx_set_framerate")?;
        self.frame_rate = Some(frame_rate);
        Ok(())
    }

    pub fn set_pixel_format(&mut self, format: i32) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_pix_fmt(self.ctx.as_ptr(), format) };
        self.setter(rc, "strim_avctx_set_pix_fmt")
    }

    pub fn set_dimensions(&mut self, width: i32, height: i32) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_width(self.ctx.as_ptr(), width) };
        self.setter(rc, "strim_avctx_set_width")?;
        let rc = unsafe { strim_avctx_set_height(self.ctx.as_ptr(), height) };
        self.setter(rc, "strim_avctx_set_height")
    }

    pub fn set_bit_rate(
        &mut self,
        bit_rate: i64,
        max_rate: Option<i64>,
        min_rate: Option<i64>,
        buffer_size: Option<i32>,
    ) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_bit_rate(self.ctx.as_ptr(), bit_rate) };
        self.setter(rc, "strim_avctx_set_bit_rate")?;
        if let Some(rate) = max_rate {
            let rc = unsafe { strim_avctx_set_rc_max_rate(self.ctx.as_ptr(), rate) };
            self.setter(rc, "strim_avctx_set_rc_max_rate")?;
        }
        if let Some(rate) = min_rate {
            let rc = unsafe { strim_avctx_set_rc_min_rate(self.ctx.as_ptr(), rate) };
            self.setter(rc, "strim_avctx_set_rc_min_rate")?;
        }
        if let Some(size) = buffer_size {
            let rc = unsafe { strim_avctx_set_rc_buffer_size(self.ctx.as_ptr(), size) };
            self.setter(rc, "strim_avctx_set_rc_buffer_size")?;
        }
        Ok(())
    }

    pub fn set_gop(&mut self, gop_size: i32, max_b_frames: i32) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_gop_size(self.ctx.as_ptr(), gop_size) };
        self.setter(rc, "strim_avctx_set_gop_size")?;
        let rc = unsafe { strim_avctx_set_max_b_frames(self.ctx.as_ptr(), max_b_frames) };
        self.setter(rc, "strim_avctx_set_max_b_frames")
    }

    pub fn set_codec_flags(
        &mut self,
        profile: i32,
        flags: i32,
        flags2: i32,
        error_recognition: i32,
    ) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_profile(self.ctx.as_ptr(), profile) };
        self.setter(rc, "strim_avctx_set_profile")?;
        let rc = unsafe { strim_avctx_set_flags(self.ctx.as_ptr(), flags) };
        self.setter(rc, "strim_avctx_set_flags")?;
        let rc = unsafe { strim_avctx_set_flags2(self.ctx.as_ptr(), flags2) };
        self.setter(rc, "strim_avctx_set_flags2")?;
        let rc = unsafe { strim_avctx_set_err_recognition(self.ctx.as_ptr(), error_recognition) };
        self.setter(rc, "strim_avctx_set_err_recognition")
    }

    pub fn set_audio_format(
        &mut self,
        sample_rate: i32,
        sample_format: i32,
        frame_size: i32,
        channels: i32,
        channel_mask: u64,
    ) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_sample_rate(self.ctx.as_ptr(), sample_rate) };
        self.setter(rc, "strim_avctx_set_sample_rate")?;
        let rc = unsafe { strim_avctx_set_sample_fmt(self.ctx.as_ptr(), sample_format) };
        self.setter(rc, "strim_avctx_set_sample_fmt")?;
        let rc = unsafe { strim_avctx_set_frame_size(self.ctx.as_ptr(), frame_size) };
        self.setter(rc, "strim_avctx_set_frame_size")?;
        let rc =
            unsafe { strim_avctx_set_channel_layout(self.ctx.as_ptr(), channel_mask, channels) };
        self.setter(rc, "strim_avctx_set_channel_layout")
    }

    pub fn open(&mut self) -> Result<(), AvError> {
        if self.opened {
            return Ok(());
        }
        let options: *mut *mut AVDictionary = core::ptr::null_mut();
        let rc = unsafe { avcodec_open2(self.ctx.as_ptr(), self.codec, options) };
        if rc < 0 {
            return Err(AvError::new(rc, "avcodec_open2"));
        }
        self.opened = true;
        Ok(())
    }

    pub fn declared_reorder_depth(&self) -> i32 {
        unsafe { strim_avctx_has_b_frames(self.ctx.as_ptr()) }
    }

    pub fn codec_reorders(&self) -> bool {
        unsafe { strim_avctx_codec_reorder_capable(self.ctx.as_ptr()) != 0 }
    }

    pub fn enable_video_dts(&mut self, delay: i32) -> Result<(), AvError> {
        let generator = VideoDtsGen::new(delay, self.codec_reorders())
            .map_err(|_| AvError::new(AVERROR_EINVAL, "VideoDtsGen::new"))?;
        self.video_dts = Some(generator);
        self.video_ledger = Some(VideoPacketLedger::new());
        Ok(())
    }

    pub fn fill_video_dts(&mut self, pts: i64) -> Option<i64> {
        let fallback_step = self.fallback_step();
        self.video_dts
            .as_mut()
            .map(|generator| generator.fill_pkt(pts, fallback_step))
    }

    #[cfg(any(test, feature = "software"))]
    #[doc(hidden)]
    pub fn video_dts_warned(&self) -> bool {
        self.video_dts
            .as_ref()
            .map_or(false, VideoDtsGen::warned)
    }

    #[cfg(feature = "software")]
    #[doc(hidden)]
    pub fn video_dts_last_input_pts(&self) -> Option<i64> {
        self.video_dts
            .as_ref()
            .and_then(VideoDtsGen::last_input_pts)
    }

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

    pub fn send_frame(&mut self, frame: Option<&Frame>) -> Result<(), AvError> {
        let frame_ptr = frame.map_or(core::ptr::null(), |frame| frame.as_ptr());
        let rc = unsafe { avcodec_send_frame(self.ctx.as_ptr(), frame_ptr) };
        if rc < 0 {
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
        let frame_duration = AVRational {
            num: frame_rate.den,
            den: frame_rate.num,
        };
        let step = unsafe { av_rescale_q(1, frame_duration, time_base) };
        if step > 0 {
            step
        } else {
            1
        }
    }

    pub fn receive_packet(&mut self) -> Result<Option<Packet>, AvError> {
        let mut packet = Packet::new()?;
        let rc = unsafe { avcodec_receive_packet(self.ctx.as_ptr(), packet.as_mut_ptr()) };
        if rc == 0 {
            return Ok(Some(packet));
        }
        if rc == AVERROR_EAGAIN || rc == AVERROR_EOF {
            return Ok(None);
        }
        Err(AvError::new(rc, "avcodec_receive_packet"))
    }

    pub fn flush(&mut self) {
        if !self.opened {
            return;
        }
        unsafe { avcodec_flush_buffers(self.ctx.as_ptr()) };
    }

    pub fn reset_video_dts(&mut self) {
        if let Some(generator) = self.video_dts.as_mut() {
            generator.reset();
        }
        self.video_dts_input_warned = false;
    }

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

    pub fn video_ledger(&self) -> Option<&VideoPacketLedger> {
        self.video_ledger.as_ref()
    }

    pub fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger> {
        self.video_ledger.as_mut()
    }

    pub fn video_ledger_counters(&self) -> VideoLedgerCounters {
        self.video_ledger
            .as_ref()
            .map_or_else(VideoLedgerCounters::default, VideoPacketLedger::counters)
    }

    pub fn reset_video_ledger(&mut self) {
        if let Some(ledger) = self.video_ledger.as_mut() {
            ledger.reset();
        }
    }

    pub fn advertises_encoder_flush(&self) -> bool {
        let capabilities = unsafe { strim_avctx_codec_caps(self.ctx.as_ptr()) };
        capabilities & AV_CODEC_CAP_ENCODER_FLUSH != 0
    }

    pub fn discard_pending(&mut self) {
        if !self.opened {
            return;
        }
        if !self.advertises_encoder_flush() {
            return;
        }
        unsafe { avcodec_send_frame(self.ctx.as_ptr(), core::ptr::null()) };
        loop {
            let Ok(mut packet) = Packet::new() else {
                break;
            };
            let rc =
                unsafe { avcodec_receive_packet(self.ctx.as_ptr(), packet.as_mut_ptr()) };
            if rc != 0 {
                break;
            }
        }
        unsafe { avcodec_flush_buffers(self.ctx.as_ptr()) };
    }

    pub(crate) fn context(&self) -> *mut AVCodecContext {
        self.ctx.as_ptr()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let mut ctx = self.ctx.as_ptr();
        unsafe { avcodec_free_context(&mut ctx) };
        self.opened = false;
    }
}

unsafe impl Send for Encoder {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::av::{av_frame_get_buffer, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P};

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
        while encoder.receive_packet().expect("receive packet").is_some() {}
        encoder.flush();
        assert_eq!(encoder.fill_video_dts(10), Some(3));
        assert_eq!(encoder.fill_video_dts(11), Some(4));
    }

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

        assert_eq!(encoder.fill_video_dts(0), Some(-2));
        assert_eq!(encoder.fill_video_dts(1), Some(-1));
        assert_eq!(encoder.fill_video_dts(2), Some(0));

        encoder.flush();

        assert_eq!(encoder.fill_video_dts(10), Some(1));
        assert_eq!(encoder.fill_video_dts(11), Some(2));
        assert!(
            !encoder.video_dts_warned(),
            "a continuing session-global timeline must not warn"
        );
    }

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
        let flags = unsafe { (*packet.as_ptr()).flags };
        assert_ne!(
            flags & AV_PKT_FLAG_KEY,
            0,
            "the encoded packet must be flagged as a key frame"
        );
    }
}
