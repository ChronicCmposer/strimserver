    use super::*;
    use crate::ffi::av::avutil::{
        AV_LOG_DEBUG, AV_LOG_ERROR, AV_LOG_INFO, AV_LOG_WARNING,
    };
    use std::ffi::CString;
    use std::sync::Mutex;

    static LEVEL_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(test)]
    unsafe extern "C" {
        fn av_log(avcl: *mut c_void, level: c_int, fmt: *const c_char, ...);
    }

    fn emit(level: c_int, message: &str) {
        let message = CString::new(message).expect("test message has no NUL");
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
