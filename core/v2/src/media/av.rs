use core::ffi::c_int;
use core::fmt;
use core::ptr::NonNull;

use crate::ffi::av::{
    self, AVRational, AVFrame, AVPacket, AV_FRAME_FLAG_KEY, AV_SAMPLE_FMT_FLTP,
    AV_SAMPLE_FMT_NONE, AV_SAMPLE_FMT_S16, AV_SAMPLE_FMT_S32, AV_SAMPLE_FMT_U8,
};

pub use crate::ffi::av::{
    Decoder, Encoder, FilterGraph, HwDevice, HwFramesContext, InputDemuxer, RtmpMuxer,
    VideoSourceParams,
};

const AV_SAMPLE_FMT_FLT: c_int = 3;
const AV_SAMPLE_FMT_DBL: c_int = 4;
const AV_SAMPLE_FMT_U8P: c_int = 5;
const AV_SAMPLE_FMT_S16P: c_int = 6;
const AV_SAMPLE_FMT_S32P: c_int = 7;
const AV_SAMPLE_FMT_DBLP: c_int = 9;
const AV_SAMPLE_FMT_S64: c_int = 10;
const AV_SAMPLE_FMT_S64P: c_int = 11;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AvError {
    pub code: c_int,
    pub operation: &'static str,
}

impl AvError {
    pub const fn new(code: c_int, operation: &'static str) -> Self {
        Self { code, operation }
    }

    pub fn description(&self) -> String {
        let mut buf = [0 as core::ffi::c_char; 256];
        let rc = unsafe { av::av_strerror(self.code, buf.as_mut_ptr(), buf.len()) };
        if rc < 0 {
            return format!("error {}", self.code);
        }
        let text = unsafe { core::ffi::CStr::from_ptr(buf.as_ptr()) };
        text.to_string_lossy().into_owned()
    }
}

impl fmt::Debug for AvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AvError {{ operation: {}, code: {}, message: {} }}",
            self.operation,
            self.code,
            self.description()
        )
    }
}

impl fmt::Display for AvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed: {}", self.operation, self.description())
    }
}

impl std::error::Error for AvError {}

pub struct Frame(NonNull<AVFrame>);

impl Frame {
    pub fn new() -> Result<Self, AvError> {
        let ptr = unsafe { av::av_frame_alloc() };
        NonNull::new(ptr)
            .map(Self)
            .ok_or(AvError::new(av::AVERROR_ENOMEM, "av_frame_alloc"))
    }

    #[allow(dead_code)]
    pub(crate) fn from_owned(ptr: NonNull<AVFrame>) -> Self {
        Self(ptr)
    }

    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVFrame {
        self.0.as_ptr()
    }

    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVFrame {
        self.0.as_ptr()
    }

    pub fn pts(&self) -> i64 {
        unsafe { (*self.0.as_ptr()).pts }
    }

    pub fn pkt_dts(&self) -> i64 {
        unsafe { (*self.0.as_ptr()).pkt_dts }
    }

    pub fn duration(&self) -> i64 {
        unsafe { (*self.0.as_ptr()).duration }
    }

    pub fn flags(&self) -> c_int {
        unsafe { (*self.0.as_ptr()).flags }
    }

    pub fn is_key(&self) -> bool {
        self.flags() & AV_FRAME_FLAG_KEY != 0
    }

    pub fn width(&self) -> c_int {
        unsafe { (*self.0.as_ptr()).width }
    }

    pub fn height(&self) -> c_int {
        unsafe { (*self.0.as_ptr()).height }
    }

    pub fn nb_samples(&self) -> c_int {
        unsafe { (*self.0.as_ptr()).nb_samples }
    }

    pub fn sample_rate(&self) -> c_int {
        unsafe { (*self.0.as_ptr()).sample_rate }
    }

    pub fn format(&self) -> c_int {
        unsafe { (*self.0.as_ptr()).format }
    }

    pub fn nb_channels(&self) -> c_int {
        unsafe { (*self.0.as_ptr()).ch_layout.nb_channels }
    }

    pub fn time_base(&self) -> AVRational {
        unsafe { (*self.0.as_ptr()).time_base }
    }

    pub fn set_pts(&mut self, pts: i64) {
        unsafe { (*self.0.as_ptr()).pts = pts };
    }

    pub fn new_audio(
        sample_rate: c_int,
        format: c_int,
        nb_samples: c_int,
        channels: c_int,
        pts: i64,
    ) -> Result<Self, AvError> {
        if sample_rate <= 0 || nb_samples <= 0 || channels <= 0 {
            return Err(AvError::new(av::AVERROR_EINVAL, "audio frame layout"));
        }
        let mut frame = Self::new()?;
        unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).format = format;
            (*raw).sample_rate = sample_rate;
            (*raw).nb_samples = nb_samples;
            (*raw).pts = pts;
            av::av_channel_layout_default(&mut (*raw).ch_layout, channels);
            let rc = av::av_frame_get_buffer(raw, 0);
            if rc < 0 {
                return Err(AvError::new(rc, "av_frame_get_buffer"));
            }
        }
        Ok(frame)
    }

    pub fn fill_silence(&mut self) {
        unsafe {
            let raw = self.0.as_ptr();
            for index in 0..8 {
                let data = (*raw).data[index];
                if data.is_null() {
                    break;
                }
                let line = (*raw).linesize[index];
                if line > 0 {
                    core::ptr::write_bytes(data, 0, line as usize);
                }
            }
        }
    }

    #[cfg(feature = "software")]
    pub fn new_video(
        width: c_int,
        height: c_int,
        format: c_int,
        pts: i64,
    ) -> Result<Self, AvError> {
        if width <= 0 || height <= 0 {
            return Err(AvError::new(av::AVERROR_EINVAL, "video frame layout"));
        }
        let mut frame = Self::new()?;
        unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).format = format;
            (*raw).width = width;
            (*raw).height = height;
            (*raw).pts = pts;
            let rc = av::av_frame_get_buffer(raw, 0);
            if rc < 0 {
                return Err(AvError::new(rc, "av_frame_get_buffer"));
            }
        }
        Ok(frame)
    }

    pub fn set_picture_type(&mut self, picture_type: c_int) {
        unsafe { (*self.0.as_ptr()).pict_type = picture_type };
    }

    pub fn set_key(&mut self, key: bool) {
        unsafe {
            if key {
                (*self.0.as_ptr()).flags |= AV_FRAME_FLAG_KEY;
            } else {
                (*self.0.as_ptr()).flags &= !AV_FRAME_FLAG_KEY;
            }
        }
    }

    pub fn set_color_space(&mut self, color_space: c_int) {
        unsafe { (*self.0.as_ptr()).colorspace = color_space };
    }

    pub fn set_color_range(&mut self, color_range: c_int) {
        unsafe { (*self.0.as_ptr()).color_range = color_range };
    }

    pub fn bytes_per_sample(format: c_int) -> usize {
        match format {
            AV_SAMPLE_FMT_NONE => 0,
            AV_SAMPLE_FMT_U8 | AV_SAMPLE_FMT_U8P => 1,
            AV_SAMPLE_FMT_S16 | AV_SAMPLE_FMT_S16P => 2,
            AV_SAMPLE_FMT_S32 | AV_SAMPLE_FMT_S32P | AV_SAMPLE_FMT_FLT | AV_SAMPLE_FMT_FLTP => 4,
            AV_SAMPLE_FMT_S64 | AV_SAMPLE_FMT_S64P | AV_SAMPLE_FMT_DBL | AV_SAMPLE_FMT_DBLP => 8,
            _ => 0,
        }
    }

}

impl Drop for Frame {
    fn drop(&mut self) {
        let mut ptr = self.0.as_ptr();
        unsafe { av::av_frame_free(&mut ptr) };
    }
}

unsafe impl Send for Frame {}

pub struct Packet(NonNull<AVPacket>);

impl Packet {
    pub fn new() -> Result<Self, AvError> {
        let ptr = unsafe { av::av_packet_alloc() };
        NonNull::new(ptr)
            .map(Self)
            .ok_or(AvError::new(av::AVERROR_ENOMEM, "av_packet_alloc"))
    }

    #[allow(dead_code)]
    pub(crate) fn from_owned(ptr: NonNull<AVPacket>) -> Self {
        Self(ptr)
    }

    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVPacket {
        self.0.as_ptr()
    }

    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVPacket {
        self.0.as_ptr()
    }

    pub fn pts(&self) -> i64 {
        unsafe { (*self.0.as_ptr()).pts }
    }

    pub fn dts(&self) -> i64 {
        unsafe { (*self.0.as_ptr()).dts }
    }

    pub fn duration(&self) -> i64 {
        unsafe { (*self.0.as_ptr()).duration }
    }

    pub fn size(&self) -> usize {
        unsafe { (*self.0.as_ptr()).size.max(0) as usize }
    }

    pub fn time_base(&self) -> AVRational {
        unsafe { (*self.0.as_ptr()).time_base }
    }

    pub fn set_dts(&mut self, dts: i64) {
        unsafe { (*self.0.as_ptr()).dts = dts };
    }

    pub fn set_pts(&mut self, pts: i64) {
        unsafe { (*self.0.as_ptr()).pts = pts };
    }
    #[doc(hidden)]
    pub fn set_time_base(&mut self, time_base: AVRational) {
        unsafe { (*self.0.as_ptr()).time_base = time_base };
    }

    pub fn is_key(&self) -> bool {
        const AV_PKT_FLAG_KEY: i32 = 0x0001;
        unsafe { (*self.0.as_ptr()).flags & AV_PKT_FLAG_KEY != 0 }
    }
    #[doc(hidden)]
    pub fn new_with_payload(size: usize, pts: i64, dts: i64, key: bool) -> Result<Self, AvError> {
        const AV_PKT_FLAG_KEY: i32 = 0x0001;
        let mut packet = Self::new()?;
        let rc = unsafe { av::av_new_packet(packet.as_mut_ptr(), size as i32) };
        if rc < 0 {
            return Err(AvError::new(rc, "av_new_packet"));
        }
        unsafe {
            (*packet.as_mut_ptr()).pts = pts;
            (*packet.as_mut_ptr()).dts = dts;
            if key {
                (*packet.as_mut_ptr()).flags |= AV_PKT_FLAG_KEY;
            }
        }
        Ok(packet)
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        let mut ptr = self.0.as_ptr();
        unsafe { av::av_packet_free(&mut ptr) };
    }
}

unsafe impl Send for Packet {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceId {
    Live,
    Offline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Video,
    Audio,
}

pub struct VideoFrame {
    frame: Frame,
    source: SourceId,
    generation: u64,
    input_pts_us: i64,
    key: bool,
}

impl VideoFrame {
    pub fn new(
        frame: Frame,
        source: SourceId,
        generation: u64,
        input_pts_us: i64,
        key: bool,
    ) -> Self {
        Self {
            frame,
            source,
            generation,
            input_pts_us,
            key,
        }
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn frame_mut(&mut self) -> &mut Frame {
        &mut self.frame
    }

    pub fn source(&self) -> SourceId {
        self.source
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn input_pts_us(&self) -> i64 {
        self.input_pts_us
    }

    pub fn is_key(&self) -> bool {
        self.key
    }

    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVFrame {
        self.frame.as_ptr()
    }

    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVFrame {
        self.frame.as_mut_ptr()
    }
}

unsafe impl Send for VideoFrame {}

pub struct AudioFrame {
    frame: Frame,
    source: SourceId,
    generation: u64,
    input_pts_us: i64,
}

impl AudioFrame {
    pub fn new(frame: Frame, source: SourceId, generation: u64, input_pts_us: i64) -> Self {
        Self {
            frame,
            source,
            generation,
            input_pts_us,
        }
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn frame_mut(&mut self) -> &mut Frame {
        &mut self.frame
    }

    pub fn source(&self) -> SourceId {
        self.source
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn input_pts_us(&self) -> i64 {
        self.input_pts_us
    }

    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVFrame {
        self.frame.as_ptr()
    }

    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVFrame {
        self.frame.as_mut_ptr()
    }
}

unsafe impl Send for AudioFrame {}

pub struct EncodedPacket {
    packet: Packet,
    stream: StreamKind,
    dts: i64,
    pts: i64,
    dur: i64,
}

impl EncodedPacket {
    pub fn new(packet: Packet, stream: StreamKind, dts: i64, pts: i64, dur: i64) -> Self {
        Self {
            packet,
            stream,
            dts,
            pts,
            dur,
        }
    }

    pub fn packet(&self) -> &Packet {
        &self.packet
    }

    pub fn packet_mut(&mut self) -> &mut Packet {
        &mut self.packet
    }

    pub fn stream(&self) -> StreamKind {
        self.stream
    }

    pub fn dts(&self) -> i64 {
        self.dts
    }

    pub fn pts(&self) -> i64 {
        self.pts
    }

    pub fn duration(&self) -> i64 {
        self.dur
    }

    pub fn set_dts(&mut self, dts: i64) {
        self.dts = dts;
        self.packet.set_dts(dts);
    }

    pub fn set_pts(&mut self, pts: i64) {
        self.pts = pts;
        self.packet.set_pts(pts);
    }

    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *const AVPacket {
        self.packet.as_ptr()
    }

    #[allow(dead_code)]
    pub(crate) fn as_mut_ptr(&mut self) -> *mut AVPacket {
        self.packet.as_mut_ptr()
    }
}

unsafe impl Send for EncodedPacket {}

#[cfg(test)]
mod wrapper_exercise_tests {

    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn software_hevc_decoder_constructs_and_opens() {
        let mut decoder = Decoder::new("hevc").expect("pinned libav exposes the hevc decoder");
        decoder.set_thread_count(1).expect("thread count is settable");
        decoder.open().expect("hevc decoder opens without a stream");
        decoder.flush();
    }

    #[test]
    fn libfdk_aac_encoder_constructs_configures_and_opens() {
        let mut encoder = Encoder::new("libfdk_aac").expect("pinned libav exposes libfdk_aac");
        encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, 0)
            .expect("audio format is settable");
        encoder
            .set_time_base(AVRational {
                num: 1,
                den: 48_000,
            })
            .expect("encoder time base is settable");
        encoder
            .set_bit_rate(160_000, None, None, None)
            .expect("encoder bit rate is settable");
        encoder.open().expect("libfdk_aac opens with the pinned options");
    }

    #[test]
    fn software_video_filter_graph_parses_links_and_configures() {
        let graph = FilterGraph::video(
            "format=pix_fmts=yuv420p",
            "video_size=16x16:pix_fmt=0:time_base=1/25",
        )
        .expect("the pinned format filter builds");
        assert!(graph.is_configured(), "the graph must be configured");
        assert_eq!(graph.sink_time_base().num > 0, true);
    }

    #[test]
    fn filter_source_creation_failure_is_reported_without_leaking() {
        let result = FilterGraph::video(
            "format=pix_fmts=yuv420p",
            "video_size=not-a-size:pix_fmt=0:time_base=1/25",
        );
        assert!(result.is_err(), "invalid source args must fail closed");
    }

    #[test]
    fn demuxer_reports_a_missing_input_as_a_bounded_error() {
        let started = Instant::now();
        let result = InputDemuxer::open_with_options(
            "/nonexistent/strimserver-w6-av-rs-test.ts",
            None,
            &[],
            std::sync::Arc::new(crate::media::source::Deadline::with_timeout(
                Duration::from_millis(500),
            )),
        );
        assert!(result.is_err(), "a missing input cannot be opened");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the demuxer open path must be bounded"
        );
    }

    #[test]
    fn rtmp_muxer_reports_an_unreachable_peer_as_a_bounded_error() {
        let started = Instant::now();
        let result = RtmpMuxer::open(
            "rtmp://127.0.0.1:1/live/strimserver-w6-av-rs-test",
            std::sync::Arc::new(crate::media::mux_rtmp::WriteDeadline::new()),
        );
        assert!(result.is_err(), "an unreachable RTMP peer cannot be opened");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the RTMP connect path must be bounded"
        );
    }

    #[test]
    fn cuda_device_constructs_or_reports_the_missing_gpu() {
        match HwDevice::cuda(None) {
            Ok(device) => drop(device),
            Err(error) => assert!(
                error.code < 0,
                "a failed CUDA probe must carry a libav error code"
            ),
        }
    }
}
