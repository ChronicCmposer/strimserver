pub mod bitrate;
pub mod duration;
pub mod envfile;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use crate::secret::SecretString;

pub use bitrate::{parse_bitrate, BitrateError};
pub use duration::{parse_go_duration, parse_timer_duration, DurationError};
pub use envfile::{load_env_file, parse_env_file, EnvFileError};

pub const DEFAULT_ENV_FILE: &str = "/strimserver.env";
pub const DEFAULT_SRT_PASSPHRASE_FILE: &str = "/run/secrets/srt-passphrase";
pub const DEFAULT_CONTROLLER_TLS_CERT_FILE: &str = "/run/secrets/tls/server.crt";
pub const DEFAULT_CONTROLLER_TLS_KEY_FILE: &str = "/run/secrets/tls/server.key";
pub const DEFAULT_CONTROLLER_TLS_CA_FILE: &str = "/run/secrets/tls/ca.crt";
pub const DEFAULT_INGEST_CREDENTIAL_CLIENT_CNS: &str = "streamer-mac";
pub const DEFAULT_SRT_LATENCY_FLOOR_MS: u32 = 20;
pub const DEFAULT_UDP_PROBE_PORT: u16 = 9001;
pub const DEFAULT_LATENCY_FORMULA_MULTIPLIER: u32 = 4;
pub const DEFAULT_LATENCY_FORMULA_OFFSET_MS: u32 = 20;
pub const DEFAULT_LATENCY_FORMULA_MIN_MS: u32 = 60;
pub const DEFAULT_LATENCY_FORMULA_MAX_MS: u32 = 1000;
pub const DEFAULT_OFFLINE_FILE: &str = "/video-files/strimserver-offline-2160p60.mp4";
pub const DEFAULT_TELEMETRY_CLOCK_ANCHOR_SECONDS: u64 = 10;
pub const DEFAULT_TELEMETRY_CLOCK_STEP_WARN_MS: u64 = 500;
pub const DEFAULT_OBS_SEI_UUID: &str = "73747269-6d73-6572-7665-720000000001";
pub const DEFAULT_EGRESS_VIDEO_BITRATE: u64 = 2_500_000;
pub const DEFAULT_EGRESS_AUDIO_BITRATE: u64 = 160_000;
pub const DEFAULT_INSTANCE_IDLE_GRACE: Duration = Duration::from_secs(600);
pub const DEFAULT_INSTANCE_IDLE_WARN: Duration = Duration::from_secs(1_200);
pub const DEFAULT_INSTANCE_IDLE_TERMINATE: Duration = Duration::from_secs(1_800);
pub const DEFAULT_INSTANCE_IDLE_TERMINATION_GRACE: Duration = Duration::from_secs(60);
pub const MAX_INSTANCE_IDLE_DURATION: Duration = Duration::from_secs(604_800);

const NVENC_PRESETS: &[&str] = &[
    "p1", "p2", "p3", "p4", "p5", "p6", "p7", "fast", "medium", "slow", "hq", "ll", "llhq", "llhp",
    "lossless", "losslesshp",
];
const NVENC_TUNES: &[&str] = &["hq", "ll", "ull", "lossless"];
const NVENC_MULTIPASS: &[&str] = &["disabled", "qres", "fullres"];

const IGNORED_VARS: &[&str] = &[
    "CONTAINERD_SOCKET",
    "CONTAINERD_NAMESPACE",
    "STRIMSERVER_HOST_ROOT",
    "MEDIAMTX_CONTAINER_ID",
    "MEDIAMTX_SNAPSHOT_ID",
    "MEDIAMTX_IMAGE_NAME",
    "MEDIAMTX_LOG_FILE",
    "NORMALIZE_CONTAINER_ID",
    "NORMALIZE_SNAPSHOT_ID",
    "NORMALIZE_LOG_FILE",
    "EGRESS_CONTAINER_ID",
    "SINGLE_STAGE_EGRESS_CONTAINER_ID",
    "EGRESS_SNAPSHOT_ID",
    "EGRESS_LOG_FILE",
    "FFMPEG_IMAGE_NAME",
    "MEDIAMTX_NICE",
    "MEDIAMTX_CONFIG_TEMPLATE",
    "STRIMSERVER_RTSP_PORT",
    "NORMALIZED_MPEGTS_SOCKET",
    "MEDIAMTX_READ_TIMEOUT_DURATION",
    "EGRESS_TIMEOUT_FILE",
    "CONTROLLER_INFLIGHT_TIMEOUT",
    "CONTROLLER_SHUTDOWN_TIMEOUT",
    "WEBSOCKET_WRITE_TIMEOUT",
];

const NORMALIZED_BITRATE_VARS: &[&str] = &[
    "NORMALIZED_VIDEO_BITRATE",
    "NORMALIZED_VIDEO_MAXRATE",
    "NORMALIZED_VIDEO_MINRATE",
    "NORMALIZED_VIDEO_BUFSIZE",
    "NORMALIZED_AUDIO_BITRATE",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub variable: Option<String>,
    pub message: String,
}

impl ConfigError {
    pub fn new(variable: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            variable: Some(variable.into()),
            message: message.into(),
        }
    }

    pub fn message(message: impl Into<String>) -> Self {
        Self {
            variable: None,
            message: message.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.variable {
            Some(variable) => write!(f, "{variable}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigErrors {
    errors: Vec<ConfigError>,
}

impl ConfigErrors {
    pub fn new() -> Self {
        Self { errors: Vec::new() }
    }

    pub fn single(error: ConfigError) -> Self {
        Self {
            errors: vec![error],
        }
    }

    pub fn push(&mut self, error: ConfigError) {
        self.errors.push(error);
    }

    pub fn extend(&mut self, other: ConfigErrors) {
        self.errors.extend(other.errors);
    }

    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn len(&self) -> usize {
        self.errors.len()
    }

    pub fn errors(&self) -> &[ConfigError] {
        &self.errors
    }

    pub fn into_vec(self) -> Vec<ConfigError> {
        self.errors
    }
}

impl fmt::Display for ConfigErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.errors.iter().enumerate() {
            if index > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigErrors {}

pub struct Config {
    pub controller_http_port: u16,
    pub controller_bind_addr: IpAddr,
    pub controller_auth_token: Option<String>,
    pub controller_tls_cert_file: PathBuf,
    pub controller_tls_key_file: PathBuf,
    pub controller_tls_ca_file: PathBuf,
    pub controller_reconcile_interval: Duration,
    pub controller_actions_buffer_size: u8,

    pub ingest_credential_client_cns: Vec<String>,

    pub stream_target_duration: Duration,
    pub stream_target_duration_secs: u64,

    pub ffmpeg_nice: i32,
    pub ffmpeg_log_level: String,
    pub scaled_video_height_pixels: u32,
    pub egress_video_bitrate: u64,
    pub egress_video_maxrate: u64,
    pub egress_video_minrate: u64,
    pub egress_video_bufsize: u64,
    pub egress_audio_bitrate: u64,

    pub egress_nvenc_preset: String,
    pub egress_nvenc_tune: String,
    pub egress_nvenc_gop: u32,
    pub egress_nvenc_bframes: u8,
    pub egress_nvenc_multipass: String,
    pub egress_nvenc_spatial_aq: bool,
    pub egress_nvenc_aq_strength: u8,
    pub egress_nvenc_temporal_aq: bool,

    pub srt_port: u16,
    pub srt_latency_ms: u32,
    pub srt_latency_floor_ms: u32,
    pub udp_probe_port: u16,
    pub latency_formula_multiplier: u32,
    pub latency_formula_offset_ms: u32,
    pub latency_formula_min_ms: u32,
    pub latency_formula_max_ms: u32,
    pub srt_publish_passphrase: SecretString,
    pub srt_publish_passphrase_file: PathBuf,

    pub rtmp_write_stall_ms: u64,

    pub telemetry_dir: PathBuf,
    pub telemetry_rotate_seconds: u64,
    pub telemetry_file_max_bytes: u64,
    pub telemetry_compress: bool,
    pub telemetry_summary_seconds: u64,
    pub telemetry_buffer_seconds: u64,
    pub telemetry_sse_max_clients: u32,
    pub telemetry_clock_anchor_seconds: u64,
    pub telemetry_clock_step_warn_ms: u64,
    pub obs_sei_uuid: String,

    pub twitch_ingest_server: String,
    pub twitch_stream_key: SecretString,
    pub bandwidth_test: bool,

    pub offline_file: PathBuf,

    pub instance_idle_grace: Duration,
    pub instance_idle_warn: Duration,
    pub instance_idle_terminate: Duration,
    pub instance_idle_termination_grace: Duration,

    pub env_file: PathBuf,
    pub warnings: Vec<String>,
    present: HashSet<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            controller_http_port: 4000,
            controller_bind_addr: IpAddr::from([0, 0, 0, 0]),
            controller_auth_token: None,
            controller_tls_cert_file: PathBuf::from(DEFAULT_CONTROLLER_TLS_CERT_FILE),
            controller_tls_key_file: PathBuf::from(DEFAULT_CONTROLLER_TLS_KEY_FILE),
            controller_tls_ca_file: PathBuf::from(DEFAULT_CONTROLLER_TLS_CA_FILE),
            controller_reconcile_interval: Duration::from_secs(5),
            controller_actions_buffer_size: 16,
            ingest_credential_client_cns: vec![DEFAULT_INGEST_CREDENTIAL_CLIENT_CNS.to_string()],
            stream_target_duration: Duration::ZERO,
            stream_target_duration_secs: 0,
            ffmpeg_nice: -5,
            ffmpeg_log_level: "info".to_string(),
            scaled_video_height_pixels: 936,
            egress_video_bitrate: DEFAULT_EGRESS_VIDEO_BITRATE,
            egress_video_maxrate: DEFAULT_EGRESS_VIDEO_BITRATE,
            egress_video_minrate: DEFAULT_EGRESS_VIDEO_BITRATE,
            egress_video_bufsize: DEFAULT_EGRESS_VIDEO_BITRATE,
            egress_audio_bitrate: DEFAULT_EGRESS_AUDIO_BITRATE,
            egress_nvenc_preset: "p7".to_string(),
            egress_nvenc_tune: "hq".to_string(),
            egress_nvenc_gop: 120,
            egress_nvenc_bframes: 4,
            egress_nvenc_multipass: "qres".to_string(),
            egress_nvenc_spatial_aq: true,
            egress_nvenc_aq_strength: 8,
            egress_nvenc_temporal_aq: true,
            srt_port: 9000,
            srt_latency_ms: 200,
            srt_latency_floor_ms: DEFAULT_SRT_LATENCY_FLOOR_MS,
            udp_probe_port: DEFAULT_UDP_PROBE_PORT,
            latency_formula_multiplier: DEFAULT_LATENCY_FORMULA_MULTIPLIER,
            latency_formula_offset_ms: DEFAULT_LATENCY_FORMULA_OFFSET_MS,
            latency_formula_min_ms: DEFAULT_LATENCY_FORMULA_MIN_MS,
            latency_formula_max_ms: DEFAULT_LATENCY_FORMULA_MAX_MS,
            srt_publish_passphrase: SecretString::new(String::new()),
            srt_publish_passphrase_file: PathBuf::from(DEFAULT_SRT_PASSPHRASE_FILE),
            rtmp_write_stall_ms: 2000,
            telemetry_dir: PathBuf::from("/mnt/nvme/logs"),
            telemetry_rotate_seconds: 21_600,
            telemetry_file_max_bytes: 1_073_741_824,
            telemetry_compress: true,
            telemetry_summary_seconds: 5,
            telemetry_buffer_seconds: 60,
            telemetry_sse_max_clients: 8,
            telemetry_clock_anchor_seconds: DEFAULT_TELEMETRY_CLOCK_ANCHOR_SECONDS,
            telemetry_clock_step_warn_ms: DEFAULT_TELEMETRY_CLOCK_STEP_WARN_MS,
            obs_sei_uuid: DEFAULT_OBS_SEI_UUID.to_string(),
            twitch_ingest_server: String::new(),
            twitch_stream_key: SecretString::new(String::new()),
            bandwidth_test: false,
            offline_file: PathBuf::from(DEFAULT_OFFLINE_FILE),
            instance_idle_grace: DEFAULT_INSTANCE_IDLE_GRACE,
            instance_idle_warn: DEFAULT_INSTANCE_IDLE_WARN,
            instance_idle_terminate: DEFAULT_INSTANCE_IDLE_TERMINATE,
            instance_idle_termination_grace: DEFAULT_INSTANCE_IDLE_TERMINATION_GRACE,
            env_file: PathBuf::from(DEFAULT_ENV_FILE),
            warnings: Vec::new(),
            present: HashSet::new(),
        }
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("controller_http_port", &self.controller_http_port)
            .field("controller_bind_addr", &self.controller_bind_addr)
            .field(
                "controller_auth_token",
                &self.controller_auth_token.as_ref().map(|_| "<redacted>"),
            )
            .field("controller_tls_cert_file", &self.controller_tls_cert_file)
            .field("controller_tls_key_file", &self.controller_tls_key_file)
            .field("controller_tls_ca_file", &self.controller_tls_ca_file)
            .field(
                "controller_reconcile_interval",
                &self.controller_reconcile_interval,
            )
            .field(
                "controller_actions_buffer_size",
                &self.controller_actions_buffer_size,
            )
            .field(
                "ingest_credential_client_cns",
                &self.ingest_credential_client_cns,
            )
            .field("stream_target_duration", &self.stream_target_duration)
            .field(
                "stream_target_duration_secs",
                &self.stream_target_duration_secs,
            )
            .field("ffmpeg_nice", &self.ffmpeg_nice)
            .field("ffmpeg_log_level", &self.ffmpeg_log_level)
            .field(
                "scaled_video_height_pixels",
                &self.scaled_video_height_pixels,
            )
            .field("egress_video_bitrate", &self.egress_video_bitrate)
            .field("egress_video_maxrate", &self.egress_video_maxrate)
            .field("egress_video_minrate", &self.egress_video_minrate)
            .field("egress_video_bufsize", &self.egress_video_bufsize)
            .field("egress_audio_bitrate", &self.egress_audio_bitrate)
            .field("egress_nvenc_preset", &self.egress_nvenc_preset)
            .field("egress_nvenc_tune", &self.egress_nvenc_tune)
            .field("egress_nvenc_gop", &self.egress_nvenc_gop)
            .field("egress_nvenc_bframes", &self.egress_nvenc_bframes)
            .field("egress_nvenc_multipass", &self.egress_nvenc_multipass)
            .field("egress_nvenc_spatial_aq", &self.egress_nvenc_spatial_aq)
            .field("egress_nvenc_aq_strength", &self.egress_nvenc_aq_strength)
            .field("egress_nvenc_temporal_aq", &self.egress_nvenc_temporal_aq)
            .field("srt_port", &self.srt_port)
            .field("srt_latency_ms", &self.srt_latency_ms)
            .field("srt_latency_floor_ms", &self.srt_latency_floor_ms)
            .field("udp_probe_port", &self.udp_probe_port)
            .field(
                "latency_formula_multiplier",
                &self.latency_formula_multiplier,
            )
            .field(
                "latency_formula_offset_ms",
                &self.latency_formula_offset_ms,
            )
            .field("latency_formula_min_ms", &self.latency_formula_min_ms)
            .field("latency_formula_max_ms", &self.latency_formula_max_ms)
            .field("srt_publish_passphrase", &"<redacted>")
            .field(
                "srt_publish_passphrase_file",
                &self.srt_publish_passphrase_file,
            )
            .field("rtmp_write_stall_ms", &self.rtmp_write_stall_ms)
            .field("telemetry_dir", &self.telemetry_dir)
            .field("telemetry_rotate_seconds", &self.telemetry_rotate_seconds)
            .field("telemetry_file_max_bytes", &self.telemetry_file_max_bytes)
            .field("telemetry_compress", &self.telemetry_compress)
            .field("telemetry_summary_seconds", &self.telemetry_summary_seconds)
            .field("telemetry_buffer_seconds", &self.telemetry_buffer_seconds)
            .field("telemetry_sse_max_clients", &self.telemetry_sse_max_clients)
            .field(
                "telemetry_clock_anchor_seconds",
                &self.telemetry_clock_anchor_seconds,
            )
            .field(
                "telemetry_clock_step_warn_ms",
                &self.telemetry_clock_step_warn_ms,
            )
            .field("obs_sei_uuid", &self.obs_sei_uuid)
            .field("twitch_ingest_server", &self.twitch_ingest_server)
            .field("twitch_stream_key", &"<redacted>")
            .field("bandwidth_test", &self.bandwidth_test)
            .field("offline_file", &self.offline_file)
            .field("instance_idle_grace", &self.instance_idle_grace)
            .field("instance_idle_warn", &self.instance_idle_warn)
            .field("instance_idle_terminate", &self.instance_idle_terminate)
            .field(
                "instance_idle_termination_grace",
                &self.instance_idle_termination_grace,
            )
            .field("env_file", &self.env_file)
            .field("warnings", &self.warnings)
            .finish()
    }
}

impl Config {
    pub fn load_from_env() -> Result<Config, ConfigErrors> {
        load_from_env()
    }

    pub fn from_map(environment: &HashMap<String, String>) -> Result<Config, ConfigErrors> {
        let (config, errors) = parse_map(environment);
        if errors.is_empty() {
            Ok(config)
        } else {
            Err(errors)
        }
    }

    pub fn validate(&self) -> Result<(), ConfigErrors> {
        let errors = self.validate_collected();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    pub fn derived_shutdown_bound(&self) -> Duration {
        const FPS: u64 = 60;
        const TAIL_ALLOWANCE: Duration = Duration::from_secs(1);
        let gop_frames = u64::from(self.egress_nvenc_gop);
        let gop_seconds = gop_frames.div_ceil(FPS);
        let recv_timeout = Duration::from_millis(
            u64::try_from(crate::media::ingest_srt::RECV_TIMEOUT_MS).unwrap_or(12_000),
        );
        Duration::from_secs(gop_seconds)
            .saturating_add(TAIL_ALLOWANCE)
            .saturating_add(recv_timeout)
    }

    pub fn auth_enabled(&self) -> bool {
        self.controller_auth_token.is_some()
    }

    pub fn check_offline_file(&self) -> Result<(), ConfigError> {
        match fs::File::open(&self.offline_file) {
            Ok(_) => Ok(()),
            Err(error) => Err(ConfigError::new(
                "OFFLINE_FILE",
                format!("cannot open {}: {error}", self.offline_file.display()),
            )),
        }
    }

    pub fn env_example() -> String {
        env_example()
    }

    fn validate_collected(&self) -> ConfigErrors {
        let mut errors = ConfigErrors::new();

        require_non_empty(
            &mut errors,
            "TWITCH_INGEST_SERVER",
            &self.twitch_ingest_server,
        );
        require_non_empty(&mut errors, "TWITCH_STREAM_KEY", self.twitch_stream_key.expose());
        require_non_empty(
            &mut errors,
            "SRT_PUBLISH_PASSPHRASE",
            self.srt_publish_passphrase.expose(),
        );
        if !self.present.contains("BANDWIDTH_TEST") {
            errors.push(ConfigError::new(
                "BANDWIDTH_TEST",
                "missing or empty (use true/false)",
            ));
        }
        if let Some(token) = &self.controller_auth_token {
            if token.trim().is_empty() {
                errors.push(ConfigError::new(
                    "CONTROLLER_AUTH_TOKEN",
                    "set to an empty/whitespace value; unset it to disable auth",
                ));
            }
        }

        if !(Duration::from_millis(50)..=Duration::from_secs(60))
            .contains(&self.controller_reconcile_interval)
        {
            errors.push(ConfigError::new(
                "CONTROLLER_RECONCILE_INTERVAL",
                "must be between 50ms and 60s",
            ));
        }

        if self.controller_http_port == 0 {
            errors.push(ConfigError::new(
                "CONTROLLER_HTTP_PORT",
                "must be in 1..=65535",
            ));
        }
        if self.srt_port == 0 {
            errors.push(ConfigError::new("STRIMSERVER_SRT_PORT", "must be in 1..=65535"));
        }
        if self.udp_probe_port == 0 {
            errors.push(ConfigError::new("UDP_PROBE_PORT", "must be in 1..=65535"));
        }
        if self.controller_http_port != 0 && self.controller_http_port == self.srt_port {
            errors.push(ConfigError::new(
                "CONTROLLER_HTTP_PORT",
                "must differ from STRIMSERVER_SRT_PORT",
            ));
        }

        in_range(&mut errors, "FFMPEG_NICE", self.ffmpeg_nice, -20, 19);
        if self.scaled_video_height_pixels == 0 || self.scaled_video_height_pixels % 2 != 0 {
            errors.push(ConfigError::new(
                "SCALED_VIDEO_HEIGHT_PIXELS",
                "must be a positive even integer",
            ));
        }
        require_positive(
            &mut errors,
            "EGRESS_VIDEO_BITRATE",
            self.egress_video_bitrate,
        );
        require_positive(
            &mut errors,
            "EGRESS_VIDEO_MAXRATE",
            self.egress_video_maxrate,
        );
        require_positive(
            &mut errors,
            "EGRESS_VIDEO_MINRATE",
            self.egress_video_minrate,
        );
        require_positive(
            &mut errors,
            "EGRESS_VIDEO_BUFSIZE",
            self.egress_video_bufsize,
        );
        require_positive(
            &mut errors,
            "EGRESS_AUDIO_BITRATE",
            self.egress_audio_bitrate,
        );

        in_range(
            &mut errors,
            "CONTROLLER_ACTIONS_BUFFER_SIZE",
            self.controller_actions_buffer_size,
            1,
            u8::MAX,
        );

        require_choice(
            &mut errors,
            "EGRESS_NVENC_PRESET",
            &self.egress_nvenc_preset,
            NVENC_PRESETS,
        );
        require_choice(
            &mut errors,
            "EGRESS_NVENC_TUNE",
            &self.egress_nvenc_tune,
            NVENC_TUNES,
        );
        in_range(&mut errors, "EGRESS_NVENC_GOP", self.egress_nvenc_gop, 1, 600);
        in_range(
            &mut errors,
            "EGRESS_NVENC_BFRAMES",
            self.egress_nvenc_bframes,
            0,
            4,
        );
        require_choice(
            &mut errors,
            "EGRESS_NVENC_MULTIPASS",
            &self.egress_nvenc_multipass,
            NVENC_MULTIPASS,
        );
        in_range(
            &mut errors,
            "EGRESS_NVENC_AQ_STRENGTH",
            self.egress_nvenc_aq_strength,
            1,
            15,
        );

        in_range(&mut errors, "SRT_LATENCY_MS", self.srt_latency_ms, 1, 8000);
        in_range(
            &mut errors,
            "SRT_LATENCY_FLOOR_MS",
            self.srt_latency_floor_ms,
            1,
            8000,
        );
        in_range(
            &mut errors,
            "LATENCY_FORMULA_MULTIPLIER",
            self.latency_formula_multiplier,
            1,
            100,
        );
        in_range(
            &mut errors,
            "LATENCY_FORMULA_OFFSET_MS",
            self.latency_formula_offset_ms,
            0,
            8000,
        );
        in_range(
            &mut errors,
            "LATENCY_FORMULA_MIN_MS",
            self.latency_formula_min_ms,
            1,
            8000,
        );
        in_range(
            &mut errors,
            "LATENCY_FORMULA_MAX_MS",
            self.latency_formula_max_ms,
            1,
            8000,
        );
        if self.latency_formula_min_ms > self.latency_formula_max_ms {
            errors.push(ConfigError::new(
                "LATENCY_FORMULA_MIN_MS",
                "must be <= LATENCY_FORMULA_MAX_MS",
            ));
        }
        in_range(
            &mut errors,
            "RTMP_WRITE_STALL_MS",
            self.rtmp_write_stall_ms,
            100,
            60_000,
        );

        if self.telemetry_dir.as_os_str().is_empty() {
            errors.push(ConfigError::new("TELEMETRY_DIR", "must not be empty"));
        }
        in_range(
            &mut errors,
            "TELEMETRY_ROTATE_SECONDS",
            self.telemetry_rotate_seconds,
            60,
            604_800,
        );
        in_range(
            &mut errors,
            "TELEMETRY_FILE_MAX_BYTES",
            self.telemetry_file_max_bytes,
            1_048_576,
            u64::MAX,
        );
        in_range(
            &mut errors,
            "TELEMETRY_SUMMARY_SECONDS",
            self.telemetry_summary_seconds,
            1,
            60,
        );
        in_range(
            &mut errors,
            "TELEMETRY_BUFFER_SECONDS",
            self.telemetry_buffer_seconds,
            1,
            600,
        );
        in_range(
            &mut errors,
            "TELEMETRY_SSE_MAX_CLIENTS",
            self.telemetry_sse_max_clients,
            1,
            64,
        );
        in_range(
            &mut errors,
            "TELEMETRY_CLOCK_ANCHOR_SECONDS",
            self.telemetry_clock_anchor_seconds,
            1,
            3600,
        );
        in_range(
            &mut errors,
            "TELEMETRY_CLOCK_STEP_WARN_MS",
            self.telemetry_clock_step_warn_ms,
            1,
            600_000,
        );
        if crate::media::sei::parse_uuid(&self.obs_sei_uuid).is_none() {
            errors.push(ConfigError::new(
                "OBS_SEI_UUID",
                "must be a 16-byte hex UUID (with or without dashes)",
            ));
        }

        in_range(
            &mut errors,
            "STREAM_TARGET_DURATION",
            self.stream_target_duration_secs,
            0,
            604_800,
        );

        for (key, value) in [
            ("INSTANCE_IDLE_GRACE_DURATION", self.instance_idle_grace),
            ("INSTANCE_IDLE_WARN_DURATION", self.instance_idle_warn),
            ("INSTANCE_IDLE_TERMINATE_DURATION", self.instance_idle_terminate),
            (
                "INSTANCE_IDLE_TERMINATION_GRACE_DURATION",
                self.instance_idle_termination_grace,
            ),
        ] {
            if value > MAX_INSTANCE_IDLE_DURATION {
                errors.push(ConfigError::new(
                    key,
                    format!(
                        "must be <= 168h (7 days), got {}",
                        value.as_secs()
                    ),
                ));
            }
            if value.subsec_nanos() != 0 {
                errors.push(ConfigError::new(
                    key,
                    format!(
                        "must be a whole number of seconds (wire fields are integer seconds), got {:?}",
                        value
                    ),
                ));
            }
        }
        if !self.instance_idle_terminate.is_zero() {
            if self.instance_idle_warn.is_zero() {
                errors.push(ConfigError::new(
                    "INSTANCE_IDLE_WARN_DURATION",
                    "must be positive when auto-termination is enabled",
                ));
            } else if self.instance_idle_warn > self.instance_idle_terminate {
                errors.push(ConfigError::new(
                    "INSTANCE_IDLE_WARN_DURATION",
                    "must be <= INSTANCE_IDLE_TERMINATE_DURATION (allow equal)",
                ));
            }
        }

        for (key, path) in [
            ("CONTROLLER_TLS_CERT_FILE", &self.controller_tls_cert_file),
            ("CONTROLLER_TLS_KEY_FILE", &self.controller_tls_key_file),
            ("CONTROLLER_TLS_CA_FILE", &self.controller_tls_ca_file),
        ] {
            if path.as_os_str().is_empty() {
                errors.push(ConfigError::new(key, "must not be empty"));
            }
        }
        for cn in &self.ingest_credential_client_cns {
            if let Err(message) = validate_client_cn(cn) {
                errors.push(ConfigError::new("INGEST_CREDENTIAL_CLIENT_CNS", message));
                break;
            }
        }

        errors
    }
}

pub fn load_from_env() -> Result<Config, ConfigErrors> {
    let environment = environment_map()?;
    let (config, mut errors) = parse_map(&environment);
    errors.extend(config.validate_collected());
    if errors.is_empty() {
        Ok(config)
    } else {
        Err(errors)
    }
}

pub fn check_env() -> Result<Config, ConfigErrors> {
    load_from_env()
}

fn environment_map() -> Result<HashMap<String, String>, ConfigErrors> {
    let mut environment: HashMap<String, String> = std::env::vars().collect();

    let path = std::env::var("STRIMSERVER_ENV_FILE")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_ENV_FILE.to_string());

    match load_env_file(std::path::Path::new(&path)) {
        Ok(Some(entries)) => {
            for (key, value) in entries {
                environment.insert(key, value);
            }
        }
        Ok(None) => {}
        Err(error) => {
            return Err(ConfigErrors::single(ConfigError::message(error.to_string())));
        }
    }

    Ok(environment)
}

fn parse_map(environment: &HashMap<String, String>) -> (Config, ConfigErrors) {
    let mut errors = ConfigErrors::new();
    let mut config = Config::default();
    config.present = environment.keys().cloned().collect();
    config.env_file = PathBuf::from(
        environment
            .get("STRIMSERVER_ENV_FILE")
            .filter(|value| !value.is_empty())
            .cloned()
            .unwrap_or_else(|| DEFAULT_ENV_FILE.to_string()),
    );

    config.controller_http_port = parse_num(
        environment,
        "CONTROLLER_HTTP_PORT",
        config.controller_http_port,
        &mut errors,
    );
    config.controller_bind_addr = match environment.get("CONTROLLER_BIND_ADDR") {
        Some(raw) => match raw.trim().parse::<IpAddr>() {
            Ok(address) => address,
            Err(error) => {
                errors.push(ConfigError::new(
                    "CONTROLLER_BIND_ADDR",
                    format!("not a parseable IP address: {error}"),
                ));
                config.controller_bind_addr
            }
        },
        None => config.controller_bind_addr,
    };
    config.controller_auth_token = environment.get("CONTROLLER_AUTH_TOKEN").cloned();
    config.controller_tls_cert_file = parse_path(
        environment,
        "CONTROLLER_TLS_CERT_FILE",
        &config.controller_tls_cert_file,
    );
    config.controller_tls_key_file = parse_path(
        environment,
        "CONTROLLER_TLS_KEY_FILE",
        &config.controller_tls_key_file,
    );
    config.controller_tls_ca_file = parse_path(
        environment,
        "CONTROLLER_TLS_CA_FILE",
        &config.controller_tls_ca_file,
    );
    config.ingest_credential_client_cns =
        match parse_client_cns(environment.get("INGEST_CREDENTIAL_CLIENT_CNS")) {
            Ok(cns) => cns,
            Err(message) => {
                errors.push(ConfigError::new("INGEST_CREDENTIAL_CLIENT_CNS", message));
                vec![DEFAULT_INGEST_CREDENTIAL_CLIENT_CNS.to_string()]
            }
        };
    config.controller_reconcile_interval = parse_duration(
        environment,
        "CONTROLLER_RECONCILE_INTERVAL",
        config.controller_reconcile_interval,
        &mut errors,
    );
    config.controller_actions_buffer_size = parse_num(
        environment,
        "CONTROLLER_ACTIONS_BUFFER_SIZE",
        config.controller_actions_buffer_size,
        &mut errors,
    );

    match environment.get("STREAM_TARGET_DURATION") {
        Some(raw) => match parse_timer_duration(raw) {
            Ok(duration) => {
                config.stream_target_duration = duration;
                config.stream_target_duration_secs = duration.as_secs();
            }
            Err(error) => errors.push(ConfigError::new(
                "STREAM_TARGET_DURATION",
                error.to_string(),
            )),
        },
        None => {}
    }

    config.instance_idle_grace = parse_duration(
        environment,
        "INSTANCE_IDLE_GRACE_DURATION",
        config.instance_idle_grace,
        &mut errors,
    );
    config.instance_idle_warn = parse_duration(
        environment,
        "INSTANCE_IDLE_WARN_DURATION",
        config.instance_idle_warn,
        &mut errors,
    );
    config.instance_idle_terminate = parse_duration(
        environment,
        "INSTANCE_IDLE_TERMINATE_DURATION",
        config.instance_idle_terminate,
        &mut errors,
    );
    config.instance_idle_termination_grace = parse_duration(
        environment,
        "INSTANCE_IDLE_TERMINATION_GRACE_DURATION",
        config.instance_idle_termination_grace,
        &mut errors,
    );

    config.ffmpeg_nice = parse_num(environment, "FFMPEG_NICE", config.ffmpeg_nice, &mut errors);
    config.ffmpeg_log_level = environment
        .get("FFMPEG_LOG_LEVEL")
        .cloned()
        .unwrap_or_else(|| config.ffmpeg_log_level.clone());
    config.scaled_video_height_pixels = parse_num(
        environment,
        "SCALED_VIDEO_HEIGHT_PIXELS",
        config.scaled_video_height_pixels,
        &mut errors,
    );
    config.egress_video_bitrate = parse_bitrate_value(
        environment,
        "EGRESS_VIDEO_BITRATE",
        config.egress_video_bitrate,
        &mut errors,
    );
    config.egress_video_maxrate = parse_bitrate_value(
        environment,
        "EGRESS_VIDEO_MAXRATE",
        config.egress_video_maxrate,
        &mut errors,
    );
    config.egress_video_minrate = parse_bitrate_value(
        environment,
        "EGRESS_VIDEO_MINRATE",
        config.egress_video_minrate,
        &mut errors,
    );
    config.egress_video_bufsize = parse_bitrate_value(
        environment,
        "EGRESS_VIDEO_BUFSIZE",
        config.egress_video_bufsize,
        &mut errors,
    );
    config.egress_audio_bitrate = parse_bitrate_value(
        environment,
        "EGRESS_AUDIO_BITRATE",
        config.egress_audio_bitrate,
        &mut errors,
    );

    config.egress_nvenc_preset = parse_string(
        environment,
        "EGRESS_NVENC_PRESET",
        &config.egress_nvenc_preset,
    );
    config.egress_nvenc_tune =
        parse_string(environment, "EGRESS_NVENC_TUNE", &config.egress_nvenc_tune);
    config.egress_nvenc_gop = parse_num(
        environment,
        "EGRESS_NVENC_GOP",
        config.egress_nvenc_gop,
        &mut errors,
    );
    config.egress_nvenc_bframes = parse_num(
        environment,
        "EGRESS_NVENC_BFRAMES",
        config.egress_nvenc_bframes,
        &mut errors,
    );
    config.egress_nvenc_multipass = parse_string(
        environment,
        "EGRESS_NVENC_MULTIPASS",
        &config.egress_nvenc_multipass,
    );
    config.egress_nvenc_spatial_aq = parse_switch(
        environment,
        "EGRESS_NVENC_SPATIAL_AQ",
        config.egress_nvenc_spatial_aq,
        &mut errors,
    );
    config.egress_nvenc_aq_strength = parse_num(
        environment,
        "EGRESS_NVENC_AQ_STRENGTH",
        config.egress_nvenc_aq_strength,
        &mut errors,
    );
    config.egress_nvenc_temporal_aq = parse_switch(
        environment,
        "EGRESS_NVENC_TEMPORAL_AQ",
        config.egress_nvenc_temporal_aq,
        &mut errors,
    );

    config.srt_port = parse_num(
        environment,
        "STRIMSERVER_SRT_PORT",
        config.srt_port,
        &mut errors,
    );
    config.srt_latency_ms = parse_num(
        environment,
        "SRT_LATENCY_MS",
        config.srt_latency_ms,
        &mut errors,
    );
    config.srt_latency_floor_ms = parse_num(
        environment,
        "SRT_LATENCY_FLOOR_MS",
        config.srt_latency_floor_ms,
        &mut errors,
    );
    config.udp_probe_port = parse_num(
        environment,
        "UDP_PROBE_PORT",
        config.udp_probe_port,
        &mut errors,
    );
    config.latency_formula_multiplier = parse_num(
        environment,
        "LATENCY_FORMULA_MULTIPLIER",
        config.latency_formula_multiplier,
        &mut errors,
    );
    config.latency_formula_offset_ms = parse_num(
        environment,
        "LATENCY_FORMULA_OFFSET_MS",
        config.latency_formula_offset_ms,
        &mut errors,
    );
    config.latency_formula_min_ms = parse_num(
        environment,
        "LATENCY_FORMULA_MIN_MS",
        config.latency_formula_min_ms,
        &mut errors,
    );
    config.latency_formula_max_ms = parse_num(
        environment,
        "LATENCY_FORMULA_MAX_MS",
        config.latency_formula_max_ms,
        &mut errors,
    );
    config.rtmp_write_stall_ms = parse_num(
        environment,
        "RTMP_WRITE_STALL_MS",
        config.rtmp_write_stall_ms,
        &mut errors,
    );

    config.telemetry_dir = PathBuf::from(
        environment
            .get("TELEMETRY_DIR")
            .map(|raw| raw.trim())
            .filter(|raw| !raw.is_empty())
            .unwrap_or("/mnt/nvme/logs"),
    );
    config.telemetry_rotate_seconds = parse_num(
        environment,
        "TELEMETRY_ROTATE_SECONDS",
        config.telemetry_rotate_seconds,
        &mut errors,
    );
    config.telemetry_file_max_bytes = parse_num(
        environment,
        "TELEMETRY_FILE_MAX_BYTES",
        config.telemetry_file_max_bytes,
        &mut errors,
    );
    config.telemetry_compress = parse_switch(
        environment,
        "TELEMETRY_COMPRESS",
        config.telemetry_compress,
        &mut errors,
    );
    config.telemetry_summary_seconds = parse_num(
        environment,
        "TELEMETRY_SUMMARY_SECONDS",
        config.telemetry_summary_seconds,
        &mut errors,
    );
    config.telemetry_buffer_seconds = parse_num(
        environment,
        "TELEMETRY_BUFFER_SECONDS",
        config.telemetry_buffer_seconds,
        &mut errors,
    );
    config.telemetry_sse_max_clients = parse_num(
        environment,
        "TELEMETRY_SSE_MAX_CLIENTS",
        config.telemetry_sse_max_clients,
        &mut errors,
    );
    config.telemetry_clock_anchor_seconds = parse_num(
        environment,
        "TELEMETRY_CLOCK_ANCHOR_SECONDS",
        config.telemetry_clock_anchor_seconds,
        &mut errors,
    );
    config.telemetry_clock_step_warn_ms = parse_num(
        environment,
        "TELEMETRY_CLOCK_STEP_WARN_MS",
        config.telemetry_clock_step_warn_ms,
        &mut errors,
    );
    config.obs_sei_uuid = parse_string(environment, "OBS_SEI_UUID", DEFAULT_OBS_SEI_UUID);

    config.twitch_ingest_server = environment
        .get("TWITCH_INGEST_SERVER")
        .cloned()
        .unwrap_or_default();
    config.twitch_stream_key = SecretString::new(
        environment
            .get("TWITCH_STREAM_KEY")
            .cloned()
            .unwrap_or_default(),
    );
    if let Some(raw) = environment.get("BANDWIDTH_TEST") {
        if raw.trim().is_empty() {
            errors.push(ConfigError::new(
                "BANDWIDTH_TEST",
                "missing or empty (use true/false)",
            ));
        } else {
            match parse_bandwidth_test(raw) {
                Ok(value) => config.bandwidth_test = value,
                Err(message) => errors.push(ConfigError::new("BANDWIDTH_TEST", message)),
            }
        }
    }

    if let Some(raw) = environment.get("OFFLINE_FILE") {
        if !raw.trim().is_empty() {
            config.offline_file = PathBuf::from(raw);
        }
    }

    config.srt_publish_passphrase_file = PathBuf::from(
        environment
            .get("SRT_PUBLISH_PASSPHRASE_FILE")
            .filter(|value| !value.is_empty())
            .cloned()
            .unwrap_or_else(|| DEFAULT_SRT_PASSPHRASE_FILE.to_string()),
    );
    let mut passphrase = environment
        .get("SRT_PUBLISH_PASSPHRASE")
        .cloned()
        .unwrap_or_default();
    if passphrase.trim().is_empty() {
        match fs::read_to_string(&config.srt_publish_passphrase_file) {
            Ok(contents) => {
                passphrase = contents
                    .trim_end_matches(|ch| ch == '\n' || ch == '\r')
                    .to_string();
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => errors.push(ConfigError::new(
                "SRT_PUBLISH_PASSPHRASE_FILE",
                format!(
                    "could not read {}: {error}",
                    config.srt_publish_passphrase_file.display()
                ),
            )),
        }
    }
    config.srt_publish_passphrase = SecretString::new(passphrase);

    for key in IGNORED_VARS {
        if environment.contains_key(*key) {
            config
                .warnings
                .push(format!("ignoring unsupported environment variable {key}"));
        }
    }
    for key in NORMALIZED_BITRATE_VARS {
        if let Some(raw) = environment.get(*key) {
            if let Err(error) = parse_bitrate(raw) {
                errors.push(ConfigError::new(*key, error.to_string()));
            }
            config.warnings.push(format!(
                "validated and ignoring legacy normalized-path variable {key}"
            ));
        }
    }

    (config, errors)
}

fn parse_num<T>(
    environment: &HashMap<String, String>,
    key: &str,
    default: T,
    errors: &mut ConfigErrors,
) -> T
where
    T: FromStr,
    T::Err: fmt::Display,
{
    match environment.get(key) {
        Some(raw) => match raw.trim().parse::<T>() {
            Ok(value) => value,
            Err(error) => {
                errors.push(ConfigError::new(key, format!("invalid value: {error}")));
                default
            }
        },
        None => default,
    }
}

fn parse_duration(
    environment: &HashMap<String, String>,
    key: &str,
    default: Duration,
    errors: &mut ConfigErrors,
) -> Duration {
    match environment.get(key) {
        Some(raw) => match parse_go_duration(raw) {
            Ok(duration) => duration,
            Err(error) => {
                errors.push(ConfigError::new(key, error.to_string()));
                default
            }
        },
        None => default,
    }
}

fn parse_bitrate_value(
    environment: &HashMap<String, String>,
    key: &str,
    default: u64,
    errors: &mut ConfigErrors,
) -> u64 {
    match environment.get(key) {
        Some(raw) => match parse_bitrate(raw) {
            Ok(value) => value,
            Err(error) => {
                errors.push(ConfigError::new(key, error.to_string()));
                default
            }
        },
        None => default,
    }
}

fn parse_path(
    environment: &HashMap<String, String>,
    key: &str,
    default: &PathBuf,
) -> PathBuf {
    environment
        .get(key)
        .map(|raw| raw.trim())
        .filter(|raw| !raw.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default.clone())
}

fn validate_client_cn(cn: &str) -> Result<(), &'static str> {
    if cn.is_empty() {
        return Err("contains an empty common name");
    }
    if cn.len() > 64 {
        return Err("common name exceeds 64 bytes");
    }
    if cn.chars().any(char::is_control) {
        return Err("common name contains control characters");
    }
    Ok(())
}

fn parse_client_cns(raw: Option<&String>) -> Result<Vec<String>, String> {
    let Some(raw) = raw else {
        return Ok(vec![DEFAULT_INGEST_CREDENTIAL_CLIENT_CNS.to_string()]);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for part in trimmed.split(',') {
        let cn = part.trim();
        validate_client_cn(cn)?;
        entries.push(cn.to_string());
    }
    Ok(entries)
}

fn parse_string(environment: &HashMap<String, String>, key: &str, default: &str) -> String {
    environment
        .get(key)
        .map(|raw| raw.trim().to_string())
        .unwrap_or_else(|| default.to_string())
}

fn parse_switch(
    environment: &HashMap<String, String>,
    key: &str,
    default: bool,
    errors: &mut ConfigErrors,
) -> bool {
    match environment.get(key) {
        Some(raw) => match raw.trim() {
            "1" => true,
            "0" => false,
            other => {
                errors.push(ConfigError::new(
                    key,
                    format!("expected 0 or 1, got {other:?}"),
                ));
                default
            }
        },
        None => default,
    }
}

fn parse_bandwidth_test(raw: &str) -> Result<bool, &'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" | "on" => Ok(true),
        "0" | "false" | "no" | "n" | "off" => Ok(false),
        _ => Err("Invalid BANDWIDTH_TEST (use true/false)"),
    }
}

fn require_non_empty(errors: &mut ConfigErrors, key: &str, value: &str) {
    if value.trim().is_empty() {
        errors.push(ConfigError::new(key, "missing or empty"));
    }
}

fn require_positive(errors: &mut ConfigErrors, key: &str, value: u64) {
    if value == 0 {
        errors.push(ConfigError::new(key, "must be positive"));
    }
}

fn require_choice(errors: &mut ConfigErrors, key: &str, value: &str, choices: &[&str]) {
    if !choices.contains(&value.trim()) {
        errors.push(ConfigError::new(
            key,
            format!(
                "must be one of {} (got {value:?})",
                choices.join(", ")
            ),
        ));
    }
}

fn in_range<T>(errors: &mut ConfigErrors, key: &str, value: T, low: T, high: T)
where
    T: PartialOrd + Copy + fmt::Display,
{
    if value < low || value > high {
        errors.push(ConfigError::new(
            key,
            format!("out of range {low}..={high} (got {value})"),
        ));
    }
}

pub fn env_example() -> String {
    let entries: &[(&str, Option<&str>, &str, &str)] = &[
        (
            "Controller",
            Some("containerd gRPC socket (accepted, ignored by v2)"),
            "CONTAINERD_SOCKET",
            "/containerd.sock",
        ),
        (
            "Controller",
            Some("containerd namespace (accepted, ignored by v2)"),
            "CONTAINERD_NAMESPACE",
            "strimserver",
        ),
        (
            "Controller",
            Some("must match the Stream Deck plugin's base URL port"),
            "CONTROLLER_HTTP_PORT",
            "4000",
        ),
        (
            "Controller",
            Some("host dir where deploy.sh stages config (accepted, ignored)"),
            "STRIMSERVER_HOST_ROOT",
            "/mnt/nvme",
        ),
        (
            "Controller",
            Some("how often the reconcile ticker fires (Go duration)"),
            "CONTROLLER_RECONCILE_INTERVAL",
            "5s",
        ),
        (
            "Controller",
            Some("buffered capacity of the actions channel (1-255)"),
            "CONTROLLER_ACTIONS_BUFFER_SIZE",
            "16",
        ),
        (
            "Controller",
            Some("optional default egress stream limit (Go duration; rounded up; 0s disables)"),
            "STREAM_TARGET_DURATION",
            "0s",
        ),
        (
            "Stage containers",
            Some("v1 stage-container keys (accepted, ignored with a warning)"),
            "MEDIAMTX_CONTAINER_ID",
            "mediamtx",
        ),
        ("Stage containers", None, "MEDIAMTX_SNAPSHOT_ID", "mediamtx-snapshot"),
        (
            "Stage containers",
            None,
            "MEDIAMTX_IMAGE_NAME",
            "mediamtx:latest",
        ),
        (
            "Stage containers",
            None,
            "MEDIAMTX_LOG_FILE",
            "/mnt/nvme/logs/mediamtx.log",
        ),
        ("Stage containers", None, "NORMALIZE_CONTAINER_ID", "normalize"),
        ("Stage containers", None, "NORMALIZE_SNAPSHOT_ID", "normalize-snapshot"),
        (
            "Stage containers",
            None,
            "NORMALIZE_LOG_FILE",
            "/mnt/nvme/logs/normalize.log",
        ),
        ("Stage containers", None, "EGRESS_CONTAINER_ID", "scale-and-egress"),
        (
            "Stage containers",
            None,
            "SINGLE_STAGE_EGRESS_CONTAINER_ID",
            "single-stage-egress",
        ),
        ("Stage containers", None, "EGRESS_SNAPSHOT_ID", "egress-snapshot"),
        (
            "Stage containers",
            None,
            "EGRESS_LOG_FILE",
            "/mnt/nvme/logs/egress.log",
        ),
        (
            "Stage containers",
            None,
            "FFMPEG_IMAGE_NAME",
            "ffmpeg:latest",
        ),
        (
            "Media / ffmpeg",
            Some("nice(1) level applied only to encoder threads"),
            "FFMPEG_NICE",
            "-5",
        ),
        ("Media / ffmpeg", None, "FFMPEG_LOG_LEVEL", "info"),
        (
            "Media / ffmpeg",
            Some("accepted, ignored by v2"),
            "MEDIAMTX_NICE",
            "-10",
        ),
        (
            "Media / ffmpeg",
            Some("accepted, ignored by v2"),
            "MEDIAMTX_CONFIG_TEMPLATE",
            "/mediamtx.yaml.template",
        ),
        (
            "Media / ffmpeg",
            Some("SRT ingest port"),
            "STRIMSERVER_SRT_PORT",
            "9000",
        ),
        (
            "Media / ffmpeg",
            Some("accepted, ignored by v2"),
            "STRIMSERVER_RTSP_PORT",
            "8554",
        ),
        (
            "Media / ffmpeg",
            Some("accepted, ignored by v2"),
            "NORMALIZED_MPEGTS_SOCKET",
            "/tmp/strimserver-normalized.sock",
        ),
        (
            "Media / ffmpeg",
            Some("accepted, ignored by v2 (SRT read timeout is fixed at 12s)"),
            "MEDIAMTX_READ_TIMEOUT_DURATION",
            "12s",
        ),
        (
            "Media / ffmpeg",
            Some("validated then ignored (legacy normalized path)"),
            "NORMALIZED_VIDEO_BITRATE",
            "9000k",
        ),
        (
            "Media / ffmpeg",
            None,
            "NORMALIZED_VIDEO_MAXRATE",
            "9000k",
        ),
        (
            "Media / ffmpeg",
            None,
            "NORMALIZED_VIDEO_MINRATE",
            "9000k",
        ),
        (
            "Media / ffmpeg",
            None,
            "NORMALIZED_VIDEO_BUFSIZE",
            "9000k",
        ),
        (
            "Media / ffmpeg",
            None,
            "NORMALIZED_AUDIO_BITRATE",
            "320k",
        ),
        (
            "Media / ffmpeg",
            Some("egress output height; width is derived (-2)"),
            "SCALED_VIDEO_HEIGHT_PIXELS",
            "936",
        ),
        ("Media / ffmpeg", None, "EGRESS_VIDEO_BITRATE", "2500k"),
        ("Media / ffmpeg", None, "EGRESS_VIDEO_MAXRATE", "2500k"),
        ("Media / ffmpeg", None, "EGRESS_VIDEO_MINRATE", "2500k"),
        ("Media / ffmpeg", None, "EGRESS_VIDEO_BUFSIZE", "2500k"),
        ("Media / ffmpeg", None, "EGRESS_AUDIO_BITRATE", "160k"),
        (
            "H.264 NVENC",
            Some("x264-style presets and NVENC options for the single-stage encoder"),
            "EGRESS_NVENC_PRESET",
            "p7",
        ),
        ("H.264 NVENC", None, "EGRESS_NVENC_TUNE", "hq"),
        ("H.264 NVENC", None, "EGRESS_NVENC_GOP", "120"),
        ("H.264 NVENC", None, "EGRESS_NVENC_BFRAMES", "4"),
        ("H.264 NVENC", None, "EGRESS_NVENC_MULTIPASS", "qres"),
        ("H.264 NVENC", None, "EGRESS_NVENC_SPATIAL_AQ", "1"),
        ("H.264 NVENC", None, "EGRESS_NVENC_AQ_STRENGTH", "8"),
        ("H.264 NVENC", None, "EGRESS_NVENC_TEMPORAL_AQ", "1"),
        (
            "Pipeline (v2)",
            Some("SRT listener latency in milliseconds"),
            "SRT_LATENCY_MS",
            "200",
        ),
        (
            "Pipeline (v2)",
            Some("mux write deadline"),
            "RTMP_WRITE_STALL_MS",
            "2000",
        ),
        (
            "Pipeline (v2)",
            Some("baked offline clip; must exist and be readable at startup"),
            "OFFLINE_FILE",
            DEFAULT_OFFLINE_FILE,
        ),
        (
            "Telemetry",
            Some("NVMe directory for telemetry.ndjson, rotated gz files, and the summary"),
            "TELEMETRY_DIR",
            "/mnt/nvme/logs",
        ),
        (
            "Telemetry",
            Some("rotate the current NDJSON file every N seconds"),
            "TELEMETRY_ROTATE_SECONDS",
            "21600",
        ),
        (
            "Telemetry",
            Some("per-file safety cap in bytes (1 GiB); rotation also triggers at this size"),
            "TELEMETRY_FILE_MAX_BYTES",
            "1073741824",
        ),
        (
            "Telemetry",
            Some("gzip rotated files on a dedicated thread"),
            "TELEMETRY_COMPRESS",
            "1",
        ),
        (
            "Telemetry",
            Some("summary cadence in seconds (0.2 Hz)"),
            "TELEMETRY_SUMMARY_SECONDS",
            "5",
        ),
        (
            "Telemetry",
            Some("media->writer bounded queue depth in seconds of events"),
            "TELEMETRY_BUFFER_SECONDS",
            "60",
        ),
        (
            "Telemetry",
            Some("maximum concurrent SSE subscribers"),
            "TELEMETRY_SSE_MAX_CLIENTS",
            "8",
        ),
        (
            "Telemetry",
            Some("periodic clock_anchor NDJSON cadence in seconds"),
            "TELEMETRY_CLOCK_ANCHOR_SECONDS",
            "10",
        ),
        (
            "Telemetry",
            Some("log a warning when a clock anchor step exceeds this many milliseconds"),
            "TELEMETRY_CLOCK_STEP_WARN_MS",
            "500",
        ),
        (
            "Telemetry",
            Some("expected OBS HEVC SEI user_data_unregistered UUID"),
            "OBS_SEI_UUID",
            DEFAULT_OBS_SEI_UUID,
        ),
        (
            "Control (v2)",
            Some("control listener bind address"),
            "CONTROLLER_BIND_ADDR",
            "0.0.0.0",
        ),
        (
            "Control (v2)",
            Some("unset disables auth; a set-but-empty value is a startup error"),
            "CONTROLLER_AUTH_TOKEN",
            "",
        ),
        (
            "Control (v2)",
            Some("TLS certificate chain served by the control listener"),
            "CONTROLLER_TLS_CERT_FILE",
            DEFAULT_CONTROLLER_TLS_CERT_FILE,
        ),
        (
            "Control (v2)",
            Some("TLS private key for the control listener"),
            "CONTROLLER_TLS_KEY_FILE",
            DEFAULT_CONTROLLER_TLS_KEY_FILE,
        ),
        (
            "Control (v2)",
            Some("CA bundle used to verify control client certificates"),
            "CONTROLLER_TLS_CA_FILE",
            DEFAULT_CONTROLLER_TLS_CA_FILE,
        ),
        (
            "Control (v2)",
            Some("path to the sourced env file"),
            "STRIMSERVER_ENV_FILE",
            DEFAULT_ENV_FILE,
        ),
        (
            "Ingest credentials / latency probe",
            Some("comma-separated exact client certificate CNs; empty denies all"),
            "INGEST_CREDENTIAL_CLIENT_CNS",
            DEFAULT_INGEST_CREDENTIAL_CLIENT_CNS,
        ),
        (
            "Ingest credentials / latency probe",
            Some("minimum SRT receive latency in milliseconds (1-8000)"),
            "SRT_LATENCY_FLOOR_MS",
            "20",
        ),
        (
            "Ingest credentials / latency probe",
            Some("UDP echo probe port"),
            "UDP_PROBE_PORT",
            "9001",
        ),
        (
            "Ingest credentials / latency probe",
            Some("max-RTT latency formula multiplier (1-100)"),
            "LATENCY_FORMULA_MULTIPLIER",
            "4",
        ),
        (
            "Ingest credentials / latency probe",
            None,
            "LATENCY_FORMULA_OFFSET_MS",
            "20",
        ),
        (
            "Ingest credentials / latency probe",
            None,
            "LATENCY_FORMULA_MIN_MS",
            "60",
        ),
        (
            "Ingest credentials / latency probe",
            None,
            "LATENCY_FORMULA_MAX_MS",
            "1000",
        ),
        (
            "Instance idle / self-termination",
            Some("boot grace before idle accrual starts; paused during this window"),
            "INSTANCE_IDLE_GRACE_DURATION",
            "10m",
        ),
        (
            "Instance idle / self-termination",
            Some("idle threshold at which state enters idle_warning (red/alerts)"),
            "INSTANCE_IDLE_WARN_DURATION",
            "20m",
        ),
        (
            "Instance idle / self-termination",
            Some("idle threshold that starts termination; 0s disables auto-termination"),
            "INSTANCE_IDLE_TERMINATE_DURATION",
            "30m",
        ),
        (
            "Instance idle / self-termination",
            Some("final grace before the termination attempt starts; 0s means immediate"),
            "INSTANCE_IDLE_TERMINATION_GRACE_DURATION",
            "60s",
        ),
        (
            "Twitch / egress",
            None,
            "TWITCH_INGEST_SERVER",
            "ingest.global-contribute.live-video.net",
        ),
        (
            "Twitch / egress",
            Some("secret; leave EMPTY in bundled builds - injected at deploy time"),
            "TWITCH_STREAM_KEY",
            "",
        ),
        (
            "Twitch / egress",
            Some("true appends ?bandwidthtest=true to the RTMP URL"),
            "BANDWIDTH_TEST",
            "false",
        ),
        (
            "Dynamic DNS (Namecheap)",
            Some("doc-only; deploy.sh consumes these, the binary ignores them"),
            "ENABLE_DDNS",
            "false",
        ),
        ("Dynamic DNS (Namecheap)", None, "DDNS_HOST", "strim"),
        ("Dynamic DNS (Namecheap)", None, "DDNS_DOMAIN", ""),
        (
            "Secrets",
            Some("optional; falls back to SRT_PUBLISH_PASSPHRASE_FILE if unset"),
            "SRT_PUBLISH_PASSPHRASE",
            "",
        ),
        (
            "Secrets",
            Some("read only when SRT_PUBLISH_PASSPHRASE is empty"),
            "SRT_PUBLISH_PASSPHRASE_FILE",
            DEFAULT_SRT_PASSPHRASE_FILE,
        ),
    ];

    let mut output = String::new();
    let mut current_group = "";
    for (group, comment, key, value) in entries {
        if *group != current_group {
            output.push('\n');
            output.push_str(&format!("# --- {group} ---\n"));
            current_group = group;
        }
        if let Some(comment) = comment {
            output.push_str(&format!("# {comment}\n"));
        }
        output.push_str(&format!("{key}=\"{}\"\n", escape_value(value)));
    }
    output
}

fn escape_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;
