//! strimserver v2 binary: CLI, startup ordering, and PID 1 wiring.
//!
//! Startup follows the design §4.6 order: pin the process umask, parse the
//! CLI, load and validate the configuration, install logging/redaction, bring
//! up the media runtime (fail-fast for GPU/NVENC/SRT/offline), then open the
//! control listener.  Shutdown drives the supervisor drain through bounded
//! joins (EF5) and stops the media pipeline before the process exits.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, SystemTime};

use crossbeam_channel::{bounded, Receiver, Sender};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use strimserver_v2::config::Config;
#[allow(unused_imports)]
use strimserver_v2::control::{
    apply_command, auth, metrics, server::ControlServer,
    state::{seeded_state, seeded_state_with_clock}, ControlCommand, ControlContext, ControlHandle,
    DesiredEgress, StatusBus,
};
use strimserver_v2::media::MediaTimerClock;
use strimserver_v2::health::{
    ControlHealth, GpuHealth, HealthReason, HealthSnapshot, SrtHealth, SupervisorHealth,
};
use strimserver_v2::supervisor::{
    channels as supervisor_channels, ActualEgress, DesiredCommand, SupervisorChannels,
    SupervisorEvent, TaskEventKind,
};
use strimserver_v2::supervisor::SupervisorState;
use strimserver_v2::supervisor::lifecycle::{BoundedJoin, DrainOutcome};
use strimserver_v2::supervisor::task::StopCause;
use strimserver_v2::{config, logging};


// Build provenance generated from the same GIT_TAG / GIT_COMMIT inputs as the
// C controller header. scripts/gen-build-info.sh owns the validation and
// formatting; BUILD_INFO_RS names the generated file for this compile.
mod build_info {
    include!(env!("BUILD_INFO_RS"));
}

use build_info::{COMMIT, VERSION};

const USAGE: &str = "\
usage: strimserver [--check-env | --print-env-example | -print-ts-types | --version | --help]";

fn main() -> ExitCode {
    // EF1: the privilege/file-mode boundary is set before any file is created
    // or any thread is spawned.  v2 creates no secret file; 0o027 keeps
    // anything it does create group-readable at most.
    set_process_umask(0o027);

    match dispatch() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("strimserver: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Apply the deployment's umask (`core/transcode.sh:5` uses 027).
#[cfg(unix)]
fn set_process_umask(mask: u32) {
    use nix::sys::stat::{umask, Mode};
    umask(Mode::from_bits_truncate(mask));
}

#[cfg(not(unix))]
fn set_process_umask(_mask: u32) {}

fn dispatch() -> Result<ExitCode, String> {
    let mut args = std::env::args().skip(1);
    let Some(flag) = args.next() else {
        return run_daemon().map(|()| ExitCode::SUCCESS);
    };
    if args.next().is_some() {
        return Err(format!("unexpected extra arguments\n{USAGE}"));
    }

    match flag.as_str() {
        "--help" | "-h" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        "--version" | "-V" => {
            println!("strimserver {VERSION} ({COMMIT})");
            Ok(ExitCode::SUCCESS)
        }
        "--print-env-example" => {
            print!("{}", config::env_example());
            Ok(ExitCode::SUCCESS)
        }
        "--check-env" => run_check_env(),
        "-print-ts-types" | "--print-ts-types" => Err(
            "print-ts-types generation lands with the Wave 6 type generator".to_owned(),
        ),
        other => Err(format!("unknown argument: {other}\n{USAGE}")),
    }
}

fn run_check_env() -> Result<ExitCode, String> {
    match Config::load_from_env() {
        Ok(config) => {
            // `--check-env` is a validation surface too: legacy/renamed
            // variables must be visible here, not only at daemon startup.
            for warning in &config.warnings {
                eprintln!("warning: {warning}");
            }
            println!("env OK");
            Ok(ExitCode::SUCCESS)
        }
        Err(errors) => {
            eprintln!("{errors}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn run_daemon() -> Result<(), String> {
    let config = load_config_and_apply_logging()?;
    redact_config_secrets(&config);

    // EF1: secret-bearing files are expected at mode 0600. Surface a wider
    // mode at startup, but never fail the daemon for it (deploy contract).
    strimserver_v2::secret::warn_passphrase_file_mode(&config.srt_publish_passphrase_file);
    strimserver_v2::secret::warn_env_file_mode(&config.env_file);

    // Fail-fast offline clip check before any runtime resource is opened; a
    // missing/unreadable OFFLINE_FILE cannot be recovered at run time.
    config
        .check_offline_file()
        .map_err(|error| error.to_string())?;

    // The control plane and the supervisor are connected by the frozen §4.4
    // channel pair: control forwards desired egress, supervisor reports actual
    // state and task events.
    let SupervisorChannels {
        desired_tx,
        desired_rx,
        event_tx,
        event_rx,
    } = supervisor_channels();

    // The media runtime probes GPU/NVENC/SRT/offline through the Wave 6 safe
    // wrappers before the control plane starts; any failure here exits nonzero
    // (CONTRACT §3 fail-fast).  It owns the supervisor thread and the SRT
    // listener, and reports real metrics/path readiness to the control plane.
    let health = Arc::new(RwLock::new(HealthSnapshot::starting()));
    let metrics = Arc::new(metrics::Metrics::new(VERSION, COMMIT));
    let telemetry_bus = Arc::new(strimserver_v2::control::telemetry::TelemetryBus::new(
        1024,
        config.telemetry_sse_max_clients as usize,
    ));
    let telemetry_config = strimserver_v2::telemetry::TelemetryConfig {
        dir: config.telemetry_dir.clone(),
        rotate_seconds: config.telemetry_rotate_seconds,
        file_max_bytes: config.telemetry_file_max_bytes,
        compress: config.telemetry_compress,
        summary_seconds: config.telemetry_summary_seconds,
        buffer_seconds: config.telemetry_buffer_seconds,
        sse_max_clients: config.telemetry_sse_max_clients as usize,
    };
    let mut telemetry = strimserver_v2::telemetry::TelemetryService::start(
        telemetry_config,
        telemetry_bus.clone(),
        metrics.clone(),
    )
    .map_err(|error| format!("telemetry start: {error}"))?;
    let telemetry_handle = telemetry.handle();
    let (path_tx, path_rx) = bounded(16);
    let supervisor_desired_tx = desired_tx.clone();
    // The media clock is created before the runtime: media publishes output
    // PTS/anchor, control publishes the timer program and reads both.
    let timer_clock = MediaTimerClock::new();
    let mut media = runtime::MediaRuntime::start(
        &config,
        desired_rx,
        event_tx,
        supervisor_desired_tx,
        metrics.clone(),
        telemetry_handle,
        path_tx,
        timer_clock.clone(),
    )?;
    let state = seeded_state_with_clock(config.stream_target_duration, timer_clock.clone());
    let bus = Arc::new(StatusBus::new(state.snapshot()));

    let (command_tx, command_rx) = bounded(usize::from(config.controller_actions_buffer_size));
    let (control_done_tx, control_done_rx) = bounded(1);
    let control_thread = {
        let bus = bus.clone();
        let health = health.clone();
        let metrics = metrics.clone();
        thread::Builder::new()
            .name("control".to_owned())
            .spawn(move || {
                run_control_thread(
                    state,
                    command_rx,
                    desired_tx,
                    event_rx,
                    path_rx,
                    bus,
                    health,
                    metrics,
                    timer_clock,
                    config.controller_reconcile_interval,
                    control_done_tx,
                );
            })
            .map_err(|error| format!("spawn control thread: {error}"))?
    };

    let auth = auth::Auth::from_token(config.controller_auth_token.as_deref())
        .map_err(|_| "CONTROLLER_AUTH_TOKEN is set but empty".to_owned())?;
    let context = Arc::new(ControlContext {
        control: ControlHandle::new(command_tx, bus),
        auth: Arc::new(auth),
        metrics: metrics.clone(),
        health: health.clone(),
        telemetry: telemetry_bus,
        version: VERSION.to_owned(),
        commit: COMMIT.to_owned(),
    });

    let addr = SocketAddr::new(config.controller_bind_addr, config.controller_http_port);
    let mut server = ControlServer::start(addr, context)
        .map_err(|error| format!("control listener bind {addr}: {error}"))?;
    log::info!(
        target: "control",
        "control listening addr={} version={VERSION} commit={COMMIT}",
        server.local_addr()
    );
    // Both readiness gates just passed: the startup probes (GPU/NVENC/CUVID/
    // SRT) returned and the control listener bound. Publish that through the
    // same `HealthSnapshot` `/healthz` reads so it stops reporting `starting`
    // (D118).
    publish_ready_health(&health);

    wait_for_shutdown_signal()?;
    log::info!(target: "control", "shutdown signal received");

    // EF5: the supervisor drain joins every media stage under the configured
    // bound; a stuck stage is force-unblocked and retried, never waited on
    // forever.
    let shutdown_bound = config.derived_shutdown_bound();
    let drain = media.shutdown(shutdown_bound);
    match drain.outcome {
        DrainOutcome::Joined | DrainOutcome::NotRunning if drain.timed_out.is_empty() => {
            log::info!(target: "control", "media drain complete (all stages joined)");
        }
        outcome => {
            log::warn!(
                target: "control",
                "media drain ended with {outcome:?}; timed_out={:?} detached={:?}                  panicked={:?} disconnected={:?}",
                drain.timed_out,
                drain.detached,
                drain.panicked,
                drain.disconnected
            );
        }
    }

    server.shutdown();
    drop(server);
    telemetry.shutdown(shutdown_bound);
    drop(telemetry);

    // D18/EF5: the outer control-thread join is bounded by the same shutdown
    // budget. A stuck control thread is classified and detached, never waited
    // on forever and never reported as a clean join.
    let clock = BoundedJoin::with_budget(shutdown_bound);
    match clock.join_thread(control_thread) {
        DrainOutcome::Joined => {
            log::info!(target: "control", "control thread joined within the shutdown bound")
        }
        other => log::warn!(
            target: "control",
            "control thread stop ended with {other:?}; detached at the {}ms bound",
            shutdown_bound.as_millis()
        ),
    }
    // The bounded join consumes the completion receiver's sender lifetime; the
    // receiver is kept so the channel closes with the thread.
    drop(control_done_rx);
    Ok(())
}

/// The single writer of [`ControllerState`]: applies commands, forwards the
/// desired egress intent to the supervisor, folds supervisor actual/task
/// events back into the snapshot, and runs the production reconcile tick.
fn run_control_thread(
    mut state: strimserver_v2::control::state::ControllerState,
    command_rx: Receiver<ControlCommand>,
    desired_tx: Sender<DesiredCommand>,
    event_rx: Receiver<SupervisorEvent>,
    path_rx: Receiver<strimserver_v2::control::state::PathEvent>,
    bus: Arc<StatusBus>,
    health: Arc<RwLock<HealthSnapshot>>,
    metrics: Arc<metrics::Metrics>,
    _timer_clock: MediaTimerClock,
    reconcile_interval: Duration,
    done: Sender<()>,
) {
    // The tick drives health/metrics refresh and retries a desired-state
    // forward rejected by a full channel. Timer expiry is *not* tick-driven:
    // the media thread is the single expiry authority and reports a terminal
    // `TimerExpired` cause on the actual-state event.
    // The cadence is the validated CONTROLLER_RECONCILE_INTERVAL (50ms-60s).
    let ticker = crossbeam_channel::tick(reconcile_interval);
    // Last value the supervisor was told, so a `try_send` rejected by a full
    // channel is retried on the next tick instead of being lost.
    let mut forwarded_desired: Option<bool> = None;
    loop {
        crossbeam_channel::select! {
            recv(command_rx) -> message => match message {
                Ok(command) => {
                    let applied = apply_command(&mut state, command);
                    if let Some(intent) = applied.desired_egress {
                        let (desired, wanted) = match intent {
                            DesiredEgress::Start => (DesiredCommand::StartEgress, true),
                            DesiredEgress::Stop => (DesiredCommand::StopEgress, false),
                        };
                        if desired_tx.try_send(desired).is_ok() {
                            forwarded_desired = Some(wanted);
                        }
                    }
                    publish_current(&mut state, &health, &metrics, &bus);
                }
                Err(_) => break,
            },
            recv(event_rx) -> message => match message {
                Ok(SupervisorEvent::Actual(actual)) => {
                    match actual.cause {
                        Some(StopCause::TimerExpired { generation })
                            if actual.egress == ActualEgress::Stopped =>
                        {
                            // Apply expiry then the stopped actual atomically,
                            // settling the timer to idle in one snapshot.
                            state.expire(generation);
                            state.set_egress_actual_stopped();
                        }
                        _ => state.set_egress_actual(actual.egress == ActualEgress::Running),
                    }
                    // The supervisor's desired bit is authoritative. Adopt it
                    // so a terminal failure/spawn failure cannot leave
                    // `desired=running, actual=stopped` in `/status`, and keep
                    // the forwarded mirror in sync so a later start retries.
                    state.set_egress_desired(actual.desired);
                    forwarded_desired = Some(actual.desired);
                    // The supervisor's own state is authoritative: a terminal
                    // exhaustion must project Failed, not the generic Degraded
                    // a restart event would leave behind.
                    // Consume the supervisor's authoritative state for every
                    // Actual event, not only terminal failure: a degraded or
                    // starting supervisor must not be projected as `ok`.
                    match actual.supervisor {
                        SupervisorState::Failed => {
                            // No drain runs for exhaustion/spawn failure, so
                            // settle the local desired/timer projection here.
                            state.reconcile_terminal_stopped();
                            forwarded_desired = None;
                            publish_failed_health(&health, "supervisor failed");
                        }
                        SupervisorState::Degraded => {
                            publish_degraded_health(&health, "supervisor degraded");
                        }
                        SupervisorState::Starting => {
                            set_supervisor_health(&health, SupervisorState::Starting);
                        }
                        SupervisorState::Healthy => {
                            if actual.egress == ActualEgress::Running {
                                publish_ready_health(&health);
                            }
                        }
                    }
                    publish_current(&mut state, &health, &metrics, &bus);
                }
                Ok(SupervisorEvent::Task(event)) => {
                    match event.kind {
                        TaskEventKind::Backoff | TaskEventKind::Restarting => {
                            metrics.inc_task_restarts(event.name);
                            metrics.set_task_state(event.name, "backoff");
                            metrics.set_last_error_timestamp(event.name, SystemTime::now());
                            state.record_restart(
                                event.error.clone(),
                                Some(format!("{:?}", event.kind)),
                            );
                            publish_degraded_health(
                                &health,
                                event
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| format!("task {:?}", event.kind)),
                            );
                        }
                        TaskEventKind::Failed => {
                            metrics.set_task_state(event.name, "failed");
                            metrics.set_last_error_timestamp(event.name, SystemTime::now());
                            // A terminal failure must be visible on
                            // `/status.lastError`, not only in health.
                            state.set_last_error(event.error.clone());
                            // Terminal failure: converge desired/timer and
                            // forget the last forwarded value so a later start
                            // is not suppressed by a stale local mirror.
                            state.reconcile_terminal_stopped();
                            forwarded_desired = None;
                            publish_failed_health(
                                &health,
                                event
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "task failed".to_owned()),
                            );
                        }
                        TaskEventKind::Started | TaskEventKind::Running => {
                            metrics.set_task_state(event.name, "running");
                            publish_ready_health(&health);
                        }
                        TaskEventKind::Stopped => {
                            metrics.set_task_state(event.name, "stopped");
                        }
                        TaskEventKind::Tolerated => {}
                    }
                    publish_current(&mut state, &health, &metrics, &bus);
                }
                Err(_) => break,
            },
            recv(path_rx) -> message => match message {
                Ok(event) => {
                    if let Some(status) = event.ingress0 {
                        state.set_ingress0(status);
                    }
                    if let Some(status) = event.normalized {
                        state.set_normalized(status);
                    }
                    publish_current(&mut state, &health, &metrics, &bus);
                }
                // The listener dropped path_tx: the sender is gone, so this
                // arm would be permanently ready and busy-spin. Stop the
                // control loop like the sibling channels do.
                Err(_) => break,
            },
            recv(ticker) -> _ => {
                sync_health_from_runtime(&mut state, &health);
                let wanted = state.egress_desired();
                if forwarded_desired != Some(wanted) {
                    let desired = if wanted {
                        DesiredCommand::StartEgress
                    } else {
                        DesiredCommand::StopEgress
                    };
                    if desired_tx.try_send(desired).is_ok() {
                        forwarded_desired = Some(wanted);
                    }
                }
                update_metrics_from_state(&mut state, &metrics);
                // Publish every tick so `remainingSec` (and the metrics gauge
                // derived from it) follows the published media PTS.
                bus.publish(state.snapshot());
            },
        }
    }
    let _ = done.send(());
}

/// Copy the runtime health snapshot (the `/healthz` source of truth) into the
/// control state the `/status` projection publishes. Returns `true` when the
/// value changed so the caller knows a new snapshot must be published.
fn sync_health_from_runtime(
    state: &mut strimserver_v2::control::state::ControllerState,
    health: &RwLock<HealthSnapshot>,
) -> bool {
    let current = health
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if state.health() == &current {
        return false;
    }
    *state.health_mut() = current;
    true
}

/// Mirror the authoritative control state into the Prometheus gauges (D118).
fn update_metrics_from_state(
    state: &mut strimserver_v2::control::state::ControllerState,
    metrics: &metrics::Metrics,
) {
    let health = state.health();
    metrics.set_health_status(health.status.as_str());
    metrics.set_supervisor_state(health.supervisor.as_str());
    metrics.set_egress_desired(state.egress_desired());
    metrics.set_egress_actual(state.egress_actual());
    let timer = state.snapshot().timer;
    metrics.set_timer_remaining_seconds(u64::try_from(timer.remaining_sec).unwrap_or(0));
    // Additive /status counters are derived from the same registry that
    // renders /metrics, so the two can never disagree (MAJ-05).
    state.set_dropped_frames(metrics.dropped_frames_total() as i64);
    state.set_reconnect_count(metrics.rtmp_reconnects() as i64);
}

/// Synchronize health/metrics and publish one `/status` snapshot.
fn publish_current(
    state: &mut strimserver_v2::control::state::ControllerState,
    health: &RwLock<HealthSnapshot>,
    metrics: &metrics::Metrics,
    bus: &StatusBus,
) {
    sync_health_from_runtime(state, health);
    update_metrics_from_state(state, metrics);
    bus.publish(state.snapshot());
}

/// GPU readiness for the running build; the software build has no CUDA device.
fn reported_gpu_health() -> GpuHealth {
    if cfg!(feature = "software") {
        GpuHealth::Software
    } else {
        GpuHealth::Ok
    }
}

/// Store a new runtime health snapshot under the shared lock.
fn write_health(health: &RwLock<HealthSnapshot>, snapshot: HealthSnapshot) {
    *health
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
}

/// Update only the `health.supervisor` component, preserving status/reason.
fn set_supervisor_health(health: &RwLock<HealthSnapshot>, state: SupervisorState) {
    let mut snapshot = health
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    snapshot.supervisor = SupervisorHealth::from(state);
}

/// Every startup readiness gate passed (probes returned, control bound): this
/// is the only way `/healthz` becomes `200 ok\n` (D118).
fn publish_failed_health(health: &RwLock<HealthSnapshot>, detail: impl Into<String>) {
    let snapshot = HealthSnapshot::failed(HealthReason::SupervisorFailed, detail)
        .with_components(
            SupervisorHealth::Failed,
            reported_gpu_health(),
            SrtHealth::Listening,
            ControlHealth::Listening,
        );
    write_health(health, snapshot);
}

fn publish_ready_health(health: &RwLock<HealthSnapshot>) {
    write_health(
        health,
        HealthSnapshot::ok(
            reported_gpu_health(),
            SrtHealth::Listening,
            ControlHealth::Listening,
        ),
    );
}

/// The pipeline is restarting/backing off while the server still serves
/// (design §12.3). The component states stay "listening"/GPU-ok so only the
/// aggregate status changes.
fn publish_degraded_health(health: &RwLock<HealthSnapshot>, detail: impl Into<String>) {
    let snapshot = HealthSnapshot::degraded(HealthReason::SupervisorFailed, detail)
        .with_components(
            SupervisorHealth::Degraded,
            reported_gpu_health(),
            SrtHealth::Listening,
            ControlHealth::Listening,
        );
    write_health(health, snapshot);
}


/// Load the process environment plus the bind-mounted env file, then apply the
/// loaded `FFMPEG_LOG_LEVEL`.
///
/// The load→apply order is the shipped behaviour (D117): applying a default or
/// partially-loaded config first would silently ignore an operator override.
fn load_config_and_apply_logging() -> Result<Config, String> {
    let config = Config::load_from_env().map_err(|errors| errors.to_string())?;
    apply_config_logging(&config);
    // Config parsing collects legacy/ignored-variable warnings; surface them
    // now that the log backend is installed.
    for warning in &config.warnings {
        log::warn!(target: "config", "{warning}");
    }
    Ok(config)
}

/// Apply the already-loaded configuration's `FFMPEG_LOG_LEVEL` to both the
/// Rust log filter and libav.
///
/// The deployed unit bind-mounts `/strimserver.env`; it is parsed into
/// [`Config`] but never exported to the process environment.  Applying the
/// parsed value here is what makes the shipped `FFMPEG_LOG_LEVEL` effective
/// (F2).  Keeping this a distinct function lets the config→logging wiring be
/// tested end to end.
fn apply_config_logging(config: &Config) -> logging::FfmpegLogLevel {
    logging::init_from_config(&config.ffmpeg_log_level)
}

fn redact_config_secrets(config: &Config) {
    logging::add_secret(config.twitch_stream_key.expose_bytes());
    logging::add_secret(config.srt_publish_passphrase.expose_bytes());
    if let Some(token) = &config.controller_auth_token {
        logging::add_secret(token);
    }
}

fn wait_for_shutdown_signal() -> Result<(), String> {
    let mut signals = Signals::new([SIGINT, SIGTERM])
        .map_err(|error| format!("install signal handlers: {error}"))?;
    signals.forever().next();
    Ok(())
}

/// Media runtime wiring (CONTRACT Amendment 2).
///
/// The runtime owns one media thread.  Startup constructs and opens every
/// CONTRACT §2 safe wrapper (GPU device, NVENC video encoder, libfdk_aac audio
/// encoder, CUDA filter graph, HEVC decoder, offline input demuxer) so the
/// wrappers are reachable from the shipped binary and the required resources
/// fail fast.  Egress starts by opening the `RtmpMuxer` and writing the FLV
/// header; shutdown writes the bounded trailer and joins under EF5.
/// Media runtime wiring (CONTRACT Amendment 2).
///
/// The runtime owns one **supervisor** thread and, under it, one media task
/// thread.  Startup constructs and opens every CONTRACT §2 safe wrapper so the
/// required resources fail fast before the control listener binds.  The
/// supervisor consumes the frozen `control → supervisor` desired channel,
/// runs the media `TaskSpec.run`, folds every task exit through
/// `on_task_exit` (5 attempts / 60 s restart policy), and publishes the
/// resulting `ActualState` on the `supervisor → control` channel.  The media
/// task itself runs the real pipeline: offline ingest → demux → decode →
/// filter → encode → `RtmpMuxer`.
mod runtime;

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
