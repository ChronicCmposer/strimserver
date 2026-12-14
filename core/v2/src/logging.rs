use core::ffi::c_int;
use std::collections::HashMap;
use std::fmt;
use std::io::{self, Write};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use crate::secret::Redactor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfmpegLogLevel {
    Quiet,
    Panic,
    Fatal,
    Error,
    Warning,
    Info,
    Verbose,
    Debug,
    Trace,
}

impl FfmpegLogLevel {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "quiet" | "-8" => Some(Self::Quiet),
            "panic" | "0" => Some(Self::Panic),
            "fatal" | "8" => Some(Self::Fatal),
            "error" | "16" => Some(Self::Error),
            "warning" | "24" => Some(Self::Warning),
            "info" | "32" => Some(Self::Info),
            "verbose" | "40" => Some(Self::Verbose),
            "debug" | "48" => Some(Self::Debug),
            "trace" | "56" => Some(Self::Trace),
            _ => None,
        }
    }

    pub fn resolve(value: Option<&str>) -> Self {
        value.and_then(Self::parse).unwrap_or(Self::Info)
    }

    pub fn from_env() -> Self {
        Self::resolve(std::env::var("FFMPEG_LOG_LEVEL").ok().as_deref())
    }

    pub fn rust_filter(self) -> log::LevelFilter {
        match self {
            Self::Quiet => log::LevelFilter::Off,
            Self::Panic | Self::Fatal | Self::Error => log::LevelFilter::Error,
            Self::Warning => log::LevelFilter::Warn,
            Self::Info => log::LevelFilter::Info,
            Self::Verbose | Self::Debug => log::LevelFilter::Debug,
            Self::Trace => log::LevelFilter::Trace,
        }
    }

    pub fn av_level(self) -> c_int {
        use crate::ffi::av::avutil::{
            AV_LOG_DEBUG, AV_LOG_ERROR, AV_LOG_FATAL, AV_LOG_INFO, AV_LOG_PANIC, AV_LOG_QUIET,
            AV_LOG_VERBOSE, AV_LOG_WARNING,
        };

        const AV_LOG_TRACE: c_int = 56;

        match self {
            Self::Quiet => AV_LOG_QUIET,
            Self::Panic => AV_LOG_PANIC,
            Self::Fatal => AV_LOG_FATAL,
            Self::Error => AV_LOG_ERROR,
            Self::Warning => AV_LOG_WARNING,
            Self::Info => AV_LOG_INFO,
            Self::Verbose => AV_LOG_VERBOSE,
            Self::Debug => AV_LOG_DEBUG,
            Self::Trace => AV_LOG_TRACE,
        }
    }
}

impl Default for FfmpegLogLevel {
    fn default() -> Self {
        Self::Info
    }
}

static LOGGER: StderrLogger = StderrLogger;
static REDACTOR: OnceLock<RwLock<Redactor>> = OnceLock::new();
static TOLERATED_LAST: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

pub fn init(level: FfmpegLogLevel) {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(level.rust_filter());
    install_av_log(level);
}

pub fn init_from_config(value: &str) -> FfmpegLogLevel {
    let level = FfmpegLogLevel::resolve(Some(value));
    init(level);
    if FfmpegLogLevel::parse(value).is_none() {
        log::warn!(
            target: "supervisor",
            "unknown FFMPEG_LOG_LEVEL={value:?}; using info",
        );
    }
    level
}

pub fn init_from_env() -> FfmpegLogLevel {
    match std::env::var("FFMPEG_LOG_LEVEL") {
        Ok(raw) => init_from_config(&raw),
        Err(_) => {
            init(FfmpegLogLevel::Info);
            FfmpegLogLevel::Info
        }
    }
}

pub fn install_redactor(redactor: Redactor) {
    *redactor_slot()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = redactor;
}

pub fn add_secret(secret: impl AsRef<[u8]>) {
    redactor_slot()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .add_secret(secret);
}

pub fn redact(input: &str) -> String {
    redactor_slot()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .redact(input)
}

pub fn redact_error(input: &str) -> String {
    redactor_slot()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .redact_error(input)
}

fn redactor_slot() -> &'static RwLock<Redactor> {
    REDACTOR.get_or_init(|| RwLock::new(Redactor::new()))
}

pub fn install_av_log(level: FfmpegLogLevel) {
    crate::ffi::av::log_bridge::install(level.av_level());
}

pub fn install_av_log_from_env() {
    install_av_log(FfmpegLogLevel::from_env());
}

pub fn log_tolerated_error(task: &str, args: fmt::Arguments<'_>) {
    log_tolerated(log::Level::Error, task, args);
}

pub fn log_tolerated_warn(task: &str, args: fmt::Arguments<'_>) {
    log_tolerated(log::Level::Warn, task, args);
}

fn log_tolerated(level: log::Level, task: &str, args: fmt::Arguments<'_>) {
    let now = Instant::now();
    let last = TOLERATED_LAST.get_or_init(|| Mutex::new(HashMap::new()));
    let mut last = last
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if last
        .get(task)
        .is_some_and(|previous| now.duration_since(*previous) < Duration::from_secs(1))
    {
        return;
    }
    last.insert(task.to_owned(), now);
    drop(last);
    log::log!(target: task, level, "{}", args);
}

pub struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let task = task_for(record.target());
        let message = format!("{}", record.args());
        write_line(record.level(), &task, &message);
    }

    fn flush(&self) {
        let _ = io::stderr().flush();
    }
}

pub fn emit_libav_line(level: c_int, message: &str) {
    if message.is_empty() {
        return;
    }
    write_line(av_level_to_log(level), "libav", message);
}

fn av_level_to_log(level: c_int) -> log::Level {
    if level <= 16 {
        log::Level::Error
    } else if level <= 24 {
        log::Level::Warn
    } else if level <= 32 {
        log::Level::Info
    } else if level <= 48 {
        log::Level::Debug
    } else {
        log::Level::Trace
    }
}

fn write_line(level: log::Level, task: &str, message: &str) {
    let level = match level {
        log::Level::Error => "error",
        log::Level::Warn => "warn",
        log::Level::Info => "info",
        log::Level::Debug => "debug",
        log::Level::Trace => "trace",
    };
    let redacted = redact_error(message);
    let line = format!(
        "ts={} level={} task={} msg=\"{}\"\n",
        iso8601_utc(SystemTime::now()),
        level,
        task_for(task),
        escape_message(&redacted),
    );
    let mut stderr = io::stderr().lock();
    let _ = stderr.write_all(line.as_bytes());
}

fn task_for(target: &str) -> String {
    if target.is_empty() {
        return "main".to_owned();
    }
    target
        .trim()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn escape_message(message: &str) -> String {
    let mut escaped = String::with_capacity(message.len());
    for character in message.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{{{:x}}}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped
}

fn iso8601_utc(time: SystemTime) -> String {
    let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since_epoch.as_secs() as i64;
    let millis = since_epoch.subsec_millis();
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        second_of_day / 3_600,
        (second_of_day % 3_600) / 60,
        second_of_day % 60,
    )
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year =
        day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d113_default_libav_log_level_is_info_not_debug_or_trace() {
        assert_eq!(FfmpegLogLevel::resolve(None), FfmpegLogLevel::Info);
        assert_eq!(FfmpegLogLevel::resolve(Some("")), FfmpegLogLevel::Info);
        assert_eq!(FfmpegLogLevel::resolve(Some("garbage")), FfmpegLogLevel::Info);
        assert_eq!(FfmpegLogLevel::default(), FfmpegLogLevel::Info);
        assert_eq!(
            FfmpegLogLevel::Info.av_level(),
            crate::ffi::av::avutil::AV_LOG_INFO,
            "default av_log_set_level must be info"
        );
        assert_eq!(FfmpegLogLevel::Info.rust_filter(), log::LevelFilter::Info);
    }

    #[test]
    fn d113_explicit_debug_knob_is_preserved() {
        assert_eq!(FfmpegLogLevel::resolve(Some("debug")), FfmpegLogLevel::Debug);
        assert_eq!(FfmpegLogLevel::resolve(Some("trace")), FfmpegLogLevel::Trace);
        assert_eq!(FfmpegLogLevel::Debug.rust_filter(), log::LevelFilter::Debug);
        assert_eq!(FfmpegLogLevel::Trace.av_level(), 56);
        assert!(
            FfmpegLogLevel::Warning.av_level() < FfmpegLogLevel::Info.av_level(),
            "warnings/errors must remain enabled below info"
        );
    }
}
