    use super::*;

    use strimserver_v2::ffi::av::AV_CODEC_ID_HEVC;
    use strimserver_v2::media::source::StreamInfo;

    #[cfg(all(test, feature = "software"))]
    impl SourcePipeline {
        fn software_test(scaled_height: u32) -> Result<Self, String> {
            let source_video = StreamInfo {
                index: 0,
                codec_type: 0,
                codec_id: AV_CODEC_ID_HEVC,
                width: 64,
                height: 64,
                format: AV_PIX_FMT_YUV420P,
                time_base: AVRational { num: 1, den: 90_000 },
                sample_rate: 0,
                channels: 0,
                color_space: strimserver_v2::ffi::av::AVCOL_SPC_UNSPECIFIED,
                color_range: strimserver_v2::ffi::av::AVCOL_RANGE_UNSPECIFIED,
            };
            let video_source_args = video_source_args(&source_video, AV_PIX_FMT_YUV420P);
            let video_chain = video_filter_chain(scaled_height, true)
                .map_err(|error| format!("video filter chain: {error}"))?
                .replace("format=nv12", "format=yuv420p");
            let video_filter = FilterGraph::video(&video_chain, &video_source_args)
                .map_err(|error| operation_error("test filter graph", error))?;
            let video_decoder = Decoder::new(SOFTWARE_DECODER_NAME)
                .map_err(|error| operation_error("test decoder", error))?;
            let mut audio_decoder =
                Decoder::new("aac").map_err(|error| operation_error("test audio decoder", error))?;
            audio_decoder
                .apply_config(&DecoderConfig::software())
                .map_err(|error| operation_error("test audio decoder policy", error))?;
            audio_decoder
                .open()
                .map_err(|error| operation_error("test audio decoder open", error))?;
            let audio_source_args =
                "time_base=1/48000:sample_rate=48000:sample_fmt=s16:channel_layout=stereo";
            let audio_filter = FilterGraph::audio(audio_filter_chain(), audio_source_args)
                .map_err(|error| operation_error("test audio filter graph", error))?;
            Ok(Self {
                video_decoder,
                audio_decoder,
                video_filter,
                audio_filter,
                video_chain,
                video_source_args,
                video_params: VideoSourceParams {
                    width: source_video.width,
                    height: source_video.height,
                    format: source_video.format,
                    time_base: source_video.time_base,
                    color_space: source_video.color_space,
                    color_range: source_video.color_range,
                },
                audio_source_args: audio_source_args.to_owned(),
                source_frames: None,
            })
        }

        pub(super) fn software_test_from_demux(
            scaled_height: u32,
            demux: &InputDemuxer,
        ) -> Result<Self, String> {
            let video_chain = video_filter_chain(scaled_height, true)
                .map_err(|error| format!("video filter chain: {error}"))?
                .replace("format=nv12", "format=yuv420p");
            Self::build_with_chain(BuildProfile::SOFTWARE, None, demux, video_chain)
        }
    }

    #[cfg(all(test, feature = "software"))]
    fn software_test_encoders(scaled_height: u32) -> Result<(Encoder, Encoder), String> {
        let (width, height) = canvas_size(scaled_height);

        let mut video_encoder = Encoder::new(selected_video_encoder())
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_time_base(VIDEO_ENCODER_TIME_BASE)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_frame_rate(AVRational { num: VIDEO_FPS, den: 1 })
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_pixel_format(AV_PIX_FMT_YUV420P)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_dimensions(width, height)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_bit_rate(1_000_000, None, None, None)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_gop(12, 0)
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .set_global_header()
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .open()
            .map_err(|error| operation_error("test video encoder", error))?;
        video_encoder
            .enable_video_dts(0)
            .map_err(|error| operation_error("test video DTS generator", error))?;

        let mut audio_encoder =
            Encoder::new("libfdk_aac").map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, 0)
            .map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .set_time_base(AUDIO_ENCODER_TIME_BASE)
            .map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .set_bit_rate(160_000, None, None, None)
            .map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .set_global_header()
            .map_err(|error| operation_error("test audio encoder", error))?;
        audio_encoder
            .open()
            .map_err(|error| operation_error("test audio encoder", error))?;

        Ok((video_encoder, audio_encoder))
    }

    #[cfg(test)]
    fn attribute_packet_spans<F: FnMut(PendingTrace)>(
        spans: &[PacketSpan],
        pending_video: &mut BTreeMap<i64, PendingTrace>,
        source: u8,
        generation: u64,
        emit: F,
    ) {
        let mut pending_audio = BTreeMap::new();
        attribute_packet_spans_split(
            spans,
            pending_video,
            Some(&mut pending_audio),
            source,
            generation,
            emit,
        );
    }

    #[cfg(all(test, feature = "software"))]
    #[path = "runtime/software_pipeline_test.rs"]
    mod software_pipeline_d78_tests;

    #[cfg(test)]
    #[path = "runtime/timer_expiry_desired_test.rs"]
    mod timer_expiry_desired_tests;

    #[cfg(test)]
    #[path = "runtime/media_time_timer_test.rs"]
    mod media_time_timer_tests;

    #[test]
    fn srt_listener_configuration_uses_the_configured_latency_floor() {
        let mut config = Config::default();
        config.srt_latency_ms = 200;
        config.srt_latency_floor_ms = 20;
        config.srt_publish_passphrase =
            strimserver_v2::secret::SecretString::new("floor-test-passphrase");
        let listener = super::supervisor::srt_listener_config(&config)
            .expect("floor configuration is valid");
        assert_eq!(listener.latency_ms(), 20);

        config.srt_latency_floor_ms = 40;
        let raised = super::supervisor::srt_listener_config(&config)
            .expect("raised floor configuration is valid");
        assert_eq!(raised.latency_ms(), 40);

        config.srt_latency_floor_ms = 0;
        assert!(super::supervisor::srt_listener_config(&config).is_err());
        config.srt_latency_floor_ms = 8001;
        assert!(super::supervisor::srt_listener_config(&config).is_err());
    }
