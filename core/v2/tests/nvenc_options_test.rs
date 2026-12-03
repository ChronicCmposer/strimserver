//! H.264 NVENC option-mapping coverage for CONTRACT §5 and EF7.
//!
//! The single-stage profile is CBR `h264_nvenc`, high profile, 60 fps, and the
//! `EGRESS_NVENC_*` overrides.  These tests pin the policy layer against the
//! real crate and then hand every mapped option pair to the real linked
//! libavcodec via `av_opt_set`, so an option name/value that the pinned
//! `h264_nvenc` no longer accepts fails here rather than at runtime.
//!
//! Test-side `unsafe` is the ABI probe permitted by CONTRACT Amendment 2 under
//! `core/v2/tests/**`; each block carries a SAFETY comment.

use std::ffi::CString;

use strimserver_v2::ffi::av::{
    av_opt_set, avcodec_alloc_context3, avcodec_find_encoder_by_name, avcodec_free_context,
    AV_OPT_SEARCH_CHILDREN, AV_PIX_FMT_CUDA, AV_PROFILE_H264_HIGH,
};
use strimserver_v2::media::encode_video::{
    rescale, IdrRequest, NvencMultipass, NvencPreset, NvencTune, VideoEncoderConfig,
    VideoEncoderEnv, AQ_STRENGTH_RANGE, B_FRAMES_RANGE, ENCODER_FRAME_RATE, ENCODER_TIME_BASE,
    GOP_RANGE, VIDEO_ENCODER_NAME, VIDEO_FRAME_RATE,
};

fn c_string(value: &str) -> CString {
    CString::new(value).expect("option names/values contain no NUL")
}

fn option(config: &VideoEncoderConfig, name: &str) -> String {
    config
        .nvenc_options()
        .into_iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
        .unwrap_or_else(|| panic!("missing NVENC option {name}"))
}

#[test]
fn default_profile_matches_the_v1_single_stage_command() {
    let config = VideoEncoderConfig::default();

    assert_eq!(config.encoder_name(), VIDEO_ENCODER_NAME);
    assert_eq!(config.encoder_name(), "h264_nvenc");
    assert_eq!(config.time_base(), ENCODER_TIME_BASE);
    assert_eq!(config.time_base().num, 1);
    assert_eq!(config.time_base().den, VIDEO_FRAME_RATE as i32);
    assert_eq!(config.frame_rate(), ENCODER_FRAME_RATE);
    assert_eq!(config.pixel_format(), AV_PIX_FMT_CUDA);
    assert_eq!(config.profile(), AV_PROFILE_H264_HIGH);

    assert_eq!(config.bit_rate(), 2_500_000);
    assert_eq!(config.max_rate(), 2_500_000);
    assert_eq!(config.min_rate(), 2_500_000);
    assert_eq!(config.buffer_size(), 2_500_000);

    assert_eq!(config.preset(), NvencPreset::P7);
    assert_eq!(config.tune(), NvencTune::Hq);
    assert_eq!(config.multipass(), NvencMultipass::Qres);
    assert_eq!(config.gop(), 120);
    assert_eq!(config.b_frames(), 4);
    assert!(config.spatial_aq());
    assert_eq!(config.aq_strength(), 8);
    assert!(config.temporal_aq());

    assert_eq!(
        config.nvenc_options(),
        vec![
            ("preset", "p7".to_string()),
            ("tune", "hq".to_string()),
            ("rc", "cbr".to_string()),
            ("multipass", "qres".to_string()),
            ("spatial-aq", "1".to_string()),
            ("aq-strength", "8".to_string()),
            ("temporal-aq", "1".to_string()),
        ]
    );

    // The v1 profile deliberately omits zerolatency/delay/rc-lookahead.
    for forbidden in ["zerolatency", "delay", "rc-lookahead"] {
        assert!(
            config.nvenc_options().iter().all(|(name, _)| *name != forbidden),
            "unexpected option {forbidden}"
        );
    }
}

#[test]
fn env_overrides_map_through_typed_parsers() {
    let env = VideoEncoderEnv {
        bit_rate: "4m",
        max_rate: "5m",
        min_rate: "3m",
        buffer_size: "10m",
        preset: "Llhq",
        tune: "ULL",
        gop: 60,
        b_frames: 0,
        multipass: "fullres",
        spatial_aq: false,
        aq_strength: 15,
        temporal_aq: false,
    };
    let config = VideoEncoderConfig::from_env(&env).expect("valid overrides");

    assert_eq!(config.bit_rate(), 4_000_000);
    assert_eq!(config.max_rate(), 5_000_000);
    assert_eq!(config.min_rate(), 3_000_000);
    assert_eq!(config.buffer_size(), 10_000_000);
    assert_eq!(config.preset(), NvencPreset::Llhq);
    assert_eq!(config.tune(), NvencTune::Ull);
    assert_eq!(config.multipass(), NvencMultipass::Fullres);
    assert_eq!(config.gop(), 60);
    assert_eq!(config.b_frames(), 0);
    assert!(!config.spatial_aq());
    assert_eq!(config.aq_strength(), 15);
    assert!(!config.temporal_aq());

    assert_eq!(option(&config, "preset"), "llhq");
    assert_eq!(option(&config, "tune"), "ull");
    assert_eq!(option(&config, "multipass"), "fullres");
    assert_eq!(option(&config, "spatial-aq"), "0");
    assert_eq!(option(&config, "aq-strength"), "15");
    assert_eq!(option(&config, "temporal-aq"), "0");
}

#[test]
fn range_and_enum_violations_fail_before_libav() {
    let mut env = VideoEncoderEnv::default();

    env.preset = "ultrafast";
    assert!(VideoEncoderConfig::from_env(&env)
        .unwrap_err()
        .to_string()
        .contains("EGRESS_NVENC_PRESET"));

    env = VideoEncoderEnv::default();
    env.tune = "film";
    assert!(VideoEncoderConfig::from_env(&env)
        .unwrap_err()
        .to_string()
        .contains("EGRESS_NVENC_TUNE"));

    env = VideoEncoderEnv::default();
    env.multipass = "triple";
    assert!(VideoEncoderConfig::from_env(&env)
        .unwrap_err()
        .to_string()
        .contains("EGRESS_NVENC_MULTIPASS"));

    env = VideoEncoderEnv::default();
    env.gop = GOP_RANGE.1 + 1;
    assert!(VideoEncoderConfig::from_env(&env).is_err());

    env = VideoEncoderEnv::default();
    env.b_frames = B_FRAMES_RANGE.1 + 1;
    assert!(VideoEncoderConfig::from_env(&env).is_err());

    env = VideoEncoderEnv::default();
    env.aq_strength = AQ_STRENGTH_RANGE.1 + 1;
    assert!(VideoEncoderConfig::from_env(&env).is_err());

    env = VideoEncoderEnv::default();
    env.bit_rate = "0";
    assert!(VideoEncoderConfig::from_env(&env).is_err());
}

#[test]
fn linked_h264_nvenc_accepts_every_mapped_option() {
    let name = c_string("h264_nvenc");
    // SAFETY: the CString outlives the call; libav returns a borrowed codec.
    let codec = unsafe { avcodec_find_encoder_by_name(name.as_ptr()) };
    assert!(!codec.is_null(), "pinned libav must expose h264_nvenc");

    // SAFETY: `codec` is a live borrowed encoder descriptor; the returned
    // context is owned by this test and freed below.
    let mut context = unsafe { avcodec_alloc_context3(codec) };
    assert!(!context.is_null(), "avcodec_alloc_context3 failed");

    let config = VideoEncoderConfig::default();
    for (option_name, option_value) in config.nvenc_options() {
        let c_name = c_string(option_name);
        let c_value = c_string(&option_value);
        // SAFETY: `context` is a live AVCodecContext; AV_OPT_SEARCH_CHILDREN
        // reaches the encoder's private AVOptions.  Both CStrings outlive the
        // call and the strings are borrowed only for its duration.
        let rc = unsafe {
            av_opt_set(
                context.cast(),
                c_name.as_ptr(),
                c_value.as_ptr(),
                AV_OPT_SEARCH_CHILDREN,
            )
        };
        assert!(
            rc >= 0,
            "linked h264_nvenc rejected {option_name}={option_value}: rc={rc}"
        );
    }

    // SAFETY: `context` was allocated by avcodec_alloc_context3 and is not
    // used afterwards; the API NULLs the local pointer.
    unsafe { avcodec_free_context(&mut context) };
}

#[test]
fn timestamps_rescale_to_the_encoder_time_base() {
    assert_eq!(rescale(0, ENCODER_TIME_BASE, ENCODER_TIME_BASE), Some(0));
    assert_eq!(rescale(1, ENCODER_TIME_BASE, ENCODER_TIME_BASE), Some(1));

    let sink = strimserver_v2::ffi::av::AVRational { num: 1, den: 90_000 };
    let config = VideoEncoderConfig::default();
    assert_eq!(config.rescale_pts(90_000, sink), Some(60));
    assert_eq!(rescale(10, sink, ENCODER_TIME_BASE), Some(0));
    assert_eq!(rescale(1, strimserver_v2::ffi::av::AVRational { num: 0, den: 1 }, sink), None);
}

#[test]
fn idr_request_is_latched_and_consumed_once() {
    let mut idr = IdrRequest::new();
    assert!(!idr.is_pending());
    idr.request();
    assert!(idr.is_pending());
    assert!(idr.take());
    assert!(!idr.take());
    assert_eq!(idr.picture_type(), strimserver_v2::ffi::av::AV_PICTURE_TYPE_I);
}
