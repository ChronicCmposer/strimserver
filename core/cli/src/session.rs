use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::config::{ConfigError, config_path, load_or_bootstrap_with};
use crate::llm::preflight::UsageSnapshot;
use crate::llm::{ChatMessage, InferenceClient, StreamEvent};
use crate::render::Renderer;
use crate::signal::Shutdown;
use crate::stats::{self, SessionStats};
use crate::strimserver::StrimserverClient;
use crate::theme::{self, Theme};
use crate::tools::ToolRegistry;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    Line(String),
    Eof,
    Shutdown,
}

pub trait LineInput {
    fn read_line(&mut self, shutdown: &Shutdown, secret: bool) -> ReadOutcome;
}

pub struct MemoryInput {
    buffer: Vec<u8>,
    position: usize,
}

impl MemoryInput {
    pub fn new(text: &str) -> Self {
        Self {
            buffer: text.as_bytes().to_vec(),
            position: 0,
        }
    }
}

impl LineInput for MemoryInput {
    fn read_line(&mut self, shutdown: &Shutdown, _secret: bool) -> ReadOutcome {
        if shutdown.is_shutting_down() {
            return ReadOutcome::Shutdown;
        }
        if self.position >= self.buffer.len() {
            return ReadOutcome::Eof;
        }
        let rest = &self.buffer[self.position..];
        match rest.iter().position(|byte| *byte == b'\n') {
            Some(offset) => {
                let raw = &rest[..=offset];
                self.position += offset + 1;
                ReadOutcome::Line(decode_line(raw))
            }
            None => {
                let raw = rest;
                self.position = self.buffer.len();
                ReadOutcome::Line(decode_line(raw))
            }
        }
    }
}

pub struct StdinInput {
    fd: libc::c_int,
    buffer: Vec<u8>,
}

impl StdinInput {
    pub fn new() -> Self {
        Self {
            fd: 0,
            buffer: Vec::new(),
        }
    }

    fn read_secret(&mut self, shutdown: &Shutdown) -> ReadOutcome {
        #[cfg(unix)]
        {
            let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
            if unsafe { libc::tcgetattr(self.fd, &mut original) } == 0 {
                let mut silent = original;
                silent.c_lflag &= !libc::ECHO;
                if unsafe { libc::tcsetattr(self.fd, libc::TCSAFLUSH, &silent) } == 0 {
                    let outcome = self.read_plain(shutdown);
                    unsafe {
                        libc::tcsetattr(self.fd, libc::TCSAFLUSH, &original);
                    }
                    let newline = b"\n";
                    let _ = unsafe { libc::write(2, newline.as_ptr().cast(), 1) };
                    return outcome;
                }
            }
        }
        self.read_plain(shutdown)
    }

    fn read_plain(&mut self, shutdown: &Shutdown) -> ReadOutcome {
        loop {
            if let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
                let raw: Vec<u8> = self.buffer.drain(..=position).collect();
                return ReadOutcome::Line(decode_line(&raw));
            }
            if shutdown.is_shutting_down() {
                return ReadOutcome::Shutdown;
            }
            let mut descriptor = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut descriptor, 1, 100) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return ReadOutcome::Eof;
            }
            if ready == 0 {
                continue;
            }
            let mut chunk = [0u8; 512];
            let read = unsafe { libc::read(self.fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if read < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return ReadOutcome::Eof;
            }
            if read == 0 {
                if self.buffer.is_empty() {
                    return ReadOutcome::Eof;
                }
                let raw = std::mem::take(&mut self.buffer);
                return ReadOutcome::Line(decode_line(&raw));
            }
            self.buffer
                .extend_from_slice(&chunk[..usize::try_from(read).unwrap_or(0)]);
        }
    }
}

impl Default for StdinInput {
    fn default() -> Self {
        Self::new()
    }
}

impl LineInput for StdinInput {
    fn read_line(&mut self, shutdown: &Shutdown, secret: bool) -> ReadOutcome {
        if secret && theme::stdin_is_tty() {
            self.read_secret(shutdown)
        } else {
            self.read_plain(shutdown)
        }
    }
}

fn decode_line(raw: &[u8]) -> String {
    let without_newline = raw.strip_suffix(b"\n").unwrap_or(raw);
    let without_carriage = without_newline.strip_suffix(b"\r").unwrap_or(without_newline);
    String::from_utf8_lossy(without_carriage).into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorProbe {
    Auto,
    Fixed(Option<u16>),
}

pub struct SessionOptions {
    pub config_path: PathBuf,
    pub stdout_is_tty: bool,
    pub term: Option<String>,
    pub color_probe: ColorProbe,
    pub shutdown: Shutdown,
    pub inference_base_url_override: Option<String>,
}

fn term_looks_color_capable(term: &str) -> bool {
    if term.is_empty() || term.eq_ignore_ascii_case("dumb") {
        return false;
    }
    let lower = term.to_ascii_lowercase();
    lower.contains("256color")
        || lower.contains("256")
        || lower.starts_with("xterm")
        || lower.starts_with("screen")
        || lower.starts_with("tmux")
        || lower.starts_with("rxvt")
        || lower.starts_with("kitty")
        || lower.starts_with("alacritty")
        || lower.starts_with("foot")
        || lower.contains("color")
        || lower == "linux"
        || lower == "ansi"
}

fn query_tput_colors(term: Option<&str>) -> Option<u16> {
    let mut command = Command::new("tput");
    command.arg("colors");
    if let Some(term) = term {
        command.env("TERM", term);
    }
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.trim().parse::<u16>().ok()
}

pub fn check_terminal_colors(term: Option<&str>, probe: &ColorProbe) -> Result<(), String> {
    let term_text = term.unwrap_or("");
    if term_looks_color_capable(term_text) {
        return Ok(());
    }
    let colors = match probe {
        ColorProbe::Auto => query_tput_colors(term),
        ColorProbe::Fixed(value) => *value,
    };
    if colors.is_some_and(|count| count >= 256) {
        return Ok(());
    }
    Err(format!(
        "terminal does not support 256 colors (TERM={term_text:?})"
    ))
}

fn parse_tool_display_args(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Value::Object(Map::new());
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => value,
        Err(_) => Value::String(raw.to_owned()),
    }
}

fn write_failure<E: Write>(err: &mut E, message: &str) -> u8 {
    let _ = writeln!(err, "strimserver-cli: {message}");
    let _ = err.flush();
    1
}

fn finish_graceful<W: Write>(
    renderer: &mut Renderer<W>,
    inference: &InferenceClient,
    stats: &SessionStats,
    wall: Duration,
) {
    let usage = match inference.probe_usage(None) {
        Ok(snapshot) => Ok(snapshot),
        Err(error) => Err(error.message),
    };
    let summary = stats::format_session_summary(stats, wall, &usage);
    let _ = renderer.blank_line();
    let _ = renderer.stats(&summary);
    let _ = renderer.end_section();
}

fn finish_without_client<W: Write>(
    out: &mut W,
    stats: &SessionStats,
    wall: Duration,
    reason: &str,
) {
    let usage: Result<UsageSnapshot, String> = Err(reason.to_owned());
    let summary = stats::format_session_summary(stats, wall, &usage);
    let _ = writeln!(out, "{summary}");
    let _ = out.flush();
}

pub fn run_cli() -> u8 {
    let shutdown = match Shutdown::install() {
        Ok(shutdown) => shutdown,
        Err(error) => {
            let mut err = io::stderr().lock();
            return write_failure(&mut err, &format!("install signal handlers: {error}"));
        }
    };
    let path = match config_path() {
        Ok(path) => path,
        Err(error) => {
            let mut err = io::stderr().lock();
            return write_failure(&mut err, &error.message());
        }
    };
    let options = SessionOptions {
        config_path: path,
        stdout_is_tty: theme::stdout_is_tty(),
        term: env::var("TERM").ok(),
        color_probe: ColorProbe::Auto,
        shutdown,
        inference_base_url_override: None,
    };
    let mut input = StdinInput::new();
    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut out = stdout.lock();
    let mut err = stderr.lock();
    run_session(&mut input, &mut out, &mut err, options)
}

pub fn run_session<R: LineInput, W: Write, E: Write>(
    input: &mut R,
    out: &mut W,
    err: &mut E,
    options: SessionOptions,
) -> u8 {
    let session_start = Instant::now();
    let shutdown = options.shutdown.clone();
    let config_result = {
        let mut read_line = |secret: bool| -> Result<String, ConfigError> {
            match input.read_line(&shutdown, secret) {
                ReadOutcome::Line(line) => Ok(line),
                ReadOutcome::Eof => Err(ConfigError::new("unexpected end of input")),
                ReadOutcome::Shutdown => Err(ConfigError::new("aborted by shutdown")),
            }
        };
        load_or_bootstrap_with(&options.config_path, &mut *err, &mut read_line)
    };
    let mut config = match config_result {
        Ok(config) => config,
        Err(error) => {
            if shutdown.is_shutting_down() {
                let stats = SessionStats::new();
                finish_without_client(
                    out,
                    &stats,
                    session_start.elapsed(),
                    "aborted during startup",
                );
                return 0;
            }
            return write_failure(err, &error.message().to_owned());
        }
    };
    if let Some(override_base) = options.inference_base_url_override.as_ref() {
        config.inference_base_url = override_base.clone();
    }
    if options.stdout_is_tty {
        if let Err(message) = check_terminal_colors(options.term.as_deref(), &options.color_probe) {
            return write_failure(err, &message);
        }
    }
    let theme = match Theme::from_config(&config, options.stdout_is_tty) {
        Ok(theme) => theme,
        Err(message) => return write_failure(err, &message),
    };
    let mut renderer = Renderer::new(&mut *out, theme);
    let client = match StrimserverClient::from_config(&config) {
        Ok(client) => client,
        Err(error) => return write_failure(err, &error.message),
    };
    if let Err(error) = client.healthz() {
        return write_failure(err, &error.message);
    }
    let registry = ToolRegistry::with_client(client);
    let inference = match InferenceClient::from_config(&config) {
        Ok(inference) => inference,
        Err(error) => return write_failure(err, &error.message),
    };
    let preflight_usage = match inference.probe_usage(Some(&shutdown)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            if error.is_aborted() || shutdown.is_shutting_down() {
                let stats = SessionStats::new();
                finish_graceful(
                    &mut renderer,
                    &inference,
                    &stats,
                    session_start.elapsed(),
                );
                return 0;
            }
            return write_failure(err, &error.message);
        }
    };
    let _ = preflight_usage;
    if let Err(error) = inference.probe_models(Some(&shutdown)) {
        if error.is_aborted() || shutdown.is_shutting_down() {
            let stats = SessionStats::new();
            finish_graceful(
                &mut renderer,
                &inference,
                &stats,
                session_start.elapsed(),
            );
            return 0;
        }
        return write_failure(err, &error.message);
    }
    let tool_definitions = registry.definitions();
    let mut history: Vec<ChatMessage> = Vec::new();
    let mut stats = SessionStats::new();
    'outer: loop {
        if shutdown.is_shutting_down() {
            break;
        }
        if renderer.prompt().is_err() {
            break;
        }
        let line = match input.read_line(&shutdown, false) {
            ReadOutcome::Line(line) => line,
            ReadOutcome::Eof | ReadOutcome::Shutdown => {
                let _ = renderer.end_section();
                break;
            }
        };
        let _ = renderer.end_section();
        if line.trim().is_empty() {
            continue;
        }
        history.push(ChatMessage::user(line));
        stats.record_turn();
        let mut tool_executed = false;
        loop {
            if shutdown.is_shutting_down() {
                break 'outer;
            }
            let step_start = Instant::now();
            let mut first_token: Option<Instant> = None;
            let result = {
                let mut observer = |event: &StreamEvent| match event {
                    StreamEvent::Content(text) => {
                        if first_token.is_none() {
                            first_token = Some(Instant::now());
                        }
                        let _ = renderer.agent_response(text);
                    }
                    StreamEvent::Reasoning(text) => {
                        if first_token.is_none() {
                            first_token = Some(Instant::now());
                        }
                        let _ = renderer.thinking(text);
                    }
                    StreamEvent::ToolCallDelta { .. } | StreamEvent::Finish(_) => {}
                };
                inference.stream_chat(
                    &config.system_prompt,
                    &history,
                    &tool_definitions,
                    &mut observer,
                    Some(&shutdown),
                )
            };
            match result {
                Ok(outcome) => {
                    let duration = step_start.elapsed();
                    let ttft = first_token.map(|moment| moment.duration_since(step_start));
                    let _ = renderer.end_section();
                    let step = stats.begin_step();
                    let block =
                        stats::format_assistant_step(step, duration, ttft, &outcome.metadata);
                    stats.record_assistant(&outcome.metadata);
                    let _ = renderer.stats(&block);
                    let _ = renderer.blank_line();
                    let message = outcome.message;
                    if message.tool_calls.is_empty() {
                        history.push(ChatMessage::from_assistant(&message));
                        break;
                    }
                    history.push(ChatMessage::from_assistant(&message));
                    for call in &message.tool_calls {
                        if shutdown.is_shutting_down() {
                            break 'outer;
                        }
                        let display_args = parse_tool_display_args(&call.function.arguments);
                        let _ = renderer.tool_call(&call.function.name, &display_args);
                        let tool_start = Instant::now();
                        let tool_result = registry
                            .execute_raw(&call.function.name, &call.function.arguments);
                        let tool_duration = tool_start.elapsed();
                        let _ = renderer.tool_result(&tool_result.output);
                        let _ = renderer.end_section();
                        let tool_step = stats.begin_step();
                        let ok = !tool_result.is_error;
                        stats.record_tool(&call.function.name, tool_duration, ok);
                        let tool_block =
                            stats::format_tool_step(tool_step, &call.function.name, tool_duration, ok);
                        let _ = renderer.stats(&tool_block);
                        let _ = renderer.blank_line();
                        history.push(ChatMessage::tool(call.id.clone(), tool_result.output));
                        tool_executed = true;
                    }
                    continue;
                }
                Err(error) => {
                    if error.is_aborted() || shutdown.is_shutting_down() {
                        if !tool_executed
                            && matches!(history.last(), Some(ChatMessage::User { .. }))
                        {
                            history.pop();
                        }
                        break 'outer;
                    }
                    let _ = writeln!(err, "strimserver-cli: {}", error.message);
                    let _ = err.flush();
                    if !tool_executed
                        && matches!(history.last(), Some(ChatMessage::User { .. }))
                    {
                        history.pop();
                    }
                    break;
                }
            }
        }
    }
    finish_graceful(
        &mut renderer,
        &inference,
        &stats,
        session_start.elapsed(),
    );
    0
}
