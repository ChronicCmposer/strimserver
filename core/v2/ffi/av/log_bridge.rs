use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicUsize, Ordering};

const LOG_BUFFER_BYTES: usize = 1024;

unsafe extern "C" {
    fn vsnprintf(
        buffer: *mut c_char,
        size: usize,
        format: *const c_char,
        args: *mut c_void,
    ) -> c_int;
}

static PROPERTY_WARNING_COUNT: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
static FORWARDED_COUNT: AtomicUsize = AtomicUsize::new(0);

#[doc(hidden)]
pub fn install_property_warning_counter() {
    PROPERTY_WARNING_COUNT.store(0, Ordering::SeqCst);
    unsafe { crate::ffi::av::avutil::av_log_set_callback(Some(counting_callback)) };
}

#[doc(hidden)]
pub fn property_warning_count() -> usize {
    PROPERTY_WARNING_COUNT.load(Ordering::SeqCst)
}

static AUDIO_BACKWARD_PTS_COUNT: AtomicUsize = AtomicUsize::new(0);

static AUDIO_FRAMES_LEFT_COUNT: AtomicUsize = AtomicUsize::new(0);

static AUDIO_EMPTY_REMOVAL_COUNT: AtomicUsize = AtomicUsize::new(0);

#[doc(hidden)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AudioQueueWarningCounts {
    pub backward_pts: usize,
    pub frames_left_on_close: usize,
    pub empty_removals: usize,
}

#[doc(hidden)]
pub fn install_audio_queue_warning_counter() {
    AUDIO_BACKWARD_PTS_COUNT.store(0, Ordering::SeqCst);
    AUDIO_FRAMES_LEFT_COUNT.store(0, Ordering::SeqCst);
    AUDIO_EMPTY_REMOVAL_COUNT.store(0, Ordering::SeqCst);
    unsafe { crate::ffi::av::avutil::av_log_set_callback(Some(audio_queue_counting_callback)) };
}

#[doc(hidden)]
pub fn audio_queue_warning_counts() -> AudioQueueWarningCounts {
    AudioQueueWarningCounts {
        backward_pts: AUDIO_BACKWARD_PTS_COUNT.load(Ordering::SeqCst),
        frames_left_on_close: AUDIO_FRAMES_LEFT_COUNT.load(Ordering::SeqCst),
        empty_removals: AUDIO_EMPTY_REMOVAL_COUNT.load(Ordering::SeqCst),
    }
}

pub fn install(level: c_int) {
    unsafe {
        crate::ffi::av::avutil::av_log_set_level(level);
        crate::ffi::av::avutil::av_log_set_callback(Some(callback));
    }
}

#[doc(hidden)]
pub fn current_level() -> c_int {
    unsafe { crate::ffi::av::avutil::av_log_get_level() }
}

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

fn level_enabled(configured: c_int, level: c_int) -> bool {
    level <= configured
}

fn forward_if_enabled(level: c_int, message: &str) {
    let configured = unsafe { crate::ffi::av::avutil::av_log_get_level() };
    if !level_enabled(configured, level) {
        return;
    }
    #[cfg(test)]
    FORWARDED_COUNT.fetch_add(1, Ordering::SeqCst);
    crate::logging::emit_libav_line(level, message.trim_end_matches(['\r', '\n']));
}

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

unsafe fn format_message(fmt: *const c_char, va_list: *mut c_void) -> Option<String> {
    if fmt.is_null() {
        return None;
    }
    let mut buffer = [0 as c_char; LOG_BUFFER_BYTES];
    let written = unsafe { vsnprintf(buffer.as_mut_ptr(), buffer.len(), fmt, va_list) };
    if written <= 0 {
        return None;
    }
    let length = (written as usize).min(buffer.len() - 1);
    let bytes = unsafe { core::slice::from_raw_parts(buffer.as_ptr() as *const u8, length) };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
#[path = "log_bridge_test.rs"]
mod tests;
