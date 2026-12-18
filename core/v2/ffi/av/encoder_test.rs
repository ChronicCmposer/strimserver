    use super::*;
    use crate::ffi::av::{av_frame_get_buffer, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P};

    #[test]
    fn d90_encoder_records_input_pts_and_generates_decode_order_dts() {
        let mut encoder = Encoder::new("mpeg4").expect("mpeg4 is linked");
        encoder
            .set_pixel_format(AV_PIX_FMT_YUV420P)
            .expect("mpeg4 accepts yuv420p");
        encoder.set_dimensions(64, 64).expect("dimensions");
        encoder
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("time base");
        encoder
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        encoder
            .set_bit_rate(500_000, None, None, None)
            .expect("bit rate");
        encoder.set_gop(12, 0).expect("gop");
        encoder.open().expect("mpeg4 opens");
        encoder
            .enable_video_dts(2)
            .expect("reorder depth 2 is valid");

        let mut generated = Vec::new();
        for pts in 0..5 {
            let mut frame = Frame::new().expect("frame alloc");
            let rc = unsafe {
                let raw = frame.as_mut_ptr();
                (*raw).format = AV_PIX_FMT_YUV420P;
                (*raw).width = 64;
                (*raw).height = 64;
                (*raw).pts = pts;
                (*raw).pict_type = AV_PICTURE_TYPE_I;
                av_frame_get_buffer(raw, 0)
            };
            assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
            encoder.send_frame(Some(&frame)).expect("frame accepted");
            while let Some(packet) = encoder.receive_packet().expect("receive packet") {
                let dts = encoder
                    .fill_video_dts(packet.pts())
                    .expect("DTS generation is enabled");
                generated.push(dts);
            }
        }
        assert_eq!(
            generated,
            vec![-2, -1, 0, 1, 2],
            "the encoder must record input PTS and fill the exact decode DTS"
        );

        encoder.send_frame(None).expect("flush frame accepted");
        while encoder.receive_packet().expect("receive packet").is_some() {}
        encoder.flush();
        assert_eq!(encoder.fill_video_dts(10), Some(3));
        assert_eq!(encoder.fill_video_dts(11), Some(4));
    }

    #[test]
    fn encoder_flush_does_not_reset_the_session_global_video_dts_generator() {
        let mut encoder = Encoder::new("mpeg4").expect("mpeg4 is linked");
        encoder
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("time base");
        encoder
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        encoder
            .enable_video_dts(2)
            .expect("reorder depth 2 is valid");

        assert_eq!(encoder.fill_video_dts(0), Some(-2));
        assert_eq!(encoder.fill_video_dts(1), Some(-1));
        assert_eq!(encoder.fill_video_dts(2), Some(0));

        encoder.flush();

        assert_eq!(encoder.fill_video_dts(10), Some(1));
        assert_eq!(encoder.fill_video_dts(11), Some(2));
        assert!(
            !encoder.video_dts_warned(),
            "a continuing session-global timeline must not warn"
        );
    }

    #[test]
    fn d78_mpeg4_emits_a_real_encoded_keyframe_for_a_forced_i_frame() {
        const AV_PKT_FLAG_KEY: i32 = 0x0001;

        let mut encoder = Encoder::new("mpeg4").expect("mpeg4 is linked");
        encoder
            .set_pixel_format(AV_PIX_FMT_YUV420P)
            .expect("mpeg4 accepts yuv420p");
        encoder.set_dimensions(64, 64).expect("dimensions");
        encoder
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("time base");
        encoder
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        encoder
            .set_bit_rate(500_000, None, None, None)
            .expect("bit rate");
        encoder.set_gop(12, 0).expect("gop");
        encoder.open().expect("mpeg4 opens");

        let mut frame = Frame::new().expect("frame alloc");
        let rc = unsafe {
            let raw = frame.as_mut_ptr();
            (*raw).format = AV_PIX_FMT_YUV420P;
            (*raw).width = 64;
            (*raw).height = 64;
            (*raw).pts = 0;
            (*raw).pict_type = AV_PICTURE_TYPE_I;
            av_frame_get_buffer(raw, 0)
        };
        assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
        frame.set_picture_type(AV_PICTURE_TYPE_I);
        frame.set_key(true);

        encoder
            .send_frame(Some(&frame))
            .expect("mpeg4 accepts the I frame");
        encoder.send_frame(None).expect("flush frame");

        let mut encoded = None;
        for _ in 0..8 {
            if let Some(packet) = encoder.receive_packet().expect("receive packet") {
                encoded = Some(packet);
                break;
            }
        }
        let packet = encoded.expect("mpeg4 emits a packet for the I frame");
        assert!(packet.size() > 0, "the encoded packet must carry data");
        let flags = unsafe { (*packet.as_ptr()).flags };
        assert_ne!(
            flags & AV_PKT_FLAG_KEY,
            0,
            "the encoded packet must be flagged as a key frame"
        );
    }
