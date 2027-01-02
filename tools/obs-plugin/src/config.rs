use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sei::{DEFAULT_OBS_SEI_UUID_STRING, parse_uuid};

pub const CONFIG_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_CONTROLLER_PORT: u16 = 4000;
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_SEI_UUID: &str = DEFAULT_OBS_SEI_UUID_STRING;
pub const DEFAULT_PROBE_PORT: u16 = 9001;
pub const DEFAULT_PROBE_COUNT: u32 = 5;
pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 500;
pub const DEFAULT_INPUT_BW_BYTES_PER_SEC: u64 = 5_040_000;
pub const DEFAULT_MAX_BW_BYTES_PER_SEC: u64 = 0;
pub const DEFAULT_OVERHEAD_BW_PERCENT: u8 = 25;
pub const DEFAULT_SRT_TIMEOUT_MS: u64 = 320;
pub const DEFAULT_INITIAL_BACKOFF_MS: u64 = 500;
pub const DEFAULT_MAX_BACKOFF_MS: u64 = 8_000;
pub const DEFAULT_BACKOFF_MULTIPLIER: u32 = 2;
pub const DEFAULT_EGRESS_INTERFACE: &str = "auto";

const MAX_PROBE_COUNT: u32 = 100;
const MAX_AUDIO_CHANNELS: u16 = 8;
const MAX_ELEMENTARY_PID: u16 = 0x1ffe;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    Json(String),
    Invalid(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "failed to read config: {message}"),
            Self::Json(message) => write!(f, "invalid config JSON: {message}"),
            Self::Invalid(message) => write!(f, "invalid config: {message}"),
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    Hevc,
    H264,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioCodec {
    AacLc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PixelFormat {
    #[serde(rename = "p010le")]
    P010Le,
    #[serde(rename = "nv12")]
    Nv12,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorRange {
    Tv,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub controller_port: u16,
    pub request_timeout_ms: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: String::new(),
            controller_port: DEFAULT_CONTROLLER_PORT,
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    pub codec: VideoCodec,
    pub profile: String,
    pub pixel_format: PixelFormat,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub constant_bit_rate: bool,
    pub gop_size: u32,
    pub bframes: u32,
    pub realtime: bool,
    pub colorspace: String,
    pub color_primaries: String,
    pub color_trc: String,
    pub color_range: ColorRange,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            codec: VideoCodec::Hevc,
            profile: "main10".to_owned(),
            pixel_format: PixelFormat::P010Le,
            width: 3840,
            height: 2160,
            fps: 60,
            bitrate_kbps: 40_000,
            constant_bit_rate: true,
            gop_size: 120,
            bframes: 0,
            realtime: true,
            colorspace: "bt709".to_owned(),
            color_primaries: "bt709".to_owned(),
            color_trc: "bt709".to_owned(),
            color_range: ColorRange::Tv,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u16,
    pub bitrate_kbps: u32,
    pub aac_at_mode: u32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            codec: AudioCodec::AacLc,
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: 320,
            aac_at_mode: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MuxConfig {
    pub program_number: u16,
    pub transport_stream_id: u16,
    pub pmt_pid: u16,
    pub video_pid: u16,
    pub audio_pid: u16,
}

impl Default for MuxConfig {
    fn default() -> Self {
        Self {
            program_number: 1,
            transport_stream_id: 1,
            pmt_pid: 0x1000,
            video_pid: 0x0100,
            audio_pid: 0x0101,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeiConfig {
    pub uuid: String,
    pub flags: u8,
}

impl Default for SeiConfig {
    fn default() -> Self {
        Self {
            uuid: DEFAULT_SEI_UUID.to_owned(),
            flags: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeConfig {
    pub port: u16,
    pub count: u32,
    pub timeout_ms: u64,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PROBE_PORT,
            count: DEFAULT_PROBE_COUNT,
            timeout_ms: DEFAULT_PROBE_TIMEOUT_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SrtConfig {
    pub input_bw_bytes_per_sec: u64,
    pub max_bw_bytes_per_sec: u64,
    pub overhead_bw_percent: u8,
    pub timeout_ms: u64,
    pub tlpktdrop: bool,
}

impl Default for SrtConfig {
    fn default() -> Self {
        Self {
            input_bw_bytes_per_sec: DEFAULT_INPUT_BW_BYTES_PER_SEC,
            max_bw_bytes_per_sec: DEFAULT_MAX_BW_BYTES_PER_SEC,
            overhead_bw_percent: DEFAULT_OVERHEAD_BW_PERCENT,
            timeout_ms: DEFAULT_SRT_TIMEOUT_MS,
            tlpktdrop: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReconnectConfig {
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub multiplier: u32,
    pub max_retries: Option<u32>,
}

impl Default for ReconnectConfig {
    fn default() -> Self {
        Self {
            initial_backoff_ms: DEFAULT_INITIAL_BACKOFF_MS,
            max_backoff_ms: DEFAULT_MAX_BACKOFF_MS,
            multiplier: DEFAULT_BACKOFF_MULTIPLIER,
            max_retries: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamerConfig {
    pub schema_version: u32,
    pub server: ServerConfig,
    pub video: VideoConfig,
    pub audio: AudioConfig,
    pub mux: MuxConfig,
    pub sei: SeiConfig,
    pub probe: ProbeConfig,
    pub srt: SrtConfig,
    pub egress_interface: String,
    pub reconnect: ReconnectConfig,
}

impl Default for StreamerConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            server: ServerConfig::default(),
            video: VideoConfig::default(),
            audio: AudioConfig::default(),
            mux: MuxConfig::default(),
            sei: SeiConfig::default(),
            probe: ProbeConfig::default(),
            srt: SrtConfig::default(),
            egress_interface: DEFAULT_EGRESS_INTERFACE.to_owned(),
            reconnect: ReconnectConfig::default(),
        }
    }
}

impl StreamerConfig {
    pub fn from_json_str(text: &str) -> Result<Self, ConfigError> {
        let mut value: Value =
            serde_json::from_str(text).map_err(|error| ConfigError::Json(error.to_string()))?;
        require_server_host(&value)?;
        fill_missing_keys(&mut value)?;
        let config: Self = serde_json::from_value(value)
            .map_err(|error| ConfigError::Json(error.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|error| {
            ConfigError::Io(format!("{}: {error}", path.display()))
        })?;
        Self::from_json_str(&text)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        check(
            self.schema_version == CONFIG_SCHEMA_VERSION,
            "schema_version",
            format!(
                "unsupported schema_version {} (expected {})",
                self.schema_version, CONFIG_SCHEMA_VERSION
            ),
        )?;
        check(
            !self.server.host.trim().is_empty(),
            "server.host",
            "must not be empty",
        )?;
        check(
            self.server.controller_port != 0,
            "server.controller_port",
            "must be in 1..=65535",
        )?;
        check(
            self.server.request_timeout_ms > 0 && self.server.request_timeout_ms <= 600_000,
            "server.request_timeout_ms",
            "must be in 1..=600000",
        )?;
        check(
            !self.video.profile.trim().is_empty(),
            "video.profile",
            "must not be empty",
        )?;
        check(self.video.width > 0, "video.width", "must be nonzero")?;
        check(self.video.height > 0, "video.height", "must be nonzero")?;
        check(self.video.fps > 0, "video.fps", "must be nonzero")?;
        check(
            self.video.bitrate_kbps > 0,
            "video.bitrate_kbps",
            "must be nonzero",
        )?;
        check(
            self.video.gop_size > 0,
            "video.gop_size",
            "must be nonzero",
        )?;
        check(
            !self.video.colorspace.trim().is_empty(),
            "video.colorspace",
            "must not be empty",
        )?;
        check(
            !self.video.color_primaries.trim().is_empty(),
            "video.color_primaries",
            "must not be empty",
        )?;
        check(
            !self.video.color_trc.trim().is_empty(),
            "video.color_trc",
            "must not be empty",
        )?;
        check(
            self.audio.sample_rate > 0,
            "audio.sample_rate",
            "must be nonzero",
        )?;
        check(
            self.audio.channels > 0 && self.audio.channels <= MAX_AUDIO_CHANNELS,
            "audio.channels",
            format!("must be in 1..={MAX_AUDIO_CHANNELS}"),
        )?;
        check(
            self.audio.bitrate_kbps > 0,
            "audio.bitrate_kbps",
            "must be nonzero",
        )?;
        check(
            self.mux.program_number != 0,
            "mux.program_number",
            "must be nonzero",
        )?;
        for (name, pid) in [
            ("mux.pmt_pid", self.mux.pmt_pid),
            ("mux.video_pid", self.mux.video_pid),
            ("mux.audio_pid", self.mux.audio_pid),
        ] {
            check(
                pid > 0 && pid <= MAX_ELEMENTARY_PID,
                name,
                format!("must be in 1..={MAX_ELEMENTARY_PID}"),
            )?;
        }
        check(
            self.mux.pmt_pid != self.mux.video_pid
                && self.mux.pmt_pid != self.mux.audio_pid
                && self.mux.video_pid != self.mux.audio_pid,
            "mux",
            "pmt_pid, video_pid, and audio_pid must be distinct",
        )?;
        check(
            parse_uuid(&self.sei.uuid).is_some(),
            "sei.uuid",
            "must be a 16-byte UUID",
        )?;
        check(
            self.probe.port != 0,
            "probe.port",
            "must be in 1..=65535",
        )?;
        check(
            self.probe.count > 0 && self.probe.count <= MAX_PROBE_COUNT,
            "probe.count",
            format!("must be in 1..={MAX_PROBE_COUNT}"),
        )?;
        check(
            self.probe.timeout_ms > 0,
            "probe.timeout_ms",
            "must be nonzero",
        )?;
        check(
            self.srt.input_bw_bytes_per_sec > 0,
            "srt.input_bw_bytes_per_sec",
            "must be nonzero",
        )?;
        check(
            self.srt.overhead_bw_percent <= 100,
            "srt.overhead_bw_percent",
            "must be in 0..=100",
        )?;
        check(
            self.srt.timeout_ms > 0,
            "srt.timeout_ms",
            "must be nonzero",
        )?;
        check(
            !self.egress_interface.trim().is_empty(),
            "egress_interface",
            "must not be empty",
        )?;
        check(
            self.reconnect.initial_backoff_ms > 0,
            "reconnect.initial_backoff_ms",
            "must be nonzero",
        )?;
        check(
            self.reconnect.max_backoff_ms >= self.reconnect.initial_backoff_ms,
            "reconnect.max_backoff_ms",
            "must be at least initial_backoff_ms",
        )?;
        check(
            self.reconnect.multiplier >= 1,
            "reconnect.multiplier",
            "must be at least 1",
        )?;
        if let Some(max_retries) = self.reconnect.max_retries {
            check(
                max_retries > 0,
                "reconnect.max_retries",
                "must be nonzero when present",
            )?;
        }
        Ok(())
    }
}

fn check(condition: bool, field: &str, message: impl fmt::Display) -> Result<(), ConfigError> {
    if condition {
        Ok(())
    } else {
        Err(ConfigError::Invalid(format!("{field}: {message}")))
    }
}

fn require_server_host(value: &Value) -> Result<(), ConfigError> {
    if !value.is_object() {
        return Err(ConfigError::Invalid(
            "config root must be a JSON object".to_owned(),
        ));
    }
    let Some(server) = value.get("server") else {
        return Err(ConfigError::Invalid(
            "server.host is required in streamer.json".to_owned(),
        ));
    };
    let Some(server) = server.as_object() else {
        return Err(ConfigError::Invalid(
            "server must be a JSON object".to_owned(),
        ));
    };
    match server.get("host") {
        None => Err(ConfigError::Invalid(
            "server.host is required in streamer.json".to_owned(),
        )),
        Some(Value::String(_)) => Ok(()),
        Some(_) => Err(ConfigError::Invalid(
            "server.host must be a string".to_owned(),
        )),
    }
}

pub fn default_config_value() -> Result<Value, ConfigError> {
    let mut value = serde_json::to_value(StreamerConfig::default())
        .map_err(|error| ConfigError::Json(error.to_string()))?;
    if let Some(server) = value.get_mut("server").and_then(Value::as_object_mut) {
        server.remove("host");
    }
    Ok(value)
}

pub fn fill_missing_keys(existing: &mut Value) -> Result<Vec<String>, ConfigError> {
    if !existing.is_object() {
        return Err(ConfigError::Invalid(
            "config root must be a JSON object".to_owned(),
        ));
    }
    let defaults = default_config_value()?;
    let mut added = Vec::new();
    fill_object(existing, &defaults, "", &mut added);
    Ok(added)
}

fn fill_object(existing: &mut Value, defaults: &Value, prefix: &str, added: &mut Vec<String>) {
    let Some(default_map) = defaults.as_object() else {
        return;
    };
    let Some(existing_map) = existing.as_object_mut() else {
        return;
    };
    for (key, default_value) in default_map {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match existing_map.get_mut(key) {
            None => {
                existing_map.insert(key.clone(), default_value.clone());
                added.push(path);
            }
            Some(value) if default_value.is_object() && value.is_object() => {
                fill_object(value, default_value, &path, added);
            }
            Some(_) => {}
        }
    }
}

pub fn default_config_json() -> Result<String, ConfigError> {
    let value = default_config_value()?;
    serde_json::to_string_pretty(&value).map_err(|error| ConfigError::Json(error.to_string()))
}
