//! Safe input demuxer wrapper (`InputDemuxer`, CONTRACT §2).
//!
//! Owns one `AVFormatContext` created by `avformat_open_input`.  It tags each
//! read [`Packet`] with the selected [`PacketKind`] so the demux router never
//! reads `AVPacket::stream_index` itself, and implements the Wave 2
//! [`DemuxSource`] seam.

use core::ffi::{c_char, c_int, c_void};
use core::ptr::NonNull;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::ffi::srt::{SrtRead, SrtSession};
use crate::media::av::{AvError, Packet};

use super::decoder::Decoder;
use super::filter_graph::VideoSourceParams;
use super::{
    av_dict_free, av_dict_set, av_find_input_format, av_free, av_get_sample_fmt_name,
    av_malloc, av_read_frame, av_seek_frame, avformat_alloc_context, avformat_close_input,
    avformat_find_stream_info, avformat_open_input, avio_alloc_context, avio_context_free,
    strim_avformat_get_flags, strim_channel_layout_describe, AVDictionary, AVFormatContext,
    AVInputFormat, AVIOContext, AVStream, AVERROR_EIO, AVERROR_EOF, AVERROR_EINVAL,
    AVERROR_ENOMEM, AVMEDIA_TYPE_AUDIO, AVMEDIA_TYPE_VIDEO, AVRational, AVSEEK_FLAG_BACKWARD,
    AVFMT_FLAG_CUSTOM_IO,
};
use crate::media::demux::{
    DemuxError, DemuxSource, DemuxedPacket, PacketKind, StreamDescriptor,
};

/// Default bound for each blocking demux operation (open, probe, and read).
///
/// Matches the SRT receive timeout (`media::ingest_srt::RECV_TIMEOUT_MS`), so a
/// stalled publisher is detected by whichever layer notices it first.
pub const DEFAULT_DEMUX_TIMEOUT: Duration = Duration::from_millis(12_000);

/// Input `fflags` matching `core/transcode.sh`'s `+nobuffer+discardcorrupt+genpts`
/// (D128). Applied to both the generic URL open and the SRT custom-IO open so
/// the runtime demux policy is the same as the reference ffmpeg invocation.
const INPUT_FFLAGS: &str = "+nobuffer+discardcorrupt+genpts";

const DISARMED_US: i64 = i64::MAX;

/// A lock-free deadline read by libav's AVIO interrupt callback.
///
/// Each input operation arms this immediately before the blocking libav call
/// and disarms it afterwards, so `avformat_open_input`,
/// `avformat_find_stream_info`, and `av_read_frame` all have an independent
/// bound.  The callback returns 1 once the armed deadline passes, which makes
/// libav abandon the blocking I/O with `AVERROR_EXIT`.
struct DemuxDeadline {
    deadline_us: AtomicI64,
    aborted: AtomicBool,
    /// Cancellation flag observed during a blocking open/probe (D122). The
    /// generic URL path leaves this `None`; the SRT probe shares the listener's
    /// per-session flag so shutdown aborts an in-flight probe promptly.
    cancelled: Mutex<Option<Arc<AtomicBool>>>,
}

impl DemuxDeadline {
    fn new() -> Self {
        Self {
            deadline_us: AtomicI64::new(DISARMED_US),
            aborted: AtomicBool::new(false),
            cancelled: Mutex::new(None),
        }
    }

    fn with_cancel(cancelled: Arc<AtomicBool>) -> Self {
        Self {
            deadline_us: AtomicI64::new(DISARMED_US),
            aborted: AtomicBool::new(false),
            cancelled: Mutex::new(Some(cancelled)),
        }
    }

    /// Point the interrupt callback at the current cancellation flag.  The
    /// slot is interior-mutable so `set_cancelled` can rebind it while the
    /// callback holds only a shared reference (D120).
    fn set_cancelled(&self, cancelled: Arc<AtomicBool>) {
        *self
            .cancelled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(cancelled);
    }

    fn arm(&self, timeout: Duration) {
        self.aborted.store(false, Ordering::Release);
        let deadline = now_us().saturating_add(duration_us(timeout));
        self.deadline_us.store(deadline, Ordering::Release);
    }

    fn disarm(&self) {
        self.deadline_us.store(DISARMED_US, Ordering::Release);
        self.aborted.store(false, Ordering::Release);
    }

    fn expired(&self) -> bool {
        let cancelled = self
            .cancelled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cancelled) = cancelled.as_ref() {
            if cancelled.load(Ordering::Acquire) {
                self.aborted.store(true, Ordering::Release);
                return true;
            }
        }
        let deadline = self.deadline_us.load(Ordering::Acquire);
        if deadline == DISARMED_US || now_us() <= deadline {
            return false;
        }
        self.aborted.store(true, Ordering::Release);
        true
    }

    /// libav interrupt callback body: 1 means abort, 0 continue.
    fn interrupt(&self) -> c_int {
        if self.expired() {
            1
        } else {
            0
        }
    }
}

unsafe extern "C" fn demux_interrupt(opaque: *mut c_void) -> c_int {
    if opaque.is_null() {
        return 0;
    }
    // SAFETY: `opaque` is the `Arc::as_ptr` of a `DemuxDeadline` kept alive by
    // the owning `InputDemuxer` (or the open helper) for the whole libav call.
    let deadline = unsafe { &*(opaque as *const DemuxDeadline) };
    deadline.interrupt()
}

/// An opened input context.
pub struct InputDemuxer {
    ctx: NonNull<AVFormatContext>,
    deadline: Arc<DemuxDeadline>,
    timeout: Duration,
    video_stream: Option<c_int>,
    audio_stream: Option<c_int>,
    /// Custom AVIO context opened over an SRT session, if any.  The AVIO and
    /// its opaque `SrtIo` are freed explicitly in `Drop`.
    avio: Option<NonNull<AVIOContext>>,
    _srt_io: Option<Box<SrtIo>>,
}

/// Codec/stream facts a decoder or filter source needs, read from the
/// demuxer's selected `AVCodecParameters` (D62/D63/D64).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub index: c_int,
    pub codec_type: c_int,
    pub codec_id: c_int,
    pub width: c_int,
    pub height: c_int,
    /// Pixel format for video, sample format for audio.
    pub format: c_int,
    pub time_base: AVRational,
    pub sample_rate: c_int,
    pub channels: c_int,
    /// Decoded video color space (`AVCOL_SPC_*`); audio ignores it (D113).
    pub color_space: c_int,
    /// Decoded video color range (`AVCOL_RANGE_*`); audio ignores it (D113).
    pub color_range: c_int,
}

struct SrtIo {
    session: SrtSession,
    cancelled: Arc<AtomicBool>,
    wait_ns: AtomicU64,
    bytes: AtomicU64,
    enter_ns: AtomicU64,
    exit_ns: AtomicU64,
}

impl SrtIo {
    fn reset_timing(&self) {
        self.wait_ns.store(0, Ordering::Relaxed);
        self.bytes.store(0, Ordering::Relaxed);
        self.enter_ns.store(0, Ordering::Relaxed);
        self.exit_ns.store(0, Ordering::Relaxed);
    }

    fn snapshot(&self, read_enter_ns: u64, read_exit_ns: u64) -> crate::media::demux::PacketTiming {
        crate::media::demux::PacketTiming {
            srt_enter_ns: self.enter_ns.load(Ordering::Relaxed),
            srt_exit_ns: self.exit_ns.load(Ordering::Relaxed),
            srt_wait_ns: self.wait_ns.load(Ordering::Relaxed),
            srt_bytes: self.bytes.load(Ordering::Relaxed),
            read_enter_ns,
            read_exit_ns,
        }
    }
}

unsafe extern "C" fn srt_read_packet(opaque: *mut c_void, buf: *mut u8, size: c_int) -> c_int {
    if opaque.is_null() || buf.is_null() || size <= 0 {
        return AVERROR_EINVAL;
    }
    // SAFETY: `opaque` is the Box<SrtIo> owned by the InputDemuxer; it stays
    // alive for as long as this AVIO context can call us.
    let io = unsafe { &mut *(opaque as *mut SrtIo) };
    // SAFETY: libav provides a writable buffer of `size` bytes.
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, size as usize) };
    let enter = now_ns();
    let read = io.session.recv(slice, &io.cancelled);
    let exit = now_ns();
    io.wait_ns.fetch_add(exit.saturating_sub(enter), Ordering::Relaxed);
    let _ = io.enter_ns.compare_exchange(0, enter, Ordering::Relaxed, Ordering::Relaxed);
    io.exit_ns.store(exit, Ordering::Relaxed);
    match read {
        SrtRead::Bytes(n) => {
            io.bytes.fetch_add(n.max(0) as u64, Ordering::Relaxed);
            n as c_int
        }
        // A timeout/cancel/loss ends this demux session; the media loop drops
        // the live input and falls back to the offline source.
        SrtRead::TimedOut | SrtRead::Closed | SrtRead::Cancelled => AVERROR_EIO,
    }
}

impl InputDemuxer {
    /// Open `url` with libavformat's auto-probe path and the default timeout.
    pub fn open_url(url: &str) -> Result<Self, AvError> {
        Self::open(url, None, DEFAULT_DEMUX_TIMEOUT)
    }

    /// Open `url` with an explicit per-operation timeout.
    pub fn open_url_with_timeout(url: &str, timeout: Duration) -> Result<Self, AvError> {
        Self::open(url, None, timeout)
    }

    /// Open `url` with an explicit input format short name (e.g. `mpegts`).
    pub fn open_with_format(url: &str, format: &str) -> Result<Self, AvError> {
        Self::open_with_format_timeout(url, format, DEFAULT_DEMUX_TIMEOUT)
    }

    /// Open `url` with an explicit input format and per-operation timeout.
    pub fn open_with_format_timeout(
        url: &str,
        format: &str,
        timeout: Duration,
    ) -> Result<Self, AvError> {
        let format = CString::new(format)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "av_find_input_format"))?;
        // SAFETY: the string outlives the call; libav returns a borrowed
        // descriptor or NULL.
        let input_format = unsafe { av_find_input_format(format.as_ptr()) };
        if input_format.is_null() {
            return Err(AvError::new(AVERROR_EINVAL, "av_find_input_format"));
        }
        Self::open(url, Some(input_format), timeout)
    }

    /// Open an accepted SRT publisher as an MPEG-TS input over a custom AVIO
    /// whose read callback drains the SRT session (D61).
    ///
    /// The pinned libav build has no `libsrt` protocol, so `srt://` URLs are
    /// not usable; this path supplies the bytes directly.
    pub fn open_srt(
        session: SrtSession,
        cancelled: Arc<AtomicBool>,
        timeout: Duration,
    ) -> Result<Self, AvError> {
        const AVIO_BUFFER_BYTES: usize = 64 * 1024;

        let deadline = Arc::new(DemuxDeadline::with_cancel(cancelled.clone()));
        let deadline_ptr = Arc::as_ptr(&deadline) as *mut c_void;
        let mut srt_io = Box::new(SrtIo {
            session,
            cancelled,
            wait_ns: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            enter_ns: AtomicU64::new(0),
            exit_ns: AtomicU64::new(0),
        });
        let opaque = (&mut *srt_io) as *mut SrtIo as *mut c_void;

        // SAFETY: allocates a writable AVIO buffer or returns NULL.
        let buffer = unsafe { av_malloc(AVIO_BUFFER_BYTES) } as *mut u8;
        if buffer.is_null() {
            return Err(AvError::new(AVERROR_ENOMEM, "av_malloc"));
        }
        // SAFETY: the buffer, opaque pointer, and callback are all live; the
        // read callback owns no Rust references after this call.
        let pb = unsafe {
            avio_alloc_context(
                buffer,
                AVIO_BUFFER_BYTES as c_int,
                0,
                opaque,
                Some(srt_read_packet),
                None,
                None,
            )
        };
        if pb.is_null() {
            // SAFETY: both allocations are owned here.
            unsafe { av_free(buffer.cast()) };
            return Err(AvError::new(AVERROR_ENOMEM, "avio_alloc_context"));
        }

        // SAFETY: returns an owned context or NULL.
        let mut ctx = unsafe { avformat_alloc_context() };
        if ctx.is_null() {
            // SAFETY: both allocations are owned here.
            unsafe {
                av_free((*pb).buffer.cast());
                let mut owned = pb;
                avio_context_free(&mut owned);
            }
            return Err(AvError::new(AVERROR_ENOMEM, "avformat_alloc_context"));
        }

        // SAFETY: `ctx` and `pb` are live and owned here.  CUSTOM_IO tells
        // libavformat to use our `pb` and not open the (empty) URL.
        unsafe {
            (*ctx).interrupt_callback.callback = Some(demux_interrupt);
            (*ctx).interrupt_callback.opaque = deadline_ptr;
            (*ctx).pb = pb;
            (*ctx).flags |= AVFMT_FLAG_CUSTOM_IO;
        }

        let format_name = CString::new("mpegts").expect("static format name");
        // SAFETY: the string outlives the call; libav returns a borrowed
        // descriptor or NULL.
        let input_format = unsafe { av_find_input_format(format_name.as_ptr()) };
        if input_format.is_null() {
            free_custom_io(&mut ctx, pb);
            return Err(AvError::new(AVERROR_EINVAL, "av_find_input_format"));
        }
        let empty_url = CString::new("").expect("empty static url");

        let mut options: *mut AVDictionary = core::ptr::null_mut();
        let options_rc = add_input_fflags(&mut options);
        if options_rc < 0 {
            // SAFETY: `options` is NULL or an owned dictionary.
            unsafe { av_dict_free(&mut options) };
            free_custom_io(&mut ctx, pb);
            return Err(AvError::new(options_rc, "av_dict_set(fflags)"));
        }

        deadline.arm(timeout);
        // SAFETY: `ctx` is pre-allocated with our custom pb; the empty URL,
        // format descriptor, and owned options are valid for the call.
        let rc = unsafe {
            avformat_open_input(
                &mut ctx,
                empty_url.as_ptr(),
                input_format,
                &mut options,
            )
        };
        deadline.disarm();
        // SAFETY: libav may leave unconsumed options in the dictionary.
        unsafe { av_dict_free(&mut options) };
        if rc < 0 {
            free_custom_io(&mut ctx, pb);
            return Err(AvError::new(rc, "avformat_open_input(srt)"));
        }

        let ctx = match NonNull::new(ctx) {
            Some(ctx) => ctx,
            None => {
                free_custom_io(&mut ctx, pb);
                return Err(AvError::new(AVERROR_EINVAL, "avformat_open_input(srt)"));
            }
        };

        deadline.arm(timeout);
        // SAFETY: `ctx` is a live input context; NULL probe options.
        let rc = unsafe { avformat_find_stream_info(ctx.as_ptr(), core::ptr::null_mut()) };
        deadline.disarm();
        if rc < 0 {
            let mut ctx_ptr = ctx.as_ptr();
            // SAFETY: closes the input context; the custom pb is freed below.
            unsafe { avformat_close_input(&mut ctx_ptr) };
            // SAFETY: the custom pb and opaque are still owned here.
            unsafe {
                av_free((*pb).buffer.cast());
                let mut owned = pb;
                avio_context_free(&mut owned);
            }
            return Err(AvError::new(rc, "avformat_find_stream_info"));
        }

        let (video_stream, audio_stream) = select_streams(ctx);
        Ok(Self {
            ctx,
            deadline,
            timeout,
            video_stream,
            audio_stream,
            avio: NonNull::new(pb),
            _srt_io: Some(srt_io),
        })
    }

    fn open(
        url: &str,
        format: Option<*const AVInputFormat>,
        timeout: Duration,
    ) -> Result<Self, AvError> {
        let url = CString::new(url)
            .map_err(|_| AvError::new(AVERROR_EINVAL, "avformat_open_input"))?;
        let deadline = Arc::new(DemuxDeadline::new());
        let deadline_ptr = Arc::as_ptr(&deadline) as *mut c_void;

        // Allocate the context ourselves so the interrupt callback is already
        // installed when `avformat_open_input` starts its blocking connect.
        // SAFETY: returns an owned context or NULL.
        let mut ctx = unsafe { avformat_alloc_context() };
        if ctx.is_null() {
            return Err(AvError::new(AVERROR_ENOMEM, "avformat_alloc_context"));
        }
        // SAFETY: `ctx` is live and owned here.
        unsafe {
            (*ctx).interrupt_callback.callback = Some(demux_interrupt);
            (*ctx).interrupt_callback.opaque = deadline_ptr;
        }

        // Protocol-level timeouts in microseconds.  `timeout` is the generic
        // libavformat option; `rw_timeout` is the AVIO-level equivalent.  With
        // both set, open/probe/read are bounded even for protocols that only
        // consult one of them.
        let mut options: *mut AVDictionary = core::ptr::null_mut();
        let timeout_us = duration_us(timeout).to_string();
        let timeout_key = CString::new("timeout").expect("static option name");
        let rw_timeout_key = CString::new("rw_timeout").expect("static option name");
        let timeout_value =
            CString::new(timeout_us).map_err(|_| AvError::new(AVERROR_EINVAL, "av_dict_set"))?;
        // SAFETY: `options` is a writable out-pointer and the strings outlive
        // the calls; libav copies the key/value into its own dictionary.
        let dict_rc = unsafe {
            av_dict_set(
                &mut options,
                timeout_key.as_ptr(),
                timeout_value.as_ptr(),
                0,
            )
        };
        let dict_rc = if dict_rc < 0 {
            dict_rc
        } else {
            // SAFETY: as above.
            unsafe {
                av_dict_set(
                    &mut options,
                    rw_timeout_key.as_ptr(),
                    timeout_value.as_ptr(),
                    0,
                )
            }
        };
        let dict_rc = if dict_rc < 0 {
            dict_rc
        } else {
            add_input_fflags(&mut options)
        };
        if dict_rc < 0 {
            // SAFETY: `options` is NULL or an owned dictionary; `ctx` is owned.
            unsafe {
                av_dict_free(&mut options);
                avformat_close_input(&mut ctx);
            }
            return Err(AvError::new(dict_rc, "av_dict_set"));
        }

        deadline.arm(timeout);
        // SAFETY: `ctx` is a writable out-pointer holding our pre-allocated
        // context, `url` outlives the call, `format` is NULL or a borrowed
        // descriptor, and `options` is an owned dictionary.
        let rc = unsafe {
            avformat_open_input(
                &mut ctx,
                url.as_ptr(),
                format.unwrap_or(core::ptr::null()),
                &mut options,
            )
        };
        deadline.disarm();
        // SAFETY: libav may leave unconsumed options in the dictionary.
        unsafe { av_dict_free(&mut options) };
        if rc < 0 {
            // On failure libav frees the context and NULLs `ctx`; close only a
            // context that is still live.
            if !ctx.is_null() {
                // SAFETY: `ctx` is an owned input context.
                unsafe { avformat_close_input(&mut ctx) };
            }
            return Err(AvError::new(rc, "avformat_open_input"));
        }
        let ctx = NonNull::new(ctx)
            .ok_or(AvError::new(AVERROR_EINVAL, "avformat_open_input"))?;

        deadline.arm(timeout);
        // SAFETY: `ctx` is a live input context; NULL probe options.
        let rc = unsafe { avformat_find_stream_info(ctx.as_ptr(), core::ptr::null_mut()) };
        deadline.disarm();
        if rc < 0 {
            let mut ctx_ptr = ctx.as_ptr();
            // SAFETY: `ctx` was opened above and is owned here.
            unsafe { avformat_close_input(&mut ctx_ptr) };
            return Err(AvError::new(rc, "avformat_find_stream_info"));
        }

        let (video_stream, audio_stream) = select_streams(ctx);
        Ok(Self {
            ctx,
            deadline,
            timeout,
            video_stream,
            audio_stream,
            avio: None,
            _srt_io: None,
        })
    }

    /// The input `AVFormatContext.flags` after option parsing (D128).
    ///
    /// Exposes the bits `fflags` set (`NOBUFFER|DISCARD_CORRUPT|GENPTS`) so a
    /// test can assert the parity policy actually reached libav.
    pub fn input_flags(&self) -> c_int {
        // SAFETY: `self.ctx` is a live, owned input context.
        unsafe { strim_avformat_get_flags(self.ctx.as_ptr()) }
    }

    /// Index of the first video stream, if any.
    pub fn video_stream_index(&self) -> Option<c_int> {
        self.video_stream
    }

    /// Index of the first audio stream, if any.
    pub fn audio_stream_index(&self) -> Option<c_int> {
        self.audio_stream
    }

    /// Every advertised stream's type/codec facts after `find_stream_info`.
    ///
    /// The production codec gate (`media::demux::select_streams`) consumes
    /// these descriptors before any decoder is opened, so the AAC-only rule is
    /// enforced on the real live and offline open paths.
    pub fn stream_descriptors(&self) -> Vec<StreamDescriptor> {
        let mut descriptors = Vec::new();
        // SAFETY: `ctx` is a live, populated input context. The stream array is
        // owned by libav and valid for the context's lifetime.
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

    /// Whether a video stream was found.
    pub fn has_video(&self) -> bool {
        self.video_stream.is_some()
    }

    /// Selected video stream's codec/format facts (D63).
    pub fn video_stream_info(&self) -> Option<StreamInfo> {
        self.stream_info(self.video_stream?)
    }

    /// Selected audio stream's codec/format facts (D64).
    pub fn audio_stream_info(&self) -> Option<StreamInfo> {
        self.stream_info(self.audio_stream?)
    }

    fn stream_info(&self, index: c_int) -> Option<StreamInfo> {
        // SAFETY: `ctx` is live; `stream` and its codecpar are checked.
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

    /// Copy the selected video stream's `AVCodecParameters` (extradata
    /// included) and time base into `decoder` before it is opened (D62).
    pub fn configure_video_decoder(&self, decoder: &mut Decoder) -> Result<(), AvError> {
        self.configure_decoder(decoder, self.video_stream)
    }

    /// Copy the selected audio stream's `AVCodecParameters` and time base into
    /// `decoder` before it is opened (D62).
    pub fn configure_audio_decoder(&self, decoder: &mut Decoder) -> Result<(), AvError> {
        self.configure_decoder(decoder, self.audio_stream)
    }

    fn configure_decoder(
        &self,
        decoder: &mut Decoder,
        index: Option<c_int>,
    ) -> Result<(), AvError> {
        let index = index.ok_or_else(|| AvError::new(AVERROR_EINVAL, "selected stream"))?;
        // SAFETY: `ctx` is live; the stream and its codecpar are checked.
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

    /// `abuffer` source arguments derived from the selected audio stream
    /// instead of a hard-coded s16/stereo/48k layout (D64).
    pub fn audio_source_args(&self) -> Option<String> {
        let info = self.audio_stream_info()?;
        let sample_format = sample_format_name(info.format)?;
        let channel_layout = self
            .audio_channel_layout_name()
            .or_else(|| match info.channels {
                1 => Some("mono".to_owned()),
                2 => Some("stereo".to_owned()),
                _ => None,
            })?;
        Some(audio_source_args(&info, &sample_format, &channel_layout))
    }

    fn audio_channel_layout_name(&self) -> Option<String> {
        let index = self.audio_stream?;
        // SAFETY: `ctx`/stream/codecpar are live; `describe` writes into the
        // local buffer only.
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

    /// Time base of `stream_index`, if it exists.
    pub fn stream_time_base(&self, stream_index: c_int) -> Option<AVRational> {
        // SAFETY: `ctx` is live; the stream pointer is checked before use.
        unsafe {
            let stream = self.stream(stream_index)?;
            Some((*stream).time_base)
        }
    }

    /// Seek an index (`-1` = default stream) to a timestamp with flags.
    pub fn seek(&mut self, stream_index: c_int, timestamp: i64, flags: c_int) -> Result<(), AvError> {
        // SAFETY: `ctx` is live and owned by this wrapper.
        let rc = unsafe { av_seek_frame(self.ctx.as_ptr(), stream_index, timestamp, flags) };
        if rc < 0 {
            return Err(AvError::new(rc, "av_seek_frame"));
        }
        Ok(())
    }

    /// Seek the default stream back to the start of the file.
    pub fn seek_to_start(&mut self) -> Result<(), AvError> {
        self.seek(-1, 0, AVSEEK_FLAG_BACKWARD)
    }

    /// Replace the cancellation flag observed by the custom SRT read callback.
    ///
    /// A session handed from the listener's discard drain to the media task
    /// must stop watching the drain's cancel flag and start watching the media
    /// task's own cancellation flag (D120). This only rewrites the shared flag
    /// pointer; the SRT socket and libav demuxer state are untouched.
    pub fn set_cancelled(&mut self, cancelled: Arc<AtomicBool>) {
        self.deadline.set_cancelled(cancelled.clone());
        if let Some(io) = self._srt_io.as_mut() {
            io.cancelled = cancelled;
        }
        // A read that observed cancellation (or the bounded SRT timeout)
        // returns AVERROR_EIO, which libavformat latches on the AVIOContext.
        // Clear that sticky error when a retained session is re-armed for the
        // next egress run, so the same connection keeps producing packets
        // (D134). The SRT socket and demuxer allocation are untouched.
        if let Some(avio) = self.avio {
            // SAFETY: `avio` is the live AVIOContext owned by this demuxer.
            unsafe {
                (*avio.as_ptr()).error = 0;
                (*avio.as_ptr()).eof_reached = 0;
            }
        }
    }

    /// Poll compact receiver statistics from the SRT session, if this input is
    /// an SRT custom-IO demuxer.  Non-blocking; call at most ~1 Hz.
    pub fn srt_stats(&self) -> Option<crate::ffi::srt::SrtStats> {
        self._srt_io.as_ref().and_then(|io| io.session.stats())
    }

    /// Read the next packet, tagging its selected stream.
    pub fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        let mut packet = Packet::new().map_err(|error| DemuxError::ReadFailed {
            code: error.code,
        })?;
        if let Some(io) = self._srt_io.as_ref() {
            io.reset_timing();
        }
        let read_enter_ns = now_ns();
        // Bound this individual read so a stalled publisher wakes the router
        // instead of blocking ingest forever.
        self.deadline.arm(self.timeout);
        // SAFETY: `ctx` is live and `packet` owns a live AVPacket.
        let rc = unsafe { av_read_frame(self.ctx.as_ptr(), packet.as_mut_ptr()) };
        self.deadline.disarm();
        let read_exit_ns = now_ns();
        if rc == AVERROR_EOF {
            return Ok(None);
        }
        if rc < 0 {
            return Err(DemuxError::ReadFailed { code: rc });
        }
        // SAFETY: on success libav filled the packet; the mirrored
        // `stream_index` field is read, not mutated.
        let stream_index = unsafe { (*packet.as_ptr()).stream_index };
        let kind = if Some(stream_index) == self.video_stream {
            PacketKind::Video
        } else if Some(stream_index) == self.audio_stream {
            PacketKind::Audio
        } else {
            PacketKind::Other
        };
        let timing = self
            ._srt_io
            .as_ref()
            .map(|io| io.snapshot(read_enter_ns, read_exit_ns))
            .unwrap_or(crate::media::demux::PacketTiming {
                read_enter_ns,
                read_exit_ns,
                ..Default::default()
            });
        Ok(Some(DemuxedPacket::with_timing(kind, packet, timing)))
    }

    fn stream(&self, stream_index: c_int) -> Option<*mut AVStream> {
        if stream_index < 0 {
            return None;
        }
        // SAFETY: `ctx` is live; both the array and the element are checked.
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
        // SAFETY: we own the input context exactly once; `avformat_close_input`
        // NULLs the local pointer.
        unsafe { avformat_close_input(&mut ctx) };
        if let Some(avio) = self.avio {
            // SAFETY: we own this custom AVIO and its buffer; libav does not
            // free a CUSTOM_IO `pb`.  Free the buffer first, then the context.
            unsafe {
                let pb = avio.as_ptr();
                if !(*pb).buffer.is_null() {
                    av_free((*pb).buffer.cast());
                    (*pb).buffer = core::ptr::null_mut();
                }
                let mut owned = pb;
                avio_context_free(&mut owned);
            }
        }
        // `self._srt_io` (the AVIO opaque) drops after this body.
    }
}

// SAFETY: the context is uniquely owned and may move between threads.
unsafe impl Send for InputDemuxer {}

impl DemuxSource for InputDemuxer {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        InputDemuxer::next_packet(self)
    }
}

/// Add the parity input `fflags` to a libavformat options dictionary.
fn add_input_fflags(options: &mut *mut AVDictionary) -> c_int {
    let key = CString::new("fflags").expect("static option name");
    let value = CString::new(INPUT_FFLAGS).expect("static fflags value");
    // SAFETY: `options` is a writable out-pointer and both strings outlive the
    // call; libav copies them into its own dictionary.
    unsafe { av_dict_set(options, key.as_ptr(), value.as_ptr(), 0) }
}

fn now_ns() -> u64 {
    // Absolute CLOCK_MONOTONIC nanoseconds: the same timebase telemetry uses
    // for every span, so SRT/demux enter/exit values are directly comparable.
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable timespec and CLOCK_MONOTONIC always
    // exists on Linux.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}

fn now_us() -> i64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_micros()
        .min(i64::MAX as u128) as i64
}

/// Build the `buffer` source arguments from the selected video stream's
/// codecpar instead of the scaled output size (D63).
pub fn video_source_args(info: &StreamInfo, pixel_format: c_int) -> String {
    // The buffer source must advertise the same colorspace/range as the
    // decoded frames or libavfilter logs "Changing video frame properties"
    // for every frame (D113).  Unspecified is a valid numeric value here and
    // leaves the source at libav's default.
    format!(
        "video_size={}x{}:pix_fmt={}:time_base={}/{}:colorspace={}:range={}",
        info.width,
        info.height,
        pixel_format,
        info.time_base.num,
        info.time_base.den,
        info.color_space,
        info.color_range
    )
}

/// Build the hardware `AVBufferSrcParameters` source description from the
/// selected video stream's codecpar.
///
/// This is the single production mapping from a decoded stream to the buffer
/// source (D113): `SourcePipeline::build_with_chain` calls it for the hardware
/// graph, and the tests call it directly so the production wiring itself is
/// under test.  Every field is copied verbatim; only the pixel format is
/// supplied by the caller because the hardware path substitutes `CUDA` for the
/// decoded software format.
pub fn video_source_params(info: &StreamInfo, pixel_format: c_int) -> VideoSourceParams {
    VideoSourceParams {
        width: info.width,
        height: info.height,
        format: pixel_format,
        time_base: info.time_base,
        color_space: info.color_space,
        color_range: info.color_range,
    }
}

/// Build the `abuffer` source arguments from the selected audio stream's
/// codecpar instead of a hard-coded s16/stereo/48k layout (D64).
pub fn audio_source_args(
    info: &StreamInfo,
    sample_format: &str,
    channel_layout: &str,
) -> String {
    format!(
        "time_base={}/{}:sample_rate={}:sample_fmt={}:channel_layout={}",
        info.time_base.num,
        info.time_base.den,
        info.sample_rate,
        sample_format,
        channel_layout
    )
}

fn sample_format_name(format: c_int) -> Option<String> {
    // SAFETY: returns a static NUL-terminated name or NULL.
    unsafe {
        let name = av_get_sample_fmt_name(format);
        if name.is_null() {
            return None;
        }
        Some(core::ffi::CStr::from_ptr(name).to_string_lossy().into_owned())
    }
}

/// Free a hand-built `AVFormatContext`/`AVIOContext` pair after a failed open.
fn free_custom_io(ctx: &mut *mut AVFormatContext, pb: *mut AVIOContext) {
    // SAFETY: on the failure path `ctx` is either NULL or an owned context and
    // `pb` is the custom AVIO we allocated.  Neither is used afterwards.
    unsafe {
        if !ctx.is_null() {
            avformat_close_input(ctx);
        }
        if !pb.is_null() {
            if !(*pb).buffer.is_null() {
                av_free((*pb).buffer.cast());
                (*pb).buffer = core::ptr::null_mut();
            }
            let mut owned = pb;
            avio_context_free(&mut owned);
        }
    }
}

fn duration_us(duration: Duration) -> i64 {
    duration.as_micros().min(i64::MAX as u128) as i64
}

fn select_streams(ctx: NonNull<AVFormatContext>) -> (Option<c_int>, Option<c_int>) {
    let mut video = None;
    let mut audio = None;
    // SAFETY: `ctx` is a live, populated input context.  The stream array is
    // owned by libav and valid for the context's lifetime.
    unsafe {
        let ctx = ctx.as_ptr();
        for index in 0..(*ctx).nb_streams {
            let stream = *(*ctx).streams.add(index as usize);
            if stream.is_null() {
                continue;
            }
            let parameters = (*stream).codecpar;
            if parameters.is_null() {
                continue;
            }
            match (*parameters).codec_type {
                AVMEDIA_TYPE_VIDEO if video.is_none() => video = Some(index as c_int),
                AVMEDIA_TYPE_AUDIO if audio.is_none() => audio = Some(index as c_int),
                _ => {}
            }
        }
    }
    (video, audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_interrupt_latches_after_expiry() {
        let deadline = DemuxDeadline::new();
        deadline.arm(Duration::from_millis(0));
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(deadline.interrupt(), 1, "expired deadline must abort");
        assert!(deadline.expired());
        deadline.disarm();
        assert_eq!(deadline.interrupt(), 0, "disarmed deadline must continue");
    }

    #[test]
    fn set_cancelled_rebinds_the_interrupt_callback_flag() {
        use std::sync::Arc;
        let deadline = DemuxDeadline::with_cancel(Arc::new(AtomicBool::new(false)));
        assert_eq!(deadline.interrupt(), 0, "not cancelled yet");
        // Rebinding the slot must be observed by the callback that holds only
        // `&DemuxDeadline` (the interrupt path).
        deadline.set_cancelled(Arc::new(AtomicBool::new(true)));
        assert_eq!(deadline.interrupt(), 1, "rebound cancellation must abort");
    }

    #[test]
    fn video_source_args_use_the_decoded_input_size_and_time_base() {
        let info = StreamInfo {
            index: 0,
            codec_type: AVMEDIA_TYPE_VIDEO,
            codec_id: 173,
            width: 3840,
            height: 2160,
            format: 62,
            time_base: AVRational { num: 1, den: 90_000 },
            sample_rate: 0,
            channels: 0,
            color_space: crate::ffi::av::AVCOL_SPC_BT709,
            color_range: crate::ffi::av::AVCOL_RANGE_MPEG,
        };
        let args = super::video_source_args(&info, 117);
        assert!(args.contains("video_size=3840x2160"), "{args}");
        assert!(args.contains("pix_fmt=117"), "{args}");
        assert!(args.contains("time_base=1/90000"), "{args}");
        assert!(args.contains("colorspace=1"), "{args}");
        assert!(args.contains("range=1"), "{args}");

        // A non-16:9 source keeps its own dimensions; no derived 16:9 width.
        let portrait = StreamInfo { width: 1080, height: 1920, ..info };
        let args = super::video_source_args(&portrait, 0);
        assert!(args.contains("video_size=1080x1920"), "{args}");
    }

    #[test]
    fn video_source_params_copy_every_stream_field_including_color() {
        let info = StreamInfo {
            index: 3,
            codec_type: AVMEDIA_TYPE_VIDEO,
            codec_id: 173,
            width: 3840,
            height: 2160,
            format: 62,
            time_base: AVRational { num: 1, den: 90_000 },
            sample_rate: 0,
            channels: 0,
            color_space: crate::ffi::av::AVCOL_SPC_BT709,
            color_range: crate::ffi::av::AVCOL_RANGE_MPEG,
        };
        // The hardware path replaces the decoded software pixel format with
        // CUDA; every other field must be the stream's own value.
        let params = super::video_source_params(&info, 174);
        assert_eq!(params.width, 3840);
        assert_eq!(params.height, 2160);
        assert_eq!(params.format, 174);
        assert_eq!(params.time_base, AVRational { num: 1, den: 90_000 });
        assert_eq!(params.color_space, crate::ffi::av::AVCOL_SPC_BT709);
        assert_eq!(params.color_range, crate::ffi::av::AVCOL_RANGE_MPEG);

        // Unspecified colors are copied as-is, not silently replaced.
        let unspecified = StreamInfo {
            color_space: crate::ffi::av::AVCOL_SPC_UNSPECIFIED,
            color_range: crate::ffi::av::AVCOL_RANGE_UNSPECIFIED,
            ..info
        };
        let params = super::video_source_params(&unspecified, info.format);
        assert_eq!(params.color_space, crate::ffi::av::AVCOL_SPC_UNSPECIFIED);
        assert_eq!(params.color_range, crate::ffi::av::AVCOL_RANGE_UNSPECIFIED);
    }

    #[test]
    fn audio_source_args_follow_the_stream_sample_format() {
        let info = StreamInfo {
            index: 1,
            codec_type: AVMEDIA_TYPE_AUDIO,
            codec_id: 86_018,
            width: 0,
            height: 0,
            format: 8, // fltp
            time_base: AVRational { num: 1, den: 48_000 },
            sample_rate: 48_000,
            channels: 2,
            color_space: crate::ffi::av::AVCOL_SPC_UNSPECIFIED,
            color_range: crate::ffi::av::AVCOL_RANGE_UNSPECIFIED,
        };
        let args = super::audio_source_args(&info, "fltp", "stereo");
        assert!(args.contains("sample_fmt=fltp"), "{args}");
        assert!(args.contains("channel_layout=stereo"), "{args}");
        assert!(args.contains("sample_rate=48000"), "{args}");
        assert!(!args.contains("sample_fmt=s16"), "must not hard-code s16: {args}");
    }

    #[test]
    fn opening_a_missing_url_returns_a_bounded_error() {
        let started = std::time::Instant::now();
        let result = InputDemuxer::open_url_with_timeout(
            "/nonexistent/strimserver-w6-no-input.ts",
            Duration::from_millis(500),
        );
        assert!(result.is_err(), "a missing input must fail");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the open path must be bounded"
        );
    }
}
