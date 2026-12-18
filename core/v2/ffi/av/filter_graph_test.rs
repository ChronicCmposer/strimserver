mod hw_frames_contract_tests {
    use super::super::*;
    use crate::ffi::av::{
        av_buffer_unref, av_hwdevice_ctx_alloc, av_hwframe_ctx_alloc,
        strim_hwframes_ctx_set_params, AV_HWDEVICE_TYPE_CUDA, AV_PIX_FMT_CUDA,
        AV_PIX_FMT_P010LE,
    };

    #[test]
    fn hw_buffer_source_requires_and_accepts_a_frames_context() {
        unsafe {
            let mut device = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_CUDA);
            assert!(!device.is_null(), "av_hwdevice_ctx_alloc(CUDA)");
            let frames_raw = av_hwframe_ctx_alloc(device);
            assert!(!frames_raw.is_null(), "av_hwframe_ctx_alloc");
            assert_eq!(
                strim_hwframes_ctx_set_params(
                    frames_raw,
                    AV_PIX_FMT_CUDA,
                    AV_PIX_FMT_P010LE,
                    16,
                    16,
                ),
                0
            );
            let frames = HwFramesContext::from_owned(
                NonNull::new(frames_raw).expect("frames ref"),
            );

            let source_args = "video_size=16x16:pix_fmt=117:time_base=1/25";
            let params = VideoSourceParams {
                width: 16,
                height: 16,
                format: AV_PIX_FMT_CUDA,
                time_base: AVRational { num: 1, den: 25 },
                color_space: crate::ffi::av::AVCOL_SPC_UNSPECIFIED,
                color_range: crate::ffi::av::AVCOL_RANGE_UNSPECIFIED,
            };
            let without = FilterGraph::build(
                "buffer",
                "buffersink",
                "null",
                source_args,
                None,
                None,
                None,
            );
            assert!(
                without.is_err(),
                "a HW buffer source with NULL hw_frames_ctx must fail"
            );

            let graph = FilterGraph::build(
                "buffer",
                "buffersink",
                "null",
                source_args,
                None,
                Some(&frames),
                Some(params),
            )
            .expect("a HW buffer source with a frames context must configure");
            assert!(graph.is_configured());
            drop(graph);
            drop(frames);

            av_buffer_unref(&mut device);
            assert!(device.is_null());
        }
    }

}

mod aac_audio_chain_tests {
    use super::super::*;
    use crate::ffi::av::{
        av_channel_layout_default, av_frame_get_buffer, AV_CH_LAYOUT_STEREO, AV_SAMPLE_FMT_S16,
    };
    use crate::media::av::Encoder;
    use crate::media::filter::audio_filter_chain;

    #[test]
    fn production_audio_chain_reframes_variable_input_for_libfdk_aac() {
        const ABUFFER_ARGS: &str =
            "time_base=1/48000:sample_rate=48000:sample_fmt=s16:channel_layout=stereo";

        let mut graph = FilterGraph::audio(audio_filter_chain(), ABUFFER_ARGS)
            .expect("the production audio chain (with asetnsamples) must configure");

        let mut pts = 0_i64;
        for nb_samples in [600_i32, 800, 200] {
            let mut frame = audio_frame(nb_samples, pts);
            pts += i64::from(nb_samples);
            graph.push_frame(&mut frame).expect("abuffer accepts the frame");
        }
        graph.finish().expect("EOS is accepted");

        let mut filtered = Vec::new();
        while let Some(frame) = graph.pull_frame().expect("abuffersink pull") {
            filtered.push(frame);
            assert!(filtered.len() <= 16, "asetnsamples must not emit unboundedly");
        }
        assert!(
            filtered.len() >= 2,
            "1600 input samples must produce at least two 1024-sample frames, got {}",
            filtered.len()
        );
        for frame in &filtered {
            assert_eq!(
                frame.nb_samples(),
                1024,
                "asetnsamples=n=1024:p=1 must make every output frame 1024 samples"
            );
        }

        let mut encoder = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
        encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, AV_CH_LAYOUT_STEREO)
            .expect("libfdk_aac audio format");
        encoder.open().expect("libfdk_aac opens");
        let mut encoded = 0;
        for frame in &filtered {
            encoder
                .send_frame(Some(frame))
                .expect("libfdk_aac must accept every non-last 1024-sample frame");
            while encoder.receive_packet().expect("receive packet").is_some() {
                encoded += 1;
            }
        }
        encoder.send_frame(None).expect("flush libfdk_aac");
        while encoder.receive_packet().expect("receive packet").is_some() {
            encoded += 1;
        }
        assert!(encoded > 0, "libfdk_aac must emit at least one packet");
    }

    fn audio_frame(nb_samples: i32, pts: i64) -> Frame {
        let mut frame = Frame::new().expect("audio frame alloc");
        unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).format = AV_SAMPLE_FMT_S16;
            (*raw).sample_rate = 48_000;
            (*raw).nb_samples = nb_samples;
            (*raw).pts = pts;
            av_channel_layout_default(&mut (*raw).ch_layout, 2);
            assert_eq!(
                av_frame_get_buffer(raw, 0),
                0,
                "av_frame_get_buffer must allocate the audio frame"
            );
        }
        frame
    }

}
