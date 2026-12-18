    use super::*;
    use crate::ffi::av::{AV_CODEC_ID_AAC, AV_CODEC_ID_AC3, AV_CODEC_ID_HEVC, AV_CODEC_ID_MP2};

    const VIDEO: StreamDescriptor = StreamDescriptor {
        index: 0,
        pid: None,
        codec_type: AVMEDIA_TYPE_VIDEO,
        codec_id: AV_CODEC_ID_HEVC,
    };

    fn audio(codec_id: c_int) -> StreamDescriptor {
        StreamDescriptor {
            index: 1,
            pid: None,
            codec_type: AVMEDIA_TYPE_AUDIO,
            codec_id,
        }
    }

    #[test]
    fn select_streams_accepts_aac_and_rejects_non_aac_with_reason_codec() {
        let selected = select_streams(&[VIDEO, audio(AV_CODEC_ID_AAC)])
            .expect("ADTS/raw AAC must be accepted");
        assert_eq!(selected.audio_index, Some(1));

        for codec in [AV_CODEC_ID_AC3, AV_CODEC_ID_MP2, 0x11] {
            let error = select_streams(&[VIDEO, audio(codec)])
                .expect_err("non-AAC audio must be rejected");
            assert_eq!(
                error,
                DemuxError::UnsupportedAudioCodec { codec_id: codec }
            );
            assert_eq!(error.metric_reason(), Some("codec"));
        }
    }

    #[test]
    fn select_streams_rejects_non_hevc_video() {
        let not_hevc = StreamDescriptor {
            codec_id: AV_CODEC_ID_AAC,
            ..VIDEO
        };
        assert_eq!(
            select_streams(&[not_hevc]),
            Err(DemuxError::UnsupportedVideoCodec {
                codec_id: AV_CODEC_ID_AAC
            })
        );
    }
