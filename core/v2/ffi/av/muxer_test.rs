    use super::*;
    use std::time::Instant;

    #[test]
    fn d81_a_rejected_flv_option_fails_before_opening_avio() {
        let deadline = Arc::new(WriteDeadline::new());
        let result = RtmpMuxer::open_with_format(
            "rtmp://127.0.0.1:1/live/d81",
            "adts",
            deadline,
            FlvOptions::default(),
            super::connect_stall(),
        );
        let error = match result {
            Ok(_) => panic!("a rejected option must not return a muxer"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("av_opt_set"),
            "the error must come from option rejection, got: {error}"
        );
    }

    #[test]
    fn d7_header_and_trailer_arm_the_configured_stall() {
        use crate::ffi::av::{AVRational, AV_SAMPLE_FMT_S16};
        use std::io::Read;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut sink = [0u8; 4096];
            while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
        });

        let mut audio = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
        audio
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, 0)
            .expect("audio format");
        audio
            .set_time_base(AVRational { num: 1, den: 48_000 })
            .expect("time base");
        audio
            .set_bit_rate(160_000, None, None, None)
            .expect("bit rate");
        audio.set_global_header().expect("global header");
        audio.open().expect("libfdk_aac opens");

        let configured = Duration::from_millis(1_234);
        let deadline = Arc::new(WriteDeadline::new());
        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv_and_stall(
            &url,
            deadline.clone(),
            FlvOptions::default(),
            configured,
        )
        .expect("FLV output over TCP opens");
        assert_eq!(
            deadline.last_arm(),
            Some(configured),
            "connect must use the configured stall"
        );
        mux.add_audio_stream(&audio).expect("audio stream");

        deadline.arm(Duration::from_millis(7));
        deadline.disarm();
        mux.write_header().expect("FLV header writes over TCP");
        assert_eq!(
            deadline.last_arm(),
            Some(configured),
            "the FLV header must use the configured stall"
        );

        deadline.arm(Duration::from_millis(7));
        deadline.disarm();
        mux.write_trailer().expect("trailer is best effort");
        assert_eq!(
            deadline.last_arm(),
            Some(configured),
            "the FLV trailer must use the configured stall"
        );

        drop(mux);
        peer.join().expect("peer thread exits");
    }

    #[test]
    fn opening_an_unreachable_rtmp_url_is_bounded() {
        let deadline = Arc::new(WriteDeadline::new());
        let started = Instant::now();
        let result = RtmpMuxer::open("rtmp://127.0.0.1:1/live/strimserver-w6", deadline);
        assert!(result.is_err(), "an unreachable RTMP endpoint must fail");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "RTMP connect must be bounded by the interrupt deadline"
        );
    }
    #[test]
    fn empty_extradata_video_write_uses_the_extract_extradata_bsf() {
        use crate::ffi::av::{
            av_frame_get_buffer, AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P,
        };
        use crate::media::av::Frame;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let peer = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().expect("accept peer");
            std::thread::sleep(Duration::from_millis(500));
        });

        let mut encoder = Encoder::new("mpeg4").expect("mpeg4 is linked");
        encoder.set_pixel_format(AV_PIX_FMT_YUV420P).expect("yuv420p");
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
        encoder.send_frame(Some(&frame)).expect("mpeg4 accepts the I frame");
        encoder.send_frame(None).expect("flush frame");

        let mut packet = None;
        for _ in 0..8 {
            if let Some(encoded) = encoder.receive_packet().expect("receive packet") {
                packet = Some(encoded);
                break;
            }
        }
        let packet = packet.expect("mpeg4 emits a packet for the I frame");

        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        let metrics = Arc::new(Metrics::new("test", "test"));
        mux.set_metrics(metrics.clone());
        mux.add_video_stream(&encoder).expect("video stream");
        unsafe {
            let stream = *(*mux.ctx.as_ptr()).streams;
            let par = (*stream).codecpar;
            assert_eq!(
                (*par).extradata_size, 0,
                "the test must exercise the empty-extradata path"
            );
        }
        unsafe { (*mux.ctx.as_ptr()).strict_std_compliance = -1 };
        mux.write_header().expect("FLV header writes over TCP");

        let mut encoded = EncodedPacket::new(packet, StreamKind::Video, 0, 0, 1);
        mux.write_packet(&mut encoded)
            .expect("empty-extradata video write must resolve extract_extradata");
        let rendered = metrics.render();
        let bytes_line = rendered
            .lines()
            .find(|line| line.starts_with("strimserver_rtmp_bytes_out_total "))
            .expect("rtmp bytes series");
        assert!(
            !bytes_line.ends_with(" 0"),
            "a successful RtmpMuxer write must add bytes out: {bytes_line}"
        );

        drop(mux);
        peer.join().expect("peer thread exits");
    }

    #[test]
    fn d89_video_and_audio_rescale_into_the_flv_millisecond_time_base() {
        use crate::ffi::av::{
            av_frame_get_buffer, AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P,
            AV_SAMPLE_FMT_S16,
        };
        use crate::media::av::Frame;
        use std::io::Read;
        use std::sync::Mutex;

        let mut video = Encoder::new("mpeg4").expect("mpeg4 is linked");
        video.set_pixel_format(AV_PIX_FMT_YUV420P).expect("yuv420p");
        video.set_dimensions(64, 64).expect("dimensions");
        video
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("video time base");
        video
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        video
            .set_bit_rate(500_000, None, None, None)
            .expect("video bit rate");
        video.set_gop(12, 0).expect("gop");
        video.open().expect("mpeg4 opens");

        let mut audio = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
        audio
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, 0)
            .expect("audio format");
        audio
            .set_time_base(AVRational { num: 1, den: 48_000 })
            .expect("audio time base");
        audio
            .set_bit_rate(160_000, None, None, None)
            .expect("audio bit rate");
        audio
            .set_global_header()
            .expect("audio global header");
        audio.open().expect("libfdk_aac opens");

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut buffer = [0u8; 4096];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => sink
                        .lock()
                        .expect("capture lock")
                        .extend_from_slice(&buffer[..n]),
                }
            }
        });

        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        mux.add_video_stream(&video).expect("video stream");
        mux.add_audio_stream(&audio).expect("audio stream");
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        unsafe {
            (*mux.ctx.as_ptr()).strict_std_compliance = -1;
            (*mux.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
        mux.write_header().expect("FLV header writes over TCP");

        let write_encoded = |mux: &mut RtmpMuxer, packet: crate::media::av::Packet, kind| {
            let dts = packet.dts();
            let pts = packet.pts();
            let duration = packet.duration();
            let mut encoded = EncodedPacket::new(packet, kind, dts, pts, duration);
            mux.write_packet(&mut encoded)
                .expect("both streams must be accepted after rescaling");
        };

        for index in 1..=120 {
            let mut frame = Frame::new().expect("frame alloc");
            let rc = unsafe {
                let raw = frame.as_mut_ptr();
                (*raw).format = AV_PIX_FMT_YUV420P;
                (*raw).width = 64;
                (*raw).height = 64;
                (*raw).pts = index;
                (*raw).pict_type = AV_PICTURE_TYPE_I;
                av_frame_get_buffer(raw, 0)
            };
            assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
            video.send_frame(Some(&frame)).expect("video frame accepted");
            drain_encoder(&mut video, &mut mux, StreamKind::Video, &write_encoded);
        }
        video.send_frame(None).expect("video flush accepted");
        drain_encoder(&mut video, &mut mux, StreamKind::Video, &write_encoded);

        for index in 0..94 {
            let frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, index * 1_024)
                .expect("audio frame allocates");
            audio.send_frame(Some(&frame)).expect("audio frame accepted");
            drain_encoder(&mut audio, &mut mux, StreamKind::Audio, &write_encoded);
        }
        audio.send_frame(None).expect("audio flush accepted");
        drain_encoder(&mut audio, &mut mux, StreamKind::Audio, &write_encoded);

        mux.write_trailer().expect("FLV trailer writes");
        drop(mux);
        peer.join().expect("peer thread exits");

        let bytes = captured.lock().expect("capture lock");
        let tags = flv_tag_timestamps(&bytes);
        let video_timestamps: Vec<u32> = tags
            .iter()
            .filter(|(kind, _)| *kind == 9)
            .map(|(_, timestamp)| *timestamp)
            .collect();
        let audio_timestamps: Vec<u32> = tags
            .iter()
            .filter(|(kind, _)| *kind == 8)
            .map(|(_, timestamp)| *timestamp)
            .collect();
        assert!(
            !video_timestamps.is_empty() && !audio_timestamps.is_empty(),
            "the receiver must see both FLV streams (captured {} bytes)",
            bytes.len()
        );
        let max_video = *video_timestamps.iter().max().expect("video tags");
        let max_audio = *audio_timestamps.iter().max().expect("audio tags");
        assert!(
            (1_800..=2_200).contains(&max_video),
            "video FLV timestamps must be milliseconds on the ~2 s timeline, got {max_video}"
        );
        assert!(
            (1_800..=2_200).contains(&max_audio),
            "audio FLV timestamps must be milliseconds on the ~2 s timeline, got {max_audio}"
        );
        assert!(
            video_timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
            "video FLV timestamps must not regress"
        );
        assert!(
            audio_timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
            "audio FLV timestamps must not regress"
        );
        assert_rescaled_spacing(&video_timestamps[1..], "video", 10, 25);
        assert_rescaled_spacing(&audio_timestamps, "audio", 15, 30);
    }

    #[test]
    fn d90_first_video_packet_uses_generated_dts_not_the_encoder_lead() {
        use crate::ffi::av::{
            av_frame_get_buffer, AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P,
        };
        use crate::media::av::Frame;
        use std::io::Read;
        use std::sync::Mutex;

        let mut video = Encoder::new("mpeg4").expect("mpeg4 is linked");
        video.set_pixel_format(AV_PIX_FMT_YUV420P).expect("yuv420p");
        video.set_dimensions(64, 64).expect("dimensions");
        video
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("video time base");
        video
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        video
            .set_bit_rate(500_000, None, None, None)
            .expect("bit rate");
        video.set_gop(12, 0).expect("gop");
        video.open().expect("mpeg4 opens");

        let mut packets = Vec::new();
        for index in 0..6 {
            let mut frame = Frame::new().expect("frame alloc");
            let rc = unsafe {
                let raw = frame.as_mut_ptr();
                (*raw).format = AV_PIX_FMT_YUV420P;
                (*raw).width = 64;
                (*raw).height = 64;
                (*raw).pts = index;
                (*raw).pict_type = AV_PICTURE_TYPE_I;
                av_frame_get_buffer(raw, 0)
            };
            assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
            video.send_frame(Some(&frame)).expect("video frame accepted");
            while let Some(packet) = video.receive_packet().expect("receive packet") {
                packets.push(packet);
            }
        }
        video.send_frame(None).expect("video flush accepted");
        while let Some(packet) = video.receive_packet().expect("receive packet") {
            packets.push(packet);
        }
        assert!(
            packets.len() >= 6,
            "the test needs at least six encoded packets, got {}",
            packets.len()
        );

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut buffer = [0u8; 4096];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => sink
                        .lock()
                        .expect("capture lock")
                        .extend_from_slice(&buffer[..n]),
                }
            }
        });

        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        mux.add_video_stream(&video).expect("video stream");
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        unsafe {
            (*mux.ctx.as_ptr()).strict_std_compliance = -1;
            (*mux.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
        mux.write_header().expect("FLV header writes over TCP");

        let delay = crate::media::dts_gen::resolve_reorder_delay(2, 4);
        assert_eq!(delay, 4, "default b_frames must win over has_b_frames");
        let mut generator = crate::media::dts_gen::VideoDtsGen::new(delay, true)
            .expect("resolved delay is valid");
        for pts in 0..=5 {
            generator.record_pts(pts);
        }
        let presentation = [0i64, 5, 4, 3, 2, 1];
        let mut generated = Vec::new();
        for (index, packet) in packets.into_iter().take(6).enumerate() {
            let pts = presentation[index];
            let ahead_dts = pts + 32;
            let mut encoded =
                EncodedPacket::new(packet, StreamKind::Video, ahead_dts, pts, 1);
            assert_eq!(encoded.dts(), ahead_dts, "the encoder lead is injected");
            let dts = generator.fill_pkt(pts, 1);
            assert!(dts <= pts, "helper DTS {dts} must not exceed PTS {pts}");
            generated.push(dts);
            encoded.set_dts(dts);
            encoded.set_pts(pts);
            mux.write_packet(&mut encoded).unwrap_or_else(|error| {
                panic!("packet {index} (pts={pts}, dts={dts}) must be accepted: {error}")
            });
        }
        assert!(
            generated.windows(2).all(|pair| pair[0] < pair[1]),
            "resolved delay must keep decode-order DTS strictly increasing: {generated:?}"
        );

        mux.write_trailer().expect("FLV trailer writes");
        drop(mux);
        peer.join().expect("peer thread exits");

        let bytes = captured.lock().expect("capture lock");
        let video_timestamps: Vec<u32> = flv_tag_timestamps(&bytes)
            .into_iter()
            .filter(|(kind, _)| *kind == 9)
            .map(|(_, timestamp)| timestamp)
            .collect();
        assert!(
            video_timestamps.len() >= 6,
            "the receiver must see the video tags (captured {} bytes)",
            bytes.len()
        );
        assert_eq!(
            video_timestamps[0], 0,
            "the negative-start DTS must be absorbed to 0 ms, got {}",
            video_timestamps[0]
        );
        assert!(
            video_timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
            "the written video DTS timeline must not regress: {video_timestamps:?}"
        );
    }

    #[test]
    fn d90_reordered_decode_order_gets_the_helper_dts() {
        let mut generator = crate::media::dts_gen::VideoDtsGen::new(2, true)
            .expect("delay 2 is valid");
        for pts in 0..=4 {
            generator.record_pts(pts);
        }
        let presentation = [0i64, 3, 1, 2, 4];
        let generated: Vec<i64> = presentation
            .iter()
            .map(|&pts| generator.fill_pkt(pts, 1))
            .collect();
        assert_eq!(
            generated,
            vec![-2, -1, 0, 1, 2],
            "the helper must preserve the decode-order spacing"
        );
        assert_ne!(
            generated,
            vec![0, 1, 1, 2],
            "the old clamp flattened reordered DTS"
        );
        let composition: Vec<i64> = presentation
            .iter()
            .zip(generated.iter())
            .map(|(&pts, &dts)| pts - dts)
            .collect();
        assert_eq!(
            composition,
            vec![2, 4, 1, 1, 2],
            "PTS is untouched, so presentation spacing is preserved"
        );
    }

    #[test]
    fn d90_reordered_video_with_helper_dts_is_accepted_by_the_flv_mux() {
        use crate::ffi::av::{
            av_frame_get_buffer, AVRational, AV_PICTURE_TYPE_I, AV_PIX_FMT_YUV420P,
        };
        use crate::media::av::Frame;
        use std::io::Read;
        use std::sync::Mutex;

        let mut video = Encoder::new("mpeg4").expect("mpeg4 is linked");
        video.set_pixel_format(AV_PIX_FMT_YUV420P).expect("yuv420p");
        video.set_dimensions(64, 64).expect("dimensions");
        video
            .set_time_base(AVRational { num: 1, den: 60 })
            .expect("video time base");
        video
            .set_frame_rate(AVRational { num: 60, den: 1 })
            .expect("frame rate");
        video
            .set_bit_rate(500_000, None, None, None)
            .expect("bit rate");
        video.set_gop(12, 0).expect("gop");
        video.open().expect("mpeg4 opens");

        let mut packets = Vec::new();
        for index in 0..8 {
            let mut frame = Frame::new().expect("frame alloc");
            let rc = unsafe {
                let raw = frame.as_mut_ptr();
                (*raw).format = AV_PIX_FMT_YUV420P;
                (*raw).width = 64;
                (*raw).height = 64;
                (*raw).pts = index;
                (*raw).pict_type = AV_PICTURE_TYPE_I;
                av_frame_get_buffer(raw, 0)
            };
            assert_eq!(rc, 0, "av_frame_get_buffer must allocate the frame");
            video.send_frame(Some(&frame)).expect("video frame accepted");
            while let Some(packet) = video.receive_packet().expect("receive packet") {
                packets.push(packet);
            }
        }
        video.send_frame(None).expect("video flush accepted");
        while let Some(packet) = video.receive_packet().expect("receive packet") {
            packets.push(packet);
        }
        assert!(
            packets.len() >= 8,
            "the test needs at least eight encoded packets, got {}",
            packets.len()
        );

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept peer");
            let mut buffer = [0u8; 4096];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => sink
                        .lock()
                        .expect("capture lock")
                        .extend_from_slice(&buffer[..n]),
                }
            }
        });

        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        mux.add_video_stream(&video).expect("video stream");
        const AVFMT_FLAG_AUTO_BSF: i32 = 0x0020_0000;
        unsafe {
            (*mux.ctx.as_ptr()).strict_std_compliance = -1;
            (*mux.ctx.as_ptr()).flags &= !AVFMT_FLAG_AUTO_BSF;
        }
        mux.write_header().expect("FLV header writes over TCP");

        let mut generator = crate::media::dts_gen::VideoDtsGen::new(2, true)
            .expect("delay 2 is valid");
        for pts in 0..8 {
            generator.record_pts(pts);
        }
        let presentation = [0i64, 2, 1, 3, 2, 4, 3, 5];
        for (index, packet) in packets.into_iter().take(8).enumerate() {
            let pts = presentation[index];
            let dts = generator.fill_pkt(pts, 1);
            let mut encoded = EncodedPacket::new(packet, StreamKind::Video, dts, pts, 1);
            encoded.set_dts(dts);
            encoded.set_pts(pts);
            mux.write_packet(&mut encoded).unwrap_or_else(|error| {
                panic!("packet {index} (pts={pts}, dts={dts}) must be accepted: {error}")
            });
        }

        mux.write_trailer().expect("FLV trailer writes");
        drop(mux);
        peer.join().expect("peer thread exits");

        let bytes = captured.lock().expect("capture lock");
        let video_timestamps: Vec<u32> = flv_tag_timestamps(&bytes)
            .into_iter()
            .filter(|(kind, _)| *kind == 9)
            .map(|(_, timestamp)| timestamp)
            .collect();
        assert!(
            video_timestamps.len() >= 8,
            "the receiver must see all eight reordered video tags, got {}",
            video_timestamps.len()
        );
        assert!(
            video_timestamps.windows(2).all(|pair| pair[0] <= pair[1]),
            "reordered video DTS must still be non-decreasing: {video_timestamps:?}"
        );
    }

    fn assert_rescaled_spacing(timestamps: &[u32], label: &str, min: u32, max: u32) {
        let deltas: Vec<u32> = timestamps
            .windows(2)
            .map(|pair| pair[1].saturating_sub(pair[0]))
            .collect();
        assert!(
            deltas.iter().any(|delta| (min..=max).contains(delta)),
            "{label} timestamps must advance at the rescaled rate; deltas: {deltas:?}"
        );
        assert!(
            deltas.iter().all(|delta| *delta <= max + 10),
            "{label} timestamps advanced far faster than the encoder time base; deltas: {deltas:?}"
        );
    }

    fn drain_encoder(
        encoder: &mut Encoder,
        mux: &mut RtmpMuxer,
        kind: StreamKind,
        write: &impl Fn(&mut RtmpMuxer, crate::media::av::Packet, StreamKind),
    ) {
        while let Some(packet) = encoder.receive_packet().expect("receive packet") {
            write(mux, packet, kind);
        }
    }

    fn flv_tag_timestamps(bytes: &[u8]) -> Vec<(u8, u32)> {
        let mut tags = Vec::new();
        let mut end = bytes.len();
        while end >= 4 {
            let previous_size = u32::from_be_bytes([
                bytes[end - 4],
                bytes[end - 3],
                bytes[end - 2],
                bytes[end - 1],
            ]) as usize;
            if previous_size < 11 || previous_size > end - 4 {
                break;
            }
            let start = end - 4 - previous_size;
            let kind = bytes[start];
            if kind != 8 && kind != 9 && kind != 18 {
                break;
            }
            let size = ((bytes[start + 1] as usize) << 16)
                | ((bytes[start + 2] as usize) << 8)
                | bytes[start + 3] as usize;
            if size + 11 != previous_size {
                break;
            }
            let timestamp = ((bytes[start + 4] as u32) << 16)
                | ((bytes[start + 5] as u32) << 8)
                | bytes[start + 6] as u32
                | ((bytes[start + 7] as u32) << 24);
            tags.push((kind, timestamp));
            end = start;
            if end == 13 {
                break;
            }
        }
        tags.reverse();
        tags
    }

    #[test]
    fn rtmp_write_stall_metric_is_wired_at_the_muxer() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
        let port = listener.local_addr().expect("local addr").port();
        let peer = std::thread::spawn(move || {
            let _stream = listener.accept().expect("accept peer");
            std::thread::sleep(Duration::from_millis(200));
        });
        let url = format!("tcp://127.0.0.1:{port}");
        let mut mux = RtmpMuxer::open_with_flv(
            &url,
            Arc::new(WriteDeadline::new()),
            FlvOptions::default(),
        )
        .expect("FLV output over TCP opens");
        let metrics = Arc::new(Metrics::new("test", "test"));
        mux.set_metrics(metrics.clone());
        mux.record_write_stall();
        let rendered = metrics.render();
        assert!(
            rendered.contains("strimserver_rtmp_write_stalls_total 1"),
            "{rendered}"
        );
        drop(mux);
        peer.join().expect("peer thread exits");
    }
