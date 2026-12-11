//! Safe installation of the libav logging bridge.
//!
//! The `log` crate facade is Rust-only; libav emits through its own C callback
//! API. This module is the single place that touches those C entry points, so
//! `src/logging.rs` can stay free of `unsafe` (CONTRACT §1: `unsafe` is
//! confined to `core/v2/ffi/**` and `core/v2/src/media/av.rs`).
//!
//! The callback formats the libav message with `vsnprintf`, then hands the
//! resulting string to [`crate::logging::emit_libav_line`], which applies the
//! shared redactor before writing one line to stderr.

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicUsize, Ordering};

/// Format buffer: libav messages are human-oriented and bounded.
const LOG_BUFFER_BYTES: usize = 1024;

// SAFETY: `vsnprintf` is the libc formatter; the callback passes a stack
// buffer and the `va_list` libav supplied for the duration of the call.
unsafe extern "C" {
    fn vsnprintf(
        buffer: *mut c_char,
        size: usize,
        format: *const c_char,
        args: *mut c_void,
    ) -> c_int;
}

/// Number of `Changing video frame properties...` warnings seen while the
/// D113 test counter is installed.
static PROPERTY_WARNING_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Test-only count of messages that passed the configured-level filter and were
/// forwarded to [`crate::logging::emit_libav_line`] (D119). It lets the test
/// observe the production callback path without capturing stderr.
#[cfg(test)]
static FORWARDED_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Install a callback that counts buffersrc property-change warnings.
///
/// Test-only (D113): the counter is process-global, so it is used by a test
/// binary that owns this process.
#[doc(hidden)]
pub fn install_property_warning_counter() {
    PROPERTY_WARNING_COUNT.store(0, Ordering::SeqCst);
    // SAFETY: the callback is a `'static` C function with the required ABI.
    unsafe { crate::ffi::av::avutil::av_log_set_callback(Some(counting_callback)) };
}

/// Number of property-change warnings observed since installation.
#[doc(hidden)]
pub fn property_warning_count() -> usize {
    PROPERTY_WARNING_COUNT.load(Ordering::SeqCst)
}

/// `Queue input is backward in time` warnings seen by the audio-queue counter.
static AUDIO_BACKWARD_PTS_COUNT: AtomicUsize = AtomicUsize::new(0);

/// `frames left in the queue on closing` warnings seen by the audio-queue
/// counter.
static AUDIO_FRAMES_LEFT_COUNT: AtomicUsize = AtomicUsize::new(0);

/// `... but the queue is empty` removals seen by the audio-queue counter.
static AUDIO_EMPTY_REMOVAL_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Counts of the libfdk_aac audio-frame-queue warnings observed by
/// [`install_audio_queue_warning_counter`].
#[doc(hidden)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AudioQueueWarningCounts {
    /// `Queue input is backward in time` (stale PTS left in the queue).
    pub backward_pts: usize,
    /// `frames left in the queue on closing` (queue not drained before close).
    pub frames_left_on_close: usize,
    /// `Trying to remove N samples, but the queue is empty` (spurious removal).
    pub empty_removals: usize,
}

/// Install a callback that counts libfdk_aac audio-frame-queue warnings.
///
/// Test-only (D144): the counters are process-global, so this is used by a
/// test binary that owns this process.  It counts the stale-timeline warning
/// emitted by `ff_af_queue_add`, the leaked-queue warning emitted by
/// `ff_af_queue_close`, and the empty-queue warning emitted by
/// `ff_af_queue_remove`.
#[doc(hidden)]
pub fn install_audio_queue_warning_counter() {
    AUDIO_BACKWARD_PTS_COUNT.store(0, Ordering::SeqCst);
    AUDIO_FRAMES_LEFT_COUNT.store(0, Ordering::SeqCst);
    AUDIO_EMPTY_REMOVAL_COUNT.store(0, Ordering::SeqCst);
    // SAFETY: the callback is a `'static` C function with the required ABI.
    unsafe { crate::ffi::av::avutil::av_log_set_callback(Some(audio_queue_counting_callback)) };
}

/// Counts seen since [`install_audio_queue_warning_counter`].
#[doc(hidden)]
pub fn audio_queue_warning_counts() -> AudioQueueWarningCounts {
    AudioQueueWarningCounts {
        backward_pts: AUDIO_BACKWARD_PTS_COUNT.load(Ordering::SeqCst),
        frames_left_on_close: AUDIO_FRAMES_LEFT_COUNT.load(Ordering::SeqCst),
        empty_removals: AUDIO_EMPTY_REMOVAL_COUNT.load(Ordering::SeqCst),
    }
}

/// Install the libav log callback and level.
///
/// The callback is a `'static` C function with the exact `AVLogCallback`
/// signature and libav owns no Rust references, so installing it is safe for
/// the process lifetime.
pub fn install(level: c_int) {
    // SAFETY: both functions are the pinned libavutil C entry points; the
    // callback is a `'static` function with the required C ABI.
    unsafe {
        crate::ffi::av::avutil::av_log_set_level(level);
        crate::ffi::av::avutil::av_log_set_callback(Some(callback));
    }
}

/// The level currently installed on libav (`av_log_get_level`).
///
/// Exposed for the config→logging wiring test; production applies the level
/// through [`install`].
#[doc(hidden)]
pub fn current_level() -> c_int {
    // SAFETY: `av_log_get_level` is a pure libavutil read with no pointers.
    unsafe { crate::ffi::av::avutil::av_log_get_level() }
}

/// libav's `av_log` callback: format, redact, and write one stderr line.
///
/// SAFETY: libav calls this with a valid `fmt`/`va_list` pair that lives for
/// the duration of the call. `vsnprintf` consumes the `va_list` according to
/// the C ABI, and the message is copied into a Rust string before returning.
unsafe extern "C" fn callback(
    _avcl: *mut c_void,
    level: c_int,
    fmt: *const c_char,
    va_list: *mut c_void,
) {
    let Some(message) = (unsafe { format_message(fmt, va_list) }) else {
        return;
    };
    forward_if_enabled(level, &message);
}

/// libav's level rule: a message passes only when its level is not more
/// verbose than the configured threshold (numerically greater = more verbose).
///
/// libav applies this inside its default callback; because a custom callback is
/// invoked for every level, the bridge must apply the same rule itself (D119).
fn level_enabled(configured: c_int, level: c_int) -> bool {
    level <= configured
}

/// Forward one formatted libav line when the configured level enables it.
///
/// The production callback and the D119 regression test both enter through
/// this single gate, so removing the filter cannot pass the test.
fn forward_if_enabled(level: c_int, message: &str) {
    // SAFETY: `av_log_get_level` is a pure libavutil read with no pointers.
    let configured = unsafe { crate::ffi::av::avutil::av_log_get_level() };
    if !level_enabled(configured, level) {
        return;
    }
    #[cfg(test)]
    FORWARDED_COUNT.fetch_add(1, Ordering::SeqCst);
    crate::logging::emit_libav_line(level, message.trim_end_matches(['\r', '\n']));
}

/// Test counter: note the buffersrc property-change warning without writing.
///
/// SAFETY: same contract as [`callback`].
unsafe extern "C" fn counting_callback(
    _avcl: *mut c_void,
    _level: c_int,
    fmt: *const c_char,
    va_list: *mut c_void,
) {
    let Some(message) = (unsafe { format_message(fmt, va_list) }) else {
        return;
    };
    if message.contains("Changing video frame properties") {
        PROPERTY_WARNING_COUNT.fetch_add(1, Ordering::SeqCst);
    }
}

/// Test counter: note the libfdk_aac audio-frame-queue warnings without writing.
///
/// SAFETY: same contract as [`callback`].
unsafe extern "C" fn audio_queue_counting_callback(
    _avcl: *mut c_void,
    _level: c_int,
    fmt: *const c_char,
    va_list: *mut c_void,
) {
    let Some(message) = (unsafe { format_message(fmt, va_list) }) else {
        return;
    };
    if message.contains("Queue input is backward in time") {
        AUDIO_BACKWARD_PTS_COUNT.fetch_add(1, Ordering::SeqCst);
    }
    if message.contains("frames left in the queue on closing") {
        AUDIO_FRAMES_LEFT_COUNT.fetch_add(1, Ordering::SeqCst);
    }
    if message.contains("but the queue is empty") {
        AUDIO_EMPTY_REMOVAL_COUNT.fetch_add(1, Ordering::SeqCst);
    }
}

/// Format one libav message into an owned string.
///
/// SAFETY: `fmt` must be a valid format string and `va_list` the matching
/// argument list for the duration of the call.
unsafe fn format_message(fmt: *const c_char, va_list: *mut c_void) -> Option<String> {
    if fmt.is_null() {
        return None;
    }
    let mut buffer = [0 as c_char; LOG_BUFFER_BYTES];
    // SAFETY: `buffer` is a valid stack allocation of the stated size and
    // `va_list` is the pair libav handed to this callback.
    let written = unsafe { vsnprintf(buffer.as_mut_ptr(), buffer.len(), fmt, va_list) };
    if written <= 0 {
        return None;
    }
    let length = (written as usize).min(buffer.len() - 1);
    // SAFETY: `vsnprintf` wrote at most `length` initialized bytes into the
    // stack buffer, which is not mutated while the slice is borrowed.
    let bytes = unsafe { core::slice::from_raw_parts(buffer.as_ptr() as *const u8, length) };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::av::avutil::{
        AV_LOG_DEBUG, AV_LOG_ERROR, AV_LOG_INFO, AV_LOG_WARNING,
    };
    use std::ffi::CString;
    use std::sync::Mutex;

    /// libav's log level is process-global; serialize the tests that mutate it.
    static LEVEL_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(test)]
    unsafe extern "C" {
        fn av_log(avcl: *mut c_void, level: c_int, fmt: *const c_char, ...);
    }

    /// Emit one message through libav so the installed production callback runs.
    fn emit(level: c_int, message: &str) {
        let message = CString::new(message).expect("test message has no NUL");
        // SAFETY: `%s` consumes exactly the one C string argument supplied; the
        // strings outlive the call.
        unsafe {
            av_log(
                std::ptr::null_mut(),
                level,
                c"%s".as_ptr(),
                message.as_ptr(),
            );
        }
    }

    #[test]
    fn level_enabled_matches_libav_threshold_semantics() {
        assert!(level_enabled(AV_LOG_INFO, AV_LOG_ERROR));
        assert!(level_enabled(AV_LOG_INFO, AV_LOG_WARNING));
        assert!(level_enabled(AV_LOG_INFO, AV_LOG_INFO));
        assert!(!level_enabled(AV_LOG_INFO, AV_LOG_DEBUG));
        assert!(!level_enabled(AV_LOG_INFO, 56), "trace is more verbose than info");
        assert!(!level_enabled(-8, 0), "quiet drops everything");
    }

    #[test]
    fn callback_drops_messages_more_verbose_than_the_configured_level() {
        let _guard = LEVEL_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = current_level();
        install(AV_LOG_INFO);
        FORWARDED_COUNT.store(0, Ordering::SeqCst);

        emit(AV_LOG_INFO, "info");
        emit(AV_LOG_WARNING, "warn");
        emit(AV_LOG_ERROR, "error");
        emit(AV_LOG_DEBUG, "debug");
        emit(56, "trace");

        assert_eq!(
            FORWARDED_COUNT.load(Ordering::SeqCst),
            3,
            "only info/warn/error may be forwarded at the info level"
        );

        install(previous);
    }
}
