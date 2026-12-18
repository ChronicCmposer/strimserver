    use super::*;

    #[test]
    fn d113_default_libav_log_level_is_info_not_debug_or_trace() {
        assert_eq!(FfmpegLogLevel::resolve(None), FfmpegLogLevel::Info);
        assert_eq!(FfmpegLogLevel::resolve(Some("")), FfmpegLogLevel::Info);
        assert_eq!(FfmpegLogLevel::resolve(Some("garbage")), FfmpegLogLevel::Info);
        assert_eq!(FfmpegLogLevel::default(), FfmpegLogLevel::Info);
        assert_eq!(
            FfmpegLogLevel::Info.av_level(),
            crate::ffi::av::avutil::AV_LOG_INFO,
            "default av_log_set_level must be info"
        );
        assert_eq!(FfmpegLogLevel::Info.rust_filter(), log::LevelFilter::Info);
    }

    #[test]
    fn d113_explicit_debug_knob_is_preserved() {
        assert_eq!(FfmpegLogLevel::resolve(Some("debug")), FfmpegLogLevel::Debug);
        assert_eq!(FfmpegLogLevel::resolve(Some("trace")), FfmpegLogLevel::Trace);
        assert_eq!(FfmpegLogLevel::Debug.rust_filter(), log::LevelFilter::Debug);
        assert_eq!(FfmpegLogLevel::Trace.av_level(), 56);
        assert!(
            FfmpegLogLevel::Warning.av_level() < FfmpegLogLevel::Info.av_level(),
            "warnings/errors must remain enabled below info"
        );
    }
