use std::time::Duration;

use strimserver_obs::config::ReconnectConfig;
use strimserver_obs::reconnect::*;

fn policy(initial_ms: u64, max_ms: u64, multiplier: u32) -> BackoffPolicy {
    BackoffPolicy {
        initial: Duration::from_millis(initial_ms),
        max: Duration::from_millis(max_ms),
        multiplier,
    }
}

#[test]
fn backoff_starts_at_initial_caps_and_resets() {
    let mut backoff = Backoff::new(policy(500, 8000, 2));
    assert_eq!(backoff.next_delay(), Duration::from_millis(500));
    assert_eq!(backoff.next_delay(), Duration::from_millis(1000));
    assert_eq!(backoff.next_delay(), Duration::from_millis(2000));
    assert_eq!(backoff.next_delay(), Duration::from_millis(4000));
    assert_eq!(backoff.next_delay(), Duration::from_millis(8000));
    assert_eq!(backoff.next_delay(), Duration::from_millis(8000));
    backoff.reset();
    assert_eq!(backoff.next_delay(), Duration::from_millis(500));
}

#[test]
fn backoff_handles_multiplier_one_and_saturation() {
    let mut constant = Backoff::new(policy(250, 250, 1));
    assert_eq!(constant.next_delay(), Duration::from_millis(250));
    assert_eq!(constant.next_delay(), Duration::from_millis(250));

    let mut saturated = Backoff::new(policy(u64::MAX, u64::MAX, 2));
    assert_eq!(saturated.next_delay(), Duration::from_millis(u64::MAX));
}

#[test]
fn reconnect_state_tracks_attempts_and_keyframe_requests() {
    let config = ReconnectConfig::default();
    let mut state = ReconnectState::from_config(&config);
    assert!(!state.is_reconnecting());
    assert_eq!(state.pending_delay(), Duration::from_millis(500));
    assert_eq!(state.on_disconnect(), Some(Duration::from_millis(500)));
    assert_eq!(state.attempts(), 1);
    assert!(state.is_reconnecting());
    assert_eq!(state.on_disconnect(), Some(Duration::from_millis(1000)));
    assert_eq!(state.attempts(), 2);
    assert!(state.on_connected());
    assert!(!state.is_reconnecting());
    assert_eq!(state.attempts(), 0);
    assert_eq!(state.pending_delay(), Duration::from_millis(500));
    assert!(!state.on_connected());
}

#[test]
fn reconnect_state_honors_max_retries_when_configured() {
    let config = ReconnectConfig {
        initial_backoff_ms: 500,
        max_backoff_ms: 8000,
        multiplier: 2,
        max_retries: Some(2),
    };
    let mut state = ReconnectState::from_config(&config);
    assert_eq!(state.on_disconnect(), Some(Duration::from_millis(500)));
    assert_eq!(state.on_disconnect(), Some(Duration::from_millis(1000)));
    assert_eq!(state.on_disconnect(), None);
    assert_eq!(state.attempts(), 2);
    assert!(state.is_reconnecting());
    assert!(state.on_connected());
    assert_eq!(state.on_disconnect(), Some(Duration::from_millis(500)));
}

#[test]
fn policy_from_config_uses_millisecond_values() {
    let config = ReconnectConfig::default();
    let derived = BackoffPolicy::from_config(&config);
    assert_eq!(derived, policy(500, 8000, 2));
}
