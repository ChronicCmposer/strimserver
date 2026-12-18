use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const DISARMED_US: i64 = i64::MAX;

pub struct Deadline {
    deadline_us: AtomicI64,
    aborted: AtomicBool,
    cancelled: Mutex<Option<Arc<AtomicBool>>>,
    timeout: Duration,
}

impl Default for Deadline {
    fn default() -> Self {
        Self::new()
    }
}

impl Deadline {
    pub fn new() -> Self {
        Self::with_timeout(super::stream::DEFAULT_DEMUX_TIMEOUT)
    }

    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            deadline_us: AtomicI64::new(DISARMED_US),
            aborted: AtomicBool::new(false),
            cancelled: Mutex::new(None),
            timeout,
        }
    }

    pub fn with_cancel(cancelled: Arc<AtomicBool>) -> Self {
        Self::with_cancel_and_timeout(cancelled, super::stream::DEFAULT_DEMUX_TIMEOUT)
    }

    pub fn with_cancel_and_timeout(cancelled: Arc<AtomicBool>, timeout: Duration) -> Self {
        Self {
            deadline_us: AtomicI64::new(DISARMED_US),
            aborted: AtomicBool::new(false),
            cancelled: Mutex::new(Some(cancelled)),
            timeout,
        }
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn set_cancel(&self, cancelled: Arc<AtomicBool>) {
        *self
            .cancelled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(cancelled);
    }

    pub fn arm(&self, timeout: Duration) {
        self.aborted.store(false, Ordering::Release);
        let deadline = now_us().saturating_add(duration_us(timeout));
        self.deadline_us.store(deadline, Ordering::Release);
    }

    pub fn disarm(&self) {
        self.deadline_us.store(DISARMED_US, Ordering::Release);
        self.aborted.store(false, Ordering::Release);
    }

    pub fn should_abort(&self) -> bool {
        if self.aborted.load(Ordering::Acquire) {
            return true;
        }
        let cancelled = self
            .cancelled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cancelled) = cancelled.as_ref() {
            if cancelled.load(Ordering::Acquire) {
                self.aborted.store(true, Ordering::Release);
                return true;
            }
        }
        let deadline = self.deadline_us.load(Ordering::Acquire);
        if deadline == DISARMED_US || now_us() <= deadline {
            return false;
        }
        self.aborted.store(true, Ordering::Release);
        true
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }
}

fn now_us() -> i64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_micros()
        .min(i64::MAX as u128) as i64
}

fn duration_us(duration: Duration) -> i64 {
    duration.as_micros().min(i64::MAX as u128) as i64
}

#[cfg(test)]
#[path = "deadline_test.rs"]
mod tests;
