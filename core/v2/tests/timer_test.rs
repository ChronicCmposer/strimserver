//! CONTRACT §2/§4: the media-time `control::timer` state machine.
//!
//! The countdown is derived from published output media ticks, never a wall
//! clock. Tests drive the shared [`MediaTimerClock`] directly so the arithmetic
//! is deterministic.

use std::time::Duration;

use strimserver_v2::control::state::ControllerState;
use strimserver_v2::control::timer::{
    MAX_TIMER_SECS, MIN_TIMER_SECS, TimerError, TimerModel, TimerSnapshot, TimerState,
};
use strimserver_v2::media::timer_clock::{AnchorPolicy, MediaTimerClock, TIMER_TICKS_PER_SECOND};

fn secs(n: i64) -> i64 {
    n.saturating_mul(TIMER_TICKS_PER_SECOND)
}

#[test]
fn seed_is_idle_without_a_default_and_armed_with_one() {
    let clock = MediaTimerClock::new();
    let idle = TimerModel::new(Duration::ZERO);
    assert_eq!(idle.state, TimerState::Idle);
    assert_eq!(idle.target_sec(), 0);

    let armed = TimerModel::new(Duration::from_secs(600));
    assert_eq!(armed.state, TimerState::Armed);
    assert_eq!(armed.target_sec(), 600);
    assert_eq!(armed.remaining_sec(&clock), 600);
}

#[test]
fn arm_enters_armed_without_actual_and_running_with_actual() {
    let mut idle = TimerModel::new(Duration::ZERO);
    assert!(idle.arm(30, false).expect("30s is valid"));
    assert_eq!(idle.state, TimerState::Armed);
    assert_eq!(idle.target_sec(), 30);

    let mut live = TimerModel::new(Duration::ZERO);
    assert!(live.arm(30, true).expect("30s is valid"));
    assert_eq!(live.state, TimerState::Running);
}

#[test]
fn arm_rejects_out_of_range_durations_and_records_them() {
    let mut timer = TimerModel::new(Duration::ZERO);
    assert_eq!(
        timer.arm(MIN_TIMER_SECS - 1, false),
        Err(TimerError::OutOfRange(0))
    );
    assert_eq!(
        timer.arm(MAX_TIMER_SECS + 1, false),
        Err(TimerError::OutOfRange(604_801))
    );
    assert_eq!(timer.arm(-1, false), Err(TimerError::OutOfRange(-1)));
    assert_eq!(timer.state, TimerState::Idle, "rejected arm must not transition");
}

#[test]
fn start_rejects_negative_and_treats_zero_or_missing_as_no_duration() {
    let mut timer = TimerModel::new(Duration::from_secs(60));

    assert_eq!(timer.start(Some(-1), true), Err(TimerError::Negative(-1)));
    assert_eq!(timer.state, TimerState::Armed);

    assert!(timer.start(None, true).expect("no duration is valid"));
    assert_eq!(timer.state, TimerState::Running);
    assert_eq!(timer.target_sec(), 60);

    let mut explicit = TimerModel::new(Duration::ZERO);
    assert!(explicit.start(Some(5), false).expect("5s is valid"));
    assert_eq!(explicit.state, TimerState::Armed);
    assert_eq!(explicit.target_sec(), 5);
}

#[test]
fn remaining_sec_derives_from_published_media_ticks_and_floors() {
    let clock = MediaTimerClock::new();
    let mut timer = TimerModel::new(Duration::ZERO);
    timer.arm(10, true).expect("10s is valid");
    timer.generation = 4;
    clock
        .program
        .publish(4, true, secs(10), AnchorPolicy::FirstFrame, 0);

    // Pending anchor: media has not latched yet, so show the full target.
    assert_eq!(timer.remaining_sec(&clock), 10);
    assert_eq!(
        timer.snapshot(&clock),
        TimerSnapshot {
            state: TimerState::Running,
            target_sec: 10,
            remaining_sec: 10,
        }
    );

    // Media latches at 1.25 s and publishes the deadline 10 s later.
    clock.state.publish_anchor(4, secs(1) + 22_500, secs(11) + 22_500);
    clock.state.publish_media_pts(secs(1) + 22_500);
    assert_eq!(timer.remaining_sec(&clock), 10);

    clock.state.publish_media_pts(secs(4) + 22_500);
    assert_eq!(timer.remaining_sec(&clock), 7);

    // 7.5 s of media elapsed -> 2.5 s remaining floors to 2.
    clock.state.publish_media_pts(secs(8) + 67_500);
    assert_eq!(timer.remaining_sec(&clock), 2);

    // Never negative, and frozen when media stops flowing.
    clock.state.publish_media_pts(secs(30));
    assert_eq!(timer.remaining_sec(&clock), 0);
}

#[test]
fn arm_on_expired_with_actual_running_cancels_the_committed_stop() {
    let clock = MediaTimerClock::new();
    let mut timer = TimerModel::new(Duration::ZERO);
    timer.arm(1, true).expect("1s is valid");
    timer.generation = 1;
    assert!(timer.expire(1));
    assert_eq!(timer.state, TimerState::Expired);

    timer.arm(5, true).expect("5s is valid");
    timer.generation = 2; // control publishes a new program generation
    assert_eq!(timer.state, TimerState::Running);
    // Expired is no longer sticky: expiry requires a matching generation.
    assert!(!timer.expire(1));
    assert_eq!(timer.state, TimerState::Running);
    assert_eq!(timer.remaining_sec(&clock), 5);
}

#[test]
fn expire_ignores_a_stale_generation() {
    let mut timer = TimerModel::new(Duration::ZERO);
    timer.arm(10, true).expect("10s is valid");
    timer.generation = 7;
    assert!(!timer.expire(6), "a stale generation must not expire the timer");
    assert_eq!(timer.state, TimerState::Running);
    assert!(timer.expire(7));
    assert_eq!(timer.state, TimerState::Expired);
}

#[test]
fn clear_resets_to_idle_and_suppresses_the_default_rearm() {
    let mut timer = TimerModel::new(Duration::from_secs(60));
    timer.arm(30, false).expect("30s is valid");
    assert_eq!(timer.state, TimerState::Armed);

    assert!(timer.clear());
    assert_eq!(timer.state, TimerState::Idle);
    assert_eq!(timer.target_sec(), 0);
    assert!(timer.default_suppressed);

    assert!(!timer.on_actual_running());
    assert_eq!(timer.state, TimerState::Idle);

    assert!(timer.start(None, true).expect("start is valid"));
    assert_eq!(timer.state, TimerState::Running);
    assert_eq!(timer.target_sec(), 60);
}

#[test]
fn stale_expiry_after_a_rearm_leaves_the_new_timer_running_but_paused() {
    // Q4a: a terminal `TimerExpired` carrying the generation of an older
    // program must not expire a newer timer. The newer countdown stays in
    // `Running` while actual egress is stopped, so `/status` shows a paused
    // timer until the operator starts egress again.
    let clock = MediaTimerClock::new();
    let mut state = ControllerState::with_timer_clock(Duration::ZERO, clock.clone());

    state.start_egress(Some(5)).expect("5s is valid");
    state.set_egress_actual_running();
    let stale_generation = clock.program_snapshot().generation;

    // Control re-arms while the countdown is live: this publishes generation
    // N+1 and switches the anchor to the next keyframe.
    state.arm_timer(9).expect("9s is valid");
    let newer_generation = clock.program_snapshot().generation;
    assert_ne!(stale_generation, newer_generation);

    assert!(
        !state.expire(stale_generation),
        "a stale expiry must be ignored"
    );
    assert_eq!(state.timer().state, TimerState::Running);

    // The supervisor still reports actual stopped; that must not settle the
    // newer timer to idle/expired. It remains paused until the next start.
    state.set_egress_actual_stopped();
    assert!(!state.egress_actual());
    assert_eq!(
        state.timer().state,
        TimerState::Running,
        "the newer timer must stay running (paused), not become idle"
    );

    // Only the matching generation may expire it.
    assert!(state.expire(newer_generation));
    assert_eq!(state.timer().state, TimerState::Expired);
    state.set_egress_actual_stopped();
    assert_eq!(state.timer().state, TimerState::Idle);
}

#[test]
fn controller_state_publishes_program_and_expires_on_terminal_generation() {
    let clock = MediaTimerClock::new();
    let mut state = ControllerState::with_timer_clock(Duration::ZERO, clock.clone());

    // A negative duration is rejected before any desired-state change.
    assert_eq!(
        state.start_egress(Some(-1)),
        Err(TimerError::Negative(-1))
    );
    assert!(!state.egress_desired());

    state.start_egress(Some(5)).expect("5s is valid");
    assert!(state.egress_desired());
    assert_eq!(state.timer().state, TimerState::Armed);
    // Armed is not active: media must not latch yet.
    assert!(!clock.program_snapshot().active);

    state.set_egress_actual_running();
    assert_eq!(state.timer().state, TimerState::Running);
    let program = clock.program_snapshot();
    assert!(program.active);
    assert_eq!(program.target_ticks, secs(5));
    assert_eq!(program.anchor_policy, AnchorPolicy::FirstFrame);

    let generation = program.generation;
    assert!(state.expire(generation), "terminal event expires the running timer");
    assert!(!state.egress_desired());
    assert_eq!(state.timer().state, TimerState::Expired);

    // Applying the stopped actual settles expired to idle.
    state.set_egress_actual_stopped();
    assert_eq!(state.timer().state, TimerState::Idle);

    // Explicit stop clears a fresh timer.
    state.start_egress(Some(5)).expect("5s is valid");
    state.stop_egress();
    assert_eq!(state.timer().state, TimerState::Idle);
}
