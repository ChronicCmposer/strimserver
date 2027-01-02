    use super::*;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strimserver-telemetry-{name}-{}-{}",
            std::process::id(),
            monotonic_ns()
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn trace_json_has_the_readable_schema() {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 7);
        trace.frame_seq = 3;
        trace.pts_us = 100;
        trace.dts_us = 90;
        trace.keyframe = 1;
        trace.out_bytes = 1234;
        trace.out_stream_index = 0;
        trace.stage_mut(STAGE_SRT).mark(10, 20);
        trace.stage_mut(STAGE_SRT).bytes = 42;
        trace.stage_mut(STAGE_SRT).wait_ns = 5;
        trace.stage_mut(STAGE_DEMUX).mark(20, 30);
        let json = trace_json_for_test(&trace);
        assert!(json.contains("\"schema_version\":1"));
        assert!(json.contains("\"trace_id\":"));
        assert!(json.contains("\"source\":\"live\""));
        assert!(json.contains("\"media\":\"video\""));
        assert!(json.contains("\"name\":\"srt\""));
        assert!(json.contains("\"wait_ns\":5"));
        assert!(json.contains("\"out\":{\"bytes\":1234,\"stream_index\":0}"));
        assert!(json.ends_with("\"drop\":null}\n"));
    }

    #[test]
    fn trace_json_emits_numeric_gpu_timing_only_when_present() {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.stage_mut(STAGE_FILTER).mark(10, 20);
        let json = trace_json_for_test(&trace);
        assert!(!json.contains("gpu_enter_ns"));
        let stage = trace.stage_mut(STAGE_FILTER);
        stage.gpu_enter_ns = 0;
        stage.gpu_exit_ns = 4200;
        stage.gpu_present = 1;
        let json = trace_json_for_test(&trace);
        assert!(json.contains("\"gpu_enter_ns\":0,\"gpu_exit_ns\":4200"));
    }

    #[test]
    fn pending_trace_derefs_and_finalizes_numeric_fields() {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.stage_mut(STAGE_FILTER).mark(10, 20);
        let mut pending = PendingTrace::new(trace);
        pending.stages[STAGE_FILTER].gpu_enter_ns = 0;
        pending.stages[STAGE_FILTER].gpu_exit_ns = 7;
        pending.stages[STAGE_FILTER].gpu_present = 1;
        let finished = pending.finish();
        assert_eq!(finished.stages[STAGE_FILTER].gpu_exit_ns, 7);
        assert_eq!(finished.stages[STAGE_FILTER].gpu_present, 1);
    }

    #[test]
    fn dropped_trace_emits_a_partial_chain() {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_OFFLINE, 1);
        trace.stage_mut(STAGE_DEMUX).mark(1, 2);
        trace.mark_drop(STAGE_DECODE, DROP_DECODE_ERROR);
        let json = trace_json_for_test(&trace);
        assert!(json.contains("\"drop\":{\"stage\":\"decode\",\"reason\":\"decode-error\"}"));
        assert!(!json.contains("\"name\":\"filter\""));
    }

    #[test]
    fn rotation_and_gzip_round_trip_keep_original_until_success() {
        let dir = tempdir("gzip");
        let plain = dir.join("telemetry-00001-000000Z.ndjson");
        let payload = b"{\"schema_version\":1}\n".repeat(100);
        fs::write(&plain, &payload).expect("write plain");
        let gz = compress_file(&plain).expect("compress");
        assert!(!plain.exists());
        assert!(gz.extension().and_then(|ext| ext.to_str()) == Some("gz"));
        assert_eq!(gunzip_to_vec(&gz).expect("gunzip"), payload);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rotated_names_are_unique_and_prefixed() {
        let dir = tempdir("names");
        let at = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let first = rotated_name(&dir, at, 0);
        assert!(first
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("telemetry-") && name.ends_with("Z.ndjson")));
        fs::write(&first, b"x").expect("touch");
        let second = rotated_name(&dir, at, 1);
        assert_ne!(first, second);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn full_queue_blocks_and_records_the_overflow() {
        use std::sync::atomic::Ordering;
        let (tx, rx) = bounded(1);
        let counters = Arc::new(TelemetryCounters::default());
        let handle = TelemetryHandle {
            tx,
            counters: counters.clone(),
        };
        handle.record(FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1));
        let producer = {
            let handle = handle.clone();
            std::thread::spawn(move || {
                handle.record(FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 2));
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            counters.disk_overflow_blocks.load(Ordering::Relaxed),
            1
        );
        let _ = rx.recv();
        producer.join().expect("producer joins after space frees");
    }

    #[test]
    fn summary_serializes_stage_stats_and_snapshots() {
        let mut summary = Summary::new(0);
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.stage_mut(STAGE_MUX).mark(1, 2);
        trace.out_bytes = 10;
        summary.absorb(&trace);
        let metrics = Metrics::new("test", "test");
        metrics.set_srt_snapshot(&[7, 8, 9]);
        metrics.set_rtmp_tcp(&[11, 12]);
        let json = summary.to_json(5_000_000_000, &metrics);
        assert!(json.contains("\"type\":\"summary\""));
        assert!(json.contains(
            "\"mux\":{\"count\":1,\"min_ns\":1,\"mean_ns\":1,\"max_ns\":1"
        ));
        assert!(json.contains("\"frames\":1"));
        assert!(json.contains("\"srt\":{\"ms_rtt\":7,\"mbps_bandwidth\":8"));
        assert!(json.contains("\"rtmp_tcp\":{\"rtt_us\":11,\"rttvar_us\":12"));
    }

    #[test]
    fn summary_percentiles_are_nearest_rank_over_stage_spans() {
        let mut summary = Summary::new(0);
        for duration in [10u64, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
            let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
            trace.stage_mut(STAGE_MUX).mark(0, duration);
            summary.absorb(&trace);
        }
        let json = summary.to_json(1_000, &Metrics::new("test", "test"));
        assert!(json.contains(
            "\"mux\":{\"count\":10,\"min_ns\":10,\"mean_ns\":55,\"max_ns\":100,\"p50_ns\":50,\"p95_ns\":100,\"p99_ns\":100}"
        ));
    }

    #[test]
    fn summary_log_appends_each_line() {
        let dir = tempdir("summary-append");
        let mut log = SummaryLog::open_with_cap(&dir, 1_024).expect("open summary log");
        log.write_line("first\n").expect("first line");
        log.write_line("second\n").expect("second line");
        log.sync();
        let text = fs::read_to_string(dir.join("telemetry-summary.log")).expect("read log");
        assert_eq!(text, "first\nsecond\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn summary_log_rotates_at_the_size_cap() {
        let dir = tempdir("summary-rotate");
        let mut log = SummaryLog::open_with_cap(&dir, 10).expect("open summary log");
        log.write_line("first\n").expect("first line");
        log.write_line("second\n").expect("second line");
        log.sync();
        let current = fs::read_to_string(dir.join("telemetry-summary.log")).expect("current");
        assert_eq!(current, "second\n");
        let rotated: Vec<PathBuf> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with("telemetry-summary-")
                            && name.ends_with(".log")
                            && name != "telemetry-summary.log"
                    })
            })
            .collect();
        assert_eq!(rotated.len(), 1, "one rotated summary file");
        assert_eq!(fs::read_to_string(&rotated[0]).expect("rotated"), "first\n");
        let _ = fs::remove_dir_all(dir);
    }

    fn writer_config(dir: &Path, compress: bool) -> TelemetryConfig {
        TelemetryConfig {
            dir: dir.to_path_buf(),
            rotate_seconds: 3_600,
            file_max_bytes: 1 << 20,
            compress,
            summary_seconds: 3_600,
            buffer_seconds: 1,
            sse_max_clients: 4,
            clock_anchor_seconds: 10,
            clock_step_warn_ns: 500_000_000,
        }
    }

    fn open_writer(
        config: TelemetryConfig,
    ) -> (
        WriterState,
        Receiver<PathBuf>,
        Arc<TelemetryCounters>,
        Arc<TelemetryBus>,
        Arc<Metrics>,
    ) {
        let (compressor_tx, compressor_rx) = bounded(8);
        let counters = Arc::new(TelemetryCounters::default());
        let bus = Arc::new(TelemetryBus::new(16, 4));
        let metrics = Arc::new(Metrics::new("test", "test"));
        let state = WriterState::open(
            config,
            compressor_tx,
            counters.clone(),
            bus.clone(),
            metrics.clone(),
        )
        .expect("open writer state");
        (state, compressor_rx, counters, bus, metrics)
    }

    #[test]
    fn writer_writes_numeric_gpu_fields_and_publishes_the_trace() {
        let dir = tempdir("writer-gpu");
        let (mut state, _rx, counters, bus, _metrics) =
            open_writer(writer_config(&dir, false));
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        let stage = trace.stage_mut(STAGE_FILTER);
        stage.mark(10, 20);
        stage.gpu_enter_ns = 0;
        stage.gpu_exit_ns = 4200;
        stage.gpu_present = 1;
        state.handle_trace(&trace, 3);

        let text = fs::read_to_string(dir.join("telemetry.ndjson")).expect("read telemetry");
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("\"gpu_enter_ns\":0,\"gpu_exit_ns\":4200"));
        assert_eq!(counters.events_written.load(Ordering::Relaxed), 1);
        let event = bus.try_recv().expect("published trace event");
        let event = String::from_utf8_lossy(&event).into_owned();
        assert!(event.contains("event: trace"));
        assert!(event.contains("\"gpu_exit_ns\":4200"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn writer_summary_fires_only_when_due_and_resets_the_window() {
        let dir = tempdir("writer-summary");
        let (mut state, _rx, _counters, bus, _metrics) =
            open_writer(writer_config(&dir, false));
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.out_bytes = 1_000;
        state.handle_trace(&trace, 0);
        let _ = bus.try_recv();

        state.write_summary_if_due(state.last_summary);
        assert!(bus.try_recv().is_none(), "summary fires before due");
        assert_eq!(state.summary.frames, 1);

        let due = state.last_summary + Duration::from_secs(3_601);
        state.write_summary_if_due(due);
        assert_eq!(state.last_summary, due);
        assert_eq!(state.summary.frames, 0);
        let event = bus.try_recv().expect("summary event");
        let event = String::from_utf8_lossy(&event).into_owned();
        assert!(event.contains("event: summary"));
        assert!(event.contains("\"type\":\"summary\""));
        let log = fs::read_to_string(dir.join("telemetry-summary.log")).expect("read summary log");
        assert!(log.contains("\"type\":\"summary\""));
        let telemetry = fs::read_to_string(dir.join("telemetry.ndjson")).expect("read telemetry");
        assert_eq!(telemetry.lines().count(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn writer_rotation_hands_rotated_path_to_compressor_when_enabled() {
        let dir = tempdir("writer-rotate");
        let (mut state, compressor_rx, _counters, _bus, _metrics) =
            open_writer(writer_config(&dir, true));
        let trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        state.handle_trace(&trace, 0);

        state.rotate_if_due(state.current.segment_start_mono);
        assert!(compressor_rx.try_recv().is_err(), "not due yet");

        let due = state.current.segment_start_mono + Duration::from_secs(3_601);
        state.rotate_if_due(due);
        let rotated = compressor_rx.try_recv().expect("rotated path handed off");
        assert!(rotated.exists());
        let telemetry = fs::read_to_string(dir.join("telemetry.ndjson")).expect("recreated file");
        assert!(telemetry.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn writer_rotation_skips_compressor_when_disabled() {
        let dir = tempdir("writer-rotate-off");
        let (mut state, compressor_rx, _counters, _bus, _metrics) =
            open_writer(writer_config(&dir, false));
        let trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        state.handle_trace(&trace, 0);
        let due = state.current.segment_start_mono + Duration::from_secs(3_601);
        state.rotate_if_due(due);
        assert!(compressor_rx.try_recv().is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn writer_shutdown_drain_writes_remaining_traces_and_finish_resets_depth() {
        let dir = tempdir("writer-drain");
        let (mut state, _compressor_rx, counters, bus, _metrics) =
            open_writer(writer_config(&dir, false));
        let (tx, rx) = bounded(4);
        tx.send(FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1))
            .expect("first queued");
        tx.send(FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 1))
            .expect("second queued");
        counters.disk_queue_depth.store(2, Ordering::Relaxed);
        state.drain_on_shutdown(&rx);
        assert!(rx.try_recv().is_err(), "queue drained");
        assert!(bus.try_recv().is_none(), "drain does not publish");
        assert_eq!(counters.events_written.load(Ordering::Relaxed), 0);
        let telemetry = fs::read_to_string(dir.join("telemetry.ndjson")).expect("read telemetry");
        assert_eq!(telemetry.lines().count(), 2);

        state.finish();
        assert_eq!(counters.disk_queue_depth.load(Ordering::Relaxed), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn writer_open_fails_on_missing_dir_but_tolerates_summary_log_error() {
        let missing = tempdir("writer-missing").join("missing");
        let (compressor_tx, _compressor_rx) = bounded(1);
        let result = WriterState::open(
            writer_config(&missing, false),
            compressor_tx,
            Arc::new(TelemetryCounters::default()),
            Arc::new(TelemetryBus::new(4, 1)),
            Arc::new(Metrics::new("test", "test")),
        );
        assert!(result.is_err(), "missing directory is an open error");

        let dir = tempdir("writer-summary-error");
        fs::create_dir_all(dir.join("telemetry-summary.log")).expect("block summary log path");
        let (mut state, _rx, _counters, _bus, _metrics) =
            open_writer(writer_config(&dir, false));
        assert!(state.summary_log.is_none());
        state.handle_trace(&FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1), 0);
        let telemetry = fs::read_to_string(dir.join("telemetry.ndjson")).expect("read telemetry");
        assert_eq!(telemetry.lines().count(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn writer_handle_trace_leaves_counters_untouched_on_write_error() {
        let dir = tempdir("writer-write-error");
        let (mut state, _rx, counters, bus, _metrics) =
            open_writer(writer_config(&dir, false));
        let file = OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .expect("open /dev/full");
        state.current = CurrentFile {
            file: BufWriter::new(file),
            path: PathBuf::from("/dev/full"),
            segment_start: SystemTime::now(),
            segment_start_mono: Instant::now(),
            bytes: 0,
            segment_index: 0,
        };
        state.handle_trace(&FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1), 0);
        assert_eq!(counters.events_written.load(Ordering::Relaxed), 0);
        assert_eq!(state.summary.frames, 0);
        assert!(bus.try_recv().is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn trace_optional_anchoring_and_sei_fields_follow_presence() {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.unix_ns = None;
        trace.obs = None;
        let json = trace_json_for_test(&trace);
        assert!(json.contains("\"schema_version\":1"));
        assert!(!json.contains("unix_ns"));
        assert!(!json.contains("obs_"));
        assert!(json.contains("\"trace_id\":"));
        assert!(json.contains("\"mono_ns\":"));
        assert!(json.contains("\"generation\":1"));
        assert!(json.contains("\"stages\":["));

        trace.unix_ns = Some(0);
        trace.obs = Some(ObsSeiFields {
            session_id: 0,
            frame_id: 0,
            timeline_ns: 0,
            unix_ns: 0,
            clock_offset_ns: 0,
        });
        let json = trace_json_for_test(&trace);
        assert!(json.contains("\"unix_ns\":0"));
        assert!(json.contains(
            "\"obs_session_id\":0,\"obs_frame_id\":0,\"obs_timeline_ns\":0,\"obs_unix_ns\":0,\"obs_clock_offset_ns\":0"
        ));

        trace.unix_ns = Some(u64::MAX);
        trace.obs = Some(ObsSeiFields {
            session_id: u64::MAX,
            frame_id: u64::MAX,
            timeline_ns: u64::MAX,
            unix_ns: u64::MAX,
            clock_offset_ns: i64::MIN,
        });
        let json = trace_json_for_test(&trace);
        assert!(json.contains(&format!("\"unix_ns\":{}", u64::MAX)));
        assert!(json.contains(&format!("\"obs_session_id\":{}", u64::MAX)));
        assert!(json.contains(&format!("\"obs_clock_offset_ns\":{}", i64::MIN)));
    }

    #[test]
    fn srt_stage_serializes_transport_timing_only_when_present() {
        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.stage_mut(STAGE_SRT).mark(10, 20);
        let json = trace_json_for_test(&trace);
        assert!(!json.contains("recv_msgs"));
        assert!(!json.contains("first_srctime"));

        trace.stage_mut(STAGE_SRT).transport = SrtRecvTiming {
            first_srctime: i64::MIN,
            last_srctime: i64::MAX,
            first_pktseq: i32::MIN,
            last_pktseq: i32::MAX,
            first_msgno: i32::MIN,
            last_msgno: i32::MAX,
            recv_msgs: u32::MAX,
            recv_start_ns: 0,
            recv_end_ns: u64::MAX,
        };
        let json = trace_json_for_test(&trace);
        assert!(json.contains(&format!(
            "\"first_srctime\":{},\"last_srctime\":{},\"first_pktseq\":{},\"last_pktseq\":{},\"first_msgno\":{},\"last_msgno\":{},\"recv_msgs\":{},\"recv_start_ns\":0,\"recv_end_ns\":{}",
            i64::MIN,
            i64::MAX,
            i32::MIN,
            i32::MAX,
            i32::MIN,
            i32::MAX,
            u32::MAX,
            u64::MAX
        )));
    }

    #[test]
    fn clock_anchor_records_are_periodic_ndjson_with_the_v1_schema() {
        let dir = tempdir("clock-anchor-due");
        let (mut state, _rx, _counters, _bus, _metrics) =
            open_writer(writer_config(&dir, false));
        let start = state.last_clock_anchor;
        assert!(!state.write_clock_anchor_if_due(start));
        let early = start + Duration::from_secs(9);
        assert!(!state.write_clock_anchor_if_due(early));
        let telemetry = fs::read_to_string(dir.join("telemetry.ndjson")).expect("telemetry");
        assert!(telemetry.is_empty());

        let due = start + Duration::from_secs(10);
        assert!(state.write_clock_anchor_if_due(due));
        let telemetry = fs::read_to_string(dir.join("telemetry.ndjson")).expect("telemetry");
        assert_eq!(telemetry.lines().count(), 1);
        let line = telemetry.lines().next().expect("clock anchor line");
        assert!(line.starts_with("{\"schema_version\":1,\"type\":\"clock_anchor\""));
        assert!(line.contains("\"unix_ns\":"));
        assert!(line.contains("\"mono_ns\":"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clock_anchor_step_warning_uses_the_configured_threshold() {
        let dir = tempdir("clock-anchor-step");
        let mut config = writer_config(&dir, false);
        config.clock_step_warn_ns = 500;
        let (mut state, _rx, _counters, _bus, _metrics) = open_writer(config);

        let base = ClockAnchor {
            unix_ns: 10_000,
            mono_ns: 10_000,
        };
        assert_eq!(state.emit_clock_anchor(base).expect("write"), None);
        let at_threshold = ClockAnchor {
            unix_ns: base.unix_ns + 1_000 + 500,
            mono_ns: base.mono_ns + 1_000,
        };
        assert_eq!(
            state.emit_clock_anchor(at_threshold).expect("write"),
            None
        );
        let over_positive = ClockAnchor {
            unix_ns: at_threshold.unix_ns + 1_000 + 501,
            mono_ns: at_threshold.mono_ns + 1_000,
        };
        assert_eq!(
            state.emit_clock_anchor(over_positive).expect("write"),
            Some(501)
        );
        let over_negative = ClockAnchor {
            unix_ns: over_positive.unix_ns + 1_000 - 501,
            mono_ns: over_positive.mono_ns + 1_000,
        };
        assert_eq!(
            state.emit_clock_anchor(over_negative).expect("write"),
            Some(-501)
        );
        let telemetry = fs::read_to_string(dir.join("telemetry.ndjson")).expect("telemetry");
        assert_eq!(telemetry.lines().count(), 4);
        assert!(telemetry
            .lines()
            .all(|line| line.contains("\"type\":\"clock_anchor\"")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn summary_window_start_unix_ns_is_optional_and_writer_sets_it() {
        let mut summary = Summary::new(0);
        let json = summary.to_json(1_000, &Metrics::new("test", "test"));
        assert!(json.contains("\"schema_version\":1"));
        assert!(json.contains("\"type\":\"summary\",\"window_ns\":1000,\"frames\":0"));
        assert!(json.contains("\"stages\":{"));
        assert!(json.contains("\"srt\":{"));
        assert!(json.contains("\"rtmp_tcp\":{"));
        assert!(!json.contains("window_start_unix_ns"));

        summary.window_start_unix_ns = Some(u64::MAX);
        let json = summary.to_json(1_000, &Metrics::new("test", "test"));
        assert!(json.contains(&format!(
            "\"window_ns\":1000,\"window_start_unix_ns\":{}",
            u64::MAX
        )));

        let dir = tempdir("summary-window-start");
        let (mut state, _rx, _counters, _bus, _metrics) =
            open_writer(writer_config(&dir, false));
        state.write_summary_if_due(state.last_summary + Duration::from_secs(3_601));
        let telemetry = fs::read_to_string(dir.join("telemetry.ndjson")).expect("telemetry");
        assert!(telemetry.contains("\"window_start_unix_ns\":"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clock_anchor_step_handles_zero_and_extreme_deltas() {
        let base = ClockAnchor {
            unix_ns: 0,
            mono_ns: 0,
        };
        let max = ClockAnchor {
            unix_ns: u64::MAX,
            mono_ns: u64::MAX,
        };
        assert_eq!(max.step_from(base), 0);
        assert_eq!(base.step_from(max), 0);
        assert_eq!(
            ClockAnchor {
                unix_ns: 0,
                mono_ns: u64::MAX,
            }
            .step_from(ClockAnchor {
                unix_ns: u64::MAX,
                mono_ns: 0,
            }),
            -(i128::from(u64::MAX) + i128::from(u64::MAX))
        );
    }

    #[test]
    fn trace_emits_media_timing_fields_only_when_present() {
        let bare = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        let json = trace_json_for_test(&bare);
        assert!(json.contains("\"schema_version\":1"));
        for name in [
            "encode_output_ns",
            "encode_latency_ns",
            "encode_wait_ns",
            "residence_ns",
        ] {
            assert!(!json.contains(name), "{name} must be absent");
        }

        let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        trace.stage_mut(STAGE_SRT).mark(100, 110);
        trace.stage_mut(STAGE_ENCODE).mark(120, 150);
        trace.stage_mut(STAGE_MUX).mark(170, 180);
        let derived = trace_json_for_test(&trace);
        assert!(derived.contains("\"residence_ns\":80"));
        assert!(!derived.contains("encode_output_ns"));
        assert!(!derived.contains("encode_latency_ns"));
        assert!(!derived.contains("encode_wait_ns"));

        trace.encode_output_ns = Some(210);
        trace.encode_latency_ns = Some(60);
        trace.encode_wait_ns = Some(10);
        let json = trace_json_for_test(&trace);
        assert!(json.contains(
            "\"encode_output_ns\":210,\"encode_latency_ns\":60,\"encode_wait_ns\":10,\"residence_ns\":80"
        ));
        assert!(json.contains("\"name\":\"srt\",\"enter_ns\":100,\"exit_ns\":110,\"bytes\":0"));
        assert!(json.ends_with("\"drop\":null}\n"));
    }

    #[test]
    fn trace_derives_encode_latency_only_when_output_differs_from_submit_exit() {
        let mut standalone = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        standalone.stage_mut(STAGE_ENCODE).mark(160, 210);
        standalone.encode_output_ns = Some(210);
        let json = trace_json_for_test(&standalone);
        assert!(json.contains("\"encode_output_ns\":210"));
        assert!(!json.contains("encode_latency_ns"));

        let mut matched = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        matched.stage_mut(STAGE_ENCODE).mark(100, 150);
        matched.encode_output_ns = Some(210);
        let json = trace_json_for_test(&matched);
        assert!(json.contains("\"encode_output_ns\":210,\"encode_latency_ns\":60"));
    }

    #[test]
    fn summary_serializes_residence_and_gpu_blocks_with_percentiles() {
        let mut summary = Summary::new(0);
        for duration in [10u64, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
            let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
            trace.stage_mut(STAGE_SRT).mark(0, 1);
            trace.stage_mut(STAGE_MUX).mark(duration, duration * 2);
            trace.residence_ns = Some(duration);
            let filter = trace.stage_mut(STAGE_FILTER);
            filter.mark(0, 1);
            filter.gpu_enter_ns = 0;
            filter.gpu_exit_ns = duration;
            filter.gpu_present = 1;
            let encode = trace.stage_mut(STAGE_ENCODE);
            encode.mark(0, 1);
            encode.gpu_enter_ns = 0;
            encode.gpu_exit_ns = duration * 2;
            encode.gpu_present = 1;
            summary.absorb(&trace);
        }
        let json = summary.to_json(1_000, &Metrics::new("test", "test"));
        assert!(json.contains(
            "\"stages\":{\"srt\":{\"count\":10,\"min_ns\":1,\"mean_ns\":1,\"max_ns\":1,\"p50_ns\":1,\"p95_ns\":1,\"p99_ns\":1}"
        ));
        assert!(json.contains(
            "\"residence\":{\"count\":10,\"min_ns\":10,\"mean_ns\":55,\"max_ns\":100,\"p50_ns\":50,\"p95_ns\":100,\"p99_ns\":100}"
        ));
        assert!(json.contains(
            "\"gpu\":{\"filter\":{\"count\":10,\"min_ns\":10,\"mean_ns\":55,\"max_ns\":100,\"p50_ns\":50,\"p95_ns\":100,\"p99_ns\":100},\"encode\":{\"count\":10,\"min_ns\":20,\"mean_ns\":110,\"max_ns\":200,\"p50_ns\":100,\"p95_ns\":200,\"p99_ns\":200}}"
        ));
    }

    #[test]
    fn summary_residence_and_gpu_ignore_missing_values() {
        let zero = "{\"count\":0,\"min_ns\":0,\"mean_ns\":0,\"max_ns\":0,\"p50_ns\":0,\"p95_ns\":0,\"p99_ns\":0}";
        let mut summary = Summary::new(0);
        let empty = summary.to_json(1_000, &Metrics::new("test", "test"));
        assert!(empty.contains(&format!("\"residence\":{zero}")));
        assert!(empty.contains(&format!("\"gpu\":{{\"filter\":{zero},\"encode\":{zero}}}")));

        let mut partial = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        partial.stage_mut(STAGE_MUX).mark(10, 25);
        summary.absorb(&partial);
        let json = summary.to_json(1_000, &Metrics::new("test", "test"));
        assert!(json.contains(&format!("\"residence\":{zero}")));
        assert!(json.contains(&format!("\"gpu\":{{\"filter\":{zero},\"encode\":{zero}}}")));
        assert!(json.contains(
            "\"mux\":{\"count\":1,\"min_ns\":15,\"mean_ns\":15,\"max_ns\":15,\"p50_ns\":15,\"p95_ns\":15,\"p99_ns\":15}"
        ));

        let mut derived = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 1);
        derived.stage_mut(STAGE_SRT).mark(30, 40);
        derived.stage_mut(STAGE_MUX).mark(50, 75);
        let mut one = Summary::new(0);
        one.absorb(&derived);
        let json = one.to_json(1_000, &Metrics::new("test", "test"));
        assert!(json.contains(
            "\"residence\":{\"count\":1,\"min_ns\":45,\"mean_ns\":45,\"max_ns\":45,\"p50_ns\":45,\"p95_ns\":45,\"p99_ns\":45}"
        ));
    }
