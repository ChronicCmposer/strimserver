//! Safe decoder wrapper (`Decoder`, CONTRACT §2).
//!
//! Owns one `AVCodecContext` and, optionally, the `HwDevice` it was bound to.
//! The public API takes and returns the safe [`Packet`]/[`Frame`] handles;
//! all libav calls stay in this module.  [`Decoder`] implements the Wave 2
//! [`VideoDecoder`] seam so the decode stage is written against a real owner.

use core::ptr::NonNull;
use std::ffi::CString;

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

/// An opened libav decoder.
pub struct Decoder {
    ctx: NonNull<AVCodecContext>,
    codec: *const AVCodec,
    hw: Option<HwDevice>,
    opened: bool,
}

impl Decoder {
    /// Find `name` (e.g. `hevc_cuvid`) and allocate an unopened context.
    pub fn new(name: &str) -> Result<Self, AvError> {
        let name = CString::new(name)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "avcodec_find_decoder_by_name"))?;
        // SAFETY: `name` is a live NUL-terminated string; libav returns a
        // borrowed codec descriptor or NULL.
        let codec = unsafe { avcodec_find_decoder_by_name(name.as_ptr()) };
        if codec.is_null() {
            return Err(AvError::new(
                AVERROR_EINVAL,
                "avcodec_find_decoder_by_name",
            ));
        }
        // SAFETY: `codec` is a live descriptor; the new context is owned here.
        let ctx = unsafe { avcodec_alloc_context3(codec) };
        let ctx = NonNull::new(ctx)
            .ok_or(AvError::new(AVERROR_ENOMEM, "avcodec_alloc_context3"))?;
        Ok(Self {
            ctx,
            codec,
            hw: None,
            opened: false,
        })
    }

    /// Create a decoder and bind a hardware device before opening it.
    pub fn with_hw(name: &str, hw: HwDevice) -> Result<Self, AvError> {
        let mut decoder = Self::new(name)?;
        decoder.attach_hw(hw)?;
        Ok(decoder)
    }

    /// Bind a device reference to the decoder context.
    pub fn attach_hw(&mut self, hw: HwDevice) -> Result<(), AvError> {
        // SAFETY: both pointers are live; the shim adds its own reference.
        let rc = unsafe { super::strim_avctx_set_hw_device_ctx(self.ctx.as_ptr(), hw.as_ptr()) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_hw_device_ctx"));
        }
        self.hw = Some(hw);
        Ok(())
    }

    /// Apply the tolerant decoder policy (`LOW_DELAY|OUTPUT_CORRUPT`,
    /// `flags2 SHOW_ALL`, `AV_EF_IGNORE_ERR`) before [`Decoder::open`] (D128).
    ///
    /// This is the single consumer of [`DecoderConfig`]: without it the
    /// configured tolerances are dead code and libav keeps its default
    /// fail-on-corruption handling.
    pub fn apply_config(&mut self, config: &DecoderConfig) -> Result<(), AvError> {
        for (rc, operation) in [
            (
                // SAFETY: `self.ctx` is live and owned by this wrapper.
                unsafe { strim_avctx_set_flags(self.ctx.as_ptr(), config.codec_flags()) },
                "strim_avctx_set_flags",
            ),
            (
                // SAFETY: as above.
                unsafe { strim_avctx_set_flags2(self.ctx.as_ptr(), config.codec_flags2()) },
                "strim_avctx_set_flags2",
            ),
            (
                // SAFETY: as above.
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

    /// The `AVCodecContext.flags` currently set (test/diagnostic accessor).
    pub fn flags(&self) -> i32 {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        unsafe { strim_avctx_get_flags(self.ctx.as_ptr()) }
    }

    /// The `AVCodecContext.flags2` currently set.
    pub fn flags2(&self) -> i32 {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        unsafe { strim_avctx_get_flags2(self.ctx.as_ptr()) }
    }

    /// The `AVCodecContext.err_recognition` mask currently set.
    pub fn err_recognition(&self) -> i32 {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        unsafe { strim_avctx_get_err_recognition(self.ctx.as_ptr()) }
    }

    /// Set the worker thread count (0 = libav default).
    pub fn set_thread_count(&mut self, count: i32) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_thread_count(self.ctx.as_ptr(), count) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_thread_count"));
        }
        Ok(())
    }

    /// Set the packet time base used to interpret incoming packet PTS.
    pub fn set_time_base(&mut self, time_base: AVRational) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_time_base(self.ctx.as_ptr(), time_base) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_time_base"));
        }
        Ok(())
    }

    /// Set `pkt_timebase`, which the decoder uses for packet timestamps.
    pub fn set_pkt_time_base(&mut self, time_base: AVRational) -> Result<(), AvError> {
        // SAFETY: `self.ctx` is live and owned by this wrapper.
        let rc = unsafe { strim_avctx_set_pkt_timebase(self.ctx.as_ptr(), time_base) };
        if rc < 0 {
            return Err(AvError::new(rc, "strim_avctx_set_pkt_timebase"));
        }
        Ok(())
    }

    /// Copy a demuxer stream's `AVCodecParameters` (extradata included) into
    /// this decoder before [`Decoder::open`].
    pub(crate) fn apply_parameters(
        &mut self,
        parameters: *const AVCodecParameters,
    ) -> Result<(), AvError> {
        if parameters.is_null() {
            return Err(AvError::new(AVERROR_EINVAL, "avcodec_parameters_to_context"));
        }
        // SAFETY: `parameters` is a live stream-owned block; libav copies the
        // extradata and fields into the owned codec context.
        let rc = unsafe { avcodec_parameters_to_context(self.ctx.as_ptr(), parameters) };
        if rc < 0 {
            return Err(AvError::new(rc, "avcodec_parameters_to_context"));
        }
        Ok(())
    }

    /// Open the codec.  Calling it twice is a no-op.
    pub fn open(&mut self) -> Result<(), AvError> {
        if self.opened {
            return Ok(());
        }
        let options: *mut *mut super::AVDictionary = core::ptr::null_mut();
        // SAFETY: the context and codec are live; NULL options means "use the
        // fields configured through the shim".
        let rc = unsafe { avcodec_open2(self.ctx.as_ptr(), self.codec, options) };
        if rc < 0 {
            return Err(AvError::new(rc, "avcodec_open2"));
        }
        self.opened = true;
        Ok(())
    }

    /// Submit one packet.  `AVERROR_EAGAIN` is returned to the caller, which
    /// drains frames and retries (see `media::decode::decode_packet`).
    pub fn send_packet(&mut self, packet: &Packet) -> Result<(), AvError> {
        // SAFETY: both pointers are live for the duration of the call; the
        // decoder does not retain the packet.
        let rc = unsafe { avcodec_send_packet(self.ctx.as_ptr(), packet.as_ptr()) };
        if rc < 0 {
            return Err(AvError::new(rc, "avcodec_send_packet"));
        }
        Ok(())
    }

    /// Pull one decoded frame, or `None` on `EAGAIN`/`EOF`.
    pub fn receive_frame(&mut self) -> Result<Option<Frame>, AvError> {
        let mut frame = Frame::new()?;
        // SAFETY: `frame` owns a live AVFrame and `self.ctx` is open.
        let rc = unsafe { avcodec_receive_frame(self.ctx.as_ptr(), frame.as_mut_ptr()) };
        if rc == 0 {
            return Ok(Some(frame));
        }
        if rc == AVERROR_EAGAIN || rc == AVERROR_EOF {
            return Ok(None);
        }
        Err(AvError::new(rc, "avcodec_receive_frame"))
    }

    /// Drop buffered frames (`avcodec_flush_buffers`).
    pub fn flush(&mut self) {
        // An unopened context has no flush implementation; calling libav here
        // would dereference codec-private state that does not exist yet.
        if !self.opened {
            return;
        }
        // SAFETY: `self.ctx` is live, opened and owned by this wrapper.
        unsafe { avcodec_flush_buffers(self.ctx.as_ptr()) };
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let mut ctx = self.ctx.as_ptr();
        // SAFETY: we own the context exactly once; `avcodec_free_context`
        // NULLs the local pointer.  The bound device is dropped afterwards.
        unsafe { avcodec_free_context(&mut ctx) };
        self.opened = false;
    }
}

// SAFETY: the context is uniquely owned and may move between threads.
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
