//! v2 configuration: env-file loading, typed parsing, and collected validation.
//!
//! Contract (`CONTRACT.md` §2): [`Config`] exposes `load_from_env()` and
//! `validate()`, plus env-example generation. The binding semantics live in
//! the design §3.8 (env-file), §5.6 (NVENC overrides), §7.1–§7.5 (loading,
//! precedence, dispositions, new vars, validation, CLI) and §3.7 (timer seed).
//!
//! Loading is two-stage so every error can be reported together, matching v1
//! `LoadConfig` (`core/controller/main.go:147-161`):
//!
//! 1. [`load_from_env`] resolves process environment plus the env file (file
//!    wins), parses every value into [`Config`], runs [`Config::validate`] and
//!    joins **all** parse and validation errors.
//! 2. [`Config::from_map`] is the same parse without reading process state, so
//!    tests can supply a map without mutating the environment.
//!
//! Secrets are held as plain `String` but the manual [`Debug`] impl redacts
//! them; the logging layer (`logging::Redactor`) performs the same redaction at
//! the output boundary.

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

/// Default env-file path when `STRIMSERVER_ENV_FILE` is unset (`design §3.8`).
pub const DEFAULT_ENV_FILE: &str = "/strimserver.env";
/// Default SRT passphrase fallback file (`design §7.3`).
pub const DEFAULT_SRT_PASSPHRASE_FILE: &str = "/run/secrets/srt-passphrase";
/// Default baked offline clip (`design §7.3`).
pub const DEFAULT_OFFLINE_FILE: &str = "/video-files/strimserver-offline-2160p60.mp4";
/// Default egress video bitrate family (`design §5.6`).
pub const DEFAULT_EGRESS_VIDEO_BITRATE: u64 = 2_500_000;
/// Default egress audio bitrate (`design §5.6`).
pub const DEFAULT_EGRESS_AUDIO_BITRATE: u64 = 160_000;

const NVENC_PRESETS: &[&str] = &[
    "p1", "p2", "p3", "p4", "p5", "p6", "p7", "fast", "medium", "slow", "hq", "ll", "llhq", "llhp",
    "lossless", "losslesshp",
];
const NVENC_TUNES: &[&str] = &["hq", "ll", "ull", "lossless"];
const NVENC_MULTIPASS: &[&str] = &["disabled", "qres", "fullres"];

/// Ignored-variable warnings are emitted once per present variable.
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
    // Removed controller knobs: the server uses fixed documented bounds, so a
    // deployment that still sets them must see a warning rather than silence.
    "CONTROLLER_INFLIGHT_TIMEOUT",
    "CONTROLLER_SHUTDOWN_TIMEOUT",
    "WEBSOCKET_WRITE_TIMEOUT",
];

/// `NORMALIZED_*` vars are validated for format, then ignored (`design §7.2`).
const NORMALIZED_BITRATE_VARS: &[&str] = &[
    "NORMALIZED_VIDEO_BITRATE",
    "NORMALIZED_VIDEO_MAXRATE",
    "NORMALIZED_VIDEO_MINRATE",
    "NORMALIZED_VIDEO_BUFSIZE",
    "NORMALIZED_AUDIO_BITRATE",
];

/// One collected configuration error.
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

/// A joined list of configuration errors, reported together at startup.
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

/// The complete, parsed v2 configuration.
///
/// Field names are the lowercased env-var names, flat so consumers can read a
/// single value without navigating groups. Secrets are redacted by the manual
/// `Debug` impl.
pub struct Config {
    // --- Control plane ---
    pub controller_http_port: u16,
    pub controller_bind_addr: IpAddr,
    pub controller_auth_token: Option<String>,
    pub controller_reconcile_interval: Duration,
    pub controller_actions_buffer_size: u8,

    // --- Timer seed (§3.7 / §6.4) ---
    pub stream_target_duration: Duration,
    pub stream_target_duration_secs: u64,

    // --- Media / encode ---
    pub ffmpeg_nice: i32,
    pub ffmpeg_log_level: String,
    pub scaled_video_height_pixels: u32,
    pub egress_video_bitrate: u64,
    pub egress_video_maxrate: u64,
    pub egress_video_minrate: u64,
    pub egress_video_bufsize: u64,
    pub egress_audio_bitrate: u64,

    // --- H.264 NVENC overrides (§5.6) ---
    pub egress_nvenc_preset: String,
    pub egress_nvenc_tune: String,
    pub egress_nvenc_gop: u32,
    pub egress_nvenc_bframes: u8,
    pub egress_nvenc_multipass: String,
    pub egress_nvenc_spatial_aq: bool,
    pub egress_nvenc_aq_strength: u8,
    pub egress_nvenc_temporal_aq: bool,

    // --- SRT / ingest ---
    pub srt_port: u16,
    pub srt_latency_ms: u32,
    pub srt_publish_passphrase: SecretString,
    pub srt_publish_passphrase_file: PathBuf,

    // --- Pipeline timers ---
    pub rtmp_write_stall_ms: u64,

    // --- Telemetry (always on) ---
    pub telemetry_dir: PathBuf,
    pub telemetry_rotate_seconds: u64,
    pub telemetry_file_max_bytes: u64,
    pub telemetry_compress: bool,
    pub telemetry_summary_seconds: u64,
    pub telemetry_buffer_seconds: u64,
    pub telemetry_sse_max_clients: u32,

    // --- Twitch / egress ---
    pub twitch_ingest_server: String,
    pub twitch_stream_key: SecretString,
    pub bandwidth_test: bool,

    // --- Offline source ---
    pub offline_file: PathBuf,

    // --- Loader bookkeeping ---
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
            controller_reconcile_interval: Duration::from_secs(5),
            controller_actions_buffer_size: 16,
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
            twitch_ingest_server: String::new(),
            twitch_stream_key: SecretString::new(String::new()),
            bandwidth_test: false,
            offline_file: PathBuf::from(DEFAULT_OFFLINE_FILE),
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
            .field(
                "controller_reconcile_interval",
                &self.controller_reconcile_interval,
            )
            .field(
                "controller_actions_buffer_size",
                &self.controller_actions_buffer_size,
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
            .field("twitch_ingest_server", &self.twitch_ingest_server)
            .field("twitch_stream_key", &"<redacted>")
            .field("bandwidth_test", &self.bandwidth_test)
            .field("offline_file", &self.offline_file)
            .field("env_file", &self.env_file)
            .field("warnings", &self.warnings)
            .finish()
    }
}

impl Config {
    /// Load and validate from the process environment plus the env file.
    pub fn load_from_env() -> Result<Config, ConfigErrors> {
        load_from_env()
    }

    /// Parse a supplied environment map without touching process state.
    pub fn from_map(environment: &HashMap<String, String>) -> Result<Config, ConfigErrors> {
        let (config, errors) = parse_map(environment);
        if errors.is_empty() {
            Ok(config)
        } else {
            Err(errors)
        }
    }

    /// Validate required values and numeric bounds. Collects all failures.
    pub fn validate(&self) -> Result<(), ConfigErrors> {
        let errors = self.validate_collected();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Derived bound for every graceful-shutdown join.
    ///
    /// A stop must let the media loop finish the current output GOP before it
    /// is hard-cancelled, so the bound is the GOP duration at 60 fps plus a
    /// 64-packet (~1 s) tail allowance plus the SRT receive timeout that bounds
    /// each blocking read. This replaces the old operator-tunable
    /// `STAGE_STOP_TIMEOUT`; the deadline is a function of real work, not a
    /// free-floating constant.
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

    /// Auth is enabled iff `CONTROLLER_AUTH_TOKEN` is present (`design §6.3`).
    pub fn auth_enabled(&self) -> bool {
        self.controller_auth_token.is_some()
    }

    /// Fail-fast startup check for the offline clip (§7.4, not part of the
    /// collected validation list).
    pub fn check_offline_file(&self) -> Result<(), ConfigError> {
        match fs::File::open(&self.offline_file) {
            Ok(_) => Ok(()),
            Err(error) => Err(ConfigError::new(
                "OFFLINE_FILE",
                format!("cannot open {}: {error}", self.offline_file.display()),
            )),
        }
    }

    /// Render the v2 `.env.example` (legacy + new groups, secrets empty).
    pub fn env_example() -> String {
        env_example()
    }

    fn validate_collected(&self) -> ConfigErrors {
        let mut errors = ConfigErrors::new();

        // Required at run time (§7.4 / Appendix A).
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

        // Controller reconcile cadence: 50 ms - 60 s (timer-expiry latency is
        // expressed in terms of this interval).
        if !(Duration::from_millis(50)..=Duration::from_secs(60))
            .contains(&self.controller_reconcile_interval)
        {
            errors.push(ConfigError::new(
                "CONTROLLER_RECONCILE_INTERVAL",
                "must be between 50ms and 60s",
            ));
        }

        // Ports.
        if self.controller_http_port == 0 {
            errors.push(ConfigError::new(
                "CONTROLLER_HTTP_PORT",
                "must be in 1..=65535",
            ));
        }
        if self.srt_port == 0 {
            errors.push(ConfigError::new("STRIMSERVER_SRT_PORT", "must be in 1..=65535"));
        }
        if self.controller_http_port != 0 && self.controller_http_port == self.srt_port {
            errors.push(ConfigError::new(
                "CONTROLLER_HTTP_PORT",
                "must differ from STRIMSERVER_SRT_PORT",
            ));
        }

        // Media / encode.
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

        // A zero-capacity actions channel is a rendezvous channel: `try_send`
        // from `/control` then only succeeds when the control thread is already
        // blocked in `recv`, turning ordinary requests into spurious 503s.
        in_range(
            &mut errors,
            "CONTROLLER_ACTIONS_BUFFER_SIZE",
            self.controller_actions_buffer_size,
            1,
            u8::MAX,
        );

        // NVENC overrides (§5.6).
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

        // SRT / discontinuity (§7.3).
        in_range(&mut errors, "SRT_LATENCY_MS", self.srt_latency_ms, 1, 8000);
        // Pipeline timers.
        in_range(
            &mut errors,
            "RTMP_WRITE_STALL_MS",
            self.rtmp_write_stall_ms,
            100,
            60_000,
        );

        // Telemetry (always on). The bounds keep a misconfiguration from
        // filling the disk or starving the writer's summary cadence.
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

        // Timer seed (§3.7): whole seconds, 0 disables, max seven days.
        in_range(
            &mut errors,
            "STREAM_TARGET_DURATION",
            self.stream_target_duration_secs,
            0,
            604_800,
        );

        errors
    }
}

/// Load and validate from the process environment plus the env file.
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

/// `--check-env`: load and validate, returning the loaded config on success.
pub fn check_env() -> Result<Config, ConfigErrors> {
    load_from_env()
}

/// Build the effective environment: process env overlaid by env-file entries.
fn environment_map() -> Result<HashMap<String, String>, ConfigErrors> {
    let mut environment: HashMap<String, String> = std::env::vars().collect();

    // STRIMSERVER_ENV_FILE is read before sourcing (§3.8 precedence exception).
    let path = std::env::var("STRIMSERVER_ENV_FILE")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_ENV_FILE.to_string());

    match load_env_file(std::path::Path::new(&path)) {
        Ok(Some(entries)) => {
            for (key, value) in entries {
                // File assignment overrides the inherited process environment.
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

    // --- Control plane ---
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

    // --- Timer seed ---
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

    // --- Media / encode ---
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

    // --- H.264 NVENC overrides (§5.6) ---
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

    // --- SRT / ingest ---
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
    // --- Pipeline timers ---
    config.rtmp_write_stall_ms = parse_num(
        environment,
        "RTMP_WRITE_STALL_MS",
        config.rtmp_write_stall_ms,
        &mut errors,
    );

    // --- Telemetry (always on) ---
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

    // --- Twitch / egress ---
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

    // --- Offline source ---
    if let Some(raw) = environment.get("OFFLINE_FILE") {
        if !raw.trim().is_empty() {
            config.offline_file = PathBuf::from(raw);
        }
    }

    // --- SRT passphrase with file fallback (§7.3) ---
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

    // --- Accepted-but-ignored vars: warn once each (§7.2) ---
    for key in IGNORED_VARS {
        if environment.contains_key(*key) {
            config
                .warnings
                .push(format!("ignoring unsupported environment variable {key}"));
        }
    }
    // NORMALIZED_* are validated for format, then ignored (decision 25b).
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

fn parse_string(environment: &HashMap<String, String>, key: &str, default: &str) -> String {
    // Values are validated in trimmed form (`require_choice` trims), so the
    // stored value must be trimmed too: otherwise `" p7 "` validates but is
    // later handed to ffmpeg with embedded whitespace.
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

/// Render the v2 `.env.example`: legacy groups plus the new v2 groups, with
/// secrets left empty (`design §7.5`).
pub fn env_example() -> String {
    // (group, optional comment, key, example value)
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
            Some("path to the sourced env file"),
            "STRIMSERVER_ENV_FILE",
            DEFAULT_ENV_FILE,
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
mod tests {
    use super::*;

    fn map(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn base() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "TWITCH_INGEST_SERVER",
                "ingest.global-contribute.live-video.net",
            ),
            ("TWITCH_STREAM_KEY", "secret-key"),
            ("BANDWIDTH_TEST", "false"),
            ("SRT_PUBLISH_PASSPHRASE", "pass"),
        ]
    }

    #[test]
    fn defaults_match_design() {
        let config = Config::from_map(&map(&base())).unwrap();
        config.validate().unwrap();
        assert_eq!(config.controller_http_port, 4000);
        assert_eq!(config.srt_latency_ms, 200);
        assert_eq!(config.egress_nvenc_preset, "p7");
    }

    #[test]
    fn collects_multiple_errors() {
        let mut entries = base();
        entries.push(("CONTROLLER_HTTP_PORT", "0"));
        entries.push(("SRT_LATENCY_MS", "9000"));
        entries.push(("EGRESS_NVENC_PRESET", "bogus"));
        let config = Config::from_map(&map(&entries)).unwrap();
        let errors = config.validate().unwrap_err();
        assert!(errors.len() >= 3);
    }

    #[test]
    fn bandwidth_truth_table() {
        for value in ["1", "true", "YES", "y", "on"] {
            let mut entries = base();
            entries[2] = ("BANDWIDTH_TEST", value);
            let config = Config::from_map(&map(&entries)).unwrap();
            assert!(config.bandwidth_test, "{value} should be true");
        }
        for value in ["0", "false", "NO", "n", "off"] {
            let mut entries = base();
            entries[2] = ("BANDWIDTH_TEST", value);
            let config = Config::from_map(&map(&entries)).unwrap();
            assert!(!config.bandwidth_test, "{value} should be false");
        }
        let mut entries = base();
        entries[2] = ("BANDWIDTH_TEST", "maybe");
        assert!(Config::from_map(&map(&entries)).is_err());
    }

    #[test]
    fn env_example_keeps_secrets_empty() {
        let example = env_example();
        assert!(example.contains("TWITCH_STREAM_KEY=\"\""));
        assert!(example.contains("CONTROLLER_AUTH_TOKEN=\"\""));
        assert!(example.contains("SRT_PUBLISH_PASSPHRASE=\"\""));
        assert!(example.contains("SRT_LATENCY_MS=\"200\""));
        assert!(example.contains("EGRESS_NVENC_PRESET=\"p7\""));
    }
}
