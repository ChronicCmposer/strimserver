//! CONTRACT §2/§4: the `control::timer` state machine (Appendix C) and the
//! serialization-derived `remainingSec`. All time arithmetic uses an explicit
//! monotonic `Instant` so the tests are deterministic.

use std::time::{Duration, Instant};

use strimserver_v2::control::state::ControllerState;
use strimserver_v2::control::timer::{
    MAX_TIMER_SECS, MIN_TIMER_SECS, TickOutcome, TimerError, TimerModel, TimerSnapshot, TimerState,
};

#[test]
fn seed_is_idle_without_a_default_and_armed_with_one() {
    let idle = TimerModel::new(Duration::ZERO);
    assert_eq!(idle.state, TimerState::Idle);
    assert_eq!(idle.target_sec(), 0);

    let armed = TimerModel::new(Duration::from_secs(600));
    assert_eq!(armed.state, TimerState::Armed);
    assert_eq!(armed.target_sec(), 600);
    assert_eq!(armed.remaining_sec(Instant::now()), 600);
}

#[test]
fn arm_enters_armed_without_actual_and_running_with_actual() {
    let now = Instant::now();

    let mut idle = TimerModel::new(Duration::ZERO);
    assert!(idle.arm(30, false, now).expect("30s is valid"));
    assert_eq!(idle.state, TimerState::Armed);
    assert_eq!(idle.target_sec(), 30);

    let mut live = TimerModel::new(Duration::ZERO);
    assert!(live.arm(30, true, now).expect("30s is valid"));
    assert_eq!(live.state, TimerState::Running);
    assert_eq!(live.started_at, Some(now));
}

#[test]
fn arm_rejects_out_of_range_durations_and_records_them() {
    let now = Instant::now();
    let mut timer = TimerModel::new(Duration::ZERO);
    assert_eq!(timer.arm(MIN_TIMER_SECS - 1, false, now), Err(TimerError::OutOfRange(0)));
    assert_eq!(
        timer.arm(MAX_TIMER_SECS + 1, false, now),
        Err(TimerError::OutOfRange(604_801))
    );
    assert_eq!(timer.arm(-1, false, now), Err(TimerError::OutOfRange(-1)));
    assert_eq!(timer.state, TimerState::Idle, "rejected arm must not transition");
}

#[test]
fn start_rejects_negative_and_treats_zero_or_missing_as_no_duration() {
    let now = Instant::now();
    let mut timer = TimerModel::new(Duration::from_secs(60));

    assert_eq!(timer.start(Some(-1), true, now), Err(TimerError::Negative(-1)));
    assert_eq!(timer.state, TimerState::Armed);

    // No explicit duration while running applies the seeded default.
    assert!(timer.start(None, true, now).expect("no duration is valid"));
    assert_eq!(timer.state, TimerState::Running);
    assert_eq!(timer.target_sec(), 60);

    // An explicit positive duration replaces the target.
    let mut explicit = TimerModel::new(Duration::ZERO);
    assert!(explicit.start(Some(5), false, now).expect("5s is valid"));
    assert_eq!(explicit.state, TimerState::Armed);
    assert_eq!(explicit.target_sec(), 5);
}

#[test]
fn tick_expires_at_the_deadline_then_expired_is_sticky_until_actual_stops() {
    let started = Instant::now();
    let mut timer = TimerModel::new(Duration::ZERO);
    timer.arm(10, true, started).expect("10s is valid");
    assert_eq!(timer.state, TimerState::Running);

    // One second before the deadline nothing changes.
    let before = timer.tick(true, started + Duration::from_secs(9));
    assert_eq!(before, TickOutcome::default());

    let expired = timer.tick(true, started + Duration::from_secs(10));
    assert!(expired.expired && expired.changed && expired.stop_egress);
    assert!(!expired.settled_idle);
    assert_eq!(timer.state, TimerState::Expired);
    assert_eq!(timer.remaining_sec(started + Duration::from_secs(10)), 0);

    // While actual is still running the expired state stays visible and keeps
    // requesting a stop, but does not re-report `expired`.
    let sticky = timer.tick(true, started + Duration::from_secs(20));
    assert!(!sticky.expired);
    assert!(sticky.stop_egress);
    assert_eq!(timer.state, TimerState::Expired);

    // Once actual stops, the expired state closes to idle.
    assert!(timer.on_actual_stopped());
    assert_eq!(timer.state, TimerState::Idle);
    assert_eq!(timer.target_sec(), 0);
}

#[test]
fn tick_settles_expired_to_idle_when_actual_is_already_stopped() {
    let started = Instant::now();
    let mut timer = TimerModel::new(Duration::ZERO);
    timer.arm(1, true, started).expect("1s is valid");

    let outcome = timer.tick(false, started + Duration::from_secs(1));
    assert!(outcome.expired && outcome.stop_egress && outcome.settled_idle);
    assert_eq!(timer.state, TimerState::Idle, "expired -> idle in one tick");
}

#[test]
fn remaining_sec_is_recomputed_from_the_monotonic_deadline() {
    let started = Instant::now();
    let mut timer = TimerModel::new(Duration::ZERO);
    timer.arm(10, true, started).expect("10s is valid");

    assert_eq!(timer.remaining_sec(started), 10);
    assert_eq!(timer.remaining_sec(started + Duration::from_secs(3)), 7);
    assert_eq!(
        timer.remaining_sec(started + Duration::from_millis(7_500)),
        2,
        "partial seconds floor"
    );
    assert_eq!(timer.remaining_sec(started + Duration::from_secs(10)), 0);
    assert_eq!(
        timer.remaining_sec(started + Duration::from_secs(30)),
        0,
        "never negative"
    );

    let snapshot = TimerSnapshot {
        state: TimerState::Running,
        target: Duration::from_secs(10),
        started_at: Some(started),
    };
    assert_eq!(snapshot.remaining_sec(started + Duration::from_secs(4)), 6);
    assert_eq!(snapshot.state, TimerState::Running);
}

#[test]
fn arm_on_expired_with_actual_running_cancels_the_committed_stop() {
    let started = Instant::now();
    let mut timer = TimerModel::new(Duration::ZERO);
    timer.arm(1, true, started).expect("1s is valid");
    timer.tick(true, started + Duration::from_secs(1));
    assert_eq!(timer.state, TimerState::Expired);

    timer
        .arm(5, true, started + Duration::from_secs(2))
        .expect("5s is valid");
    assert_eq!(timer.state, TimerState::Running);
    let tick = timer.tick(true, started + Duration::from_secs(3));
    assert!(!tick.stop_egress, "cancelled timer must not commit a stop");
}

#[test]
fn clear_resets_to_idle_and_suppresses_the_default_rearm() {
    let now = Instant::now();
    let mut timer = TimerModel::new(Duration::from_secs(60));
    timer.arm(30, false, now).expect("30s is valid");
    assert_eq!(timer.state, TimerState::Armed);

    assert!(timer.clear());
    assert_eq!(timer.state, TimerState::Idle);
    assert_eq!(timer.target_sec(), 0);
    assert!(timer.default_suppressed);

    // Actual running does not resurrect a cleared timer.
    assert!(!timer.on_actual_running(now));
    assert_eq!(timer.state, TimerState::Idle);

    // An explicit start clears suppression and applies the default.
    assert!(timer.start(None, true, now).expect("start is valid"));
    assert_eq!(timer.state, TimerState::Running);
    assert_eq!(timer.target_sec(), 60);
}

#[test]
fn controller_state_applies_start_stop_and_tick_expiry() {
    let started = Instant::now();

    // A negative duration is rejected before any desired-state change.
    let mut state = ControllerState::new(Duration::ZERO);
    assert_eq!(
        state.start_egress(Some(-1), started),
        Err(TimerError::Negative(-1))
    );
    assert!(!state.egress_desired());

    // Explicit duration arms the timer; actual running starts the countdown.
    state.start_egress(Some(5), started).expect("5s is valid");
    assert!(state.egress_desired());
    assert_eq!(state.timer().state, TimerState::Armed);
    state.set_egress_actual_running(started);
    assert_eq!(state.timer().state, TimerState::Running);

    // Expiry commits desired = stopped through the reconcile tick.
    let outcome = state.reconcile_tick(started + Duration::from_secs(5));
    assert!(outcome.stop_egress);
    assert!(!state.egress_desired());

    // Egress stop clears the timer.
    state.stop_egress();
    assert_eq!(state.timer().state, TimerState::Idle);
}
