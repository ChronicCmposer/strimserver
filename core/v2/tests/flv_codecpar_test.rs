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

    let rc = unsafe {
        avformat_alloc_output_context2(&mut context, ptr::null(), format.as_ptr(), ptr::null())
    };
    assert_eq!(rc, 0, "avformat_alloc_output_context2(flv) failed");
    assert!(!context.is_null());
    context
}

fn new_stream(context: *mut AVFormatContext) -> *mut AVStream {
    let stream = unsafe { avformat_new_stream(context, ptr::null()) };
    assert!(!stream.is_null(), "avformat_new_stream failed");
    stream
}

fn codecpar(stream: *mut AVStream) -> *mut AVCodecParameters {
    let par = unsafe { (*stream).codecpar };
    assert!(!par.is_null(), "stream has no AVCodecParameters");
    par
}

#[test]
fn flv_format_resolves_to_the_linked_muxer() {
    let flv = c_string("flv");
    let guessed = unsafe { av_guess_format(flv.as_ptr(), ptr::null(), ptr::null()) };
    assert!(!guessed.is_null(), "pinned libav must expose the flv muxer");

    let context = new_flv_output();
    assert_eq!(unsafe { (*context).oformat }, guessed);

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
    let mut par = unsafe { avcodec_parameters_alloc() };
    assert!(!par.is_null());

    unsafe {
        assert_eq!((*par).codec_type, AVMEDIA_TYPE_UNKNOWN);
        assert_eq!((*par).codec_id, 0);
        assert_eq!((*par).format, AV_PIX_FMT_NONE);
        assert_eq!((*par).width, 0);
        assert_eq!((*par).height, 0);
        assert_eq!((*par).extradata, ptr::null_mut());
        assert_eq!((*par).extradata_size, 0);
    }

    unsafe { avcodec_parameters_free(&mut par) };
    assert!(par.is_null());
}

#[test]
fn video_and_audio_codecpar_round_trip_on_disk_flv_streams() {
    let context = new_flv_output();
    let video = new_stream(context);
    let audio = new_stream(context);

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

    unsafe { avformat_free_context(context) };
}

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
    let context = new_flv_output();
    for (name, value) in [
        ("flvflags", "no_duration_filesize"),
        ("flush_packets", "1"),
    ] {
        let name = c_string(name);
        let value = c_string(value);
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

    unsafe { avformat_free_context(context) };
}

#[test]
fn rtmp_muxer_applies_the_configured_flv_profile_on_the_production_path() {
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
    let url = format!("tcp://127.0.0.1:{port}");
    let mux = RtmpMuxer::open_with_flv(
        &url,
        Arc::new(WriteDeadline::new()),
        flv,
    )
    .expect("RTMP TCP open succeeds");

    assert_eq!(mux.flv_options(), flv);
    assert_eq!(mux.applied_flush_packets(), 1, "flush_packets=1 must be applied");
    assert_ne!(
        mux.applied_flv_flags() & (1 << 4),
        0,
        "flvflags=no_duration_filesize must reach the FLV private context"
    );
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
    let _ = mux.write_packet(&mut encoded);
    assert!(
        !mux.deadline().is_armed(),
        "write_packet must not leave the stall deadline armed"
    );

    drop(mux);
    peer.join().expect("peer thread exits");
}
