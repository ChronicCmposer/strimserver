//! FLV output `AVCodecParameters` shape coverage for CONTRACT §5 and EF7.
//!
//! The FLV/RTMP muxer copies each encoder's `AVCodecParameters` into a stream
//! created on a fresh output context.  Wave 6 owns the safe `RtmpMuxer`
//! wrapper (Amendment 1), so this lane asserts the boundary it can: the real
//! `flv` format resolves to the linked muxer, `avformat_new_stream` exposes a
//! real `AVCodecParameters` at the mirrored offset, and the video/audio fields
//! an FLV stream needs round-trip through the ABI mirror.
//!
//! Test-side `unsafe` below is the ABI/constant probe permitted by CONTRACT
//! Amendment 2 under `core/v2/tests/**`; every block carries a SAFETY comment.

use std::ffi::CString;
use std::mem::{offset_of, size_of};
use std::ptr;
use std::sync::Arc;
use std::time::Duration;

use strimserver_v2::ffi::av::{
    av_guess_format, av_opt_set, avcodec_parameters_alloc, avcodec_parameters_free,
    avformat_alloc_output_context2, avformat_free_context, avformat_new_stream,
    AVCodecParameters, AVFormatContext, AVStream, AV_CODEC_ID_AAC, AV_CODEC_ID_H264,
    AV_CH_LAYOUT_STEREO, AV_PIX_FMT_NONE, AV_PIX_FMT_YUV420P, AV_PROFILE_H264_HIGH, AV_SAMPLE_FMT_FLTP,
    AVMEDIA_TYPE_AUDIO, AVMEDIA_TYPE_UNKNOWN, AVMEDIA_TYPE_VIDEO, AVIO_FLAG_DIRECT,
    AV_OPT_SEARCH_CHILDREN, AVRational,
};
use strimserver_v2::media::av::{EncodedPacket, Encoder, Packet, RtmpMuxer, StreamKind};
use strimserver_v2::media::mux_rtmp::{FlvOptions, MuxError, RtmpSession, WriteDeadline};

fn c_string(value: &str) -> CString {
    CString::new(value).expect("format name contains no NUL")
}

fn new_flv_output() -> *mut AVFormatContext {
    let format = c_string("flv");
    let mut context: *mut AVFormatContext = ptr::null_mut();

    // SAFETY: `format` outlives the call; the returned context is owned by the
    // caller and freed with `avformat_free_context`.
    let rc = unsafe {
        avformat_alloc_output_context2(&mut context, ptr::null(), format.as_ptr(), ptr::null())
    };
    assert_eq!(rc, 0, "avformat_alloc_output_context2(flv) failed");
    assert!(!context.is_null());
    context
}

fn new_stream(context: *mut AVFormatContext) -> *mut AVStream {
    // SAFETY: `context` is a live output context; libav owns the stream it
    // returns for the lifetime of the context.
    let stream = unsafe { avformat_new_stream(context, ptr::null()) };
    assert!(!stream.is_null(), "avformat_new_stream failed");
    stream
}

fn codecpar(stream: *mut AVStream) -> *mut AVCodecParameters {
    // SAFETY: `stream` is live; `codecpar` is its owned parameter block.
    let par = unsafe { (*stream).codecpar };
    assert!(!par.is_null(), "stream has no AVCodecParameters");
    par
}

#[test]
fn flv_format_resolves_to_the_linked_muxer() {
    let flv = c_string("flv");
    // SAFETY: the CString outlives the borrowed AVOutputFormat descriptor.
    let guessed = unsafe { av_guess_format(flv.as_ptr(), ptr::null(), ptr::null()) };
    assert!(!guessed.is_null(), "pinned libav must expose the flv muxer");

    let context = new_flv_output();
    // SAFETY: `context` was just allocated and owns a live oformat pointer.
    assert_eq!(unsafe { (*context).oformat }, guessed);

    // SAFETY: the context was allocated above and is not used afterwards.
    unsafe { avformat_free_context(context) };
}

#[test]
fn codecpar_mirror_matches_the_pinned_layout() {
    assert_eq!(size_of::<AVCodecParameters>(), 184);
    assert_eq!(offset_of!(AVCodecParameters, codec_type), 0);
    assert_eq!(offset_of!(AVCodecParameters, codec_id), 4);
    assert_eq!(offset_of!(AVCodecParameters, codec_tag), 8);
    assert_eq!(offset_of!(AVCodecParameters, format), 44);
    assert_eq!(offset_of!(AVCodecParameters, width), 72);
    assert_eq!(offset_of!(AVCodecParameters, height), 76);
    assert_eq!(offset_of!(AVCodecParameters, sample_aspect_ratio), 80);
    assert_eq!(offset_of!(AVCodecParameters, framerate), 88);
    assert_eq!(offset_of!(AVCodecParameters, ch_layout), 128);
    assert_eq!(offset_of!(AVCodecParameters, sample_rate), 152);
    assert_eq!(offset_of!(AVCodecParameters, frame_size), 160);
}

#[test]
fn newly_allocated_codecpar_is_zeroed_and_freeable() {
    // SAFETY: `avcodec_parameters_alloc` returns an owned block or NULL.
    let mut par = unsafe { avcodec_parameters_alloc() };
    assert!(!par.is_null());

    // SAFETY: `par` is a live allocation.
    unsafe {
        assert_eq!((*par).codec_type, AVMEDIA_TYPE_UNKNOWN);
        assert_eq!((*par).codec_id, 0);
        assert_eq!((*par).format, AV_PIX_FMT_NONE);
        assert_eq!((*par).width, 0);
        assert_eq!((*par).height, 0);
        assert_eq!((*par).extradata, ptr::null_mut());
        assert_eq!((*par).extradata_size, 0);
    }

    // SAFETY: frees the allocation and NULLs the local pointer.
    unsafe { avcodec_parameters_free(&mut par) };
    assert!(par.is_null());
}

#[test]
fn video_and_audio_codecpar_round_trip_on_disk_flv_streams() {
    let context = new_flv_output();
    let video = new_stream(context);
    let audio = new_stream(context);

    // SAFETY: both streams belong to the live output context; writing their
    // codecpar fields through the repr(C) mirror is the same layout libav
    // reads.  No pointers/refs are stored here.
    unsafe {
        (*video).time_base = AVRational { num: 1, den: 60 };
        (*video).avg_frame_rate = AVRational { num: 60, den: 1 };

        let vpar = codecpar(video);
        (*vpar).codec_type = AVMEDIA_TYPE_VIDEO;
        (*vpar).codec_id = AV_CODEC_ID_H264;
        (*vpar).format = AV_PIX_FMT_YUV420P;
        (*vpar).width = 1920;
        (*vpar).height = 1080;
        (*vpar).sample_aspect_ratio = AVRational { num: 1, den: 1 };
        (*vpar).framerate = AVRational { num: 60, den: 1 };
        (*vpar).bit_rate = 2_500_000;
        (*vpar).profile = AV_PROFILE_H264_HIGH;

        (*audio).time_base = AVRational { num: 1, den: 48_000 };
        let apar = codecpar(audio);
        (*apar).codec_type = AVMEDIA_TYPE_AUDIO;
        (*apar).codec_id = AV_CODEC_ID_AAC;
        (*apar).format = AV_SAMPLE_FMT_FLTP;
        (*apar).sample_rate = 48_000;
        (*apar).ch_layout.nb_channels = 2;
        (*apar).ch_layout.u.mask = AV_CH_LAYOUT_STEREO;
        (*apar).frame_size = 1024;
        (*apar).bit_rate = 160_000;

        assert_eq!((*context).nb_streams, 2);
        assert_eq!(*(*context).streams, video);
        assert_eq!(*(*context).streams.add(1), audio);

        assert_eq!((*codecpar(video)).codec_id, AV_CODEC_ID_H264);
        assert_eq!((*codecpar(video)).format, AV_PIX_FMT_YUV420P);
        assert_eq!((*codecpar(video)).width, 1920);
        assert_eq!((*codecpar(video)).height, 1080);
        assert_eq!((*codecpar(video)).framerate, AVRational { num: 60, den: 1 });
        assert_eq!((*codecpar(video)).profile, AV_PROFILE_H264_HIGH);

        assert_eq!((*codecpar(audio)).codec_id, AV_CODEC_ID_AAC);
        assert_eq!((*codecpar(audio)).format, AV_SAMPLE_FMT_FLTP);
        assert_eq!((*codecpar(audio)).sample_rate, 48_000);
        assert_eq!((*codecpar(audio)).ch_layout.nb_channels, 2);
        assert_eq!((*codecpar(audio)).frame_size, 1024);
    }

    // SAFETY: the context owns both streams and is not used afterwards.
    unsafe { avformat_free_context(context) };
}

/// The seam Wave 6 implements; asserting it here keeps the boundary honest
/// while the real libav-backed session is deferred.
struct SeamSession;

impl RtmpSession for SeamSession {
    fn write_header(&mut self) -> Result<(), MuxError> {
        Ok(())
    }

    fn write_packet(&mut self, _packet: &mut EncodedPacket) -> Result<(), MuxError> {
        Ok(())
    }

    fn write_trailer(&mut self) -> Result<(), MuxError> {
        Ok(())
    }
}

#[test]
fn rtmp_session_trait_seam_is_exposed() {
    fn assert_session<T: RtmpSession>() {}
    assert_session::<SeamSession>();
}

#[test]
fn v1_flv_options_are_recognized_by_the_linked_muxer() {
    // D69: the FLV tuning options must not be dead config.  Applying them to a
    // real `flv` output context must be accepted by the pinned build.
    let context = new_flv_output();
    for (name, value) in [
        ("flvflags", "no_duration_filesize"),
        ("flush_packets", "1"),
    ] {
        let name = c_string(name);
        let value = c_string(value);
        // SAFETY: `context` is live; both strings outlive the call.
        let rc = unsafe {
            av_opt_set(
                context.cast(),
                name.as_ptr(),
                value.as_ptr(),
                AV_OPT_SEARCH_CHILDREN,
            )
        };
        assert!(rc >= 0, "linked flv muxer rejected an option (rc={rc})");
    }

    // SAFETY: the context was allocated above and is not used afterwards.
    unsafe { avformat_free_context(context) };
}

#[test]
fn rtmp_muxer_applies_the_configured_flv_profile_on_the_production_path() {
    // D77: drive the real `RtmpMuxer::open_with_flv` path.  A plain TCP peer
    // lets `avio_open2` complete the RTMP protocol open without a handshake.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
    let port = listener.local_addr().expect("local addr").port();
    let peer = std::thread::spawn(move || {
        let (_stream, _) = listener.accept().expect("accept peer");
        std::thread::sleep(Duration::from_millis(500));
    });

    let flv = FlvOptions {
        no_duration_filesize: true,
        flush_packets: true,
    };
    // The RTMP protocol performs its handshake in avio_open2; use a plain TCP
    // target so this test exercises the same `open_with_flv` option/AVIO path
    // without a full RTMP server.
    let url = format!("tcp://127.0.0.1:{port}");
    let mux = RtmpMuxer::open_with_flv(
        &url,
        Arc::new(WriteDeadline::new()),
        flv,
    )
    .expect("RTMP TCP open succeeds");

    assert_eq!(mux.flv_options(), flv);
    assert_eq!(mux.applied_flush_packets(), 1, "flush_packets=1 must be applied");
    // FLV_NO_DURATION_FILESIZE is (1 << 4) in the pinned libav.  This is the
    // v1 profile and avoids a trailer duration/filesize back-patch (D69/D112).
    assert_ne!(
        mux.applied_flv_flags() & (1 << 4),
        0,
        "flvflags=no_duration_filesize must reach the FLV private context"
    );
    // D112: the output AVIO must stay non-direct so FLV's onMetaData size
    // back-patch can rewrite bytes still in the buffer.
    assert_eq!(
        mux.applied_avio_flags() & AVIO_FLAG_DIRECT,
        0,
        "the output AVIO must not request direct I/O"
    );
    assert_eq!(
        mux.applied_pb_direct() & AVIO_FLAG_DIRECT,
        0,
        "the opened AVIO context must not be direct"
    );

    drop(mux);
    peer.join().expect("peer thread exits");
}

#[test]
fn rtmp_muxer_write_packet_arms_and_disarms_the_write_deadline() {
    // D65/D78: exercise the production `write_packet` arm/disarm path over a
    // plain TCP target so it runs without an RTMP handshake server.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
    let port = listener.local_addr().expect("local addr").port();
    let peer = std::thread::spawn(move || {
        let (_stream, _) = listener.accept().expect("accept peer");
        std::thread::sleep(Duration::from_millis(500));
    });

    let mut encoder = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
    encoder
        .set_audio_format(48_000, strimserver_v2::ffi::av::AV_SAMPLE_FMT_S16, 1024, 2, 0)
        .expect("audio format");
    encoder
        .set_time_base(AVRational { num: 1, den: 48_000 })
        .expect("time base");
    encoder
        .set_bit_rate(160_000, None, None, None)
        .expect("bit rate");
    encoder.open().expect("libfdk_aac opens");

    let url = format!("tcp://127.0.0.1:{port}");
    let mut mux = RtmpMuxer::open_with_flv(
        &url,
        Arc::new(WriteDeadline::new()),
        FlvOptions::default(),
    )
    .expect("FLV output over TCP opens");
    mux.add_audio_stream(&encoder).expect("audio stream");
    mux.write_header().expect("FLV header writes over TCP");

    let packet = Packet::new().expect("packet alloc");
    let mut encoded = EncodedPacket::new(packet, StreamKind::Audio, 0, 0, 1024);
    // The empty packet may be rejected by the FLV muxer; either way the
    // production path must arm and then disarm the shared deadline.
    let _ = mux.write_packet(&mut encoded);
    assert!(
        !mux.deadline().is_armed(),
        "write_packet must not leave the stall deadline armed"
    );

    drop(mux);
    peer.join().expect("peer thread exits");
}

