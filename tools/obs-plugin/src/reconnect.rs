use std::time::Duration;

use crate::config::ReconnectConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackoffPolicy {
    pub initial: Duration,
    pub max: Duration,
    pub multiplier: u32,
}

impl BackoffPolicy {
    pub fn from_config(config: &ReconnectConfig) -> Self {
        Self {
            initial: Duration::from_millis(config.initial_backoff_ms),
            max: Duration::from_millis(config.max_backoff_ms),
            multiplier: config.multiplier,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backoff {
    policy: BackoffPolicy,
    next: Duration,
}

impl Backoff {
    pub fn new(policy: BackoffPolicy) -> Self {
        Self {
            policy,
            next: policy.initial,
        }
    }

    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        let max_ms = self.policy.max.as_millis();
        let next_ms = self
            .next
            .as_millis()
            .saturating_mul(u128::from(self.policy.multiplier))
            .min(max_ms);
        self.next = Duration::from_millis(u64::try_from(next_ms).unwrap_or(u64::MAX));
        delay
    }

    pub fn reset(&mut self) {
        self.next = self.policy.initial;
    }

    pub fn pending_delay(&self) -> Duration {
        self.next
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconnectState {
    backoff: Backoff,
    max_retries: Option<u32>,
    attempts: u32,
    reconnecting: bool,
}

impl ReconnectState {
    pub fn from_config(config: &ReconnectConfig) -> Self {
        Self {
            backoff: Backoff::new(BackoffPolicy::from_config(config)),
            max_retries: config.max_retries,
            attempts: 0,
            reconnecting: false,
        }
    }

    pub fn on_disconnect(&mut self) -> Option<Duration> {
        if let Some(max_retries) = self.max_retries {
            if self.attempts >= max_retries {
                return None;
            }
        }
        self.attempts = self.attempts.saturating_add(1);
        self.reconnecting = true;
        Some(self.backoff.next_delay())
    }

    pub fn on_connected(&mut self) -> bool {
        let needs_keyframe = self.reconnecting;
        self.reconnecting = false;
        self.attempts = 0;
        self.backoff.reset();
        needs_keyframe
    }

    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    pub fn is_reconnecting(&self) -> bool {
        self.reconnecting
    }

    pub fn pending_delay(&self) -> Duration {
        self.backoff.pending_delay()
    }
}
