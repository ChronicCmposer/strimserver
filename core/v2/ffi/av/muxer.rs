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
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn d81_a_rejected_flv_option_fails_before_opening_avio() {
        let deadline = Arc::new(WriteDeadline::new());
        let result = RtmpMuxer::open_with_format(
            "rtmp://127.0.0.1:1/live/d81",
            "adts",
            deadline,
            FlvOptions::default(),
            super::connect_stall(),
        );
        let error = match result {
            Ok(_) => panic!("a rejected option must not return a muxer"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("av_opt_set"),
            "the error must come from option rejection, got: {error}"
        );
    }

    #[test]
    fn d7_header_and_trailer_arm_the_configured_stall() {
        use crate::ffi::av::{AVRational, AV_SAMPLE_FMT_S16};
        use std::io::Read;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut sink = [0u8; 4096];
            while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
        });

        let mut audio = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
        audio
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, 0)
            .expect("audio format");
        audio
            .set_time_base(AVRational { num: 1, den: 48_000 })
            .expect("time base");
        audio
            .set_bit_rate(160_000, None, None, None)
            .expect("bit rate");
        audio.set_global_header().expect("global header");
        audio.open().expect("libfdk_aac opens");

        let configured = Duration::from_millis(1_234);
        let deadline = Arc::new(WriteDeadline::new());
        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv_and_stall(
            &url,
            deadline.clone(),
            FlvOptions::default(),
            configured,
        )
        .expect("FLV output over TCP opens");
        assert_eq!(
            deadline.last_arm(),
            Some(configured),
            "connect must use the configured stall"
        );
        mux.add_audio_stream(&audio).expect("audio stream");

        deadline.arm(Duration::from_millis(7));
        deadline.disarm();
        mux.write_header().expect("FLV header writes over TCP");
        assert_eq!(
            deadline.last_arm(),
            Some(configured),
            "the FLV header must use the configured stall"
        );

        deadline.arm(Duration::from_millis(7));
        deadline.disarm();
        mux.write_trailer().expect("trailer is best effort");
        assert_eq!(
            deadline.last_arm(),
            Some(configured),
            "the FLV trailer must use the configured stall"
        );

        drop(mux);
        peer.join().expect("peer thread exits");
    }

    #[test]
    fn opening_an_unreachable_rtmp_url_is_bounded() {
        let deadline = Arc::new(WriteDeadline::new());
        let started = Instant::now();
        let result = RtmpMuxer::open("rtmp://127.0.0.1:1/live/strimserver-w6", deadline);
        assert!(result.is_err(), "an unreachable RTMP endpoint must fail");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "RTMP connect must be bounded by the interrupt deadline"
        );
    }
    #[test]
    fn empty_extradata_video_write_uses_the_extract_extradata_bsf() {
        use crate::ffi::av::{
            av_frame_get_buffer, AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P,
        };
        use crate::media::av::Frame;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let peer = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().expect("accept peer");
            std::thread::sleep(Duration::from_millis(500));
        });

        let mut encoder = Encoder::new("mpeg4").expect("mpeg4 is linked");
        encoder.set_pixel_format(AV_PIX_FMT_YUV420P).expect("yuv420p");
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
        encoder.send_frame(Some(&frame)).expect("mpeg4 accepts the I frame");
        encoder.send_frame(None).expect("flush frame");

        let mut packet = None;
        for _ in 0..8 {
            if let Some(encoded) = encoder.receive_packet().expect("receive packet") {
                packet = Some(encoded);
                break;
            }
        }
        let packet = packet.expect("mpeg4 emits a packet for the I frame");

        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        let metrics = Arc::new(Metrics::new("test", "test"));
        mux.set_metrics(metrics.clone());
        mux.add_video_stream(&encoder).expect("video stream");
        unsafe {
            let stream = *(*mux.ctx.as_ptr()).streams;
            let par = (*stream).codecpar;
            assert_eq!(
                (*par).extradata_size, 0,
                "the test must exercise the empty-extradata path"
            );
        }
        unsafe { (*mux.ctx.as_ptr()).strict_std_compliance = -1 };
        mux.write_header().expect("FLV header writes over TCP");

        let mut encoded = EncodedPacket::new(packet, StreamKind::Video, 0, 0, 1);
        mux.write_packet(&mut encoded)
            .expect("empty-extradata video write must resolve extract_extradata");
        let rendered = metrics.render();
        let bytes_line = rendered
            .lines()
            .find(|line| line.starts_with("strimserver_rtmp_bytes_out_total "))
            .expect("rtmp bytes series");
        assert!(
            !bytes_line.ends_with(" 0"),
            "a successful RtmpMuxer write must add bytes out: {bytes_line}"
        );

        drop(mux);
        peer.join().expect("peer thread exits");
    }

    #[test]
    fn d89_video_and_audio_rescale_into_the_flv_millisecond_time_base() {
        use crate::ffi::av::{
            av_frame_get_buffer, AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P,
            AV_SAMPLE_FMT_S16,
        };
        use crate::media::av::Frame;
        use std::io::Read;
        use std::sync::Mutex;

        let mut video = Encoder::new("mpeg4").expect("mpeg4 is linked");
        video.set_pixel_format(AV_PIX_FMT_YUV420P).expect("yuv420p");
        video.set_dimensions(64, 64).expect("dimensions");
        video
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("video time base");
        video
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        video
            .set_bit_rate(500_000, None, None, None)
            .expect("video bit rate");
        video.set_gop(12, 0).expect("gop");
        video.open().expect("mpeg4 opens");

        let mut audio = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
        audio
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, 0)
            .expect("audio format");
        audio
            .set_time_base(AVRational { num: 1, den: 48_000 })
            .expect("audio time base");
        audio
            .set_bit_rate(160_000, None, None, None)
            .expect("audio bit rate");
        audio
            .set_global_header()
            .expect("audio global header");
        audio.open().expect("libfdk_aac opens");

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut buffer = [0u8; 4096];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => sink
                        .lock()
                        .expect("capture lock")
                        .extend_from_slice(&buffer[..n]),
                }
            }
        });

        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        mux.add_video_stream(&video).expect("video stream");
        mux.add_audio_stream(&audio).expect("audio stream");
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        unsafe {
            (*mux.ctx.as_ptr()).strict_std_compliance = -1;
            (*mux.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
        mux.write_header().expect("FLV header writes over TCP");

        let write_encoded = |mux: &mut RtmpMuxer, packet: crate::media::av::Packet, kind| {
            let dts = packet.dts();
            let pts = packet.pts();
            let duration = packet.duration();
            let mut encoded = EncodedPacket::new(packet, kind, dts, pts, duration);
            mux.write_packet(&mut encoded)
                .expect("both streams must be accepted after rescaling");
        };

        for index in 1..=120 {
            let mut frame = Frame::new().expect("frame alloc");
            let rc = unsafe {
                let raw = frame.as_mut_ptr();
                (*raw).format = AV_PIX_FMT_YUV420P;
                (*raw).width = 64;
                (*raw).height = 64;
                (*raw).pts = index;
                (*raw).pict_type = AV_PICTURE_TYPE_I;
                av_frame_get_buffer(raw, 0)
            };
            assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
            video.send_frame(Some(&frame)).expect("video frame accepted");
            drain_encoder(&mut video, &mut mux, StreamKind::Video, &write_encoded);
        }
        video.send_frame(None).expect("video flush accepted");
        drain_encoder(&mut video, &mut mux, StreamKind::Video, &write_encoded);

        for index in 0..94 {
            let frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, index * 1_024)
                .expect("audio frame allocates");
            audio.send_frame(Some(&frame)).expect("audio frame accepted");
            drain_encoder(&mut audio, &mut mux, StreamKind::Audio, &write_encoded);
        }
        audio.send_frame(None).expect("audio flush accepted");
        drain_encoder(&mut audio, &mut mux, StreamKind::Audio, &write_encoded);

        mux.write_trailer().expect("FLV trailer writes");
        drop(mux);
        peer.join().expect("peer thread exits");

        let bytes = captured.lock().expect("capture lock");
        let tags = flv_tag_timestamps(&bytes);
        let video_timestamps: Vec<u32> = tags
            .iter()
            .filter(|(kind, _)| *kind == 9)
            .map(|(_, timestamp)| *timestamp)
            .collect();
        let audio_timestamps: Vec<u32> = tags
            .iter()
            .filter(|(kind, _)| *kind == 8)
            .map(|(_, timestamp)| *timestamp)
            .collect();
        assert!(
            !video_timestamps.is_empty() && !audio_timestamps.is_empty(),
            "the receiver must see both FLV streams (captured {} bytes)",
            bytes.len()
        );
        let max_video = *video_timestamps.iter().max().expect("video tags");
        let max_audio = *audio_timestamps.iter().max().expect("audio tags");
        assert!(
            (1_800..=2_200).contains(&max_video),
            "video FLV timestamps must be milliseconds on the ~2 s timeline, got {max_video}"
        );
        assert!(
            (1_800..=2_200).contains(&max_audio),
            "audio FLV timestamps must be milliseconds on the ~2 s timeline, got {max_audio}"
        );
        assert!(
            video_timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
            "video FLV timestamps must not regress"
        );
        assert!(
            audio_timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
            "audio FLV timestamps must not regress"
        );
        assert_rescaled_spacing(&video_timestamps[1..], "video", 10, 25);
        assert_rescaled_spacing(&audio_timestamps, "audio", 15, 30);
    }

    #[test]
    fn d90_first_video_packet_uses_generated_dts_not_the_encoder_lead() {
        use crate::ffi::av::{
            av_frame_get_buffer, AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P,
        };
        use crate::media::av::Frame;
        use std::io::Read;
        use std::sync::Mutex;

        let mut video = Encoder::new("mpeg4").expect("mpeg4 is linked");
        video.set_pixel_format(AV_PIX_FMT_YUV420P).expect("yuv420p");
        video.set_dimensions(64, 64).expect("dimensions");
        video
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("video time base");
        video
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        video
            .set_bit_rate(500_000, None, None, None)
            .expect("bit rate");
        video.set_gop(12, 0).expect("gop");
        video.open().expect("mpeg4 opens");

        let mut packets = Vec::new();
        for index in 0..6 {
            let mut frame = Frame::new().expect("frame alloc");
            let rc = unsafe {
                let raw = frame.as_mut_ptr();
                (*raw).format = AV_PIX_FMT_YUV420P;
                (*raw).width = 64;
                (*raw).height = 64;
                (*raw).pts = index;
                (*raw).pict_type = AV_PICTURE_TYPE_I;
                av_frame_get_buffer(raw, 0)
            };
            assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
            video.send_frame(Some(&frame)).expect("video frame accepted");
            while let Some(packet) = video.receive_packet().expect("receive packet") {
                packets.push(packet);
            }
        }
        video.send_frame(None).expect("video flush accepted");
        while let Some(packet) = video.receive_packet().expect("receive packet") {
            packets.push(packet);
        }
        assert!(
            packets.len() >= 6,
            "the test needs at least six encoded packets, got {}",
            packets.len()
        );

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut buffer = [0u8; 4096];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => sink
                        .lock()
                        .expect("capture lock")
                        .extend_from_slice(&buffer[..n]),
                }
            }
        });

        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        mux.add_video_stream(&video).expect("video stream");
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        unsafe {
            (*mux.ctx.as_ptr()).strict_std_compliance = -1;
            (*mux.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
        mux.write_header().expect("FLV header writes over TCP");

        let delay = crate::media::dts_gen::resolve_reorder_delay(2, 4);
        assert_eq!(delay, 4, "default b_frames must win over has_b_frames");
        let mut generator = crate::media::dts_gen::VideoDtsGen::new(delay, true)
            .expect("resolved delay is valid");
        for pts in 0..=5 {
            generator.record_pts(pts);
        }
        let presentation = [0i64, 5, 4, 3, 2, 1];
        let mut generated = Vec::new();
        for (index, packet) in packets.into_iter().take(6).enumerate() {
            let pts = presentation[index];
            let ahead_dts = pts + 32;
            let mut encoded =
                EncodedPacket::new(packet, StreamKind::Video, ahead_dts, pts, 1);
            assert_eq!(encoded.dts(), ahead_dts, "the encoder lead is injected");
            let dts = generator.fill_pkt(pts, 1);
            assert!(dts <= pts, "helper DTS {dts} must not exceed PTS {pts}");
            generated.push(dts);
            encoded.set_dts(dts);
            encoded.set_pts(pts);
            mux.write_packet(&mut encoded).unwrap_or_else(|error| {
                panic!("packet {index} (pts={pts}, dts={dts}) must be accepted: {error}")
            });
        }
        assert!(
            generated.windows(2).all(|pair| pair[0] < pair[1]),
            "resolved delay must keep decode-order DTS strictly increasing: {generated:?}"
        );

        mux.write_trailer().expect("FLV trailer writes");
        drop(mux);
        peer.join().expect("peer thread exits");

        let bytes = captured.lock().expect("capture lock");
        let video_timestamps: Vec<u32> = flv_tag_timestamps(&bytes)
            .into_iter()
            .filter(|(kind, _)| *kind == 9)
            .map(|(_, timestamp)| timestamp)
            .collect();
        assert!(
            video_timestamps.len() >= 6,
            "the receiver must see the video tags (captured {} bytes)",
            bytes.len()
        );
        assert_eq!(
            video_timestamps[0], 0,
            "the negative-start DTS must be absorbed to 0 ms, got {}",
            video_timestamps[0]
        );
        assert!(
            video_timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
            "the written video DTS timeline must not regress: {video_timestamps:?}"
        );
    }

    #[test]
    fn d90_reordered_decode_order_gets_the_helper_dts() {
        let mut generator = crate::media::dts_gen::VideoDtsGen::new(2, true)
            .expect("delay 2 is valid");
        for pts in 0..=4 {
            generator.record_pts(pts);
        }
        let presentation = [0i64, 3, 1, 2, 4];
        let generated: Vec<i64> = presentation
            .iter()
            .map(|&pts| generator.fill_pkt(pts, 1))
            .collect();
        assert_eq!(
            generated,
            vec![-2, -1, 0, 1, 2],
            "the helper must preserve the decode-order spacing"
        );
        assert_ne!(
            generated,
            vec![0, 1, 1, 2],
            "the old clamp flattened reordered DTS"
        );
        let composition: Vec<i64> = presentation
            .iter()
            .zip(generated.iter())
            .map(|(&pts, &dts)| pts - dts)
            .collect();
        assert_eq!(
            composition,
            vec![2, 4, 1, 1, 2],
            "PTS is untouched, so presentation spacing is preserved"
        );
    }

    #[test]
    fn d90_reordered_video_with_helper_dts_is_accepted_by_the_flv_mux() {
        use crate::ffi::av::{
            av_frame_get_buffer, AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P,
        };
        use crate::media::av::Frame;
        use std::io::Read;
        use std::sync::Mutex;

        let mut video = Encoder::new("mpeg4").expect("mpeg4 is linked");
        video.set_pixel_format(AV_PIX_FMT_YUV420P).expect("yuv420p");
        video.set_dimensions(64, 64).expect("dimensions");
        video
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("video time base");
        video
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        video
            .set_bit_rate(500_000, None, None, None)
            .expect("bit rate");
        video.set_gop(12, 0).expect("gop");
        video.open().expect("mpeg4 opens");

        let mut packets = Vec::new();
        for index in 0..8 {
            let mut frame = Frame::new().expect("frame alloc");
            let rc = unsafe {
                let raw = frame.as_mut_ptr();
                (*raw).format = AV_PIX_FMT_YUV420P;
                (*raw).width = 64;
                (*raw).height = 64;
                (*raw).pts = index;
                (*raw).pict_type = AV_PICTURE_TYPE_I;
                av_frame_get_buffer(raw, 0)
            };
            assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
            video.send_frame(Some(&frame)).expect("video frame accepted");
            while let Some(packet) = video.receive_packet().expect("receive packet") {
                packets.push(packet);
            }
        }
        video.send_frame(None).expect("video flush accepted");
        while let Some(packet) = video.receive_packet().expect("receive packet") {
            packets.push(packet);
        }
        assert!(
            packets.len() >= 8,
            "the test needs at least eight encoded packets, got {}",
            packets.len()
        );

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut buffer = [0u8; 4096];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => sink
                        .lock()
                        .expect("capture lock")
                        .extend_from_slice(&buffer[..n]),
                }
            }
        });

        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        mux.add_video_stream(&video).expect("video stream");
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        unsafe {
            (*mux.ctx.as_ptr()).strict_std_compliance = -1;
            (*mux.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
        mux.write_header().expect("FLV header writes over TCP");

        let mut generator = crate::media::dts_gen::VideoDtsGen::new(2, true)
            .expect("delay 2 is valid");
        for pts in 0..8 {
            generator.record_pts(pts);
        }
        let presentation = [0i64, 2, 1, 3, 2, 4, 3, 5];
        for (index, packet) in packets.into_iter().take(8).enumerate() {
            let pts = presentation[index];
            let dts = generator.fill_pkt(pts, 1);
            let mut encoded = EncodedPacket::new(packet, StreamKind::Video, dts, pts, 1);
            encoded.set_dts(dts);
            encoded.set_pts(pts);
            mux.write_packet(&mut encoded).unwrap_or_else(|error| {
                panic!("packet {index} (pts={pts}, dts={dts}) must be accepted: {error}")
            });
        }

        mux.write_trailer().expect("FLV trailer writes");
        drop(mux);
        peer.join().expect("peer thread exits");

        let bytes = captured.lock().expect("capture lock");
        let video_timestamps: Vec<u32> = flv_tag_timestamps(&bytes)
            .into_iter()
            .filter(|(kind, _)| *kind == 9)
            .map(|(_, timestamp)| timestamp)
            .collect();
        assert!(
            video_timestamps.len() >= 8,
            "the receiver must see all eight reordered video tags, got {}",
            video_timestamps.len()
        );
        assert!(
            video_timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
            "reordered video DTS must still be non-decreasing: {video_timestamps:?}"
        );
    }

    fn assert_rescaled_spacing(timestamps: &[u32], label: &str, min: u32, max: u32) {
        let deltas: Vec<u32> = timestamps
            .windows(2)
            .map(|pair| pair[1].saturating_sub(pair[0]))
            .collect();
        assert!(
            deltas.iter().any(|delta| (min..=max).contains(delta)),
            "{label} timestamps must advance at the rescaled rate; deltas: {deltas:?}"
        );
        assert!(
            deltas.iter().all(|delta| *delta <= max + 10),
            "{label} timestamps advanced far faster than the encoder time base; deltas: {deltas:?}"
        );
    }

    fn drain_encoder(
        encoder: &mut Encoder,
        mux: &mut RtmpMuxer,
        kind: StreamKind,
        write: &impl Fn(&mut RtmpMuxer, crate::media::av::Packet, StreamKind),
    ) {
        while let Some(packet) = encoder.receive_packet().expect("receive packet") {
            write(mux, packet, kind);
        }
    }

    fn flv_tag_timestamps(bytes: &[u8]) -> Vec<(u8, u32)> {
        let mut tags = Vec::new();
        let mut end = bytes.len();
        while end >= 4 {
            let previous_size = u32::from_be_bytes([
                bytes[end - 4],
                bytes[end - 3],
                bytes[end - 2],
                bytes[end - 1],
            ]) as usize;
            if previous_size < 11 || previous_size > end - 4 {
                break;
            }
            let start = end - 4 - previous_size;
            let kind = bytes[start];
            if kind != 8 && kind != 9 && kind != 18 {
                break;
            }
            let size = ((bytes[start + 1] as usize) << 16)
                | ((bytes[start + 2] as usize) << 8)
                | bytes[start + 3] as usize;
            if size + 11 != previous_size {
                break;
            }
            let timestamp = ((bytes[start + 4] as u32) << 16)
                | ((bytes[start + 5] as u32) << 8)
                | bytes[start + 6] as u32
                | ((bytes[start + 7] as u32) << 24);
            tags.push((kind, timestamp));
            end = start;
            if end == 13 {
                break;
            }
        }
        tags.reverse();
        tags
    }

    #[test]
    fn rtmp_write_stall_metric_is_wired_at_the_muxer() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let peer = std::thread::spawn(move || {
            let _stream = listener.accept().expect("accept peer");
            std::thread::sleep(Duration::from_millis(200));
        });
        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        let metrics = Arc::new(Metrics::new("test", "test"));
        mux.set_metrics(metrics.clone());
        mux.record_write_stall();
        let rendered = metrics.render();
        assert!(
            rendered.contains("strimserver_rtmp_write_stalls_total 1"),
            "{rendered}"
        );
        drop(mux);
        peer.join().expect("peer thread exits");
    }
}
