//! Offline ("BRB") source (§5.11).
//!
//! The offline decoder runs continuously while egress is running.  It keeps
//! the latest decoded video frame and audio frame in the arbiter's one-slot
//! hot caches so a live-publisher loss can switch to BRB without waiting for a
//! seek (§5.11, §5.12 rule 5).
//!
//! On EOF the loop flushes the decoder, seeks to the start, and continues; if
//! the seek fails it reopens the file.  EOF is never a task exit.  A mid-run
//! decode/open failure is restartable (`OfflineDecode`); only startup
//! unreadability is fatal, which is classified by the caller using
//! [`OfflineError::is_startup`].
//!
//! The libav demux/decode calls are hidden behind [`OfflineDecoder`]; this
//! module therefore contains no `unsafe` (CONTRACT §1).  The concrete decoder
//! is supplied by the FFI wiring and tags each produced frame with the
//! generation passed into [`OfflineDecoder::next_event`].

use core::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::arbiter::{GenerationClock, OfflineSlots};
use super::av::{AudioFrame, VideoFrame};

/// v1 baked offline artifact (§5.11).
pub const DEFAULT_OFFLINE_FILE: &str = "/video-files/strimserver-offline-2160p60.mp4";

/// One decoded item from the offline file.
pub enum OfflineEvent {
    Video(VideoFrame),
    Audio(AudioFrame),
    /// End of file; the runner seeks/reopens and continues.
    Eof,
}

/// Offline file configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineConfig {
    path: String,
}

impl OfflineConfig {
    /// `OFFLINE_FILE`, defaulting to the v1 baked artifact (§5.11, §7.3).
    pub fn from_env(raw: Option<&str>) -> Self {
        let path = raw
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_OFFLINE_FILE);
        Self {
            path: path.to_owned(),
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

impl Default for OfflineConfig {
    fn default() -> Self {
        Self::from_env(None)
    }
}

/// Classification of offline failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfflineFailure {
    /// Cannot open/parse the file, or it has no video stream.  Fatal at
    /// startup (§5.11).
    Unavailable,
    /// The file could not be read or validated at startup.
    NoVideoStream,
    /// A mid-run decode error.  Restartable as `OfflineDecode` (§5.11).
    Decode,
    /// Seeking failed; the runner falls back to reopening.
    Seek,
    /// Reopening after a failed seek also failed.
    Reopen,
}

/// An offline error carrying the failing operation and libav code without any
/// path or secret in the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfflineError {
    pub failure: OfflineFailure,
    /// Negative `AVERROR_*` code or errno, `0` when not applicable.
    pub code: i32,
    /// Static operation name, e.g. `"avformat_open_input"`.
    pub operation: &'static str,
}

impl OfflineError {
    pub const fn new(failure: OfflineFailure, code: i32, operation: &'static str) -> Self {
        Self {
            failure,
            code,
            operation,
        }
    }

    /// Startup failures are fatal; everything after a successful open is
    /// restartable (§5.11, §8.2).
    pub fn is_startup(&self) -> bool {
        matches!(
            self.failure,
            OfflineFailure::Unavailable | OfflineFailure::NoVideoStream
        )
    }

    /// Whether the supervisor should restart the offline task with backoff.
    pub fn is_restartable(&self) -> bool {
        !self.is_startup()
    }
}

impl fmt::Display for OfflineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} failed ({:?}, code {})",
            self.operation, self.failure, self.code
        )
    }
}

impl std::error::Error for OfflineError {}

/// The demux/decode seam implemented by the FFI-backed offline source.
pub trait OfflineDecoder {
    /// Produce the next decoded event, tagging any frame with `generation`.
    ///
    /// `Eof` means the demuxer reached end of file; the runner then flushes,
    /// seeks to the start, and continues.
    fn next_event(&mut self, generation: u64) -> Result<OfflineEvent, OfflineError>;

    /// `avcodec_flush_buffers` before a seek/reopen (§5.11).
    fn flush(&mut self);

    /// Seek to the beginning of the file.
    fn seek_to_start(&mut self) -> Result<(), OfflineError>;

    /// Reopen the file when seeking is not possible.
    fn reopen(&mut self) -> Result<(), OfflineError>;
}

/// Runs the offline decoder forever while egress is running.
pub struct OfflineRunner<D: OfflineDecoder> {
    decoder: D,
    slots: Arc<OfflineSlots>,
    generation: GenerationClock,
}

impl<D: OfflineDecoder> OfflineRunner<D> {
    pub fn new(decoder: D, slots: Arc<OfflineSlots>, generation: GenerationClock) -> Self {
        Self {
            decoder,
            slots,
            generation,
        }
    }

    /// Publish one event into the hot slots.  `Eof` is handled by the caller.
    fn publish(&self, event: OfflineEvent) -> Result<(), OfflineError> {
        match event {
            OfflineEvent::Video(frame) => self.slots.publish_video(frame),
            OfflineEvent::Audio(frame) => self.slots.publish_audio(frame),
            OfflineEvent::Eof => {}
        }
        Ok(())
    }

    /// Run until `stop` is set.  Returns `Ok(())` on a clean stop, or the
    /// restartable failure that ended the run.
    pub fn run(mut self, stop: &AtomicBool) -> Result<(), OfflineError> {
        while !stop.load(Ordering::Acquire) {
            let generation = self.generation.load();
            let event = self.decoder.next_event(generation)?;
            if let OfflineEvent::Eof = event {
                self.restart_after_eof()?;
                continue;
            }
            self.publish(event)?;
        }
        Ok(())
    }

    fn restart_after_eof(&mut self) -> Result<(), OfflineError> {
        // Flush decoder buffers first, then seek; if the seek fails, reopen
        // the file rather than exiting the task (§5.11).
        self.decoder.flush();
        if self.decoder.seek_to_start().is_err() {
            self.decoder.reopen()?;
            self.decoder.flush();
        }
        Ok(())
    }
}
