    use super::*;

    #[test]
    fn dropped_frames_count_every_stage_and_reconnect_is_rtmp_only() {
        let metrics = Metrics::new("test", "test");
        metrics.inc_video_frames_dropped("decode", "overflow");
        metrics.inc_video_frames_dropped("filter", "overflow");
        metrics.inc_video_frames_dropped("encoder", "stale");
        assert_eq!(metrics.dropped_frames_total(), 3);
        metrics.inc_rtmp_reconnects();
        metrics.inc_rtmp_reconnects();
        assert_eq!(metrics.rtmp_reconnects(), 2);
        assert!(!metrics.render().contains("strimserver_queue_depth"));
        assert!(!metrics.render().contains("strimserver_queue_bytes"));
    }

    #[test]
    fn rendered_dropped_frames_equals_the_status_aggregation() {
        let metrics = Metrics::new("test", "test");
        metrics.add_video_frames_dropped("decode", "decode-error", 2);
        metrics.add_video_frames_dropped("filter", "filter-error", 3);
        metrics.add_video_frames_dropped("encoder", "ledger", 5);
        let rendered = metrics.render();
        let line = rendered
            .lines()
            .find(|line| line.starts_with("strimserver_dropped_frames_total "))
            .expect("dropped frames series");
        assert_eq!(
            line,
            format!(
                "strimserver_dropped_frames_total {}",
                metrics.dropped_frames_total()
            )
        );
        assert!(line.ends_with(" 10"), "got {line}");
    }

    #[test]
    fn rendered_reconnect_count_equals_the_status_source() {
        let metrics = Metrics::new("test", "test");
        metrics.inc_rtmp_reconnects();
        metrics.inc_rtmp_reconnects();
        metrics.inc_rtmp_reconnects();
        let rendered = metrics.render();
        let line = rendered
            .lines()
            .find(|line| line.starts_with("strimserver_reconnect_count "))
            .expect("reconnect series");
        assert_eq!(
            line,
            format!(
                "strimserver_reconnect_count {}",
                metrics.rtmp_reconnects()
            )
        );
        assert!(line.ends_with(" 3"), "got {line}");
        assert!(
            !rendered.contains("strimserver_reconnect_count 0"),
            "reconnect gauge must not be stuck at zero: {rendered}"
        );
    }

    #[test]
    fn video_drop_reason_renders_the_actual_label() {
        let metrics = Metrics::new("test", "test");
        metrics.inc_video_frames_dropped("decode", "decode-error");
        let rendered = metrics.render();
        assert!(
            rendered.contains(
                "strimserver_video_frames_dropped_total{stage=\"decode\",reason=\"decode-error\"} 1"
            ),
            "{rendered}"
        );
        assert!(
            !rendered.contains("strimserver_video_frames_dropped_total{stage=\"decode\",reason=\"overflow\"}"),
            "the hard-coded overflow label must be gone: {rendered}"
        );
        assert_eq!(metrics.dropped_frames_total(), 1);
    }

    #[test]
    fn timer_remaining_gauge_renders_the_published_value() {
        let metrics = Metrics::new("test", "test");
        metrics.set_timer_remaining_seconds(42);
        let rendered = metrics.render();
        assert!(
            rendered.contains("strimserver_timer_remaining_seconds 42"),
            "{rendered}"
        );
    }

    #[test]
    fn instance_idle_gauges_render_remaining_and_one_hot_state() {
        let metrics = Metrics::new("test", "test");
        metrics.set_instance_idle_remaining_seconds(1234);
        metrics.set_instance_idle_state("idle_warning");
        let rendered = metrics.render();
        assert!(
            rendered.contains("strimserver_instance_idle_remaining_seconds 1234"),
            "{rendered}"
        );
        for state in IDLE_STATES {
            let expected = if state == "idle_warning" { "1" } else { "0" };
            let line = format!(
                "strimserver_instance_idle_state{{state=\"{state}\"}} {expected}"
            );
            assert!(rendered.contains(&line), "missing {line}: {rendered}");
        }
    }

    #[test]
    fn instance_idle_state_selection_is_one_hot_for_every_state() {
        let metrics = Metrics::new("test", "test");
        for selected in IDLE_STATES {
            metrics.set_instance_idle_state(selected);
            let rendered = metrics.render();
            let ones: Vec<&str> = IDLE_STATES
                .iter()
                .copied()
                .filter(|state| {
                    rendered.contains(&format!(
                        "strimserver_instance_idle_state{{state=\"{state}\"}} 1"
                    ))
                })
                .collect();
            assert_eq!(ones, vec![selected], "selected={selected}");
        }
    }

    #[test]
    fn audio_drop_reasons_render_non_zero() {
        let metrics = Metrics::new("test", "test");
        metrics.inc_audio_frames_dropped("decode");
        metrics.inc_audio_frames_dropped("filter");
        let rendered = metrics.render();
        assert!(
            rendered.contains("strimserver_audio_frames_dropped_total{reason=\"decode\"} 1"),
            "{rendered}"
        );
        assert!(
            rendered.contains("strimserver_audio_frames_dropped_total{reason=\"filter\"} 1"),
            "{rendered}"
        );
    }

    mod srt_metric_tests {
    use super::super::*;

    #[test]
    fn srt_override_and_rejection_reasons_render_non_zero() {
        let metrics = Metrics::new("test", "test");
        metrics.inc_srt_override();
        metrics.inc_srt_rejected("codec");
        metrics.inc_srt_rejected("probe");
        let rendered = metrics.render();
        assert!(rendered.contains("strimserver_srt_override_total 1"), "{rendered}");
        assert!(
            rendered.contains("strimserver_srt_rejected_total{reason=\"codec\"} 1"),
            "{rendered}"
        );
        assert!(
            rendered.contains("strimserver_srt_rejected_total{reason=\"probe\"} 1"),
            "{rendered}"
        );
    }
    }
