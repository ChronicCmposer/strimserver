use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{bounded, Receiver, Sender};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use strimserver_v2::config::Config;
use strimserver_v2::control::ingest::IngestSettings;
#[allow(unused_imports)]
use strimserver_v2::control::{
    apply_command, auth, metrics, server::ControlServer, tls,
    state::{seeded_state, seeded_state_with_clock, seeded_state_with_clock_and_idle},
    CommandError, ControlAction, ControlCommand, ControlContext, ControlHandle, DesiredEgress,
    StatusBus,
};
use strimserver_v2::control::idle::{IdleConfig, IdleUpdate};
use strimserver_v2::preflight::{self, PreflightSettings};
use strimserver_v2::termination::{TerminationSettings, TerminationWorker};
use strimserver_v2::media::MediaTimerClock;
use strimserver_v2::media::source::{ProductionSourceFactory, SourceFactory};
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

mod build_info {
    include!(env!("BUILD_INFO_RS"));
}

use build_info::{COMMIT, VERSION};

const USAGE: &str = "\
usage: strimserver [--check-env | --print-env-example | -print-ts-types | --version | --help]";

fn main() -> ExitCode {
    set_process_umask(0o027);

    match dispatch() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("strimserver: {message}");
            ExitCode::FAILURE
        }
    }
}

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
    let process_started_at = Instant::now();
    let config = load_config_and_apply_logging()?;
    redact_config_secrets(&config);

    strimserver_v2::secret::warn_passphrase_file_mode(&config.srt_publish_passphrase_file);
    strimserver_v2::secret::warn_env_file_mode(&config.env_file);

    config
        .check_offline_file()
        .map_err(|error| error.to_string())?;

    // Fail-closed boot preflight: must run before telemetry/media/control
    // startup or any other side effect. Disabled auto-termination returns
    // Ok(None) and skips the AWS checks entirely.
    let preflight_result = preflight::run_startup_preflight(&config, &PreflightSettings::default())
        .map_err(|error| error.to_string())?;
    let termination_worker = match preflight_result {
        Some(result) => Some(TerminationWorker::spawn(
            result.instance_id,
            result.region,
            TerminationSettings::default(),
        )?),
        None => None,
    };

    let SupervisorChannels {
        desired_tx,
        desired_rx,
        event_tx,
        event_rx,
    } = supervisor_channels();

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
        clock_anchor_seconds: config.telemetry_clock_anchor_seconds,
        clock_step_warn_ns: config.telemetry_clock_step_warn_ms.saturating_mul(1_000_000),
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
    let timer_clock = MediaTimerClock::new();
    let source_factory: Arc<dyn SourceFactory + Send + Sync> =
        Arc::new(ProductionSourceFactory::new());
    let mut media = runtime::MediaRuntime::start(
        &config,
        desired_rx,
        event_tx,
        supervisor_desired_tx,
        metrics.clone(),
        telemetry_handle,
        path_tx,
        timer_clock.clone(),
        source_factory,
    )?;
    let mut state = seeded_state_with_clock_and_idle(
        config.stream_target_duration,
        timer_clock.clone(),
        IdleConfig::from_config(&config),
        process_started_at,
    );
    // Prime idle/health/egress gauges from the seeded state so /metrics never
    // disagrees with the initial /status snapshot before the first control tick.
    update_metrics_from_state(&mut state, &metrics);
    let bus = Arc::new(StatusBus::new(state.snapshot()));
    let shutdown_bound = config.derived_shutdown_bound();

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
                    termination_worker,
                    shutdown_bound,
                    control_done_tx,
                );
            })
            .map_err(|error| format!("spawn control thread: {error}"))?
    };

    let auth = auth::Auth::from_token(config.controller_auth_token.as_deref())
        .map_err(|_| "CONTROLLER_AUTH_TOKEN is set but empty".to_owned())?;
    let control_tls = Arc::new(
        tls::load_server_context(
            &config.controller_tls_cert_file,
            &config.controller_tls_key_file,
            &config.controller_tls_ca_file,
        )
        .map_err(|error| format!("control TLS configuration: {error}"))?,
    );
    let context = Arc::new(ControlContext {
        control: ControlHandle::new(command_tx, bus),
        auth: Arc::new(auth),
        metrics: metrics.clone(),
        health: health.clone(),
        telemetry: telemetry_bus,
        tls: control_tls,
        ingest: IngestSettings::from_config(&config),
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
    let probe_addr = SocketAddr::new(config.controller_bind_addr, config.udp_probe_port);
    let mut probe_echo = strimserver_v2::probe::UdpProbeEcho::start(probe_addr)
        .map_err(|error| format!("UDP probe listener bind {probe_addr}: {error}"))?;
    log::info!(
        target: "probe",
        "UDP probe echo listening addr={}",
        probe_echo.local_addr()
    );
    publish_ready_health(&health);

    wait_for_shutdown_signal()?;
    log::info!(target: "control", "shutdown signal received");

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
    probe_echo.shutdown();
    drop(probe_echo);
    telemetry.shutdown(shutdown_bound);
    drop(telemetry);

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
    drop(control_done_rx);
    Ok(())
}

fn refresh_idle(
    state: &mut strimserver_v2::control::state::ControllerState,
    worker: &Option<TerminationWorker>,
) -> IdleUpdate {
    let update = state.update_idle(Instant::now());
    if let Some(worker) = worker {
        worker.set_egress_active(state.egress_desired() || state.egress_actual());
        if update.start_termination {
            worker.request_attempt();
        }
    }
    update
}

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
    mut termination_worker: Option<TerminationWorker>,
    shutdown_bound: Duration,
    done: Sender<()>,
) {
    let ticker = crossbeam_channel::tick(reconcile_interval);
    let mut forwarded_desired: Option<bool> = None;
    loop {
        crossbeam_channel::select! {
            recv(command_rx) -> message => match message {
                Ok(ControlCommand::Apply {
                    action: ControlAction::Terminate,
                    reply,
                }) => {
                    let result = match termination_worker.as_ref() {
                        Some(worker) => {
                            worker.request_terminate();
                            Ok(())
                        }
                        None => Err(CommandError::Unavailable(
                            "instance termination unavailable: auto-termination is disabled"
                                .to_owned(),
                        )),
                    };
                    let _ = reply.send(result);
                    refresh_idle(&mut state, &termination_worker);
                    publish_current(&mut state, &health, &metrics, &bus);
                }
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
                    refresh_idle(&mut state, &termination_worker);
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
                            state.expire(generation);
                            state.set_egress_actual_stopped();
                        }
                        _ => state.set_egress_actual(actual.egress == ActualEgress::Running),
                    }
                    state.set_egress_desired(actual.desired);
                    forwarded_desired = Some(actual.desired);
                    match actual.supervisor {
                        SupervisorState::Failed => {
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
                    refresh_idle(&mut state, &termination_worker);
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
                            state.set_last_error(event.error.clone());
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
                    refresh_idle(&mut state, &termination_worker);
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
                    refresh_idle(&mut state, &termination_worker);
                    publish_current(&mut state, &health, &metrics, &bus);
                }
                Err(_) => break,
            },
            recv(ticker) -> _ => {
                sync_health_from_runtime(&mut state, &health);
                refresh_idle(&mut state, &termination_worker);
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
                bus.publish(state.snapshot());
            },
        }
    }
    if let Some(mut worker) = termination_worker.take() {
        worker.shutdown(shutdown_bound);
    }
    let _ = done.send(());
}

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
    let idle = state.instance_idle();
    metrics.set_instance_idle_remaining_seconds(u64::try_from(idle.remaining_sec).unwrap_or(0));
    metrics.set_instance_idle_state(idle.state.as_str());
    state.set_dropped_frames(metrics.dropped_frames_total() as i64);
    state.set_reconnect_count(metrics.rtmp_reconnects() as i64);
}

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

fn reported_gpu_health() -> GpuHealth {
    if cfg!(feature = "software") {
        GpuHealth::Software
    } else {
        GpuHealth::Ok
    }
}

fn write_health(health: &RwLock<HealthSnapshot>, snapshot: HealthSnapshot) {
    *health
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
}

fn set_supervisor_health(health: &RwLock<HealthSnapshot>, state: SupervisorState) {
    let mut snapshot = health
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    snapshot.supervisor = SupervisorHealth::from(state);
}

fn publish_failed_health(health: &RwLock<HealthSnapshot>, detail: impl Into<String>) {
    let detail = detail.into();
    let snapshot = HealthSnapshot::failed(
        HealthReason::SupervisorFailed,
        logging::redact_error(&detail),
    )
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

fn publish_degraded_health(health: &RwLock<HealthSnapshot>, detail: impl Into<String>) {
    let detail = detail.into();
    let snapshot = HealthSnapshot::degraded(
        HealthReason::SupervisorFailed,
        logging::redact_error(&detail),
    )
    .with_components(
            SupervisorHealth::Degraded,
            reported_gpu_health(),
            SrtHealth::Listening,
            ControlHealth::Listening,
        );
    write_health(health, snapshot);
}

fn load_config_and_apply_logging() -> Result<Config, String> {
    let config = Config::load_from_env().map_err(|errors| errors.to_string())?;
    apply_config_logging(&config);
    for warning in &config.warnings {
        log::warn!(target: "config", "{warning}");
    }
    Ok(config)
}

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

mod runtime;

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
