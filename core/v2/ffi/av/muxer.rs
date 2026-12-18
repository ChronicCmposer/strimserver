use core::ffi::c_void;
use core::ptr::NonNull;
use std::ffi::CString;
use std::sync::Arc;
use std::time::Duration;

use crate::control::metrics::Metrics;
use crate::media::av::{AvError, EncodedPacket, StreamKind};
use crate::media::mux_rtmp::{
    FlvOptions, MuxError, RtmpSession, WriteDeadline, DEFAULT_RTMP_WRITE_STALL_MS,
};

use super::{
    av_interleaved_write_frame, av_opt_set, av_packet_rescale_ts, av_write_trailer,
    avcodec_parameters_from_context, avformat_alloc_output_context2, avformat_free_context,
    avformat_new_stream, avformat_write_header, avio_closep, avio_open2,
    strim_avformat_get_avio_flags, strim_avformat_get_flags, strim_avformat_get_flush_packets,
    strim_avformat_get_flv_flags, strim_avformat_get_pb_direct,
    strim_avformat_get_tcp_info, AVFormatContext, AVRational,
    AVIO_FLAG_WRITE, AV_OPT_SEARCH_CHILDREN,
};

use super::encoder::Encoder;

pub struct RtmpMuxer {
    ctx: NonNull<AVFormatContext>,
    deadline: Arc<WriteDeadline>,
    video_stream: Option<i32>,
    audio_stream: Option<i32>,
    video_time_base: Option<AVRational>,
    audio_time_base: Option<AVRational>,
    header_written: bool,
    trailer_written: bool,
    write_stall: Duration,
    flv: FlvOptions,
    metrics: Option<Arc<Metrics>>,
}

impl RtmpMuxer {
    pub fn open(url: &str, deadline: Arc<WriteDeadline>) -> Result<Self, MuxError> {
        Self::open_with_flv(url, deadline, FlvOptions::default())
    }

    pub fn open_with_flv(
        url: &str,
        deadline: Arc<WriteDeadline>,
        flv: FlvOptions,
    ) -> Result<Self, MuxError> {
        Self::open_with_flv_and_stall(url, deadline, flv, connect_stall())
    }

    pub fn open_with_flv_and_stall(
        url: &str,
        deadline: Arc<WriteDeadline>,
        flv: FlvOptions,
        stall: Duration,
    ) -> Result<Self, MuxError> {
        Self::open_with_format(url, "flv", deadline, flv, stall)
    }

    fn open_with_format(
        url: &str,
        format_name: &str,
        deadline: Arc<WriteDeadline>,
        flv: FlvOptions,
        stall: Duration,
    ) -> Result<Self, MuxError> {
        let url = CString::new(url)
            .map_err(|_| MuxError::Connect("URL contains a NUL byte".to_string()))?;
        let format = CString::new(format_name).expect("static format name");
        let mut ctx: *mut AVFormatContext = core::ptr::null_mut();

        let rc = unsafe {
            avformat_alloc_output_context2(
                &mut ctx,
                core::ptr::null(),
                format.as_ptr(),
                url.as_ptr(),
            )
        };
        if rc < 0 || ctx.is_null() {
            return Err(MuxError::Connect(format!(
                "avformat_alloc_output_context2: {}",
                AvError::new(rc, "avformat_alloc_output_context2").description()
            )));
        }
        let ctx = NonNull::new(ctx).expect("checked non-null");
        let deadline_ptr = Arc::as_ptr(&deadline) as *mut c_void;

        if let Err(error) = apply_flv_options(ctx, &flv) {
            unsafe { avformat_free_context(ctx.as_ptr()) };
            return Err(error);
        }

        let avio_flags = AVIO_FLAG_WRITE;
        deadline.arm(stall);
        let rc = unsafe {
            let ctx_ptr = ctx.as_ptr();
            (*ctx_ptr).interrupt_callback.callback = Some(deadline_interrupt);
            (*ctx_ptr).interrupt_callback.opaque = deadline_ptr;
            avio_open2(
                &mut (*ctx_ptr).pb,
                url.as_ptr(),
                avio_flags,
                &(*ctx_ptr).interrupt_callback,
                core::ptr::null_mut(),
            )
        };
        deadline.disarm();
        if rc < 0 {
            unsafe { avformat_free_context(ctx.as_ptr()) };
            return Err(MuxError::Connect(format!(
                "avio_open2: {}",
                AvError::new(rc, "avio_open2").description()
            )));
        }

        Ok(Self {
            ctx,
            deadline,
            video_stream: None,
            audio_stream: None,
            video_time_base: None,
            audio_time_base: None,
            header_written: false,
            trailer_written: false,
            write_stall: stall,
            flv,
            metrics: None,
        })
    }

    pub fn flv_options(&self) -> FlvOptions {
        self.flv
    }

    #[cfg(feature = "software")]
    #[doc(hidden)]
    pub fn allow_software_test_codecs(&mut self) {
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        unsafe {
            (*self.ctx.as_ptr()).strict_std_compliance = -1;
            (*self.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
    }

    #[doc(hidden)]
    pub fn disable_auto_bitstream_filters_for_test(&mut self) {
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        unsafe {
            (*self.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
    }

    pub fn applied_avio_flags(&self) -> i32 {
        unsafe { strim_avformat_get_avio_flags(self.ctx.as_ptr()) }
    }

    pub fn applied_flush_packets(&self) -> i32 {
        unsafe { strim_avformat_get_flush_packets(self.ctx.as_ptr()) }
    }

    pub fn applied_pb_direct(&self) -> i32 {
        unsafe { strim_avformat_get_pb_direct(self.ctx.as_ptr()) }
    }

    pub fn applied_flv_flags(&self) -> i32 {
        unsafe { strim_avformat_get_flv_flags(self.ctx.as_ptr()) }
    }

    pub fn applied_format_flags(&self) -> i32 {
        unsafe { strim_avformat_get_flags(self.ctx.as_ptr()) }
    }

    pub fn tcp_info(&self) -> Option<super::avformat::TcpInfo> {
        let mut info = super::avformat::TcpInfo::default();
        let rc = unsafe { strim_avformat_get_tcp_info(self.ctx.as_ptr(), &mut info) };
        (rc == 0 && info.valid == 1).then_some(info)
    }

    pub fn set_write_stall(&mut self, stall: Duration) {
        self.write_stall = stall;
    }

    pub fn set_metrics(&mut self, metrics: Arc<Metrics>) {
        self.metrics = Some(metrics);
    }

    pub fn add_video_stream(&mut self, encoder: &Encoder) -> Result<i32, MuxError> {
        let index = self.add_stream(encoder, StreamKind::Video)?;
        self.video_stream = Some(index);
        Ok(index)
    }

    pub fn add_audio_stream(&mut self, encoder: &Encoder) -> Result<i32, MuxError> {
        let index = self.add_stream(encoder, StreamKind::Audio)?;
        self.audio_stream = Some(index);
        Ok(index)
    }

    fn add_stream(&mut self, encoder: &Encoder, kind: StreamKind) -> Result<i32, MuxError> {
        let stream = unsafe { avformat_new_stream(self.ctx.as_ptr(), core::ptr::null()) };
        if stream.is_null() {
            return Err(MuxError::Header(
                "avformat_new_stream returned NULL".to_string(),
            ));
        }
        let index = unsafe { (*stream).index };
        let parameters = unsafe { (*stream).codecpar };
        if parameters.is_null() {
            return Err(MuxError::Header(
                "new stream has no codec parameters".to_string(),
            ));
        }
        let rc = unsafe { avcodec_parameters_from_context(parameters, encoder.context()) };
        if rc < 0 {
            return Err(MuxError::Header(format!(
                "avcodec_parameters_from_context({kind:?}): {}",
                AvError::new(rc, "avcodec_parameters_from_context").description()
            )));
        }
        let Some(time_base) = encoder.time_base else {
            return Err(MuxError::Header(format!(
                "{kind:?} encoder has no time base to rescale from"
            )));
        };
        unsafe { (*stream).time_base = time_base };
        match kind {
            StreamKind::Video => self.video_time_base = Some(time_base),
            StreamKind::Audio => self.audio_time_base = Some(time_base),
        }
        Ok(index)
    }

    pub fn write_header(&mut self) -> Result<(), MuxError> {
        if self.header_written {
            return Ok(());
        }
        self.deadline.arm(self.write_stall);
        let rc = unsafe { avformat_write_header(self.ctx.as_ptr(), core::ptr::null_mut()) };
        let aborted = self.deadline.aborted();
        self.deadline.disarm();
        if aborted {
            self.record_write_stall();
        }
        if rc < 0 {
            return Err(MuxError::Header(format!(
                "avformat_write_header: {}",
                AvError::new(rc, "avformat_write_header").description()
            )));
        }
        self.header_written = true;
        Ok(())
    }

    pub fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
        let (index, source_time_base) = match packet.stream() {
            StreamKind::Video => (self.video_stream, self.video_time_base),
            StreamKind::Audio => (self.audio_stream, self.audio_time_base),
        };
        let index = index
            .ok_or_else(|| MuxError::Write("packet for an unconfigured stream".to_string()))?;
        let source_time_base = source_time_base.ok_or_else(|| {
            MuxError::Write(format!(
                "packet for a stream without a source time base: {:?}",
                packet.stream()
            ))
        })?;

        let packet_bytes = packet.packet().size() as u64;
        let packet_ptr = packet.packet_mut().as_mut_ptr();
        let target_time_base = self.stream_time_base(index)?;
        unsafe {
            (*packet_ptr).stream_index = index;
            av_packet_rescale_ts(packet_ptr, source_time_base, target_time_base);
        }
        packet.set_dts(unsafe { (*packet_ptr).dts });
        packet.set_pts(unsafe { (*packet_ptr).pts });
        self.deadline.arm(self.write_stall);
        let rc = unsafe { av_interleaved_write_frame(self.ctx.as_ptr(), packet_ptr) };
        let aborted = self.deadline.aborted();
        self.deadline.disarm();
        if aborted {
            self.record_write_stall();
        }
        if rc < 0 {
            return Err(MuxError::Write(format!(
                "av_interleaved_write_frame: {}",
                AvError::new(rc, "av_interleaved_write_frame").description()
            )));
        }
        if let Some(metrics) = &self.metrics {
            metrics.add_rtmp_bytes_out(packet_bytes);
        }
        Ok(())
    }

    fn stream_time_base(&self, index: i32) -> Result<AVRational, MuxError> {
        let ctx = self.ctx.as_ptr();
        let stream = unsafe { *(*ctx).streams.offset(index as isize) };
        if stream.is_null() {
            return Err(MuxError::Write(format!(
                "output stream {index} is missing from the format context"
            )));
        }
        let time_base = unsafe { (*stream).time_base };
        if time_base.num <= 0 || time_base.den <= 0 {
            return Err(MuxError::Write(format!(
                "output stream {index} has an invalid time base {}/{}",
                time_base.num, time_base.den
            )));
        }
        Ok(time_base)
    }

    pub fn write_trailer(&mut self) -> Result<(), MuxError> {
        if !self.header_written || self.trailer_written {
            return Ok(());
        }
        self.deadline.arm(self.write_stall);
        let _rc = unsafe { av_write_trailer(self.ctx.as_ptr()) };
        let aborted = self.deadline.aborted();
        self.deadline.disarm();
        if aborted {
            self.record_write_stall();
        }
        self.trailer_written = true;
        Ok(())
    }

    fn record_write_stall(&self) {
        if let Some(metrics) = &self.metrics {
            metrics.inc_rtmp_write_stalls();
        }
    }

    pub fn deadline(&self) -> &Arc<WriteDeadline> {
        &self.deadline
    }
}

impl Drop for RtmpMuxer {
    fn drop(&mut self) {
        unsafe {
            let ctx = self.ctx.as_ptr();
            if !(*ctx).pb.is_null() {
                avio_closep(&mut (*ctx).pb);
            }
            avformat_free_context(ctx);
        }
    }
}

unsafe impl Send for RtmpMuxer {}

impl RtmpSession for RtmpMuxer {
    fn write_header(&mut self) -> Result<(), MuxError> {
        RtmpMuxer::write_header(self)
    }

    fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
        RtmpMuxer::write_packet(self, packet)
    }

    fn write_trailer(&mut self) -> Result<(), MuxError> {
        RtmpMuxer::write_trailer(self)
    }

    fn tcp_info(&self) -> Option<super::avformat::TcpInfo> {
        RtmpMuxer::tcp_info(self)
    }
}

fn connect_stall() -> Duration {
    Duration::from_millis(DEFAULT_RTMP_WRITE_STALL_MS)
}

fn apply_flv_options(
    ctx: NonNull<AVFormatContext>,
    flv: &FlvOptions,
) -> Result<(), MuxError> {
    let mut options: Vec<(&'static str, &'static str)> = Vec::new();
    if flv.no_duration_filesize {
        options.push(("flvflags", "no_duration_filesize"));
    }
    options.push(("flush_packets", if flv.flush_packets { "1" } else { "0" }));

    for (name, value) in options {
        let name_c = CString::new(name).expect("static option name");
        let value_c = CString::new(value).expect("static option value");
        let rc = unsafe {
            av_opt_set(
                ctx.as_ptr().cast(),
                name_c.as_ptr(),
                value_c.as_ptr(),
                AV_OPT_SEARCH_CHILDREN,
            )
        };
        if rc < 0 {
            return Err(MuxError::Connect(format!(
                "av_opt_set({name}={value}): {}",
                AvError::new(rc, "av_opt_set").description()
            )));
        }
    }
    Ok(())
}

unsafe extern "C" fn deadline_interrupt(opaque: *mut c_void) -> i32 {
    if opaque.is_null() {
        return 0;
    }
    let deadline = unsafe { &*(opaque as *const WriteDeadline) };
    deadline.interrupt()
}

#[cfg(test)]
#[path = "muxer_test.rs"]
mod tests;
