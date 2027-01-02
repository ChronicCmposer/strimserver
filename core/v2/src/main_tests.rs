    use super::*;
    use std::io::{Read, Write};
    use std::net::SocketAddr;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use strimserver_openssl::TlsClientContext;
    use strimserver_v2::ffi::av::log_bridge;
    use strimserver_v2::ffi::av::{AV_LOG_DEBUG, AV_LOG_INFO};

    #[path = "../tests/test_tls.rs"]
    mod test_tls;

    use test_tls::{TestClient, TestPki};

    static GLOBAL_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct MiniFake {
        addr: SocketAddr,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        bodies: std::sync::Arc<Mutex<Vec<String>>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl MiniFake {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(&str, &str) -> (u16, &'static str, String) + Send + Sync + 'static,
        {
            use std::net::TcpListener;
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mini fake");
            let addr = listener.local_addr().expect("mini fake addr");
            listener
                .set_nonblocking(true)
                .expect("nonblocking mini fake");
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let bodies = std::sync::Arc::new(Mutex::new(Vec::new()));
            let server_stop = stop.clone();
            let server_bodies = bodies.clone();
            let handler = std::sync::Arc::new(handler);
            let handle = thread::spawn(move || {
                while !server_stop.load(std::sync::atomic::Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buffer = Vec::new();
                            let mut chunk = [0u8; 1024];
                            let mut header_end = None;
                            loop {
                                let read = match stream.read(&mut chunk) {
                                    Ok(0) | Err(_) => break,
                                    Ok(read) => read,
                                };
                                buffer.extend_from_slice(&chunk[..read]);
                                if let Some(index) =
                                    buffer.windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    header_end = Some(index + 4);
                                    break;
                                }
                            }
                            let Some(header_end) = header_end else {
                                continue;
                            };
                            let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
                            let mut lines = head.split("\r\n");
                            let request_line = lines.next().unwrap_or("").to_owned();
                            let mut parts = request_line.split_whitespace();
                            let method = parts.next().unwrap_or("").to_owned();
                            let target = parts.next().unwrap_or("").to_owned();
                            let mut content_length = 0usize;
                            for line in lines {
                                if let Some((name, value)) = line.split_once(':') {
                                    if name.eq_ignore_ascii_case("content-length") {
                                        content_length = value.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            let mut body = buffer[header_end..].to_vec();
                            while body.len() < content_length {
                                let read = match stream.read(&mut chunk) {
                                    Ok(0) | Err(_) => break,
                                    Ok(read) => read,
                                };
                                body.extend_from_slice(&chunk[..read]);
                            }
                            body.truncate(content_length);
                            let body = String::from_utf8_lossy(&body).into_owned();
                            server_bodies
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .push(body.clone());
                            let path = target.split('?').next().unwrap_or(&target);
                            let (status, content_type, response) = handler(&format!("{method} {path}"), &body);
                            let reason = match status { 200 => "OK", 412 => "Precondition Failed", _ => "Status" };
                            let _ = write!(
                                stream,
                                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                                response.len()
                            );
                            let _ = stream.flush();
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                addr,
                stop,
                bodies,
                handle: Some(handle),
            }
        }

        fn endpoint(&self) -> String {
            format!("http://{}", self.addr)
        }

        fn bodies(&self) -> Vec<String> {
            self.bodies
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        }
    }

    impl Drop for MiniFake {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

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

        let debug_config = load("FFMPEG_LOG_LEVEL=\"debug\"\n");
        assert_eq!(
            apply_config_logging(&debug_config),
            logging::FfmpegLogLevel::Debug
        );
        assert_eq!(log_bridge::current_level(), AV_LOG_DEBUG);
        assert_eq!(log::max_level(), log::LevelFilter::Debug);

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

        let previous = umask(Mode::from_bits_truncate(0));
        set_process_umask(0o027);
        let observed = umask(previous);
        assert_eq!(observed.bits() & 0o777, 0o027);
    }

    #[test]
    fn terminal_supervisor_failure_projects_failed_health_not_degraded() {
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
        assert_eq!(outcome, runtime::JoinCompletion::TimedOut);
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
        assert_eq!(outcome, runtime::JoinCompletion::Joined);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn ef5_control_join_is_bounded_by_the_shutdown_deadline() {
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

    fn http_exchange(
        addr: SocketAddr,
        raw: &[u8],
        context: &TlsClientContext,
    ) -> (String, String) {
        let mut client = TestClient::connect(addr, context, Duration::from_secs(5))
            .expect("connect to control server");
        client.write_all(raw).expect("write request");
        let buffer = client
            .read_to_end(Duration::from_secs(5))
            .expect("read response");
        client.shutdown();
        let text = String::from_utf8_lossy(&buffer).into_owned();
        let split = text.find("\r\n\r\n").expect("response header terminator");
        (text[..split + 4].to_owned(), text[split + 4..].to_owned())
    }

    fn http_get(addr: SocketAddr, path: &str, context: &TlsClientContext) -> (String, String) {
        let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
        http_exchange(addr, request.as_bytes(), context)
    }

    fn http_post(
        addr: SocketAddr,
        path: &str,
        body: &str,
        context: &TlsClientContext,
    ) -> (String, String) {
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        http_exchange(addr, request.as_bytes(), context)
    }

    fn wait_for_http(
        addr: SocketAddr,
        path: &str,
        needle: &str,
        context: &TlsClientContext,
    ) -> String {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let (headers, body) = http_get(addr, path, context);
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
                        None,
                        Duration::from_secs(1),
                        done_tx,
                    );
                })
                .expect("spawn control thread")
        };

        let pki = TestPki::new();
        let client_ctx = pki.client_context();
        let context = Arc::new(ControlContext {
            control: ControlHandle::new(command_tx, bus.clone()),
            auth: Arc::new(auth::Auth::from_token(None).expect("auth disabled")),
            metrics: metrics.clone(),
            health: health.clone(),
            telemetry: Arc::new(
                strimserver_v2::control::telemetry::TelemetryBus::new(16, 8),
            ),
            tls: pki.server_context(),
            ingest: strimserver_v2::control::ingest::IngestSettings::from_config(
                &Config::default(),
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

        let (headers, body) = http_get(addr, "/healthz", &client_ctx);
        assert!(headers.starts_with("HTTP/1.1 503"), "headers: {headers}");
        assert!(
            body.contains("\"status\":\"starting\""),
            "body: {body}"
        );

        publish_ready_health(&health);
        let (headers, body) = http_get(addr, "/healthz", &client_ctx);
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
            &client_ctx,
        );
        assert!(
            status.contains(&format!("\"gpu\":\"{expected_gpu}\"")),
            "status: {status}"
        );

        let metrics_body = wait_for_http(
            addr,
            "/metrics",
            "strimserver_health_status{status=\"ok\"} 1",
            &client_ctx,
        );
        assert!(
            metrics_body.contains("strimserver_supervisor_state{state=\"healthy\"} 1"),
            "metrics: {metrics_body}"
        );

        let (headers, _) = http_post(
            addr,
            "/control",
            r#"{"component":"egress","action":"start","durationSec":30}"#,
            &client_ctx,
        );
        assert!(headers.starts_with("HTTP/1.1 204"), "headers: {headers}");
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
            wait_for_http(addr, "/metrics", "strimserver_egress_desired 1", &client_ctx);
        assert!(
            metrics_body.contains("strimserver_egress_actual 0"),
            "desired must lead actual: {metrics_body}"
        );

        event_tx
            .send(SupervisorEvent::Actual(ActualState {
                egress: ActualEgress::Running,
                desired: true,
                supervisor: SupervisorState::Healthy,
                cause: None,
            }))
            .expect("send actual state");
        let metrics_body = wait_for_http(addr, "/metrics", "strimserver_egress_actual 1", &client_ctx);
        assert!(
            metrics_body.contains("strimserver_egress_desired 1"),
            "metrics: {metrics_body}"
        );
        let status = wait_for_http(addr, "/status", "\"actual\":\"running\"", &client_ctx);
        assert!(
            status.contains("\"desired\":\"running\""),
            "status: {status}"
        );

        server.shutdown();
        drop(server);
        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "control thread did not stop"
        );
        control_thread.join().expect("control thread joins");
    }

    #[test]
    fn check_env_cli_reports_idle_validation_success_and_failure() {
        let _guard = GLOBAL_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = std::env::temp_dir().join(format!("strimserver-checkenv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let env_file = dir.join("strimserver.env");
        let base = concat!(
            "TWITCH_INGEST_SERVER=\"127.0.0.1:1935\"\n",
            "TWITCH_STREAM_KEY=\"key\"\n",
            "SRT_PUBLISH_PASSPHRASE=\"pass\"\n",
            "BANDWIDTH_TEST=\"false\"\n",
        );

        std::fs::write(&env_file, format!("{base}INSTANCE_IDLE_WARN_DURATION=\"20m\"\n"))
            .expect("write valid env file");
        let previous = std::env::var_os("STRIMSERVER_ENV_FILE");
        unsafe { std::env::set_var("STRIMSERVER_ENV_FILE", &env_file) };
        let ok = run_check_env();
        assert!(
            matches!(ok, Ok(ExitCode::SUCCESS)),
            "valid idle config must pass --check-env: {ok:?}"
        );

        std::fs::write(&env_file, format!("{base}INSTANCE_IDLE_WARN_DURATION=\"31m\"\n"))
            .expect("write invalid env file");
        let failed = run_check_env();
        assert!(
            matches!(failed, Ok(ExitCode::FAILURE)),
            "warn > terminate must fail --check-env: {failed:?}"
        );

        match previous {
            Some(value) => unsafe { std::env::set_var("STRIMSERVER_ENV_FILE", value) },
            None => unsafe { std::env::remove_var("STRIMSERVER_ENV_FILE") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_control_loop_publishes_pending_state_metrics_and_egress_cancels() {
        use strimserver_v2::control::idle::IdleConfig;
        use strimserver_v2::control::ControlAction;

        let idle = IdleConfig {
            grace: Duration::ZERO,
            warn: Duration::from_secs(1),
            terminate: Duration::from_secs(2),
            termination_grace: Duration::ZERO,
        };
        let started = Instant::now() - Duration::from_secs(5);
        let state = seeded_state_with_clock_and_idle(
            Duration::from_secs(3_600),
            MediaTimerClock::new(),
            idle,
            started,
        );
        let bus = Arc::new(StatusBus::new(state.snapshot()));
        let health = Arc::new(RwLock::new(HealthSnapshot::starting()));
        let metrics = Arc::new(metrics::Metrics::new(VERSION, "idle-loop"));
        let (command_tx, command_rx) = bounded(8);
        let (desired_tx, _desired_rx) = bounded(8);
        let (_event_tx, event_rx) = bounded(8);
        let (_path_tx, path_rx) = bounded(8);
        let (done_tx, done_rx) = bounded(1);
        let control_thread = {
            let bus = bus.clone();
            let health = health.clone();
            let metrics = metrics.clone();
            thread::spawn(move || {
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
                    Duration::from_millis(20),
                    None,
                    Duration::from_secs(1),
                    done_tx,
                );
            })
        };

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = bus.current();
            if snapshot.instance_idle.state.as_str() == "termination_pending" {
                assert_eq!(snapshot.instance_idle.remaining_sec, 0);
                break;
            }
            assert!(Instant::now() < deadline, "control loop never entered termination_pending");
            thread::sleep(Duration::from_millis(10));
        }
        let rendered = metrics.render();
        assert!(
            rendered.contains("strimserver_instance_idle_state{state=\"termination_pending\"} 1"),
            "{rendered}"
        );
        assert!(
            rendered.contains("strimserver_instance_idle_remaining_seconds 0"),
            "{rendered}"
        );

        let (reply_tx, _reply_rx) = bounded(1);
        command_tx
            .send(ControlCommand::Apply {
                action: ControlAction::EgressStart { duration_secs: None },
                reply: reply_tx,
            })
            .expect("send egress start");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = bus.current();
            if snapshot.instance_idle.state.as_str() == "egress_running" {
                assert_eq!(snapshot.instance_idle.remaining_sec, 0);
                break;
            }
            assert!(Instant::now() < deadline, "egress start did not cancel pending idle state");
            thread::sleep(Duration::from_millis(10));
        }
        let rendered = metrics.render();
        assert!(
            rendered.contains("strimserver_instance_idle_state{state=\"egress_running\"} 1"),
            "{rendered}"
        );

        drop(command_tx);
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        control_thread.join().expect("control thread joins");
    }

    #[test]
    fn idle_control_loop_dispatches_termination_to_the_worker() {
        use strimserver_v2::control::idle::IdleConfig;
        use strimserver_v2::termination::RetryPolicy;

        let imds = MiniFake::start(|request, _body| match request {
            "PUT /latest/api/token" => (200, "text/plain", "test-token".to_owned()),
            "GET /latest/meta-data/iam/security-credentials/" => {
                (200, "text/plain", "fake-role".to_owned())
            }
            "GET /latest/meta-data/iam/security-credentials/fake-role" => (
                200,
                "application/json",
                r#"{"Code":"Success","AccessKeyId":"AKIAFAKE","SecretAccessKey":"secret-fake","Token":"token-fake","Expiration":"2099-01-01T00:00:00Z"}"#.to_owned(),
            ),
            _ => (404, "text/plain", "not found".to_owned()),
        });
        let ec2 = MiniFake::start(|_request, _body| {
            (
                200,
                "text/xml",
                "<TerminateInstancesResponse><instancesSet><item><instanceId>i-0123456789abcdef0</instanceId><currentState><name>shutting-down</name></currentState></item></instancesSet></TerminateInstancesResponse>".to_owned(),
            )
        });
        let settings = TerminationSettings {
            imds_endpoint: Some(imds.endpoint()),
            ec2_endpoint: Some(ec2.endpoint()),
            retry_policy: Some(RetryPolicy {
                base_delay: Duration::from_millis(20),
                max_delay: Duration::from_millis(80),
                jitter_max: Duration::ZERO,
                log_interval: Duration::from_millis(10),
            }),
        };
        let worker = TerminationWorker::spawn(
            "i-0123456789abcdef0".to_owned(),
            "us-east-1".to_owned(),
            settings,
        )
        .expect("spawn termination worker");
        let idle = IdleConfig {
            grace: Duration::ZERO,
            warn: Duration::from_secs(1),
            terminate: Duration::from_secs(2),
            termination_grace: Duration::ZERO,
        };
        let started = Instant::now() - Duration::from_secs(5);
        let state = seeded_state_with_clock_and_idle(
            Duration::from_secs(3_600),
            MediaTimerClock::new(),
            idle,
            started,
        );
        let bus = Arc::new(StatusBus::new(state.snapshot()));
        let health = Arc::new(RwLock::new(HealthSnapshot::starting()));
        let metrics = Arc::new(metrics::Metrics::new(VERSION, "idle-worker"));
        let (command_tx, command_rx) = bounded(8);
        let (desired_tx, _desired_rx) = bounded(8);
        let (_event_tx, event_rx) = bounded(8);
        let (_path_tx, path_rx) = bounded(8);
        let (done_tx, done_rx) = bounded(1);
        let control_thread = {
            let bus = bus.clone();
            let health = health.clone();
            let metrics = metrics.clone();
            thread::spawn(move || {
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
                    Duration::from_millis(20),
                    Some(worker),
                    Duration::from_secs(1),
                    done_tx,
                );
            })
        };

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if !ec2.bodies().is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "control loop never asked the worker to terminate"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let bodies = ec2.bodies();
        assert!(
            bodies[0].contains("InstanceId.1=i-0123456789abcdef0"),
            "worker must terminate only its own id: {}",
            bodies[0]
        );
        let snapshot = bus.current();
        assert_eq!(snapshot.instance_idle.state.as_str(), "termination_pending");
        assert_eq!(snapshot.instance_idle.remaining_sec, 0);

        drop(command_tx);
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        control_thread.join().expect("control thread joins");
    }

    #[test]
    fn terminate_control_command_forces_termination_while_egress_runs() {
        use strimserver_v2::control::ControlAction;
        use strimserver_v2::control::idle::IdleConfig;
        use strimserver_v2::termination::RetryPolicy;

        let imds = MiniFake::start(|request, _body| match request {
            "PUT /latest/api/token" => (200, "text/plain", "test-token".to_owned()),
            "GET /latest/meta-data/iam/security-credentials/" => {
                (200, "text/plain", "fake-role".to_owned())
            }
            "GET /latest/meta-data/iam/security-credentials/fake-role" => (
                200,
                "application/json",
                r#"{"Code":"Success","AccessKeyId":"AKIAFAKE","SecretAccessKey":"secret-fake","Token":"token-fake","Expiration":"2099-01-01T00:00:00Z"}"#.to_owned(),
            ),
            _ => (404, "text/plain", "not found".to_owned()),
        });
        let ec2 = MiniFake::start(|_request, _body| {
            (
                200,
                "text/xml",
                "<TerminateInstancesResponse><instancesSet><item><instanceId>i-0123456789abcdef0</instanceId><currentState><name>shutting-down</name></currentState></item></instancesSet></TerminateInstancesResponse>".to_owned(),
            )
        });
        let settings = TerminationSettings {
            imds_endpoint: Some(imds.endpoint()),
            ec2_endpoint: Some(ec2.endpoint()),
            retry_policy: Some(RetryPolicy {
                base_delay: Duration::from_millis(20),
                max_delay: Duration::from_millis(80),
                jitter_max: Duration::ZERO,
                log_interval: Duration::from_millis(10),
            }),
        };
        let worker = TerminationWorker::spawn(
            "i-0123456789abcdef0".to_owned(),
            "us-east-1".to_owned(),
            settings,
        )
        .expect("spawn termination worker");
        let idle = IdleConfig {
            grace: Duration::ZERO,
            warn: Duration::from_secs(1),
            terminate: Duration::from_secs(1_800),
            termination_grace: Duration::ZERO,
        };
        let state = seeded_state_with_clock_and_idle(
            Duration::from_secs(3_600),
            MediaTimerClock::new(),
            idle,
            Instant::now(),
        );
        let bus = Arc::new(StatusBus::new(state.snapshot()));
        let health = Arc::new(RwLock::new(HealthSnapshot::starting()));
        let metrics = Arc::new(metrics::Metrics::new(VERSION, "terminate-command"));
        let (command_tx, command_rx) = bounded(8);
        let (desired_tx, _desired_rx) = bounded(8);
        let (_event_tx, event_rx) = bounded(8);
        let (_path_tx, path_rx) = bounded(8);
        let (done_tx, done_rx) = bounded(1);
        let control_thread = {
            let bus = bus.clone();
            let health = health.clone();
            let metrics = metrics.clone();
            thread::spawn(move || {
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
                    Duration::from_millis(20),
                    Some(worker),
                    Duration::from_secs(1),
                    done_tx,
                );
            })
        };

        let (reply_tx, _reply_rx) = bounded(1);
        command_tx
            .send(ControlCommand::Apply {
                action: ControlAction::EgressStart { duration_secs: None },
                reply: reply_tx,
            })
            .expect("send egress start");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if bus.current().instance_idle.state.as_str() == "egress_running" {
                break;
            }
            assert!(Instant::now() < deadline, "egress start did not become visible");
            thread::sleep(Duration::from_millis(10));
        }

        let (reply_tx, reply_rx) = bounded(1);
        command_tx
            .send(ControlCommand::Apply {
                action: ControlAction::Terminate,
                reply: reply_tx,
            })
            .expect("send terminate");
        assert_eq!(
            reply_rx.recv_timeout(Duration::from_secs(2)).expect("terminate reply"),
            Ok(())
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if !ec2.bodies().is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "explicit terminate must reach the worker even with egress running"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let bodies = ec2.bodies();
        assert!(bodies[0].contains("InstanceId.1=i-0123456789abcdef0"));

        drop(command_tx);
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        control_thread.join().expect("control thread joins");
    }

    #[test]
    fn initial_seeded_state_primes_idle_metrics_before_control_tick() {
        use strimserver_v2::control::idle::IdleConfig;

        let idle = IdleConfig {
            grace: Duration::from_secs(600),
            warn: Duration::from_secs(1_200),
            terminate: Duration::from_secs(1_800),
            termination_grace: Duration::from_secs(60),
        };
        let mut state = seeded_state_with_clock_and_idle(
            Duration::from_secs(3_600),
            MediaTimerClock::new(),
            idle,
            Instant::now(),
        );
        let metrics = metrics::Metrics::new(VERSION, "idle-init");
        update_metrics_from_state(&mut state, &metrics);
        let rendered = metrics.render();
        assert!(
            rendered.contains("strimserver_instance_idle_state{state=\"boot_grace\"} 1"),
            "initial idle state metric not primed: {rendered}"
        );
        assert!(
            rendered.contains("strimserver_instance_idle_remaining_seconds 2460")
                || rendered.contains("strimserver_instance_idle_remaining_seconds 2459"),
            "initial idle remaining metric not primed: {rendered}"
        );
    }

