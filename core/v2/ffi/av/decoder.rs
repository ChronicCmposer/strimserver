use core::ptr::NonNull;
use std::ffi::CString;
#[cfg(feature = "software")]
use std::collections::VecDeque;

use crate::media::av::{AvError, Frame, Packet};
use crate::media::decode::{DecoderConfig, VideoDecoder};

use super::{
    avcodec_alloc_context3, avcodec_find_decoder_by_name, avcodec_free_context, avcodec_open2,
    avcodec_parameters_to_context, avcodec_receive_frame, avcodec_send_packet,
    avcodec_flush_buffers, strim_avctx_get_err_recognition, strim_avctx_get_flags,
    strim_avctx_get_flags2, strim_avctx_set_err_recognition, strim_avctx_set_flags,
    strim_avctx_set_flags2, strim_avctx_set_pkt_timebase, strim_avctx_set_thread_count,
    strim_avctx_set_time_base, AVCodec, AVCodecContext, AVCodecParameters, AVERROR_EAGAIN,
    AVERROR_EOF, AVERROR_EINVAL, AVERROR_ENOMEM, AVRational,
};

use super::hw::HwDevice;

pub struct Decoder {
    ctx: NonNull<AVCodecContext>,
    codec: *const AVCodec,
    hw: Option<HwDevice>,
    opened: bool,
    #[cfg(feature = "software")]
    injected_send: Option<Result<(), AvError>>,
    #[cfg(feature = "software")]
    injected_receive: VecDeque<Result<Option<Frame>, AvError>>,
}

impl Decoder {
    pub fn new(name: &str) -> Result<Self, AvError> {
        let name = CString::new(name)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "avcodec_find_decoder_by_name"))?;
        let codec = unsafe { avcodec_find_decoder_by_name(name.as_ptr()) };
        if codec.is_null() {
            return Err(AvError::new(
                AVERROR_EINVAL,
                "avcodec_find_decoder_by_name",
            ));
        }
        let ctx = unsafe { avcodec_alloc_context3(codec) };
        let ctx = NonNull::new(ctx)
            .ok_or(AvError::new(AVERROR_ENOMEM, "avcodec_alloc_context3"))?;
        Ok(Self {
            ctx,
            codec,
            hw: None,
            opened: false,
            #[cfg(feature = "software")]
            injected_send: None,
            #[cfg(feature = "software")]
            injected_receive: VecDeque::new(),
        })
    }

    pub fn with_hw(name: &str, hw: HwDevice) -> Result<Self, AvError> {
        let mut decoder = Self::new(name)?;
        decoder.attach_hw(hw)?;
        Ok(decoder)
    }

    pub fn attach_hw(&mut self, hw: HwDevice) -> Result<(), AvError> {
        let rc = unsafe { super::strim_avctx_set_hw_device_ctx(self.ctx.as_ptr(), hw.as_ptr()) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_hw_device_ctx"));
        }
        self.hw = Some(hw);
        Ok(())
    }

    pub fn apply_config(&mut self, config: &DecoderConfig) -> Result<(), AvError> {
        for (rc, operation) in [
            (
                unsafe { strim_avctx_set_flags(self.ctx.as_ptr(), config.codec_flags()) },
                "strim_avctx_set_flags",
            ),
            (
                unsafe { strim_avctx_set_flags2(self.ctx.as_ptr(), config.codec_flags2()) },
                "strim_avctx_set_flags2",
            ),
            (
                unsafe {
                    strim_avctx_set_err_recognition(self.ctx.as_ptr(), config.error_recognition())
                },
                "strim_avctx_set_err_recognition",
            ),
        ] {
            if rc < 0 {
                return Err(AvError::new(rc, operation));
            }
        }
        Ok(())
    }

    pub fn flags(&self) -> i32 {
        unsafe { strim_avctx_get_flags(self.ctx.as_ptr()) }
    }

    pub fn flags2(&self) -> i32 {
        unsafe { strim_avctx_get_flags2(self.ctx.as_ptr()) }
    }

    pub fn err_recognition(&self) -> i32 {
        unsafe { strim_avctx_get_err_recognition(self.ctx.as_ptr()) }
    }

    pub fn set_thread_count(&mut self, count: i32) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_thread_count(self.ctx.as_ptr(), count) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_thread_count"));
        }
        Ok(())
    }

    pub fn set_time_base(&mut self, time_base: AVRational) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_time_base(self.ctx.as_ptr(), time_base) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_time_base"));
        }
        Ok(())
    }

    pub fn set_pkt_time_base(&mut self, time_base: AVRational) -> Result<(), AvError> {
        let rc = unsafe { strim_avctx_set_pkt_timebase(self.ctx.as_ptr(), time_base) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_pkt_timebase"));
        }
        Ok(())
    }

    pub(crate) fn apply_parameters(
        &mut self,
        parameters: *const AVCodecParameters,
    ) -> Result<(), AvError> {
        if parameters.is_null() {
            return Err(AvError::new(AVERROR_EINVAL, "avcodec_parameters_to_context"));
        }
        let rc = unsafe { avcodec_parameters_to_context(self.ctx.as_ptr(), parameters) };
        if rc < 0 {
            return Err(AvError::new(rc, "avcodec_parameters_to_context"));
        }
        Ok(())
    }

    pub fn open(&mut self) -> Result<(), AvError> {
        if self.opened {
            return Ok(());
        }
        let options: *mut *mut super::AVDictionary = core::ptr::null_mut();
        let rc = unsafe { avcodec_open2(self.ctx.as_ptr(), self.codec, options) };
        if rc < 0 {
            return Err(AvError::new(rc, "avcodec_open2"));
        }
        self.opened = true;
        Ok(())
    }

    pub fn send_packet(&mut self, packet: &Packet) -> Result<(), AvError> {
        #[cfg(feature = "software")]
        if let Some(result) = self.injected_send.take() {
            return result;
        }
        let rc = unsafe { avcodec_send_packet(self.ctx.as_ptr(), packet.as_ptr()) };
        if rc < 0 {
            return Err(AvError::new(rc, "avcodec_send_packet"));
        }
        Ok(())
    }

    pub fn receive_frame(&mut self) -> Result<Option<Frame>, AvError> {
        #[cfg(feature = "software")]
        if let Some(result) = self.injected_receive.pop_front() {
            return result;
        }
        let mut frame = Frame::new()?;
        let rc = unsafe { avcodec_receive_frame(self.ctx.as_ptr(), frame.as_mut_ptr()) };
        if rc == 0 {
            return Ok(Some(frame));
        }
        if rc == AVERROR_EAGAIN || rc == AVERROR_EOF {
            return Ok(None);
        }
        Err(AvError::new(rc, "avcodec_receive_frame"))
    }

    #[cfg(feature = "software")]
    pub fn inject_send_result(&mut self, result: Result<(), AvError>) {
        self.injected_send = Some(result);
    }

    #[cfg(feature = "software")]
    pub fn inject_receive_result(&mut self, result: Result<Option<Frame>, AvError>) {
        self.injected_receive.push_back(result);
    }

    pub fn flush(&mut self) {
        if !self.opened {
            return;
        }
        unsafe { avcodec_flush_buffers(self.ctx.as_ptr()) };
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let mut ctx = self.ctx.as_ptr();
        unsafe { avcodec_free_context(&mut ctx) };
        self.opened = false;
    }
}

unsafe impl Send for Decoder {}

impl VideoDecoder for Decoder {
    fn send_packet(&mut self, packet: &Packet) -> Result<(), AvError> {
        Decoder::send_packet(self, packet)
    }

    fn receive_frame(&mut self) -> Result<Option<Frame>, AvError> {
        Decoder::receive_frame(self)
    }

    fn flush(&mut self) {
        Decoder::flush(self);
    }
}
