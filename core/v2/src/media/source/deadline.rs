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
mod tests {
    use super::*;

    #[test]
    fn disarmed_deadline_never_aborts() {
        let deadline = Deadline::new();
        assert!(!deadline.should_abort(), "a fresh deadline is disarmed");
        deadline.arm(Duration::from_secs(1));
        deadline.disarm();
        assert!(!deadline.should_abort(), "disarm must clear the bound");
    }

    #[test]
    fn expiry_latches_the_abort() {
        let deadline = Deadline::new();
        deadline.arm(Duration::from_millis(0));
        std::thread::sleep(Duration::from_millis(2));
        assert!(deadline.should_abort(), "an expired bound must abort");
        assert!(deadline.is_aborted(), "the abort latches");
        deadline.disarm();
        assert!(!deadline.should_abort(), "disarm clears the latch");
    }

    #[test]
    fn a_not_yet_expired_deadline_does_not_abort() {
        let deadline = Deadline::new();
        deadline.arm(Duration::from_secs(60));
        assert!(!deadline.should_abort());
    }

    #[test]
    fn cancellation_aborts_without_expiry() {
        let flag = Arc::new(AtomicBool::new(false));
        let deadline = Deadline::with_cancel(flag.clone());
        assert!(!deadline.should_abort(), "not cancelled yet");
        flag.store(true, Ordering::Release);
        assert!(deadline.should_abort(), "a set cancel flag aborts");
    }

    #[test]
    fn set_cancel_rebinds_the_observed_flag() {
        let deadline = Deadline::with_cancel(Arc::new(AtomicBool::new(false)));
        assert!(!deadline.should_abort());
        deadline.set_cancel(Arc::new(AtomicBool::new(true)));
        assert!(deadline.should_abort(), "the rebound flag is observed");
    }
}
