use core::ffi::{c_char, c_int, c_void};
use core::ptr::NonNull;
use std::ffi::CString;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use crate::ffi::srt::avio::RawAvio;
use crate::media::av::{AvError, Packet};
use crate::media::demux::{DemuxError, StreamDescriptor};
use crate::media::source::deadline::Deadline;
use crate::media::source::demux_source::{RawPacketReader, RawRead, RawTiming};
use crate::media::source::stream::StreamInfo;

use super::decoder::Decoder;
use super::{
    av_dict_free, av_dict_set, av_find_input_format, av_get_sample_fmt_name, av_read_frame,
    av_seek_frame, avformat_alloc_context, avformat_close_input, avformat_find_stream_info,
    avformat_open_input, strim_avformat_get_flags, strim_channel_layout_describe, AVDictionary,
    AVFormatContext, AVInputFormat, AVERROR_EINVAL, AVERROR_ENOMEM, AVFMT_FLAG_CUSTOM_IO,
    AVRational, AVStream,
};

unsafe extern "C" fn demux_interrupt(opaque: *mut c_void) -> c_int {
    if opaque.is_null() {
        return 0;
    }
    let deadline = unsafe { &*(opaque as *const Deadline) };
    c_int::from(deadline.should_abort())
}

pub struct InputDemuxer {
    ctx: NonNull<AVFormatContext>,
    deadline: Arc<Deadline>,
    avio: Option<RawAvio>,
    last_timing: RawTiming,
}

impl InputDemuxer {
    pub fn open_with_options(
        url: &str,
        format: Option<&str>,
        options: &[(&str, &str)],
        deadline: Arc<Deadline>,
    ) -> Result<Self, AvError> {
        let url =
            CString::new(url).map_err(|_| AvError::new(AVERROR_EINVAL, "avformat_open_input"))?;
        let input_format = match format {
            Some(name) => find_input_format(name)?,
            None => core::ptr::null::<AVInputFormat>(),
        };
        let mut dict = build_options(options)?;
        let mut ctx = match alloc_ctx_with_deadline(&deadline) {
            Ok(ctx) => ctx,
            Err(error) => {
                unsafe { av_dict_free(&mut dict) };
                return Err(error);
            }
        };

        deadline.arm(deadline.timeout());
        let rc = unsafe {
            avformat_open_input(&mut ctx, url.as_ptr(), input_format, &mut dict)
        };
        deadline.disarm();
        unsafe { av_dict_free(&mut dict) };
        if rc < 0 {
            if !ctx.is_null() {
                unsafe { avformat_close_input(&mut ctx) };
            }
            return Err(AvError::new(rc, "avformat_open_input"));
        }
        let ctx = NonNull::new(ctx)
            .ok_or(AvError::new(AVERROR_EINVAL, "avformat_open_input"))?;
        probe_stream_info(ctx, &deadline)?;

        Ok(Self {
            ctx,
            deadline,
            avio: None,
            last_timing: RawTiming::default(),
        })
    }

    pub fn open_with_custom_io(
        io: RawAvio,
        format: &str,
        options: &[(&str, &str)],
        deadline: Arc<Deadline>,
    ) -> Result<Self, AvError> {
        let input_format = find_input_format(format)?;
        let empty_url = CString::new("").expect("empty static url");
        let mut dict = build_options(options)?;
        let mut ctx = match alloc_ctx_with_deadline(&deadline) {
            Ok(ctx) => ctx,
            Err(error) => {
                unsafe { av_dict_free(&mut dict) };
                return Err(error);
            }
        };
        unsafe {
            (*ctx).pb = io.as_ptr();
            (*ctx).flags |= AVFMT_FLAG_CUSTOM_IO;
        }

        deadline.arm(deadline.timeout());
        let rc = unsafe {
            avformat_open_input(
                &mut ctx,
                empty_url.as_ptr(),
                input_format,
                &mut dict,
            )
        };
        deadline.disarm();
        unsafe { av_dict_free(&mut dict) };
        if rc < 0 {
            if !ctx.is_null() {
                unsafe { avformat_close_input(&mut ctx) };
            }
            return Err(AvError::new(rc, "avformat_open_input(srt)"));
        }
        let ctx = NonNull::new(ctx)
            .ok_or(AvError::new(AVERROR_EINVAL, "avformat_open_input(srt)"))?;
        probe_stream_info(ctx, &deadline)?;

        Ok(Self {
            ctx,
            deadline,
            avio: Some(io),
            last_timing: RawTiming::default(),
        })
    }

    pub fn deadline(&self) -> Arc<Deadline> {
        self.deadline.clone()
    }

    pub fn timeout(&self) -> Duration {
        self.deadline.timeout()
    }

    pub fn read_packet(&mut self, packet: &mut Packet) -> c_int {
        if let Some(io) = self.avio.as_ref() {
            io.reset_timing();
        }
        let read_enter_ns = now_ns();
        let rc = unsafe { av_read_frame(self.ctx.as_ptr(), packet.as_mut_ptr()) };
        let read_exit_ns = now_ns();
        self.last_timing = match self.avio.as_ref() {
            Some(io) => io.snapshot(read_enter_ns, read_exit_ns),
            None => RawTiming {
                read_enter_ns,
                read_exit_ns,
                ..RawTiming::default()
            },
        };
        rc
    }

    pub fn last_read_timing(&self) -> RawTiming {
        self.last_timing
    }

    pub fn set_cancel_flag(&mut self, cancelled: Arc<AtomicBool>) {
        self.deadline.set_cancel(cancelled.clone());
        if let Some(io) = self.avio.as_mut() {
            io.set_cancel(cancelled);
        }
    }

    pub fn clear_sticky_error(&mut self) {
        if let Some(avio) = self.avio.as_ref() {
            unsafe {
                let pb = avio.as_ptr();
                (*pb).error = 0;
                (*pb).eof_reached = 0;
            }
        }
    }

    pub fn input_flags(&self) -> c_int {
        unsafe { strim_avformat_get_flags(self.ctx.as_ptr()) }
    }

    pub fn stream_descriptors(&self) -> Vec<StreamDescriptor> {
        let mut descriptors = Vec::new();
        unsafe {
            let ctx = self.ctx.as_ptr();
            for index in 0..(*ctx).nb_streams {
                let stream = *(*ctx).streams.add(index as usize);
                if stream.is_null() {
                    continue;
                }
                let parameters = (*stream).codecpar;
                if parameters.is_null() {
                    continue;
                }
                descriptors.push(StreamDescriptor {
                    index: index as usize,
                    pid: None,
                    codec_type: (*parameters).codec_type,
                    codec_id: (*parameters).codec_id,
                });
            }
        }
        descriptors
    }

    pub fn stream_info(&self, index: c_int) -> Option<StreamInfo> {
        unsafe {
            let stream = self.stream(index)?;
            let parameters = (*stream).codecpar;
            if parameters.is_null() {
                return None;
            }
            Some(StreamInfo {
                index,
                codec_type: (*parameters).codec_type,
                codec_id: (*parameters).codec_id,
                width: (*parameters).width,
                height: (*parameters).height,
                format: (*parameters).format,
                time_base: (*stream).time_base,
                sample_rate: (*parameters).sample_rate,
                channels: (*parameters).ch_layout.nb_channels,
                color_space: (*parameters).color_space,
                color_range: (*parameters).color_range,
            })
        }
    }

    pub fn configure_decoder(
        &self,
        index: c_int,
        decoder: &mut Decoder,
    ) -> Result<(), AvError> {
        unsafe {
            let stream = self
                .stream(index)
                .ok_or_else(|| AvError::new(AVERROR_EINVAL, "selected stream"))?;
            let parameters = (*stream).codecpar;
            if parameters.is_null() {
                return Err(AvError::new(AVERROR_EINVAL, "selected stream codecpar"));
            }
            decoder.apply_parameters(parameters)?;
            decoder.set_pkt_time_base((*stream).time_base)
        }
    }

    pub fn channel_layout_name(&self, index: c_int) -> Option<String> {
        unsafe {
            let stream = self.stream(index)?;
            let parameters = (*stream).codecpar;
            if parameters.is_null() {
                return None;
            }
            let mut buffer = [0 as c_char; 128];
            let rc = strim_channel_layout_describe(
                &(*parameters).ch_layout,
                buffer.as_mut_ptr(),
                buffer.len(),
            );
            if rc < 0 {
                return None;
            }
            Some(core::ffi::CStr::from_ptr(buffer.as_ptr()).to_string_lossy().into_owned())
        }
    }

    pub fn seek(&mut self, stream_index: c_int, timestamp: i64, flags: c_int) -> Result<(), AvError> {
        let rc = unsafe { av_seek_frame(self.ctx.as_ptr(), stream_index, timestamp, flags) };
        if rc < 0 {
            return Err(AvError::new(rc, "av_seek_frame"));
        }
        Ok(())
    }

    pub fn srt_stats(&self) -> Option<crate::ffi::srt::SrtStats> {
        self.avio.as_ref().and_then(|io| io.stats())
    }

    fn stream(&self, stream_index: c_int) -> Option<*mut AVStream> {
        if stream_index < 0 {
            return None;
        }
        unsafe {
            let ctx = self.ctx.as_ptr();
            if stream_index as u32 >= (*ctx).nb_streams {
                return None;
            }
            let stream = *(*ctx).streams.add(stream_index as usize);
            if stream.is_null() {
                None
            } else {
                Some(stream)
            }
        }
    }
}

impl Drop for InputDemuxer {
    fn drop(&mut self) {
        let mut ctx = self.ctx.as_ptr();
        unsafe { avformat_close_input(&mut ctx) };
    }
}

unsafe impl Send for InputDemuxer {}

impl RawPacketReader for InputDemuxer {
    fn read_packet(&mut self, packet: &mut Packet) -> Result<RawRead, DemuxError> {
        let rc = InputDemuxer::read_packet(self, packet);
        if rc == super::AVERROR_EOF {
            return Ok(RawRead::Eof);
        }
        if rc < 0 {
            return Err(DemuxError::ReadFailed { code: rc });
        }
        let stream_index = unsafe { (*packet.as_ptr()).stream_index };
        Ok(RawRead::Packet { stream_index })
    }

    fn last_read_timing(&self) -> RawTiming {
        InputDemuxer::last_read_timing(self)
    }

    fn timeout(&self) -> Duration {
        InputDemuxer::timeout(self)
    }

    fn stream_time_base(&self, stream_index: c_int) -> Option<AVRational> {
        self.stream_info(stream_index).map(|info| info.time_base)
    }

    fn set_cancel_flag(&mut self, cancelled: Arc<AtomicBool>) {
        InputDemuxer::set_cancel_flag(self, cancelled)
    }

    fn clear_sticky_error(&mut self) {
        InputDemuxer::clear_sticky_error(self)
    }
}

pub fn sample_format_name(format: c_int) -> Option<String> {
    unsafe {
        let name = av_get_sample_fmt_name(format);
        if name.is_null() {
            return None;
        }
        Some(core::ffi::CStr::from_ptr(name).to_string_lossy().into_owned())
    }
}

fn find_input_format(format: &str) -> Result<*const AVInputFormat, AvError> {
    let format =
        CString::new(format).map_err(|_| AvError::new(AVERROR_EINVAL, "av_find_input_format"))?;
    let input_format = unsafe { av_find_input_format(format.as_ptr()) };
    if input_format.is_null() {
        return Err(AvError::new(AVERROR_EINVAL, "av_find_input_format"));
    }
    Ok(input_format)
}

fn alloc_ctx_with_deadline(
    deadline: &Arc<Deadline>,
) -> Result<*mut AVFormatContext, AvError> {
    let ctx = unsafe { avformat_alloc_context() };
    if ctx.is_null() {
        return Err(AvError::new(AVERROR_ENOMEM, "avformat_alloc_context"));
    }
    unsafe {
        (*ctx).interrupt_callback.callback = Some(demux_interrupt);
        (*ctx).interrupt_callback.opaque = Arc::as_ptr(deadline) as *mut c_void;
    }
    Ok(ctx)
}

fn build_options(options: &[(&str, &str)]) -> Result<*mut AVDictionary, AvError> {
    let mut dict: *mut AVDictionary = core::ptr::null_mut();
    for (key, value) in options {
        let key =
            CString::new(*key).map_err(|_| AvError::new(AVERROR_EINVAL, "av_dict_set"))?;
        let value =
            CString::new(*value).map_err(|_| AvError::new(AVERROR_EINVAL, "av_dict_set"))?;
        let rc = unsafe { av_dict_set(&mut dict, key.as_ptr(), value.as_ptr(), 0) };
        if rc < 0 {
            unsafe { av_dict_free(&mut dict) };
            return Err(AvError::new(rc, "av_dict_set"));
        }
    }
    Ok(dict)
}

fn probe_stream_info(
    ctx: NonNull<AVFormatContext>,
    deadline: &Deadline,
) -> Result<(), AvError> {
    deadline.arm(deadline.timeout());
    let rc = unsafe { avformat_find_stream_info(ctx.as_ptr(), core::ptr::null_mut()) };
    deadline.disarm();
    if rc < 0 {
        let mut ctx_ptr = ctx.as_ptr();
        unsafe { avformat_close_input(&mut ctx_ptr) };
        return Err(AvError::new(rc, "avformat_find_stream_info"));
    }
    Ok(())
}

fn now_ns() -> u64 {
    super::monotonic_ns()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::source::Deadline;

    #[test]
    fn opening_a_missing_url_returns_a_bounded_error() {
        let started = std::time::Instant::now();
        let deadline = Arc::new(Deadline::with_timeout(Duration::from_millis(500)));
        let result = InputDemuxer::open_with_options(
            "/nonexistent/strimserver-w6-no-input.ts",
            None,
            &[],
            deadline,
        );
        assert!(result.is_err(), "a missing input must fail");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the open path must be bounded"
        );
    }
}
