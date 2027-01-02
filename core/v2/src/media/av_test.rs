    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn packet_payload_exposes_the_allocated_bytes_and_empty_packets_are_empty() {
        let empty = Packet::new().expect("empty packet allocates");
        assert!(empty.payload().is_empty());
        let packet = Packet::new_with_payload(16, 0, 0, false).expect("payload packet allocates");
        assert_eq!(packet.payload().len(), 16);
    }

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
