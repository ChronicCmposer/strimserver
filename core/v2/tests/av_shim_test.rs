use std::ffi::CString;
use std::ptr;

use strimserver_v2::ffi::av::{
    avcodec_alloc_context3, avcodec_find_encoder_by_name, avcodec_free_context,
    Encoder, HwDevice, AV_PIX_FMT_CUDA, AV_PIX_FMT_NV12,
    avcodec_parameters_alloc, avcodec_parameters_free, avcodec_parameters_from_context,
    avfilter_get_by_name, avfilter_graph_alloc, avfilter_graph_create_filter, avfilter_graph_free,
    strim_avctx_get_hw_frames_ctx, strim_avctx_get_thread_count, strim_avctx_priv_data,
    strim_avctx_set_framerate, strim_avctx_set_hw_device_ctx, strim_avctx_set_hw_frames_ctx,
    strim_avctx_set_pix_fmt, strim_avctx_set_thread_count, strim_avctx_set_time_base,
    strim_buffersink_get_hw_frames_ctx, strim_filter_set_hw_device_ctx,
    strim_filtergraph_set_filter_hw_device, AVCodecContext, AVCodecParameters, AVFilterContext,
    AVFilterGraph, AV_PIX_FMT_YUV420P, AVERROR_EINVAL,
};
use strimserver_v2::ffi::av::AVRational;

fn c_string(value: &str) -> CString {
    CString::new(value).expect("no NUL in test strings")
}

fn encoder_context() -> *mut AVCodecContext {
    let name = c_string("h264_nvenc");
    unsafe {
        let codec = avcodec_find_encoder_by_name(name.as_ptr());
        assert!(!codec.is_null(), "pinned libav must expose h264_nvenc");
        let context = avcodec_alloc_context3(codec);
        assert!(!context.is_null(), "avcodec_alloc_context3 failed");
        context
    }
}

#[test]
fn every_shim_fails_closed_on_a_null_pointer() {
    unsafe {
        assert_eq!(strim_avctx_set_thread_count(ptr::null_mut(), 4), AVERROR_EINVAL);
        assert_eq!(strim_avctx_get_thread_count(ptr::null_mut()), 0);
        assert!(strim_avctx_priv_data(ptr::null_mut()).is_null());

        assert_eq!(
            strim_avctx_set_time_base(ptr::null_mut(), AVRational { num: 1, den: 60 }),
            AVERROR_EINVAL
        );
        assert_eq!(
            strim_avctx_set_framerate(ptr::null_mut(), AVRational { num: 60, den: 1 }),
            AVERROR_EINVAL
        );
        assert_eq!(
            strim_avctx_set_pix_fmt(ptr::null_mut(), AV_PIX_FMT_YUV420P),
            AVERROR_EINVAL
        );

        assert_eq!(
            strim_avctx_set_hw_frames_ctx(ptr::null_mut(), ptr::null_mut()),
            AVERROR_EINVAL
        );
        assert!(strim_avctx_get_hw_frames_ctx(ptr::null_mut()).is_null());
        assert_eq!(
            strim_avctx_set_hw_device_ctx(ptr::null_mut(), ptr::null_mut()),
            AVERROR_EINVAL
        );

        assert_eq!(
            strim_filtergraph_set_filter_hw_device(ptr::null_mut(), ptr::null_mut()),
            AVERROR_EINVAL
        );
        assert_eq!(
            strim_filter_set_hw_device_ctx(ptr::null_mut(), ptr::null_mut()),
            AVERROR_EINVAL
        );
        assert!(strim_buffersink_get_hw_frames_ctx(ptr::null_mut()).is_null());
    }
}

#[test]
fn thread_count_round_trips_through_the_shim() {
    let mut context = encoder_context();

    unsafe {
        assert_eq!(strim_avctx_set_thread_count(context, 7), 0);
        assert_eq!(strim_avctx_get_thread_count(context), 7);
        assert_eq!(strim_avctx_set_thread_count(context, 0), 0);
        assert_eq!(strim_avctx_get_thread_count(context), 0);
        assert!(!strim_avctx_priv_data(context).is_null());

        avcodec_free_context(&mut context);
    }
    assert!(context.is_null());
}

#[test]
fn context_setters_reach_the_real_codecpar_fields() {
    let mut context = encoder_context();
    let mut parameters: *mut AVCodecParameters =
        unsafe { avcodec_parameters_alloc() };
    assert!(!parameters.is_null());

    let time_base = AVRational { num: 1, den: 60 };
    let framerate = AVRational { num: 60, den: 1 };

    unsafe {
        assert_eq!(strim_avctx_set_time_base(context, time_base), 0);
        assert_eq!(strim_avctx_set_framerate(context, framerate), 0);
        assert_eq!(strim_avctx_set_pix_fmt(context, AV_PIX_FMT_YUV420P), 0);

        assert_eq!(avcodec_parameters_from_context(parameters, context), 0);
        assert_eq!((*parameters).format, AV_PIX_FMT_YUV420P);
        assert_eq!((*parameters).framerate, framerate);
    }

    unsafe {
        avcodec_parameters_free(&mut parameters);
        avcodec_free_context(&mut context);
    }
}

#[test]
fn hw_context_setters_accept_clear_and_report_no_reference() {
    let mut context = encoder_context();

    unsafe {
        assert!(strim_avctx_get_hw_frames_ctx(context).is_null());
        assert_eq!(strim_avctx_set_hw_frames_ctx(context, ptr::null_mut()), 0);
        assert!(strim_avctx_get_hw_frames_ctx(context).is_null());
        assert_eq!(strim_avctx_set_hw_device_ctx(context, ptr::null_mut()), 0);

        avcodec_free_context(&mut context);
    }
}

#[test]
fn filter_device_binding_walks_a_real_graph() {
    unsafe {
        let mut graph: *mut AVFilterGraph = avfilter_graph_alloc();
        assert!(!graph.is_null(), "avfilter_graph_alloc failed");

        assert_eq!(strim_filtergraph_set_filter_hw_device(graph, ptr::null_mut()), 0);

        let buffersink = c_string("buffersink");
        let filter = avfilter_get_by_name(buffersink.as_ptr());
        assert!(!filter.is_null(), "pinned libav must expose buffersink");

        let mut sink: *mut AVFilterContext = ptr::null_mut();
        let name = c_string("sink");
        let rc = avfilter_graph_create_filter(
            &mut sink,
            filter,
            name.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
            graph,
        );
        assert_eq!(rc, 0, "avfilter_graph_create_filter(buffersink) failed");
        assert!(!sink.is_null());

        assert_eq!(strim_filtergraph_set_filter_hw_device(graph, ptr::null_mut()), 0);
        assert_eq!(strim_filter_set_hw_device_ctx(sink, ptr::null_mut()), 0);

        avfilter_graph_free(&mut graph);
        assert!(graph.is_null());
    }
}

#[test]
fn cuda_encoder_attach_hw_frames_populates_the_frames_context() {
    let mut encoder = Encoder::new("h264_nvenc").expect("pinned libav exposes h264_nvenc");
    assert!(!encoder.has_hw_frames_ctx(), "a fresh context has no frames ctx");

    match HwDevice::cuda(None) {
        Ok(device) => {
            encoder.attach_hw(&device).expect("device ctx attaches");
            encoder
                .attach_hw_frames(&device, AV_PIX_FMT_CUDA, AV_PIX_FMT_NV12, 1920, 1080)
                .expect("CUDA frames ctx is allocated and attached");
            assert!(
                encoder.has_hw_frames_ctx(),
                "D60: NVENC needs hw_frames_ctx, not only hw_device_ctx"
            );
        }
        Err(error) => {
            assert!(error.code < 0, "missing GPU must surface a libav error");
            assert!(!encoder.has_hw_frames_ctx());
        }
    }
}

#[test]
fn global_header_flag_is_set_on_both_encoder_kinds() {
    let mut video = Encoder::new("h264_nvenc").expect("h264_nvenc is linked");
    assert!(!video.has_global_header());
    video.set_global_header().expect("flags are settable");
    assert!(video.has_global_header(), "D66: video needs global-header extradata");

    let mut audio = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
    assert!(!audio.has_global_header());
    audio.set_global_header().expect("flags are settable");
    assert!(audio.has_global_header(), "D66: audio needs global-header extradata");
}
