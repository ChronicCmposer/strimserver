use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

const HEALTH_STATES: [&str; 4] = ["starting", "ok", "degraded", "failed"];
const SUPERVISOR_STATES: [&str; 4] = ["starting", "healthy", "degraded", "failed"];
const TASK_STATES: [&str; 5] = ["starting", "running", "backoff", "failed", "stopped"];
const IDLE_STATES: [&str; 6] = [
    "auto_terminate_disabled",
    "egress_running",
    "boot_grace",
    "idle_below_warning",
    "idle_warning",
    "termination_pending",
];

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
    video_dropped: Mutex<BTreeMap<(String, String), u64>>,
    audio_dropped: Mutex<BTreeMap<String, u64>>,
    drop_windows_total: AtomicU64,
    video_frames_encoded_total: AtomicU64,
    audio_frames_encoded_total: AtomicU64,
    audio_liveness_stalls_total: AtomicU64,

    rtmp_connected: AtomicU64,
    rtmp_reconnects_total: AtomicU64,
    rtmp_bytes_out_total: AtomicU64,
    rtmp_write_stalls_total: AtomicU64,

    pipeline_discontinuities_total: AtomicU64,

    egress_desired: AtomicU64,
    egress_actual: AtomicU64,
    timer_remaining_seconds: AtomicU64,
    instance_idle_remaining_seconds: AtomicU64,
    instance_idle_state: AtomicU8,

    force_idr: Mutex<BTreeMap<String, u64>>,
    task_restarts: Mutex<BTreeMap<String, u64>>,
    task_state: Mutex<BTreeMap<String, u8>>,
    last_error_timestamp: Mutex<BTreeMap<String, u64>>,

    telemetry_disk_queue_depth: AtomicU64,
    telemetry_disk_overflow_blocks: AtomicU64,
    telemetry_sse_events_dropped: AtomicU64,
    telemetry_egress_bitrate_bps: AtomicU64,
    telemetry_stage_events: Mutex<BTreeMap<String, u64>>,
    srt_snapshot: [AtomicU64; SRT_SNAPSHOT_FIELDS.len()],
    rtmp_tcp: [AtomicU64; RTMP_TCP_FIELDS.len()],
}

pub const SRT_SNAPSHOT_FIELDS: &[(&str, &str, &str)] = &[
    ("ms_rtt", "gauge", "SRT smoothed round-trip time (ms)"),
    ("mbps_bandwidth", "gauge", "SRT estimated bandwidth (milli-Mbps)"),
    ("mbps_recv_rate", "gauge", "SRT receive rate (milli-Mbps)"),
    ("pkt_flight_size", "gauge", "SRT packets in flight"),
    ("byte_avail_rcv_buf", "gauge", "SRT receiver available buffer bytes"),
    ("byte_rcv_buf", "gauge", "SRT receiver buffer bytes"),
    ("ms_rcv_buf", "gauge", "SRT receiver buffer time (ms)"),
    ("ms_rcv_tsbpd_delay", "gauge", "SRT receiver TSBPD delay (ms)"),
    ("pkt_recv_total", "counter", "SRT packets received"),
    ("pkt_rcv_loss_total", "counter", "SRT packets lost"),
    ("pkt_retrans_total", "counter", "SRT sender-side retransmissions (zero on a receiver)"),
    ("byte_recv_total", "counter", "SRT bytes received on the session"),
    ("byte_rcv_loss_total", "counter", "SRT bytes lost"),
];

pub const RTMP_TCP_FIELDS: &[(&str, &str, &str)] = &[
    ("rtt_us", "gauge", "RTMP TCP smoothed RTT (us)"),
    ("rttvar_us", "gauge", "RTMP TCP RTT variance (us)"),
    ("min_rtt_us", "gauge", "RTMP TCP minimum RTT (us)"),
    ("snd_cwnd", "gauge", "RTMP TCP congestion window"),
    ("snd_ssthresh", "gauge", "RTMP TCP slow-start threshold"),
    ("unacked", "gauge", "RTMP TCP unacknowledged packets"),
    ("retransmits", "gauge", "RTMP TCP current retransmits"),
    ("total_retrans", "counter", "RTMP TCP total retransmissions"),
    ("sndbuf", "gauge", "RTMP TCP send buffer bytes"),
    ("notsent_bytes", "gauge", "RTMP TCP not-sent bytes"),
    ("rcv_space", "gauge", "RTMP TCP receive space bytes"),
    ("segs_out", "counter", "RTMP TCP segments sent"),
    ("bytes_acked", "counter", "RTMP TCP bytes acknowledged"),
    ("delivery_rate", "gauge", "RTMP TCP delivery rate bytes/s"),
];

impl Metrics {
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
            video_dropped: Mutex::new(BTreeMap::new()),
            audio_dropped: Mutex::new(BTreeMap::new()),
            drop_windows_total: AtomicU64::new(0),
            video_frames_encoded_total: AtomicU64::new(0),
            audio_frames_encoded_total: AtomicU64::new(0),
            audio_liveness_stalls_total: AtomicU64::new(0),
            rtmp_connected: AtomicU64::new(0),
            rtmp_reconnects_total: AtomicU64::new(0),
            rtmp_bytes_out_total: AtomicU64::new(0),
            rtmp_write_stalls_total: AtomicU64::new(0),
            pipeline_discontinuities_total: AtomicU64::new(0),
            egress_desired: AtomicU64::new(0),
            egress_actual: AtomicU64::new(0),
            timer_remaining_seconds: AtomicU64::new(0),
            instance_idle_remaining_seconds: AtomicU64::new(0),
            instance_idle_state: AtomicU8::new(0),
            force_idr: Mutex::new(BTreeMap::new()),
            task_restarts: Mutex::new(BTreeMap::new()),
            task_state: Mutex::new(BTreeMap::new()),
            last_error_timestamp: Mutex::new(BTreeMap::new()),
            telemetry_disk_queue_depth: AtomicU64::new(0),
            telemetry_disk_overflow_blocks: AtomicU64::new(0),
            telemetry_sse_events_dropped: AtomicU64::new(0),
            telemetry_egress_bitrate_bps: AtomicU64::new(0),
            telemetry_stage_events: Mutex::new(BTreeMap::new()),
            srt_snapshot: std::array::from_fn(|_| AtomicU64::new(0)),
            rtmp_tcp: std::array::from_fn(|_| AtomicU64::new(0)),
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

    pub fn inc_srt_connections(&self) {
        Self::inc(&self.srt_connections_total);
    }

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

    pub fn inc_video_frames_dropped(&self, stage: &str, reason: &str) {
        self.add_video_frames_dropped(stage, reason, 1);
    }

    pub fn add_video_frames_dropped(&self, stage: &str, reason: &str, count: u64) {
        if count == 0 {
            return;
        }
        let mut map = self
            .video_dropped
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *map.entry((stage.to_owned(), reason.to_owned())).or_insert(0) += count;
    }

    pub fn dropped_frames_total(&self) -> u64 {
        let map = self
            .video_dropped
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.values().copied().sum()
    }

    pub fn rtmp_reconnects(&self) -> u64 {
        self.rtmp_reconnects_total.load(Ordering::Relaxed)
    }

    pub fn video_frames_encoded(&self) -> u64 {
        self.video_frames_encoded_total.load(Ordering::Relaxed)
    }

    pub fn audio_frames_encoded(&self) -> u64 {
        self.audio_frames_encoded_total.load(Ordering::Relaxed)
    }

    pub fn inc_audio_frames_dropped(&self, reason: &str) {
        let mut map = self
            .audio_dropped
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *map.entry(reason.to_owned()).or_insert(0) += 1;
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

    pub fn inc_audio_liveness_stalls(&self) {
        Self::inc(&self.audio_liveness_stalls_total);
    }

    pub fn audio_liveness_stalls(&self) -> u64 {
        self.audio_liveness_stalls_total.load(Ordering::Relaxed)
    }

    pub fn pipeline_discontinuities(&self) -> u64 {
        self.pipeline_discontinuities_total.load(Ordering::Relaxed)
    }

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

    pub fn set_instance_idle_remaining_seconds(&self, remaining: u64) {
        Self::set(&self.instance_idle_remaining_seconds, remaining);
    }

    pub fn set_instance_idle_state(&self, state: &str) {
        let index = IDLE_STATES
            .iter()
            .position(|candidate| *candidate == state)
            .unwrap_or(0);
        self.instance_idle_state.store(index as u8, Ordering::Relaxed);
    }

    pub fn set_telemetry_disk_queue_depth(&self, depth: u64) {
        Self::set(&self.telemetry_disk_queue_depth, depth);
    }

    pub fn set_telemetry_disk_overflow_blocks(&self, blocks: u64) {
        Self::set(&self.telemetry_disk_overflow_blocks, blocks);
    }

    pub fn set_telemetry_sse_events_dropped(&self, dropped: u64) {
        Self::set(&self.telemetry_sse_events_dropped, dropped);
    }

    pub fn set_telemetry_egress_bitrate_bps(&self, bitrate: u64) {
        Self::set(&self.telemetry_egress_bitrate_bps, bitrate);
    }

    pub fn inc_telemetry_stage_event(&self, stage: &str) {
        let mut map = self
            .telemetry_stage_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *map.entry(stage.to_owned()).or_insert(0) += 1;
    }

    pub fn set_srt_snapshot(&self, values: &[u64]) {
        for (slot, value) in self.srt_snapshot.iter().zip(values) {
            slot.store(*value, Ordering::Relaxed);
        }
    }

    pub fn set_rtmp_tcp(&self, values: &[u64]) {
        for (slot, value) in self.rtmp_tcp.iter().zip(values) {
            slot.store(*value, Ordering::Relaxed);
        }
    }

    pub fn srt_snapshot_values(&self) -> Vec<u64> {
        self.srt_snapshot
            .iter()
            .map(|slot| slot.load(Ordering::Relaxed))
            .collect()
    }

    pub fn rtmp_tcp_values(&self) -> Vec<u64> {
        self.rtmp_tcp
            .iter()
            .map(|slot| slot.load(Ordering::Relaxed))
            .collect()
    }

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
        {
            let map = self
                .video_dropped
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for ((stage, reason), value) in map.iter() {
                sample(
                    &mut out,
                    "strimserver_video_frames_dropped_total",
                    &[("stage", stage), ("reason", reason)],
                    &value.to_string(),
                );
            }
        }

        counter_header(
            &mut out,
            "strimserver_audio_frames_dropped_total",
            "Audio frames dropped by reason",
        );
        {
            let map = self
                .audio_dropped
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (reason, value) in map.iter() {
                sample(
                    &mut out,
                    "strimserver_audio_frames_dropped_total",
                    &[("reason", reason)],
                    &value.to_string(),
                );
            }
        }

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

        counter_header(
            &mut out,
            "strimserver_audio_liveness_stalls_total",
            "Audio liveness stall episodes (audio vanished while media advanced)",
        );
        sample(
            &mut out,
            "strimserver_audio_liveness_stalls_total",
            &[],
            &self.audio_liveness_stalls_total.load(Ordering::Relaxed).to_string(),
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
            "strimserver_instance_idle_remaining_seconds",
            "gauge",
            "Current instance idle countdown to termination (seconds)",
        );
        sample(
            &mut out,
            "strimserver_instance_idle_remaining_seconds",
            &[],
            &self
                .instance_idle_remaining_seconds
                .load(Ordering::Relaxed)
                .to_string(),
        );

        header(
            &mut out,
            "strimserver_instance_idle_state",
            "gauge",
            "Current instance idle state (1 for current)",
        );
        let idle_state = self.instance_idle_state.load(Ordering::Relaxed) as usize;
        for (index, state) in IDLE_STATES.iter().enumerate() {
            sample(
                &mut out,
                "strimserver_instance_idle_state",
                &[("state", state)],
                if index == idle_state { "1" } else { "0" },
            );
        }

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
            "Aggregate dropped frames (the same value /status reports)",
        );
        sample(
            &mut out,
            "strimserver_dropped_frames_total",
            &[],
            &self.dropped_frames_total().to_string(),
        );

        header(
            &mut out,
            "strimserver_reconnect_count",
            "gauge",
            "Reconnect count (the same value /status reports)",
        );
        sample(
            &mut out,
            "strimserver_reconnect_count",
            &[],
            &self.rtmp_reconnects().to_string(),
        );

        header(
            &mut out,
            "strimserver_telemetry_disk_queue_depth",
            "gauge",
            "Pending media->writer trace records",
        );
        sample(
            &mut out,
            "strimserver_telemetry_disk_queue_depth",
            &[],
            &self.telemetry_disk_queue_depth.load(Ordering::Relaxed).to_string(),
        );

        counter_header(
            &mut out,
            "strimserver_telemetry_disk_overflow_blocks_total",
            "Times the media thread blocked on a full telemetry queue",
        );
        sample(
            &mut out,
            "strimserver_telemetry_disk_overflow_blocks_total",
            &[],
            &self
                .telemetry_disk_overflow_blocks
                .load(Ordering::Relaxed)
                .to_string(),
        );

        counter_header(
            &mut out,
            "strimserver_telemetry_sse_events_dropped_total",
            "SSE telemetry events dropped by the bounded bus",
        );
        sample(
            &mut out,
            "strimserver_telemetry_sse_events_dropped_total",
            &[],
            &self
                .telemetry_sse_events_dropped
                .load(Ordering::Relaxed)
                .to_string(),
        );

        counter_header(
            &mut out,
            "strimserver_telemetry_stage_events_total",
            "Completed per-stage telemetry events",
        );
        {
            let map = self
                .telemetry_stage_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (stage, value) in map.iter() {
                sample(
                    &mut out,
                    "strimserver_telemetry_stage_events_total",
                    &[("stage", stage)],
                    &value.to_string(),
                );
            }
        }

        header(
            &mut out,
            "strimserver_telemetry_egress_bitrate_bps",
            "gauge",
            "Derived RTMP egress bitrate (bits/s)",
        );
        sample(
            &mut out,
            "strimserver_telemetry_egress_bitrate_bps",
            &[],
            &self
                .telemetry_egress_bitrate_bps
                .load(Ordering::Relaxed)
                .to_string(),
        );

        for (index, (name, kind, help)) in SRT_SNAPSHOT_FIELDS.iter().enumerate() {
            let metric = format!("strimserver_srt_snapshot_{name}");
            header(&mut out, &metric, kind, help);
            sample(
                &mut out,
                &metric,
                &[],
                &self.srt_snapshot[index].load(Ordering::Relaxed).to_string(),
            );
        }

        for (index, (name, kind, help)) in RTMP_TCP_FIELDS.iter().enumerate() {
            let metric = format!("strimserver_rtmp_tcp_{name}");
            header(&mut out, &metric, kind, help);
            sample(
                &mut out,
                &metric,
                &[],
                &self.rtmp_tcp[index].load(Ordering::Relaxed).to_string(),
            );
        }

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

#[cfg(test)]
mod tests {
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
}

#[cfg(test)]
mod srt_metric_tests {
    use super::*;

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
