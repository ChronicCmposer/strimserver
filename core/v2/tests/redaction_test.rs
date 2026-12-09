//! Secret redaction coverage for CONTRACT §3/§5.
//!
//! The contract says secrets never appear in argv, logs, `/status`, or
//! `/metrics`.  These tests exercise the real crate types on every observable
//! path this lane owns: `SecretString`'s `Debug`/`Display`, `Redactor` text and
//! error scrubbing, the global `logging` façade used by the stderr backend, and
//! the `StatusSnapshot` value served by `/status`.

use std::time::{Duration, Instant};

use strimserver_v2::control::state::ControllerState;
use strimserver_v2::logging;
use strimserver_v2::secret::{Redactor, SecretString};
use strimserver_v2::supervisor::lifecycle::Supervisor;
use strimserver_v2::supervisor::task::{
    RestartClass, TaskError, TaskSpec,
};

const CANARY: &str = "sk-live-CANARY-4f8a2d";

#[test]
fn secret_string_never_renders_its_value() {
    let secret = SecretString::new(CANARY);

    assert_eq!(format!("{secret:?}"), "REDACTED");
    assert_eq!(format!("{secret}"), "REDACTED");
    assert!(!format!("{secret:?}").contains(CANARY));

    // Use sites still reach the real value; the type is not `Clone`, so the
    // only copy is the one the caller explicitly exposes.
    assert_eq!(secret.expose(), CANARY);
    assert_eq!(secret.expose_bytes(), CANARY.as_bytes());
    assert_eq!(secret.len(), CANARY.len());
    assert!(!secret.is_empty());
}

#[test]
fn redactor_replaces_secrets_longest_first_and_folds_duplicates() {
    let mut redactor = Redactor::new();
    assert!(redactor.is_empty());

    redactor.add_secret("abc");
    redactor.add_secret(CANARY);
    redactor.add_secret(CANARY); // duplicate folded
    redactor.add_secret(""); // empty ignored
    redactor.add_secret("abcdef"); // longer than "abc", must win whole
    assert!(!redactor.is_empty());

    assert_eq!(redactor.redact("token=abc"), "token=REDACTED");
    assert_eq!(redactor.redact("xabcdefy"), "xREDACTEDy");
    assert_eq!(
        redactor.redact(&format!("stream key {CANARY} rejected")),
        "stream key REDACTED rejected"
    );
    assert_eq!(redactor.redact("no secret here"), "no secret here");
}

#[test]
fn redactor_debug_never_renders_installed_secrets() {
    let mut redactor = Redactor::new();
    redactor.add_secret(CANARY);
    redactor.add_secret("another-secret-value");

    let debug = format!("{redactor:?}");
    assert!(debug.contains("Redactor"));
    assert!(debug.contains("2 redacted"));
    assert!(!debug.contains(CANARY));
    assert!(!debug.contains("another-secret-value"));
}

#[test]
fn redactor_error_path_scrubs_rtmp_userinfo_and_stream_path() {
    let redactor = Redactor::new();

    let scrubbed = redactor.redact_error(
        "connect failed: rtmp://publisher:hunter2@ingest.example.test/live/stream-key-123 refused",
    );
    assert!(scrubbed.contains("rtmp://ingest.example.test/REDACTED"));
    assert!(!scrubbed.contains("publisher"));
    assert!(!scrubbed.contains("hunter2"));
    assert!(!scrubbed.contains("stream-key-123"));

    let secure = redactor.redact_error(
        "rtmps://user:pass@secure.example.test/app/key timed out after 5000 ms",
    );
    assert!(secure.contains("rtmps://secure.example.test/REDACTED"));
    assert!(!secure.contains("user:pass"));
    assert!(secure.contains("timed out after 5000 ms"));
}

#[test]
fn logging_facade_redacts_installed_secrets_for_log_lines_and_errors() {
    logging::add_secret(CANARY);

    let line = logging::redact(&format!("mux failed for {CANARY} on retry 2"));
    assert!(!line.contains(CANARY));
    assert!(line.contains("REDACTED"));

    let error = logging::redact_error(&format!(
        "rtmp://user:pw@host.test/live/{CANARY} disconnected"
    ));
    assert!(!error.contains(CANARY));
    assert!(!error.contains("user:pw"));
    assert!(error.contains("rtmp://host.test/REDACTED"));
}

#[test]
fn status_snapshot_redacts_raw_errors_at_the_production_writer() {
    let raw_error = format!(
        "rtmp://publisher:hunter2@ingest.example.test/live/{CANARY} failed after 3 retries"
    );

    let mut state = ControllerState::new(Duration::from_secs(3_600));
    // D15: pass the rendered task error verbatim, exactly as the supervisor
    // bridge does. The writer (`record_restart`/`set_last_error`) must redact,
    // not the caller.
    state.record_restart(Some(raw_error.clone()), Some("exit 1".to_owned()));
    state.set_last_exit(Some("exit 1".to_owned()));

    let snapshot = state.snapshot();
    let last_error = snapshot
        .stages
        .single_stage_egress
        .last_error
        .as_deref()
        .expect("last error was set");
    assert!(!last_error.contains(CANARY));
    assert!(!last_error.contains("hunter2"));
    assert!(last_error.contains("rtmp://ingest.example.test/REDACTED"));

    // `set_last_error` is the other production writer for the same field.
    state.set_last_error(Some(raw_error));
    let last_error = state
        .snapshot()
        .stages
        .single_stage_egress
        .last_error
        .expect("last error was replaced");
    assert!(!last_error.contains(CANARY));
    assert!(!last_error.contains("hunter2"));
    assert!(last_error.contains("rtmp://ingest.example.test/REDACTED"));

    // `Debug` is observable by any in-process log of the snapshot; it must not
    // resurrect the raw values either.
    let debug = format!("{snapshot:?}");
    assert!(!debug.contains(CANARY));
    assert!(!debug.contains("hunter2"));
    assert!(debug.contains("REDACTED"));
}

#[test]
fn supervisor_last_error_bridge_redacts_the_raw_task_error() {
    let spec = TaskSpec {
        name: "egress",
        class: RestartClass::Restartable,
    };
    let mut supervisor = Supervisor::new([spec]).expect("register the egress task");
    let raw = format!(
        "rtmp://publisher:hunter2@ingest.example.test/live/{CANARY} disconnected"
    );
    supervisor
        .on_task_exit(
            "egress",
            TaskError::Restartable(strimserver_v2::supervisor::task::RestartableError::RtmpDisconnect(raw)),
            Instant::now(),
        )
        .expect("fold the restartable failure");

    let stored = supervisor
        .runtime("egress")
        .expect("egress runtime exists")
        .last_error
        .as_deref()
        .expect("last error was stored");
    assert!(!stored.contains(CANARY));
    assert!(!stored.contains("hunter2"));
    assert!(stored.contains("rtmp://ingest.example.test/REDACTED"));
}

#[test]
fn redactor_error_path_preserves_an_authority_only_rtmp_url() {
    let redactor = Redactor::new();

    // A URL followed by a message terminator has no path suffix: it must not
    // gain a spurious `/REDACTED`.
    let spaced = redactor.redact_error("connect to rtmp://host.test failed");
    assert_eq!(spaced, "connect to rtmp://host.test failed");

    let quoted = redactor.redact_error("bad \"rtmp://host.test\" value");
    assert_eq!(quoted, "bad \"rtmp://host.test\" value");

    // Userinfo is still stripped even when there is no path.
    let credentials = redactor.redact_error("rtmp://user:pw@host.test refused");
    assert_eq!(credentials, "rtmp://host.test refused");

    // A real path/query/fragment is still replaced.
    let with_path = redactor.redact_error("rtmp://host.test/live/key failed");
    assert_eq!(with_path, "rtmp://host.test/REDACTED failed");
    let with_query = redactor.redact_error("rtmp://host.test?key=secret failed");
    assert_eq!(with_query, "rtmp://host.test/REDACTED failed");
}
