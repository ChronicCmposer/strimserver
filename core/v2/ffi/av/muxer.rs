//! Safe FLV/RTMP muxer wrapper (`RtmpMuxer`, CONTRACT §2).
//!
//! Owns one FLV output `AVFormatContext` and its `AVIOContext`.  Encoder
//! `AVCodecParameters` are copied into fresh output streams, and the shared
//! [`WriteDeadline`] drives libav's interrupt callback so a stalled socket
//! aborts the write (design §5.10).  Implements the Wave 2 [`RtmpSession`]
//! seam.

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

/// An opened FLV output context.
pub struct RtmpMuxer {
    ctx: NonNull<AVFormatContext>,
    deadline: Arc<WriteDeadline>,
    video_stream: Option<i32>,
    audio_stream: Option<i32>,
    /// Source time base each stream's encoder stamps packets in.  The FLV
    /// header overwrites `AVStream::time_base`, so the pre-header value must be
    /// kept here to rescale packets at the write boundary (D89).
    video_time_base: Option<AVRational>,
    audio_time_base: Option<AVRational>,
    header_written: bool,
    trailer_written: bool,
    write_stall: Duration,
    flv: FlvOptions,
    /// Optional media metrics. Attached by the production `open_session` so
    /// packet bytes and deadline stalls are counted at the muxer write seam
    /// (MAJ-01/D-06). Tests can attach their own registry.
    metrics: Option<Arc<Metrics>>,
}

impl RtmpMuxer {
    /// Allocate an FLV output context and open its RTMP URL for writing using
    /// the default v1 FLV profile.
    pub fn open(url: &str, deadline: Arc<WriteDeadline>) -> Result<Self, MuxError> {
        Self::open_with_flv(url, deadline, FlvOptions::default())
    }

    /// Open the RTMP URL with an explicit [`FlvOptions`] profile.
    pub fn open_with_flv(
        url: &str,
        deadline: Arc<WriteDeadline>,
        flv: FlvOptions,
    ) -> Result<Self, MuxError> {
        Self::open_with_flv_and_stall(url, deadline, flv, connect_stall())
    }

    /// Open with the configured `RTMP_WRITE_STALL_MS`, applied before the
    /// connect so `avio_open2`, the header, and the trailer all share it.
    pub fn open_with_flv_and_stall(
        url: &str,
        deadline: Arc<WriteDeadline>,
        flv: FlvOptions,
        stall: Duration,
    ) -> Result<Self, MuxError> {
        Self::open_with_format(url, "flv", deadline, flv, stall)
    }

    /// Open an output context for `format_name`.  Production always passes
    /// `"flv"`; the explicit name lets the failure test force an option
    /// rejection through this same apply/AVIO path (D81).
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

        // SAFETY: `ctx` is a writable out-pointer; the strings outlive the
        // call.  On success libav returns an owned context.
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

        // Apply the caller's FLV tuning before the AVIO is opened so the
        // format and protocol see it.  On rejection the freshly allocated
        // context must be freed before returning (D81).
        if let Err(error) = apply_flv_options(ctx, &flv) {
            // SAFETY: the context was just allocated and is owned here; it is
            // not used after this free.
            unsafe { avformat_free_context(ctx.as_ptr()) };
            return Err(error);
        }

        // v1 parity (D112): ffmpeg's output AVIO is opened write-only.  Direct
        // IO makes FLV's onMetaData size back-patch a no-op, so the RTMP data
        // message length stays 0 and the receiver loses chunk sync.
        let avio_flags = AVIO_FLAG_WRITE;
        // SAFETY: `ctx` is live.  The opaque pointer points into the Arc we
        // keep alive in this struct; the callback only reads it.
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
            // SAFETY: the context was just allocated and is owned here.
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

    /// The FLV profile this session was opened with.
    pub fn flv_options(&self) -> FlvOptions {
        self.flv
    }

    /// Relax FLV's official-profile codec gate for the software integration
    /// tests, which must mux the only linked software video encoder (`mpeg4`).
    ///
    /// Production never needs this: the release path muxes H.264 from NVENC.
    /// Call after `open_with_flv` and before `add_video_stream`/`write_header`.
    #[cfg(feature = "software")]
    #[doc(hidden)]
    pub fn allow_software_test_codecs(&mut self) {
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        // SAFETY: `ctx` is live and owned by this muxer; these are documented
        // AVFormatContext fields.
        unsafe {
            (*self.ctx.as_ptr()).strict_std_compliance = -1;
            (*self.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
    }

    /// Disable libav's automatic output bitstream filters.
    ///
    /// Test-only: synthetic H.264 streams with no extradata would otherwise
    /// get FLV's `extract_extradata` filter inserted, which rejects arbitrary
    /// framing payloads.  Production H.264 (NVENC) always carries extradata.
    #[doc(hidden)]
    pub fn disable_auto_bitstream_filters_for_test(&mut self) {
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        // SAFETY: `ctx` is live and owned by this muxer.
        unsafe {
            (*self.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
    }

    /// The `avio_flags` the format context actually holds.
    pub fn applied_avio_flags(&self) -> i32 {
        // SAFETY: `ctx` is live and owned by this muxer.
        unsafe { strim_avformat_get_avio_flags(self.ctx.as_ptr()) }
    }

    /// The `flush_packets` field the format context actually holds.
    pub fn applied_flush_packets(&self) -> i32 {
        // SAFETY: `ctx` is live and owned by this muxer.
        unsafe { strim_avformat_get_flush_packets(self.ctx.as_ptr()) }
    }

    /// Whether the opened AVIO context has `direct` set.
    pub fn applied_pb_direct(&self) -> i32 {
        // SAFETY: `ctx` is live and owned by this muxer.
        unsafe { strim_avformat_get_pb_direct(self.ctx.as_ptr()) }
    }

    /// The `flvflags` bits the FLV private context actually holds.
    pub fn applied_flv_flags(&self) -> i32 {
        // SAFETY: `ctx` is live and owned by this muxer.
        unsafe { strim_avformat_get_flv_flags(self.ctx.as_ptr()) }
    }

    /// The format flags (`AVFMT_FLAG_*`) the context actually holds.
    pub fn applied_format_flags(&self) -> i32 {
        // SAFETY: `ctx` is live and owned by this muxer.
        unsafe { strim_avformat_get_flags(self.ctx.as_ptr()) }
    }

    /// Poll the RTMP socket's Linux `TCP_INFO` (non-blocking, 1 Hz).
    pub fn tcp_info(&self) -> Option<super::avformat::TcpInfo> {
        let mut info = super::avformat::TcpInfo::default();
        // SAFETY: `ctx` is live; `info` is the exact shim layout.
        let rc = unsafe { strim_avformat_get_tcp_info(self.ctx.as_ptr(), &mut info) };
        (rc == 0 && info.valid == 1).then_some(info)
    }

    /// Override the per-packet write-stall bound (`RTMP_WRITE_STALL_MS`).
    pub fn set_write_stall(&mut self, stall: Duration) {
        self.write_stall = stall;
    }

    /// Attach the metrics registry so successful packet writes add their byte
    /// count and deadline-expired writes increment the stall counter.
    pub fn set_metrics(&mut self, metrics: Arc<Metrics>) {
        self.metrics = Some(metrics);
    }

    /// Create the video output stream and copy the encoder parameters.
    pub fn add_video_stream(&mut self, encoder: &Encoder) -> Result<i32, MuxError> {
        let index = self.add_stream(encoder, StreamKind::Video)?;
        self.video_stream = Some(index);
        Ok(index)
    }

    /// Create the audio output stream and copy the encoder parameters.
    pub fn add_audio_stream(&mut self, encoder: &Encoder) -> Result<i32, MuxError> {
        let index = self.add_stream(encoder, StreamKind::Audio)?;
        self.audio_stream = Some(index);
        Ok(index)
    }

    fn add_stream(&mut self, encoder: &Encoder, kind: StreamKind) -> Result<i32, MuxError> {
        // SAFETY: `ctx` is a live output context; libav owns the new stream
        // for the context's lifetime.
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
        // SAFETY: stream and encoder contexts are live; libav copies the
        // parameters into the stream's owned block.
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
        // SAFETY: `stream` is owned by the live context.
        unsafe { (*stream).time_base = time_base };
        match kind {
            StreamKind::Video => self.video_time_base = Some(time_base),
            StreamKind::Audio => self.audio_time_base = Some(time_base),
        }
        Ok(index)
    }

    /// Write the FLV header and start the RTMP session.
    pub fn write_header(&mut self) -> Result<(), MuxError> {
        if self.header_written {
            return Ok(());
        }
        // The header handshake writes over the freshly connected socket, so
        // bound it with the configured RTMP_WRITE_STALL_MS.
        self.deadline.arm(self.write_stall);
        // SAFETY: `ctx` is live with an open `pb`; NULL options.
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

    /// Write one encoded packet to its stream.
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
        // The FLV header forces every output stream to `1/1000`, so the packet
        // must be rescaled out of the encoder time base before the interleaver
        // sees it (D89).
        let target_time_base = self.stream_time_base(index)?;
        // SAFETY: `packet_ptr` is live and owned by `packet`; setting the
        // stream index and rescaling its timestamps in place is the documented
        // muxer contract.
        unsafe {
            (*packet_ptr).stream_index = index;
            av_packet_rescale_ts(packet_ptr, source_time_base, target_time_base);
        }
        packet.set_dts(unsafe { (*packet_ptr).dts });
        packet.set_pts(unsafe { (*packet_ptr).pts });
        // A stalled peer must abort the blocking write: arm the shared
        // RTMP_WRITE_STALL_MS deadline for every packet, not just connect.
        self.deadline.arm(self.write_stall);
        // SAFETY: `ctx` is live; the muxer takes ownership of the packet's
        // data references and unrefs the packet before returning.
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

    /// The current time base of output stream `index`, read after the header
    /// has applied the muxer's time base (FLV forces `1/1000`, D89).
    fn stream_time_base(&self, index: i32) -> Result<AVRational, MuxError> {
        let ctx = self.ctx.as_ptr();
        // SAFETY: `ctx` is live and owns its stream array; the index came from
        // `avformat_new_stream`.
        let stream = unsafe { *(*ctx).streams.offset(index as isize) };
        if stream.is_null() {
            return Err(MuxError::Write(format!(
                "output stream {index} is missing from the format context"
            )));
        }
        // SAFETY: `stream` is a live AVStream owned by the context.
        let time_base = unsafe { (*stream).time_base };
        if time_base.num <= 0 || time_base.den <= 0 {
            return Err(MuxError::Write(format!(
                "output stream {index} has an invalid time base {}/{}",
                time_base.num, time_base.den
            )));
        }
        Ok(time_base)
    }

    /// Write the FLV trailer/END on graceful stop.
    ///
    /// The trailer is best-effort: a dead endpoint may already have dropped
    /// the socket, and failing the shutdown path for a missing END tag would
    /// turn a graceful stop into a fatal error.  The write is still bounded by
    /// the shared deadline, and the context is closed by `Drop` either way.
    pub fn write_trailer(&mut self) -> Result<(), MuxError> {
        if !self.header_written || self.trailer_written {
            return Ok(());
        }
        self.deadline.arm(self.write_stall);
        // SAFETY: `ctx` is live and the header was written.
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

    /// The shared write-stall deadline.
    pub fn deadline(&self) -> &Arc<WriteDeadline> {
        &self.deadline
    }
}

impl Drop for RtmpMuxer {
    fn drop(&mut self) {
        // SAFETY: `ctx` is live and owned here.  Close the AVIO context (if
        // still open), then free the format context.  The deadline Arc drops
        // afterwards, after the callback pointer is no longer reachable.
        unsafe {
            let ctx = self.ctx.as_ptr();
            if !(*ctx).pb.is_null() {
                avio_closep(&mut (*ctx).pb);
            }
            avformat_free_context(ctx);
        }
    }
}

// SAFETY: the context and deadline handle are uniquely owned and may move
// between threads; `Sync` is deliberately not implemented.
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

/// Apply the configured FLV/RTMP tuning options to a freshly allocated
/// output context.  The declared [`FlvOptions`] are the single source of truth.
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
        // SAFETY: `ctx` is a live output context; both strings outlive the
        // call and libav copies the value into its option table.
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
    // SAFETY: `opaque` is the `Arc::as_ptr` of a `WriteDeadline` kept alive by
    // the owning `RtmpMuxer` for at least as long as libav can call us.
    let deadline = unsafe { &*(opaque as *const WriteDeadline) };
    deadline.interrupt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn d81_a_rejected_flv_option_fails_before_opening_avio() {
        // A non-FLV muxer has no `flvflags` private option, so the production
        // apply path rejects it.  This exercises the error branch that used to
        // leak the freshly allocated AVFormatContext (D81).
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

    /// D7/EF5 + MAJ-13: the configured `RTMP_WRITE_STALL_MS` (not the 2 s
    /// default) must bound connect, header, and trailer writes.  We observe
    /// the stall each call arms through [`WriteDeadline::last_arm`], so the
    /// assertion is exact and does not depend on wall-clock timing.
    #[test]
    fn d7_header_and_trailer_arm_the_configured_stall() {
        use crate::ffi::av::{AVRational, AV_SAMPLE_FMT_S16};
        use std::io::Read;

        // A peer that drains everything, so connect/header/trailer complete.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut sink = [0u8; 4096];
            while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
        });

        // Audio-only: libfdk_aac is an official FLV codec, so the header path
        // emits no codec warnings that could perturb the global log bridge.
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

        // Poison the recording so a header that armed the constant would show.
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
    /// D85: the FLV muxer auto-inserts `extract_extradata` on the first packet
    /// when a H264/HEVC/VVC/AV1/MPEG4 stream has no extradata.  The mpeg4
    /// encoder does not set global-header extradata by default, so writing its
    /// first packet exercises the empty-extradata path.  If the BSF were not
    /// registered, libav would fail this write with AVERROR_BSF_NOT_FOUND.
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
        // SAFETY: `frame` owns a live AVFrame; filling its public fields and
        // allocating the pixel buffer is the normal encode setup.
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
        // SAFETY: `mux` owns the context and its stream array; the mpeg4
        // encoder does not emit global-header extradata, which is the path
        // FLV detects to insert `extract_extradata`.
        unsafe {
            let stream = *(*mux.ctx.as_ptr()).streams;
            let par = (*stream).codecpar;
            assert_eq!(
                (*par).extradata_size, 0,
                "the test must exercise the empty-extradata path"
            );
        }
        // The mpeg4 encoder is a CPU stand-in for the NVENC H264 path; FLV's
        // official profile gates mpeg4 behind strict=-1.  This is test-only
        // and does not change the production FLV profile.
        // SAFETY: `mux` owns a live output context and is not writing yet.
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

    /// D89: the FLV header forces every stream to a `1/1000` time base, so the
    /// muxer must rescale packet timestamps from each encoder's time base
    /// before `av_interleaved_write_frame`.  This drives real mpeg4 video
    /// (`1/60`) and libfdk AAC audio (`1/48000`) through the real FLV header
    /// and reads the timestamps the muxer actually wrote from the FLV tags.
    /// Before the fix the video tags carried frame counts (~119 ms) and the
    /// audio tags carried sample counts (~95 s); after the fix both land on the
    /// same ~2 s wall-clock timeline and every write is accepted.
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
        // Test-only: FLV's official profile gates mpeg4 behind strict=-1.
        // Disable the auto bitstream filter so this mirrors the production
        // H.264 stream, which carries global-header extradata and therefore
        // does not get FLV's `extract_extradata` BSF.  That BSF rescales packet
        // timestamps itself and would mask the muxer's missing rescale.
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        // SAFETY: `mux` owns a live output context and is not writing yet.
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

        // 120 video frames at 60 fps (2 s).  Start at PTS 1 so the encoder's
        // first DTS is 0, keeping the FLV tag timestamps simple to read.
        for index in 1..=120 {
            let mut frame = Frame::new().expect("frame alloc");
            // SAFETY: `frame` owns a live AVFrame; the fields and the pixel
            // buffer are the normal encode setup.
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

        // 94 AAC frames of 1024 samples (about 2 s) at 48 kHz.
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
        // The first video tag is the codec sequence header written by
        // `write_header`, not a timed frame.  Since D112 let FLV back-patch the
        // metadata size, the backward tag walk now reaches it; exclude it so
        // the spacing check measures real frames.
        assert_rescaled_spacing(&video_timestamps[1..], "video", 10, 25);
        // Rescaling changes the per-packet spacing: 1/60 video is ~17 ms and
        // 1024 samples at 48 kHz is ~21 ms.  Without the rescale the video
        // spacing is one unit and the audio spacing is 1024 units, so these
        // bounds catch a missing rescale on either stream.
        assert_rescaled_spacing(&audio_timestamps, "audio", 15, 30);
    }

    /// D90: the first video packet can arrive with a positive DTS lead
    /// (`pts=0`, `dts=32` in `1/60`).  This models the canary shape and drives
    /// it through the production mux boundary and a real FLV receiver.  The
    /// helper generates DTS from the recorded input PTS, so the encoder's
    /// ahead DTS is never forwarded: the first written DTS is 0, no DTS
    /// exceeds its PTS, and DTS never regresses.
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

        // Collect real encoded packets, then rewrite only their timestamps to
        // the NVENC-shaped sequence (PTS 0,1,2,3; DTS 32,33,34,35).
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
        // Test-only: FLV's official profile gates mpeg4 behind strict=-1, and
        // disabling auto-BSF mirrors production H.264 global-header extradata.
        unsafe {
            (*mux.ctx.as_ptr()).strict_std_compliance = -1;
            (*mux.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
        mux.write_header().expect("FLV header writes over TCP");

        // The default production resolution: the pinned NVENC declares
        // `has_b_frames = 2` but the configured depth (`EGRESS_NVENC_BFRAMES`)
        // is 4.  The resolver must pick 4 so the observed decode-order shape
        // `[0, 5, 4, 3, 2, 1]` stays monotonic.  The old delay-2 resolution
        // produced `[-2, -1, 0, 3, 2, 1]`, which the FLV interleaver rejects
        // (`3 -> 2 -> 1`); this test therefore fails without the fix.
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
            // Inject the canary shape: the encoder hands over DTS 32 ticks
            // ahead of PTS.  The helper must discard it, not forward it.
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

    /// D90: a reordered decode order must receive the helper's decode-order
    /// DTS, not the old mux clamp's flattened `[0, 1, 1, 2]`.  PTS is never
    /// reordered, so the composition time still describes presentation order.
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

    /// D90: the helper's reordered decode timeline must survive the real FLV
    /// header, interleaver, and TCP write.  The old code either rejected the
    /// first packet (`pts < dts`) or flattened the reorder.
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

        // Input frames arrive in display order 0..8; the encoder emits them in
        // reordered decode order.  The generator sees the input PTS records,
        // then generates one DTS per output packet.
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

    /// Walk the FLV tags backwards using each tag's trailing `PreviousTagSize`.
    /// The tags written before a reconnect boundary may not start at the FLV
    /// header, so a backward walk is more robust than a forward one.  The walk
    /// stops when the trailing size no longer matches the tag header.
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

    /// D-06: the muxer's write-stall seam increments the metric. The deadline
    /// expiry path calls this same helper from header/packet/trailer.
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

