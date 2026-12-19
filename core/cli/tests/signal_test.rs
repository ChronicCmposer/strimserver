use strimserver_cli::signal::{Shutdown, ShutdownState};

#[test]
fn signal_flags_transition_from_running_to_shutdown_to_force_exit() {
    let shutdown = Shutdown::new();
    assert_eq!(shutdown.state(), ShutdownState::Running);
    assert!(!shutdown.is_shutting_down());
    assert!(!shutdown.force_exit_requested());

    assert_eq!(shutdown.trigger(), ShutdownState::ShuttingDown);
    assert_eq!(shutdown.state(), ShutdownState::ShuttingDown);
    assert!(shutdown.is_shutting_down());
    assert!(!shutdown.force_exit_requested());

    assert_eq!(shutdown.trigger(), ShutdownState::ForceExit);
    assert_eq!(shutdown.state(), ShutdownState::ForceExit);
    assert!(shutdown.is_shutting_down());
    assert!(shutdown.force_exit_requested());

    assert_eq!(shutdown.trigger(), ShutdownState::ForceExit);
    assert_eq!(shutdown.state(), ShutdownState::ForceExit);
}

#[test]
fn shutdown_clone_shares_state() {
    let shutdown = Shutdown::new();
    let clone = shutdown.clone();
    assert_eq!(clone.trigger(), ShutdownState::ShuttingDown);
    assert_eq!(shutdown.state(), ShutdownState::ShuttingDown);
    assert_eq!(shutdown.trigger(), ShutdownState::ForceExit);
    assert!(clone.force_exit_requested());
}

#[test]
fn default_is_running() {
    let shutdown = Shutdown::default();
    assert_eq!(shutdown.state(), ShutdownState::Running);
    assert!(!shutdown.is_shutting_down());
}
