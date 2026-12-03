//! Prometheus metric registry (design §12.2).
//!
//! Names, label sets, and types are fixed by §12.2 (`counters` end in `_total`).
//! Values live in atomics; the render path reads them without touching the
//! control state lock, so a slow scrape cannot stall the control thread.
//!
//! Dynamic label sets (`reason`, `task`) are held in small mutexed maps. They
//! are the only locks this module takes; atomics handle every fixed series.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Prometheus text exposition content type (`design §6.2`, §12.2).
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

const HEALTH_STATES: [&str; 4] = ["starting", "ok", "degraded", "failed"];
const SUPERVISOR_STATES: [&str; 4] = ["starting", "healthy", "degraded", "failed"];
const TASK_STATES: [&str; 5] = ["starting", "running", "backoff", "failed", "stopped"];
const VIDEO_SOURCES: [&str; 2] = ["live", "offline"];
const QUEUE_NAMES: [&str; 5] = ["live_video", "filter_video", "audio", "mux_video", "mux_audio"];
const BYTE_QUEUE_NAMES: [&str; 2] = ["mux_video", "mux_audio"];

/// Counter/gauge holder for the fixed series plus a `/metrics` renderer.
pub struct Metrics {
    version: String,
    commit: String,
    process_start_bits: AtomicU64,
    health_status: AtomicU8,
    supervisor_state: AtomicU8,

    srt_connections_total: AtomicU64,
    srt_rejected_streamid: AtomicU64,
    srt_rejected_codec: AtomicU64,
    srt_rejected_probe: AtomicU64,
    srt_override_total: AtomicU64,
    srt_bytes_in_total: AtomicU64,

    video_decoded_live: AtomicU64,
    video_decoded_offline: AtomicU64,
    video_decode_errors_live: AtomicU64,
    video_decode_errors_offline: AtomicU64,
    video_dropped_decode: AtomicU64,
    video_dropped_filter: AtomicU64,
    audio_dropped_reconnect: AtomicU64,
    drop_windows_total: AtomicU64,
    video_frames_encoded_total: AtomicU64,
    audio_frames_encoded_total: AtomicU64,

    rtmp_connected: AtomicU64,
    rtmp_reconnects_total: AtomicU64,
    rtmp_bytes_out_total: AtomicU64,
    rtmp_write_stalls_total: AtomicU64,

    queue_depth: [AtomicU64; 5],
    queue_bytes: [AtomicU64; 2],

    pipeline_discontinuities_total: AtomicU64,

    egress_desired: AtomicU64,
    egress_actual: AtomicU64,
    timer_remaining_seconds: AtomicU64,
    dropped_frames_total: AtomicU64,
    reconnect_count: AtomicU64,

    force_idr: Mutex<BTreeMap<String, u64>>,
    task_restarts: Mutex<BTreeMap<String, u64>>,
    task_state: Mutex<BTreeMap<String, u8>>,
    last_error_timestamp: Mutex<BTreeMap<String, u64>>,
}

impl Metrics {
    /// Construct with `process_start_time_seconds = now`.
    pub fn new(version: impl Into<String>, commit: impl Into<String>) -> Self {
        Self::with_start_time(version, commit, SystemTime::now())
    }

    pub fn with_start_time(
        version: impl Into<String>,
        commit: impl Into<String>,
        started: SystemTime,
    ) -> Self {
        let seconds = started
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        Self {
            version: version.into(),
            commit: commit.into(),
            process_start_bits: AtomicU64::new(seconds.to_bits()),
            health_status: AtomicU8::new(0),
            supervisor_state: AtomicU8::new(0),
            srt_connections_total: AtomicU64::new(0),
            srt_rejected_streamid: AtomicU64::new(0),
            srt_rejected_codec: AtomicU64::new(0),
            srt_rejected_probe: AtomicU64::new(0),
            srt_override_total: AtomicU64::new(0),
            srt_bytes_in_total: AtomicU64::new(0),
            video_decoded_live: AtomicU64::new(0),
            video_decoded_offline: AtomicU64::new(0),
            video_decode_errors_live: AtomicU64::new(0),
            video_decode_errors_offline: AtomicU64::new(0),
            video_dropped_decode: AtomicU64::new(0),
            video_dropped_filter: AtomicU64::new(0),
            audio_dropped_reconnect: AtomicU64::new(0),
            drop_windows_total: AtomicU64::new(0),
            video_frames_encoded_total: AtomicU64::new(0),
            audio_frames_encoded_total: AtomicU64::new(0),
            rtmp_connected: AtomicU64::new(0),
            rtmp_reconnects_total: AtomicU64::new(0),
            rtmp_bytes_out_total: AtomicU64::new(0),
            rtmp_write_stalls_total: AtomicU64::new(0),
            queue_depth: std::array::from_fn(|_| AtomicU64::new(0)),
            queue_bytes: std::array::from_fn(|_| AtomicU64::new(0)),
            pipeline_discontinuities_total: AtomicU64::new(0),
            egress_desired: AtomicU64::new(0),
            egress_actual: AtomicU64::new(0),
            timer_remaining_seconds: AtomicU64::new(0),
            dropped_frames_total: AtomicU64::new(0),
            reconnect_count: AtomicU64::new(0),
            force_idr: Mutex::new(BTreeMap::new()),
            task_restarts: Mutex::new(BTreeMap::new()),
            task_state: Mutex::new(BTreeMap::new()),
            last_error_timestamp: Mutex::new(BTreeMap::new()),
        }
    }

    fn inc(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn add(counter: &AtomicU64, value: u64) {
        counter.fetch_add(value, Ordering::Relaxed);
    }

    fn set(gauge: &AtomicU64, value: u64) {
        gauge.store(value, Ordering::Relaxed);
    }

    // ---- SRT ----

    pub fn inc_srt_connections(&self) {
        Self::inc(&self.srt_connections_total);
    }

    /// `reason` is one of `streamid`, `codec`, `probe`.
    pub fn inc_srt_rejected(&self, reason: &str) {
        match reason {
            "streamid" => Self::inc(&self.srt_rejected_streamid),
            "codec" => Self::inc(&self.srt_rejected_codec),
            "probe" => Self::inc(&self.srt_rejected_probe),
            _ => {}
        }
    }

    pub fn inc_srt_override(&self) {
        Self::inc(&self.srt_override_total);
    }

    pub fn add_srt_bytes_in(&self, bytes: u64) {
        Self::add(&self.srt_bytes_in_total, bytes);
    }

    // ---- video / audio ----

    pub fn inc_video_frames_decoded(&self, source: &str) {
        match source {
            "live" => Self::inc(&self.video_decoded_live),
            "offline" => Self::inc(&self.video_decoded_offline),
            _ => {}
        }
    }

    pub fn inc_video_decode_errors(&self, source: &str) {
        match source {
            "live" => Self::inc(&self.video_decode_errors_live),
            "offline" => Self::inc(&self.video_decode_errors_offline),
            _ => {}
        }
    }

    /// `stage` is `decode` or `filter`; `reason` is always `overflow`.
    pub fn inc_video_frames_dropped(&self, stage: &str, _reason: &str) {
        match stage {
            "decode" => Self::inc(&self.video_dropped_decode),
            "filter" => Self::inc(&self.video_dropped_filter),
            _ => {}
        }
    }

    /// `reason` is `reconnect`.
    pub fn inc_audio_frames_dropped(&self, _reason: &str) {
        Self::inc(&self.audio_dropped_reconnect);
    }

    pub fn inc_drop_windows(&self) {
        Self::inc(&self.drop_windows_total);
    }

    pub fn inc_video_frames_encoded(&self) {
        Self::inc(&self.video_frames_encoded_total);
    }

    pub fn inc_audio_frames_encoded(&self) {
        Self::inc(&self.audio_frames_encoded_total);
    }

    // ---- RTMP ----

    pub fn set_rtmp_connected(&self, connected: bool) {
        Self::set(&self.rtmp_connected, u64::from(connected));
    }

    pub fn inc_rtmp_reconnects(&self) {
        Self::inc(&self.rtmp_reconnects_total);
    }

    pub fn add_rtmp_bytes_out(&self, bytes: u64) {
        Self::add(&self.rtmp_bytes_out_total, bytes);
    }

    pub fn inc_rtmp_write_stalls(&self) {
        Self::inc(&self.rtmp_write_stalls_total);
    }

    // ---- queues ----

    pub fn set_queue_depth(&self, queue: &str, depth: u64) {
        if let Some(index) = QUEUE_NAMES.iter().position(|name| *name == queue) {
            Self::set(&self.queue_depth[index], depth);
        }
    }

    pub fn set_queue_bytes(&self, queue: &str, bytes: u64) {
        if let Some(index) = BYTE_QUEUE_NAMES.iter().position(|name| *name == queue) {
            Self::set(&self.queue_bytes[index], bytes);
        }
    }

    // ---- pipeline ----

    pub fn inc_pipeline_discontinuities(&self) {
        Self::inc(&self.pipeline_discontinuities_total);
    }

    pub fn inc_force_idr(&self, reason: &str) {
        let mut map = self
            .force_idr
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *map.entry(reason.to_owned()).or_insert(0) += 1;
    }

    // ---- supervisor / control ----

    pub fn inc_task_restarts(&self, task: &str) {
        let mut map = self
            .task_restarts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *map.entry(task.to_owned()).or_insert(0) += 1;
    }

    pub fn set_task_state(&self, task: &str, state: &str) {
        let Some(index) = TASK_STATES.iter().position(|name| *name == state) else {
            return;
        };
        let mut map = self
            .task_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(task.to_owned(), index as u8);
    }

    pub fn set_last_error_timestamp(&self, task: &str, at: SystemTime) {
        let seconds = at
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut map = self
            .last_error_timestamp
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(task.to_owned(), seconds);
    }

    pub fn set_health_status(&self, status: &str) {
        if let Some(index) = HEALTH_STATES.iter().position(|name| *name == status) {
            self.health_status.store(index as u8, Ordering::Relaxed);
        }
    }

    pub fn set_supervisor_state(&self, state: &str) {
        if let Some(index) = SUPERVISOR_STATES.iter().position(|name| *name == state) {
            self.supervisor_state.store(index as u8, Ordering::Relaxed);
        }
    }

    pub fn set_egress_desired(&self, running: bool) {
        Self::set(&self.egress_desired, u64::from(running));
    }

    pub fn set_egress_actual(&self, running: bool) {
        Self::set(&self.egress_actual, u64::from(running));
    }

    pub fn set_timer_remaining_seconds(&self, remaining: u64) {
        Self::set(&self.timer_remaining_seconds, remaining);
    }

    pub fn inc_dropped_frames_total(&self) {
        Self::inc(&self.dropped_frames_total);
    }

    pub fn set_reconnect_count(&self, count: u64) {
        Self::set(&self.reconnect_count, count);
    }

    // ---- rendering ----

    /// Render the §12.2 registry as Prometheus text. Reads atomics and takes
    /// only this module's label-map locks, never the control state lock.
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(4096);

        header(&mut out, "strimserver_build_info", "gauge", "Build version and commit");
        sample(
            &mut out,
            "strimserver_build_info",
            &[("version", &self.version), ("commit", &self.commit)],
            "1",
        );

        header(
            &mut out,
            "strimserver_process_start_time_seconds",
            "gauge",
            "Process start time since Unix epoch",
        );
        let start = f64::from_bits(self.process_start_bits.load(Ordering::Relaxed));
        sample(
            &mut out,
            "strimserver_process_start_time_seconds",
            &[],
            &format!("{start}"),
        );

        header(&mut out, "strimserver_health_status", "gauge", "Current health status");
        let health = self.health_status.load(Ordering::Relaxed) as usize;
        for (index, status) in HEALTH_STATES.iter().enumerate() {
            sample(
                &mut out,
                "strimserver_health_status",
                &[("status", status)],
                if index == health { "1" } else { "0" },
            );
        }

        header(
            &mut out,
            "strimserver_supervisor_state",
            "gauge",
            "Current supervisor state",
        );
        let supervisor = self.supervisor_state.load(Ordering::Relaxed) as usize;
        for (index, state) in SUPERVISOR_STATES.iter().enumerate() {
            sample(
                &mut out,
                "strimserver_supervisor_state",
                &[("state", state)],
                if index == supervisor { "1" } else { "0" },
            );
        }

        counter_header(&mut out, "strimserver_srt_connections_total", "SRT connections accepted");
        sample(
            &mut out,
            "strimserver_srt_connections_total",
            &[],
            &self.srt_connections_total.load(Ordering::Relaxed).to_string(),
        );

        counter_header(
            &mut out,
            "strimserver_srt_rejected_total",
            "SRT publishers rejected by reason",
        );
        for (reason, counter) in [
            ("streamid", &self.srt_rejected_streamid),
            ("codec", &self.srt_rejected_codec),
            ("probe", &self.srt_rejected_probe),
        ] {
            sample(
                &mut out,
                "strimserver_srt_rejected_total",
                &[("reason", reason)],
                &counter.load(Ordering::Relaxed).to_string(),
            );
        }

        counter_header(&mut out, "strimserver_srt_override_total", "SRT publisher overrides");
        sample(
            &mut out,
            "strimserver_srt_override_total",
            &[],
            &self.srt_override_total.load(Ordering::Relaxed).to_string(),
        );

        counter_header(&mut out, "strimserver_srt_bytes_in_total", "SRT bytes received");
        sample(
            &mut out,
            "strimserver_srt_bytes_in_total",
            &[],
            &self.srt_bytes_in_total.load(Ordering::Relaxed).to_string(),
        );

        counter_header(
            &mut out,
            "strimserver_video_frames_decoded_total",
            "Video frames decoded by source",
        );
        for (source, counter) in [
            ("live", &self.video_decoded_live),
            ("offline", &self.video_decoded_offline),
        ] {
            sample(
                &mut out,
                "strimserver_video_frames_decoded_total",
                &[("source", source)],
                &counter.load(Ordering::Relaxed).to_string(),
            );
        }

        counter_header(
            &mut out,
            "strimserver_video_decode_errors_total",
            "Video decode errors by source",
        );
        for (source, counter) in [
            ("live", &self.video_decode_errors_live),
            ("offline", &self.video_decode_errors_offline),
        ] {
            sample(
                &mut out,
                "strimserver_video_decode_errors_total",
                &[("source", source)],
                &counter.load(Ordering::Relaxed).to_string(),
            );
        }

        counter_header(
            &mut out,
            "strimserver_video_frames_dropped_total",
            "Video frames dropped before encode",
        );
        for (stage, counter) in [
            ("decode", &self.video_dropped_decode),
            ("filter", &self.video_dropped_filter),
        ] {
            sample(
                &mut out,
                "strimserver_video_frames_dropped_total",
                &[("stage", stage), ("reason", "overflow")],
                &counter.load(Ordering::Relaxed).to_string(),
            );
        }

        counter_header(
            &mut out,
            "strimserver_audio_frames_dropped_total",
            "Audio frames dropped by reason",
        );
        sample(
            &mut out,
            "strimserver_audio_frames_dropped_total",
            &[("reason", "reconnect")],
            &self.audio_dropped_reconnect.load(Ordering::Relaxed).to_string(),
        );

        counter_header(&mut out, "strimserver_drop_windows_total", "Drop-IDR windows");
        sample(
            &mut out,
            "strimserver_drop_windows_total",
            &[],
            &self.drop_windows_total.load(Ordering::Relaxed).to_string(),
        );

        counter_header(
            &mut out,
            "strimserver_video_frames_encoded_total",
            "Video frames encoded",
        );
        sample(
            &mut out,
            "strimserver_video_frames_encoded_total",
            &[],
            &self.video_frames_encoded_total.load(Ordering::Relaxed).to_string(),
        );

        counter_header(
            &mut out,
            "strimserver_audio_frames_encoded_total",
            "Audio frames encoded",
        );
        sample(
            &mut out,
            "strimserver_audio_frames_encoded_total",
            &[],
            &self.audio_frames_encoded_total.load(Ordering::Relaxed).to_string(),
        );

        header(&mut out, "strimserver_rtmp_connected", "gauge", "RTMP connected (1) or not (0)");
        sample(
            &mut out,
            "strimserver_rtmp_connected",
            &[],
            &self.rtmp_connected.load(Ordering::Relaxed).to_string(),
        );

        counter_header(&mut out, "strimserver_rtmp_reconnects_total", "RTMP reconnects");
        sample(
            &mut out,
            "strimserver_rtmp_reconnects_total",
            &[],
            &self.rtmp_reconnects_total.load(Ordering::Relaxed).to_string(),
        );

        counter_header(&mut out, "strimserver_rtmp_bytes_out_total", "RTMP bytes written");
        sample(
            &mut out,
            "strimserver_rtmp_bytes_out_total",
            &[],
            &self.rtmp_bytes_out_total.load(Ordering::Relaxed).to_string(),
        );

        counter_header(
            &mut out,
            "strimserver_rtmp_write_stalls_total",
            "RTMP write stalls",
        );
        sample(
            &mut out,
            "strimserver_rtmp_write_stalls_total",
            &[],
            &self.rtmp_write_stalls_total.load(Ordering::Relaxed).to_string(),
        );

        header(&mut out, "strimserver_queue_depth", "gauge", "Pipeline queue depth");
        for (index, queue) in QUEUE_NAMES.iter().enumerate() {
            sample(
                &mut out,
                "strimserver_queue_depth",
                &[("queue", queue)],
                &self.queue_depth[index].load(Ordering::Relaxed).to_string(),
            );
        }

        header(&mut out, "strimserver_queue_bytes", "gauge", "Mux queue bytes");
        for (index, queue) in BYTE_QUEUE_NAMES.iter().enumerate() {
            sample(
                &mut out,
                "strimserver_queue_bytes",
                &[("queue", queue)],
                &self.queue_bytes[index].load(Ordering::Relaxed).to_string(),
            );
        }

        counter_header(
            &mut out,
            "strimserver_pipeline_discontinuities_total",
            "Pipeline discontinuities",
        );
        sample(
            &mut out,
            "strimserver_pipeline_discontinuities_total",
            &[],
            &self
                .pipeline_discontinuities_total
                .load(Ordering::Relaxed)
                .to_string(),
        );

        counter_header(&mut out, "strimserver_force_idr_total", "Force-IDR requests by reason");
        {
            let map = self
                .force_idr
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (reason, value) in map.iter() {
                sample(
                    &mut out,
                    "strimserver_force_idr_total",
                    &[("reason", reason)],
                    &value.to_string(),
                );
            }
        }

        counter_header(&mut out, "strimserver_task_restarts_total", "Task restarts");
        {
            let map = self
                .task_restarts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (task, value) in map.iter() {
                sample(
                    &mut out,
                    "strimserver_task_restarts_total",
                    &[("task", task)],
                    &value.to_string(),
                );
            }
        }

        header(&mut out, "strimserver_task_state", "gauge", "Task state (1 for current)");
        {
            let map = self
                .task_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (task, current) in map.iter() {
                for (index, state) in TASK_STATES.iter().enumerate() {
                    sample(
                        &mut out,
                        "strimserver_task_state",
                        &[("task", task), ("state", state)],
                        if index == *current as usize { "1" } else { "0" },
                    );
                }
            }
        }

        header(&mut out, "strimserver_egress_desired", "gauge", "Desired egress (1 running)");
        sample(
            &mut out,
            "strimserver_egress_desired",
            &[],
            &self.egress_desired.load(Ordering::Relaxed).to_string(),
        );

        header(&mut out, "strimserver_egress_actual", "gauge", "Actual egress (1 running)");
        sample(
            &mut out,
            "strimserver_egress_actual",
            &[],
            &self.egress_actual.load(Ordering::Relaxed).to_string(),
        );

        header(
            &mut out,
            "strimserver_timer_remaining_seconds",
            "gauge",
            "Timer remaining seconds",
        );
        sample(
            &mut out,
            "strimserver_timer_remaining_seconds",
            &[],
            &self.timer_remaining_seconds.load(Ordering::Relaxed).to_string(),
        );

        header(
            &mut out,
            "strimserver_last_error_timestamp_seconds",
            "gauge",
            "Last error time per task",
        );
        {
            let map = self
                .last_error_timestamp
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (task, value) in map.iter() {
                sample(
                    &mut out,
                    "strimserver_last_error_timestamp_seconds",
                    &[("task", task)],
                    &value.to_string(),
                );
            }
        }

        counter_header(
            &mut out,
            "strimserver_dropped_frames_total",
            "Aggregate dropped frames (for /status)",
        );
        sample(
            &mut out,
            "strimserver_dropped_frames_total",
            &[],
            &self.dropped_frames_total.load(Ordering::Relaxed).to_string(),
        );

        header(
            &mut out,
            "strimserver_reconnect_count",
            "gauge",
            "Reconnect count (for /status)",
        );
        sample(
            &mut out,
            "strimserver_reconnect_count",
            &[],
            &self.reconnect_count.load(Ordering::Relaxed).to_string(),
        );

        out
    }
}

fn header(out: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

fn counter_header(out: &mut String, name: &str, help: &str) {
    header(out, name, "counter", help);
}

fn sample(out: &mut String, name: &str, labels: &[(&str, &str)], value: &str) {
    let _ = write!(out, "{name}");
    if !labels.is_empty() {
        let _ = write!(out, "{{");
        for (index, (label, value)) in labels.iter().enumerate() {
            if index > 0 {
                let _ = write!(out, ",");
            }
            let escaped = escape_label_value(value);
            let _ = write!(out, "{label}=\"{escaped}\"");
        }
        let _ = write!(out, "}}");
    }
    let _ = writeln!(out, " {value}");
}

fn escape_label_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            other => escaped.push(other),
        }
    }
    escaped
}
