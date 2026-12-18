    use super::*;

    const VIDEO_INDEX: usize = 0;
    const AUDIO_INDEX: usize = 1;

    fn video(codec_id: c_int) -> StreamDescriptor {
        StreamDescriptor {
            index: VIDEO_INDEX,
            pid: None,
            codec_type: AVMEDIA_TYPE_VIDEO,
            codec_id,
        }
    }

    fn audio(index: usize, codec_id: c_int) -> StreamDescriptor {
        StreamDescriptor {
            index,
            pid: None,
            codec_type: AVMEDIA_TYPE_AUDIO,
            codec_id,
        }
    }

    fn second_video() -> StreamDescriptor {
        StreamDescriptor {
            index: 2,
            pid: None,
            codec_type: AVMEDIA_TYPE_VIDEO,
            codec_id: AV_CODEC_ID_HEVC,
        }
    }

    #[test]
    fn accepts_exactly_one_hevc_video_and_one_aac_audio() {
        let selected = select_streams(&[video(AV_CODEC_ID_HEVC), audio(AUDIO_INDEX, AV_CODEC_ID_AAC)])
            .expect("a strict active source is valid");
        assert_eq!(
            selected,
            StreamSelection {
                video: VIDEO_INDEX as c_int,
                audio: AUDIO_INDEX as c_int,
            }
        );
    }

    #[test]
    fn rejects_zero_video() {
        assert_eq!(
            select_streams(&[audio(AUDIO_INDEX, AV_CODEC_ID_AAC)]),
            Err(DemuxError::NoVideoStream)
        );
    }

    #[test]
    fn rejects_two_video_streams() {
        assert_eq!(
            select_streams(&[
                video(AV_CODEC_ID_HEVC),
                second_video(),
                audio(AUDIO_INDEX, AV_CODEC_ID_AAC),
            ]),
            Err(DemuxError::MultipleVideoStreams)
        );
    }

    #[test]
    fn rejects_zero_audio() {
        assert_eq!(
            select_streams(&[video(AV_CODEC_ID_HEVC)]),
            Err(DemuxError::NoAudioStream)
        );
    }

    #[test]
    fn rejects_two_audio_streams() {
        assert_eq!(
            select_streams(&[
                video(AV_CODEC_ID_HEVC),
                audio(AUDIO_INDEX, AV_CODEC_ID_AAC),
                audio(2, AV_CODEC_ID_AAC),
            ]),
            Err(DemuxError::MultipleAudioStreams)
        );
    }

    #[test]
    fn keeps_the_codec_gate() {
        assert_eq!(
            select_streams(&[video(AV_CODEC_ID_AAC), audio(AUDIO_INDEX, AV_CODEC_ID_AAC)]),
            Err(DemuxError::UnsupportedVideoCodec {
                codec_id: AV_CODEC_ID_AAC
            })
        );
        assert_eq!(
            select_streams(&[video(AV_CODEC_ID_HEVC), audio(AUDIO_INDEX, AV_CODEC_ID_HEVC)]),
            Err(DemuxError::UnsupportedAudioCodec {
                codec_id: AV_CODEC_ID_HEVC
            })
        );
    }

    #[test]
    fn rejects_a_stream_index_that_does_not_fit_c_int() {
        let too_large = (c_int::MAX as usize) + 1;
        assert_eq!(
            select_streams(&[
                video(AV_CODEC_ID_HEVC),
                audio(too_large, AV_CODEC_ID_AAC),
            ]),
            Err(DemuxError::InvalidStreamIndex { index: too_large })
        );
        assert_eq!(
            select_streams(&[
                StreamDescriptor {
                    index: too_large,
                    ..video(AV_CODEC_ID_HEVC)
                },
                audio(AUDIO_INDEX, AV_CODEC_ID_AAC),
            ]),
            Err(DemuxError::InvalidStreamIndex { index: too_large })
        );
    }

    #[test]
    fn channel_layout_prefers_the_described_value_then_mono_or_stereo() {
        assert_eq!(
            channel_layout(Some("5.1"), 6),
            Some("5.1".to_owned()),
            "the described layout wins"
        );
        assert_eq!(channel_layout(None, 1), Some("mono".to_owned()));
        assert_eq!(channel_layout(None, 2), Some("stereo".to_owned()));
        assert_eq!(channel_layout(None, 6), None, "no fallback beyond mono/stereo");
    }

    #[test]
    fn video_args_format_every_field() {
        let info = sample_info();
        let args = video_source_args(&info, 117);
        assert!(args.contains("video_size=1920x1080"), "{args}");
        assert!(args.contains("pix_fmt=117"), "{args}");
        assert!(args.contains("time_base=1/90000"), "{args}");
        assert!(args.contains("colorspace=1"), "{args}");
        assert!(args.contains("range=1"), "{args}");
    }

    #[test]
    fn video_params_copy_every_field() {
        let info = sample_info();
        let params = video_source_params(&info, 174);
        assert_eq!(params.width, 1920);
        assert_eq!(params.height, 1080);
        assert_eq!(params.format, 174);
        assert_eq!(params.time_base, info.time_base);
        assert_eq!(params.color_space, info.color_space);
        assert_eq!(params.color_range, info.color_range);
    }

    #[test]
    fn audio_args_format_every_field() {
        let info = sample_info();
        let args = audio_source_args(&info, "fltp", "stereo");
        assert!(args.contains("time_base=1/90000"), "{args}");
        assert!(args.contains("sample_rate=48000"), "{args}");
        assert!(args.contains("sample_fmt=fltp"), "{args}");
        assert!(args.contains("channel_layout=stereo"), "{args}");
        assert!(!args.contains("sample_fmt=s16"), "must not hard-code s16: {args}");
    }

    fn sample_info() -> StreamInfo {
        StreamInfo {
            index: AUDIO_INDEX as c_int,
            codec_type: AVMEDIA_TYPE_AUDIO,
            codec_id: AV_CODEC_ID_AAC,
            width: 1920,
            height: 1080,
            format: 8,
            time_base: crate::ffi::av::AVRational { num: 1, den: 90_000 },
            sample_rate: 48_000,
            channels: 2,
            color_space: crate::ffi::av::AVCOL_SPC_BT709,
            color_range: crate::ffi::av::AVCOL_RANGE_MPEG,
        }
    }
