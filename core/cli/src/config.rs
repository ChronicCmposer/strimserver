use std::env;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::theme::Color;

pub const DEFAULT_STRIMSERVER_BASE_URL: &str = "https://strim.cmposer.cc:4000";
pub const DEFAULT_INFERENCE_BASE_URL: &str = "https://opencode.ai/inference/go/openai/v1";
pub const DEFAULT_MODEL: &str = "deepseek-v4.1-flash-fast";
pub const DEFAULT_TEXT_COLOR: &str = "#ffffff";
pub const DEFAULT_THINKING_TEXT_COLOR: &str = "#b0b0b0";
pub const DEFAULT_TOOL_CALL_COLOR: &str = "#ffffff";
pub const DEFAULT_AGENT_RESPONSE_COLOR: &str = "#ffffff";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl From<io::Error> for ConfigError {
    fn from(error: io::Error) -> Self {
        Self::new(error.to_string())
    }
}

fn default_strimserver_base_url() -> String {
    DEFAULT_STRIMSERVER_BASE_URL.to_owned()
}

fn default_inference_base_url() -> String {
    DEFAULT_INFERENCE_BASE_URL.to_owned()
}

fn default_model() -> String {
    DEFAULT_MODEL.to_owned()
}

fn default_text_color() -> String {
    DEFAULT_TEXT_COLOR.to_owned()
}

fn default_thinking_text_color() -> String {
    DEFAULT_THINKING_TEXT_COLOR.to_owned()
}

fn default_tool_call_color() -> String {
    DEFAULT_TOOL_CALL_COLOR.to_owned()
}

fn default_agent_response_color() -> String {
    DEFAULT_AGENT_RESPONSE_COLOR.to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    pub opencode_api_token: String,
    #[serde(default = "default_strimserver_base_url")]
    pub strimserver_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strimserver_auth_token: Option<String>,
    #[serde(default = "default_inference_base_url")]
    pub inference_base_url: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default = "default_text_color")]
    pub text_color: String,
    #[serde(default = "default_thinking_text_color")]
    pub thinking_text_color: String,
    #[serde(default = "default_tool_call_color")]
    pub tool_call_color: String,
    #[serde(default = "default_agent_response_color")]
    pub agent_response_color: String,
}

impl Config {
    pub fn with_required(opencode_api_token: String, strimserver_base_url: String) -> Self {
        Self {
            opencode_api_token,
            strimserver_base_url,
            strimserver_auth_token: None,
            inference_base_url: default_inference_base_url(),
            model: default_model(),
            system_prompt: String::new(),
            text_color: default_text_color(),
            thinking_text_color: default_thinking_text_color(),
            tool_call_color: default_tool_call_color(),
            agent_response_color: default_agent_response_color(),
        }
    }

    pub fn parse_json(input: &str) -> Result<Self, ConfigError> {
        let parsed: Self = serde_json::from_str(input)
            .map_err(|error| ConfigError::new(format!("invalid config: {error}")))?;
        parsed.validate()
    }

    pub fn validate(mut self) -> Result<Self, ConfigError> {
        if self.opencode_api_token.trim().is_empty() {
            return Err(ConfigError::new("opencodeApiToken must not be empty"));
        }

        let (scheme, _authority) = parse_absolute_url(&self.strimserver_base_url, "strimserverBaseUrl")?;
        if scheme != "https" {
            return Err(ConfigError::new(
                "strimserverBaseUrl must use https (mTLS client certificates are required)",
            ));
        }
        self.strimserver_base_url = strip_trailing_slash(&self.strimserver_base_url);

        parse_absolute_url(&self.inference_base_url, "inferenceBaseUrl")?;

        validate_model(&self.model)?;

        validate_color(&self.text_color, "textColor")?;
        validate_color(&self.thinking_text_color, "thinkingTextColor")?;
        validate_color(&self.tool_call_color, "toolCallColor")?;
        validate_color(&self.agent_response_color, "agentResponseColor")?;

        Ok(self)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, ConfigError> {
        let contents = fs::read_to_string(path).map_err(|error| {
            ConfigError::new(format!("read config {}: {error}", path.display()))
        })?;
        Self::parse_json(&contents)
    }

    pub fn write_atomic(path: &Path, config: &Self) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|error| {
                    ConfigError::new(format!("create config directory {}: {error}", parent.display()))
                })?;
            }
        }

        let mut json = serde_json::to_string_pretty(config)
            .map_err(|error| ConfigError::new(format!("encode config: {error}")))?;
        json.push('\n');

        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| ConfigError::new(format!("invalid config path {}", path.display())))?;
        let directory = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp_path = directory.join(format!(
            ".{file_name}.{}.{}.tmp",
            std::process::id(),
            nanos
        ));

        let write_result = write_temp_file(&temp_path, json.as_bytes());
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }

        if let Err(error) = fs::rename(&temp_path, path) {
            let _ = fs::remove_file(&temp_path);
            return Err(ConfigError::new(format!(
                "replace config {}: {error}",
                path.display()
            )));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = fs::Permissions::from_mode(0o600);
            if let Err(error) = fs::set_permissions(path, permissions) {
                return Err(ConfigError::new(format!(
                    "set config permissions {}: {error}",
                    path.display()
                )));
            }
        }

        Ok(())
    }
}

fn write_temp_file(path: &Path, contents: &[u8]) -> Result<(), ConfigError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| ConfigError::new(format!("create temp config {}: {error}", path.display())))?;
    file.write_all(contents)
        .map_err(|error| ConfigError::new(format!("write temp config {}: {error}", path.display())))?;
    file.sync_all()
        .map_err(|error| ConfigError::new(format!("sync temp config {}: {error}", path.display())))?;
    Ok(())
}

pub fn config_path_from(
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, ConfigError> {
    let base = match xdg_config_home {
        Some(path) if !path.as_os_str().is_empty() => path.to_path_buf(),
        _ => match home {
            Some(path) if !path.as_os_str().is_empty() => path.join(".config"),
            _ => {
                return Err(ConfigError::new(
                    "cannot resolve config directory: set XDG_CONFIG_HOME or HOME",
                ))
            }
        },
    };
    Ok(base.join("strimserver").join("config.json"))
}

pub fn config_path() -> Result<PathBuf, ConfigError> {
    let xdg = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let home = env::var_os("HOME").map(PathBuf::from);
    config_path_from(xdg.as_deref(), home.as_deref())
}

pub fn load_or_bootstrap_with<W, F>(
    path: &Path,
    prompt: &mut W,
    mut read_line: F,
) -> Result<Config, ConfigError>
where
    W: Write,
    F: FnMut(bool) -> Result<String, ConfigError>,
{
    match fs::read_to_string(path) {
        Ok(contents) => return Config::parse_json(&contents),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(ConfigError::new(format!(
                "read config {}: {error}",
                path.display()
            )))
        }
    }

    prompt.write_all(b"opencodeApiToken: ")?;
    prompt.flush()?;
    let token = read_line(true)?;
    if token.trim().is_empty() {
        return Err(ConfigError::new("opencodeApiToken must not be empty"));
    }

    let base_prompt = format!("strimserverBaseUrl [{DEFAULT_STRIMSERVER_BASE_URL}]: ");
    prompt.write_all(base_prompt.as_bytes())?;
    prompt.flush()?;
    let base_url = read_line(false)?;
    let base_url = if base_url.trim().is_empty() {
        DEFAULT_STRIMSERVER_BASE_URL.to_owned()
    } else {
        base_url
    };

    let config = Config::with_required(token, base_url).validate()?;
    Config::write_atomic(path, &config)?;
    Ok(config)
}

pub fn load_or_bootstrap_from_env() -> Result<Config, ConfigError> {
    let path = config_path()?;
    let stderr = io::stderr();
    let mut prompt = stderr.lock();
    load_or_bootstrap_with(&path, &mut prompt, read_line_from_stdin)
}

fn read_line_from_stdin(secret: bool) -> Result<String, ConfigError> {
    if secret && crate::theme::stdin_is_tty() {
        read_secret_line_tty()
    } else {
        read_plain_stdin_line()
    }
}

fn read_plain_stdin_line() -> Result<String, ConfigError> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = String::new();
    let read = input
        .read_line(&mut line)
        .map_err(|error| ConfigError::new(format!("read stdin: {error}")))?;
    if read == 0 {
        return Err(ConfigError::new("unexpected end of input"));
    }
    Ok(strip_line_ending(line))
}

#[cfg(unix)]
fn read_secret_line_tty() -> Result<String, ConfigError> {
    use std::os::unix::io::AsRawFd;
    let stdin = io::stdin();
    let fd = stdin.as_raw_fd();
    let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
    if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
        return read_plain_stdin_line();
    }
    let mut silent = original;
    silent.c_lflag &= !libc::ECHO;
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &silent) } != 0 {
        return read_plain_stdin_line();
    }
    let result = read_plain_stdin_line();
    unsafe {
        libc::tcsetattr(fd, libc::TCSAFLUSH, &original);
    }
    let _ = writeln!(io::stderr());
    result
}

#[cfg(not(unix))]
fn read_secret_line_tty() -> Result<String, ConfigError> {
    read_plain_stdin_line()
}

fn strip_line_ending(mut line: String) -> String {
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    line
}

fn strip_trailing_slash(raw: &str) -> String {
    if raw.contains('?') || raw.contains('#') {
        return raw.to_owned();
    }
    let mut normalized = raw.to_owned();
    while normalized.ends_with('/') && normalized.len() > 1 {
        normalized.pop();
    }
    normalized
}

fn validate_color(value: &str, field: &str) -> Result<(), ConfigError> {
    Color::parse(value).map_err(|error| ConfigError::new(format!("{field}: {error}")))?;
    Ok(())
}

fn validate_model(model: &str) -> Result<(), ConfigError> {
    if model.trim().is_empty() {
        return Err(ConfigError::new("model must not be empty"));
    }
    if model != model.trim() || model.chars().any(char::is_whitespace) {
        return Err(ConfigError::new(
            "model must be a bare wire model id without whitespace",
        ));
    }
    if model.contains('/') {
        return Err(ConfigError::new(
            "model must be a bare wire model id without a provider prefix",
        ));
    }
    Ok(())
}

fn parse_absolute_url<'a>(raw: &'a str, field: &str) -> Result<(String, &'a str), ConfigError> {
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ConfigError::new(format!("{field} must be a non-empty URL")));
    }
    let separator = raw
        .find("://")
        .ok_or_else(|| ConfigError::new(format!("{field} must be an absolute URL")))?;
    let scheme = raw[..separator].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(ConfigError::new(format!(
            "{field} must use http or https"
        )));
    }
    let rest = &raw[separator + 3..];
    if rest.is_empty() {
        return Err(ConfigError::new(format!("{field} must include a host")));
    }
    let authority_end = rest
        .find(|c| c == '/' || c == '?' || c == '#')
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err(ConfigError::new(format!("{field} must include a host")));
    }
    if authority.contains('@') {
        return Err(ConfigError::new(format!(
            "{field} must not contain userinfo"
        )));
    }
    validate_authority(authority, field)?;
    Ok((scheme, authority))
}

fn validate_authority(authority: &str, field: &str) -> Result<(), ConfigError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| ConfigError::new(format!("{field} has an invalid host")))?;
        if close == 0 {
            return Err(ConfigError::new(format!("{field} must include a host")));
        }
        let suffix = &rest[close + 1..];
        if !suffix.is_empty() {
            let port = suffix
                .strip_prefix(':')
                .ok_or_else(|| ConfigError::new(format!("{field} has an invalid authority")))?;
            validate_port(port, field)?;
        }
        return Ok(());
    }

    let mut parts = authority.split(':');
    let host = parts.next().unwrap_or("");
    if host.is_empty() {
        return Err(ConfigError::new(format!("{field} must include a host")));
    }
    if let Some(port) = parts.next() {
        validate_port(port, field)?;
    }
    if parts.next().is_some() {
        return Err(ConfigError::new(format!(
            "{field} has an invalid host or port"
        )));
    }
    Ok(())
}

fn validate_port(port: &str, field: &str) -> Result<(), ConfigError> {
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ConfigError::new(format!("{field} has an invalid port")));
    }
    let parsed: u32 = port
        .parse()
        .map_err(|_| ConfigError::new(format!("{field} has an invalid port")))?;
    if parsed == 0 || parsed > 65_535 {
        return Err(ConfigError::new(format!("{field} has an invalid port")));
    }
    Ok(())
}
