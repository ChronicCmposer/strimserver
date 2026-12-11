    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use strimserver_v2::ffi::av::demuxer::StreamInfo;
    use strimserver_v2::ffi::av::log_bridge;
    use strimserver_v2::ffi::av::{AV_LOG_DEBUG, AV_LOG_INFO, AVRational};

    /// Serialize the tests that mutate process-global state (the env file
    /// selector and libav's log level).
    static GLOBAL_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn d113_env_file_log_level_reaches_libav_and_rust_filter() {
        let dir = std::env::temp_dir().join(format!("strimserver-f2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("strimserver.env");
        let load = |contents: &str| {
            std::fs::write(&path, contents).expect("write env file");
            let entries = config::load_env_file(&path)
                .expect("env file parses")
                .expect("env file exists");
            let environment: std::collections::HashMap<String, String> =
                entries.into_iter().collect();
            Config::from_map(&environment).expect("config parses")
        };

        // Production ordering: parse the bind-mounted env file into Config,
        // then apply that Config value to the log bridge and libav.
        let debug_config = load("FFMPEG_LOG_LEVEL=\"debug\"\n");
        assert_eq!(
            apply_config_logging(&debug_config),
            logging::FfmpegLogLevel::Debug
        );
        assert_eq!(log_bridge::current_level(), AV_LOG_DEBUG);
        assert_eq!(log::max_level(), log::LevelFilter::Debug);

        // The shipped default is still info, not debug/trace.
        let default_config = load("FFMPEG_LOG_LEVEL=\"info\"\n");
        assert_eq!(
            apply_config_logging(&default_config),
            logging::FfmpegLogLevel::Info
        );
        assert_eq!(log_bridge::current_level(), AV_LOG_INFO);
        assert_eq!(log::max_level(), log::LevelFilter::Info);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn ef1_process_umask_is_pinned_to_0027() {
        use nix::sys::stat::{umask, Mode};

        // Read the current mask by replacing it with 0, then apply the pinned
        // value and read that back.  Restore the original before returning so
        // other tests in this binary see the process's starting umask.
        let previous = umask(Mode::from_bits_truncate(0));
        set_process_umask(0o027);
        let observed = umask(previous);
        assert_eq!(observed.bits() & 0o777, 0o027);
    }

    #[test]
    fn terminal_supervisor_failure_projects_failed_health_not_degraded() {
        // Change 5: exhaustion must surface as Failed on /healthz and
        // /status.health, not the generic Degraded used for backoff.
        let health = RwLock::new(HealthSnapshot::starting());
        publish_failed_health(&health, "supervisor exhausted");
        let snapshot = health
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert_eq!(
            snapshot.status,
            strimserver_v2::health::HealthStatus::Failed
        );
        assert_eq!(snapshot.supervisor, SupervisorHealth::Failed);
    }

    #[test]
    fn ef5_bounded_shutdown_reports_timeout_instead_of_blocking() {
        let (release_tx, release_rx) = crossbeam_channel::bounded::<()>(1);
        let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
        let worker = std::thread::spawn(move || {
            let _ = release_rx.recv();
            let _ = done_tx.send(());
        });

        let started = Instant::now();
        let outcome = runtime::await_completion(&done_rx, Duration::from_millis(50));
        assert_eq!(outcome, runtime::Completion::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert!(started.elapsed() < Duration::from_secs(2));

        let _ = release_tx.send(());
        worker.join().expect("worker exits after release");
    }

    #[test]
    fn ef5_bounded_shutdown_observes_completion() {
        let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
        done_tx.send(()).expect("completion receiver is live");
        let started = Instant::now();
        let outcome = runtime::await_completion(&done_rx, Duration::from_secs(1));
        assert_eq!(outcome, runtime::Completion::Joined);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn ef5_control_join_is_bounded_by_the_shutdown_deadline() {
        // D18: the outer control-thread join goes through `BoundedJoin`, which
        // must return at the deadline instead of blocking forever.
        let handle = std::thread::spawn(|| std::thread::sleep(Duration::from_secs(30)));
        let started = Instant::now();
        assert_eq!(
            BoundedJoin::with_budget(Duration::from_millis(50)).join_thread(handle),
            DrainOutcome::Timeout
        );
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert!(started.elapsed() < Duration::from_secs(2));

        let (tx, rx) = crossbeam_channel::bounded::<()>(1);
        let handle = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        tx.send(()).expect("control completion receiver is live");
        assert_eq!(
            BoundedJoin::with_budget(Duration::from_secs(1)).join_thread(handle),
            DrainOutcome::Joined
        );
    }

    fn stream_info(codec_id: i32, width: i32, height: i32, format: i32) -> StreamInfo {
        StreamInfo {
            index: 0,
            codec_type: 0,
            codec_id,
            width,
            height,
            format,
            time_base: AVRational { num: 1, den: 90_000 },
            sample_rate: 0,
            channels: 0,
            color_space: strimserver_v2::ffi::av::AVCOL_SPC_UNSPECIFIED,
            color_range: strimserver_v2::ffi::av::AVCOL_RANGE_UNSPECIFIED,
        }
    }

    #[test]
    fn d74_live_source_accepts_only_hevc_video() {
        use strimserver_v2::ffi::av::{AV_CODEC_ID_HEVC, AV_PIX_FMT_YUV420P};

        let hevc = stream_info(AV_CODEC_ID_HEVC, 3840, 2160, AV_PIX_FMT_YUV420P);
        assert!(runtime::validate_live_video(Some(hevc)).is_ok());

        // Geometry and pixel format are reconfigured, not rejected (Q6a/Q7a).
        let portrait = StreamInfo { width: 1080, height: 1920, ..hevc };
        assert!(
            runtime::validate_live_video(Some(portrait)).is_ok(),
            "a differently shaped HEVC publisher must be accepted"
        );

        let not_hevc = StreamInfo { codec_id: 27, ..hevc };
        let error = runtime::validate_live_video(Some(not_hevc))
            .expect_err("a non-HEVC publisher must be rejected");
        assert!(error.contains("not HEVC"), "{error}");

        let error = runtime::validate_live_video(None)
            .expect_err("a source without video must be rejected");
        assert!(error.contains("no video stream"), "{error}");
    }

    #[test]
    fn d74_fixed_canvas_is_16_by_9_with_an_even_width() {
        assert_eq!(runtime::canvas_size(936), (1664, 936));
        assert_eq!(runtime::canvas_size(1080), (1920, 1080));
        let (width, height) = runtime::canvas_size(100);
        assert_eq!(height, 100);
        assert_eq!(width, 178);
        assert_eq!(width % 2, 0, "the encoder canvas width must stay even");
    }

    #[test]
    fn d73_d80_decoded_formats_map_to_nvdec_sw_formats() {
        use strimserver_v2::ffi::av::{
            AV_PIX_FMT_NV12, AV_PIX_FMT_P010LE, AV_PIX_FMT_P210LE, AV_PIX_FMT_YUV420P,
            AV_PIX_FMT_YUV420P10LE, AV_PIX_FMT_YUV422P10LE,
        };
        assert_eq!(
            runtime::hardware_sw_format(AV_PIX_FMT_YUV420P),
            Some(AV_PIX_FMT_NV12)
        );
        assert_eq!(
            runtime::hardware_sw_format(AV_PIX_FMT_YUV420P10LE),
            Some(AV_PIX_FMT_P010LE),
            "10-bit HEVC must use a P010 buffer-source frames context"
        );
        assert_eq!(
            runtime::hardware_sw_format(AV_PIX_FMT_YUV422P10LE),
            Some(AV_PIX_FMT_P210LE)
        );
        // D80: already-hardware forms must pass through unchanged.
        assert_eq!(
            runtime::hardware_sw_format(AV_PIX_FMT_NV12),
            Some(AV_PIX_FMT_NV12)
        );
        assert_eq!(
            runtime::hardware_sw_format(AV_PIX_FMT_P010LE),
            Some(AV_PIX_FMT_P010LE)
        );
        assert_eq!(
            runtime::hardware_sw_format(AV_PIX_FMT_P210LE),
            Some(AV_PIX_FMT_P210LE)
        );
        assert_eq!(runtime::hardware_sw_format(123_456), None);
    }

    #[test]
    fn d79_production_nvenc_options_reach_the_context() {
        use strimserver_v2::media::encode_video::VideoEncoderConfig;

        let mut encoder = strimserver_v2::media::av::Encoder::new("h264_nvenc")
            .expect("h264_nvenc is linked");
        runtime::apply_nvenc_options(&mut encoder, &VideoEncoderConfig::default())
            .expect("the v1 NVENC options are accepted");
        assert_eq!(encoder.option_int("spatial-aq").unwrap(), 1);
        assert_eq!(encoder.option_int("aq-strength").unwrap(), 8);
        assert_eq!(encoder.option_int("temporal-aq").unwrap(), 1);
        assert_eq!(encoder.option_int("forced-idr").unwrap(), 1);
        assert!(
            encoder.option_int("multipass").unwrap() >= 0,
            "multipass qres must reach the encoder"
        );
    }

    #[test]
    fn d66_production_video_codec_flags_enable_global_header() {
        use strimserver_v2::media::av::Encoder;
        use strimserver_v2::media::encode_video::VideoEncoderConfig;

        let mut encoder = Encoder::new("h264_nvenc").expect("h264_nvenc is linked");
        runtime::apply_video_codec_flags(&mut encoder, &VideoEncoderConfig::default())
            .expect("flags are settable");
        assert!(encoder.has_global_header(), "FLV needs avcC extradata");
    }

    #[test]
    fn d70_forced_idr_marks_exactly_the_next_frame() {
        use strimserver_v2::media::av::Frame;

        let mut frame = Frame::new().expect("frame alloc");
        let mut force_idr = true;
        runtime::apply_forced_idr(&mut frame, &mut force_idr);
        assert!(frame.is_key(), "the next frame after reconnect must be a key frame");
        assert!(!force_idr, "the request is consumed exactly once");

        let mut next = Frame::new().expect("frame alloc");
        runtime::apply_forced_idr(&mut next, &mut force_idr);
        assert!(!next.is_key(), "only the first frame is forced");
    }

    #[test]
    fn d44_software_build_selects_a_matching_codec_path() {
        if cfg!(feature = "software") {
            assert!(runtime::software_build());
            assert_eq!(
                runtime::selected_decoder(),
                strimserver_v2::media::decode::SOFTWARE_DECODER_NAME
            );
            assert_eq!(runtime::selected_video_encoder(), "mpeg4");
        } else {
            assert!(!runtime::software_build());
            assert_eq!(runtime::selected_decoder(), "hevc_cuvid");
            assert_eq!(runtime::selected_video_encoder(), "h264_nvenc");
        }
    }

    /// D117: the daemon loads the env file before applying the log level, so
    /// an operator override is what reaches libav. Replacing the loaded config
    /// with a default before applying must fail this test (MF2c).
    #[test]
    fn d117_run_daemon_loads_the_env_file_before_applying_logging() {
        let _guard = GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = std::env::temp_dir().join(format!("strimserver-d117-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let env_file = dir.join("strimserver.env");
        std::fs::write(
            &env_file,
            concat!(
                "TWITCH_INGEST_SERVER=\"127.0.0.1:1935\"\n",
                "TWITCH_STREAM_KEY=\"d117-key\"\n",
                "SRT_PUBLISH_PASSPHRASE=\"d117-passphrase\"\n",
                "BANDWIDTH_TEST=\"false\"\n",
                "FFMPEG_LOG_LEVEL=\"debug\"\n",
            ),
        )
        .expect("write env file");

        let previous = std::env::var_os("STRIMSERVER_ENV_FILE");
        // SAFETY: GLOBAL_TEST_LOCK serializes the mutation and it is restored.
        unsafe { std::env::set_var("STRIMSERVER_ENV_FILE", &env_file) };
        let loaded = load_config_and_apply_logging();
        match previous {
            Some(value) => unsafe { std::env::set_var("STRIMSERVER_ENV_FILE", value) },
            None => unsafe { std::env::remove_var("STRIMSERVER_ENV_FILE") },
        }

        let config = loaded.expect("the d117 env file loads");
        assert_eq!(config.ffmpeg_log_level, "debug");
        assert_eq!(log_bridge::current_level(), AV_LOG_DEBUG);

        logging::init_from_config("info");
        std::fs::remove_dir_all(&dir).ok();
    }

    fn http_exchange(addr: SocketAddr, raw: &[u8]) -> (String, String) {
        let mut stream = TcpStream::connect(addr).expect("connect to control server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("write timeout");
        stream.write_all(raw).expect("write request");
        let mut buffer = Vec::new();
        stream.read_to_end(&mut buffer).expect("read response");
        let text = String::from_utf8_lossy(&buffer).into_owned();
        let split = text.find("\r\n\r\n").expect("response header terminator");
        (text[..split + 4].to_owned(), text[split + 4..].to_owned())
    }

    fn http_get(addr: SocketAddr, path: &str) -> (String, String) {
        let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
        http_exchange(addr, request.as_bytes())
    }

    fn http_post(addr: SocketAddr, path: &str, body: &str) -> (String, String) {
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        http_exchange(addr, request.as_bytes())
    }

    /// Poll an HTTP endpoint until the body contains `needle`, bounded to 2 s.
    fn wait_for_http(addr: SocketAddr, path: &str, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let (headers, body) = http_get(addr, path);
            assert!(
                headers.starts_with("HTTP/1.1 200"),
                "{path} returned: {headers}"
            );
            if body.contains(needle) {
                return body;
            }
            assert!(
                Instant::now() < deadline,
                "{path} never contained {needle:?}; last body was {body}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// D118: exercise the production control-thread + server wiring. `/healthz`
    /// starts 503, a ready publish makes it `200 ok\n`, `/status.health` and
    /// `/metrics` follow, and the egress gauges track the real channels.
    #[test]
    fn d118_production_wiring_publishes_ready_health_and_egress_metrics() {
        use strimserver_v2::control::server::ControlServer;
        use strimserver_v2::supervisor::task::{ActualState, SupervisorState};

        let health = Arc::new(RwLock::new(HealthSnapshot::starting()));
        let metrics = Arc::new(metrics::Metrics::new(VERSION, "d118"));
        let state = seeded_state(Duration::from_secs(3_600));
        let bus = Arc::new(StatusBus::new(state.snapshot()));
        let (command_tx, command_rx) = bounded(8);
        let (desired_tx, desired_rx) = bounded(8);
        let (event_tx, event_rx) = bounded(8);
        let (_path_tx, path_rx) = bounded(8);
        let (done_tx, done_rx) = bounded(1);

        let control_thread = {
            let bus = bus.clone();
            let health = health.clone();
            let metrics = metrics.clone();
            thread::Builder::new()
                .name("d118-control".to_owned())
                .spawn(move || {
                    run_control_thread(
                        state,
                        command_rx,
                        desired_tx,
                        event_rx,
                        path_rx,
                        bus,
                        health,
                        metrics,
                        MediaTimerClock::new(),
                        Duration::from_millis(100),
                        done_tx,
                    );
                })
                .expect("spawn control thread")
        };

        let context = Arc::new(ControlContext {
            control: ControlHandle::new(command_tx, bus.clone()),
            auth: Arc::new(auth::Auth::from_token(None).expect("auth disabled")),
            metrics: metrics.clone(),
            health: health.clone(),
            telemetry: Arc::new(
                strimserver_v2::control::telemetry::TelemetryBus::new(16, 8),
            ),
            version: VERSION.to_owned(),
            commit: "d118".to_owned(),
        });
        let mut server = ControlServer::start(
            "127.0.0.1:0".parse().expect("loopback address"),
            context,
        )
        .expect("start control server");
        let addr = server.local_addr();

        // C1 before the readiness producer runs.
        let (headers, body) = http_get(addr, "/healthz");
        assert!(headers.starts_with("HTTP/1.1 503"), "headers: {headers}");
        assert!(
            body.contains("\"status\":\"starting\""),
            "body: {body}"
        );

        // The production ready producer flips both `/healthz` and `/status`.
        publish_ready_health(&health);
        let (headers, body) = http_get(addr, "/healthz");
        assert!(headers.starts_with("HTTP/1.1 200"), "headers: {headers}");
        assert_eq!(body, "ok\n");

        let expected_gpu = if cfg!(feature = "software") {
            "software"
        } else {
            "ok"
        };
        let status = wait_for_http(
            addr,
            "/status",
            "\"health\":{\"status\":\"ok\",\"supervisor\":\"healthy\"",
        );
        assert!(
            status.contains(&format!("\"gpu\":\"{expected_gpu}\"")),
            "status: {status}"
        );

        let metrics_body = wait_for_http(
            addr,
            "/metrics",
            "strimserver_health_status{status=\"ok\"} 1",
        );
        assert!(
            metrics_body.contains("strimserver_supervisor_state{state=\"healthy\"} 1"),
            "metrics: {metrics_body}"
        );

        // Desired egress through the real control channel.
        let (headers, _) = http_post(
            addr,
            "/control",
            r#"{"component":"egress","action":"start","durationSec":30}"#,
        );
        assert!(headers.starts_with("HTTP/1.1 204"), "headers: {headers}");
        // The first reconcile tick may already have forwarded the initial
        // stopped intent; wait for the start that the command must produce.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match desired_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(DesiredCommand::StartEgress) => break,
                Ok(DesiredCommand::StopEgress) | Ok(DesiredCommand::Shutdown) => {}
                Err(_) if Instant::now() >= deadline => {
                    panic!("control thread did not forward StartEgress")
                }
                Err(_) => {}
            }
        }
        let metrics_body =
            wait_for_http(addr, "/metrics", "strimserver_egress_desired 1");
        assert!(
            metrics_body.contains("strimserver_egress_actual 0"),
            "desired must lead actual: {metrics_body}"
        );

        // Actual egress through the real supervisor event channel.
        event_tx
            .send(SupervisorEvent::Actual(ActualState {
                egress: ActualEgress::Running,
                desired: true,
                supervisor: SupervisorState::Healthy,
                cause: None,
            }))
            .expect("send actual state");
        let metrics_body = wait_for_http(addr, "/metrics", "strimserver_egress_actual 1");
        assert!(
            metrics_body.contains("strimserver_egress_desired 1"),
            "metrics: {metrics_body}"
        );
        let status = wait_for_http(addr, "/status", "\"actual\":\"running\"");
        assert!(
            status.contains("\"desired\":\"running\""),
            "status: {status}"
        );

        // Stop the control thread by dropping its command sender with the
        // server, then join within a bounded deadline.
        server.shutdown();
        drop(server);
        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "control thread did not stop"
        );
        control_thread.join().expect("control thread joins");
    }
