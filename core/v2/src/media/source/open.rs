use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use crate::ffi::srt::{SrtAvio, SrtSession};
use crate::media::av::{AvError, InputDemuxer};

use super::deadline::Deadline;
use super::stream::{DEFAULT_DEMUX_TIMEOUT, LIVE_FFLAGS};

pub fn open_offline_demux(url: &str) -> Result<InputDemuxer, AvError> {
    open_offline_demux_with_timeout(url, DEFAULT_DEMUX_TIMEOUT)
}

pub fn open_offline_demux_with_timeout(
    url: &str,
    timeout: Duration,
) -> Result<InputDemuxer, AvError> {
    let timeout_us = timeout.as_micros().to_string();
    let options = [
        ("timeout", timeout_us.as_str()),
        ("rw_timeout", timeout_us.as_str()),
        ("fflags", LIVE_FFLAGS),
    ];
    let deadline = Arc::new(Deadline::with_timeout(timeout));
    InputDemuxer::open_with_options(url, None, &options, deadline)
}

pub fn open_live_demux(
    session: SrtSession,
    cancel: Arc<AtomicBool>,
    timeout: Duration,
    options: &[(&str, &str)],
) -> Result<InputDemuxer, AvError> {
    let deadline = Arc::new(Deadline::with_cancel_and_timeout(
        cancel.clone(),
        timeout,
    ));
    let mut all_options = Vec::with_capacity(options.len() + 1);
    all_options.push(("fflags", LIVE_FFLAGS));
    all_options.extend_from_slice(options);
    let io = SrtAvio::new(session, cancel).into_avio()?;
    InputDemuxer::open_with_custom_io(io, "mpegts", &all_options, deadline)
}
