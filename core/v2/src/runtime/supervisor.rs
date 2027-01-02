use super::*;

pub(super) fn srt_listener_config(
    config: &Config,
) -> Result<ListenerConfig, strimserver_v2::media::ingest_srt::SrtConfigError> {
    ListenerConfig::new(
        config.srt_port,
        config.srt_latency_floor_ms,
        config.srt_publish_passphrase.expose().to_owned(),
    )
}

pub struct MediaRuntime {
    pub(super) desired_tx: Sender<DesiredCommand>,
    pub(super) report: Receiver<DrainReport>,
    pub(super) handle: Option<JoinHandle<()>>,
    pub(super) listener_cancel: Arc<AtomicBool>,
    pub(super) listener_handle: Option<JoinHandle<()>>,
    pub(super) sessions: Arc<LiveSessionSource>,
}

impl MediaRuntime {
    pub fn start(
        config: &Config,
        desired_rx: Receiver<DesiredCommand>,
        event_tx: Sender<SupervisorEvent>,
        desired_tx: Sender<DesiredCommand>,
        metrics: Arc<strimserver_v2::control::metrics::Metrics>,
        telemetry: strimserver_v2::telemetry::TelemetryHandle,
        path_events: Sender<strimserver_v2::control::state::PathEvent>,
        timer_clock: MediaTimerClock,
        source_factory: Arc<dyn SourceFactory + Send + Sync>,
    ) -> Result<Self, String> {
        let runtime_config = RuntimeConfig::from_config(config)?;
        let resources = Arc::new(Mutex::new(Some(MediaTaskResources::initialize(
            &runtime_config,
            metrics.clone(),
            telemetry,
        )?)));
        install_runtime_config(runtime_config)?;

        let listener_config = srt_listener_config(config)
            .map_err(|error| format!("SRT config: {error}"))?;
        let listener = SrtListener::bind(&listener_config).map_err(|error| {
            format!("SRT bind 0.0.0.0:{}: {error}", config.srt_port)
        })?;
        let sessions: Arc<LiveSessionSource> = Arc::new(SessionSource::new());
        SRT_SESSIONS
            .set(sessions.clone())
            .map_err(|_| "SRT session source already installed".to_owned())?;
        let listener_cancel = Arc::new(AtomicBool::new(false));
        let listener_shutdown_timeout = config.derived_shutdown_bound();
        let listener_handle = {
            let cancel = listener_cancel.clone();
            let listener_sessions = sessions.clone();
            let listener_metrics = metrics.clone();
            thread::Builder::new()
                .name("srt-listener".to_owned())
                .spawn(move || {
                    run_srt_listener_with_paths(
                        listener,
                        listener_sessions,
                        cancel,
                        DEFAULT_DEMUX_TIMEOUT,
                        listener_shutdown_timeout,
                        None,
                        Some(path_events),
                        Some(listener_metrics),
                    )
                })
                .map_err(|error| format!("spawn SRT listener thread: {error}"))?
        };

        let supervisor = Supervisor::new(vec![TaskSpec {
            name: MEDIA_TASK_NAME,
            class: RestartClass::Restartable,
        }])
        .map_err(|error| error.to_string())?;
        let stage_timeout = config.derived_shutdown_bound();
        let (report_tx, report) = bounded(1);
        let supervisor_resources = resources.clone();
        let handle = thread::Builder::new()
            .name("supervisor".to_owned())
            .spawn(move || {
                supervisor_thread(
                    supervisor,
                    desired_rx,
                    event_tx,
                    stage_timeout,
                    report_tx,
                    supervisor_resources,
                    metrics.clone(),
                    timer_clock,
                    source_factory,
                );
            })
            .map_err(|error| format!("spawn supervisor thread: {error}"))?;

        Ok(Self {
            desired_tx,
            report,
            handle: Some(handle),
            listener_cancel,
            listener_handle: Some(listener_handle),
            sessions,
        })
    }

    pub fn shutdown(&mut self, stage_timeout: Duration) -> DrainReport {
        let _ = self.desired_tx.send(DesiredCommand::Shutdown);
        let outer_bound = stage_timeout.saturating_add(Duration::from_secs(1));
        let clock = BoundedJoin::with_budget(outer_bound);
        let mut report = match self.report.recv_timeout(outer_bound) {
            Ok(report) => report,
            Err(RecvTimeoutError::Timeout) => {
                log::error!(
                    target: "supervisor",
                    "media supervisor did not report its drain within {:?}",
                    outer_bound
                );
                DrainReport {
                    outcome: DrainOutcome::Timeout,
                    ..DrainReport::default()
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                log::error!(
                    target: "supervisor",
                    "media supervisor report channel disconnected before drain"
                );
                DrainReport {
                    outcome: DrainOutcome::Disconnected,
                    ..DrainReport::default()
                }
            }
        };
        if let Some(handle) = self.handle.take() {
            merge_drain_outcome(&mut report, clock.join_thread(handle));
        }
        self.listener_cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = self.listener_handle.take() {
            merge_drain_outcome(&mut report, clock.join_thread(handle));
        }
        merge_drain_outcome(&mut report, self.sessions.shutdown(clock.remaining()));
        report
    }
}

pub(super) fn merge_drain_outcome(report: &mut DrainReport, outcome: DrainOutcome) {
    fn rank(outcome: DrainOutcome) -> u8 {
        match outcome {
            DrainOutcome::Joined => 0,
            DrainOutcome::NotRunning => 1,
            DrainOutcome::Timeout => 2,
            DrainOutcome::Detached => 3,
            DrainOutcome::Disconnected => 4,
            DrainOutcome::Panicked => 5,
        }
    }
    if rank(outcome) > rank(report.outcome) {
        report.outcome = outcome;
    }
}

pub(super) struct SupervisorLoop {
    pub(super) supervisor: Supervisor,
    pub(super) event_tx: Sender<SupervisorEvent>,
    pub(super) stage_timeout: Duration,
    pub(super) report_tx: Sender<DrainReport>,
    pub(super) resources: Arc<Mutex<Option<MediaTaskResources>>>,
    pub(super) metrics: Arc<strimserver_v2::control::metrics::Metrics>,
    pub(super) timer_clock: MediaTimerClock,
    pub(super) source_factory: Arc<dyn SourceFactory + Send + Sync>,
    pub(super) exit_tx: Sender<TaskOutcome>,
    pub(super) task: Option<JoinHandle<()>>,
    pub(super) token: Option<ShutdownToken>,
    pub(super) generation: u64,
    pub(super) media_time_offset: i64,
    pub(super) desired: bool,
    pub(super) restart_at: Option<Instant>,
}

impl SupervisorLoop {
    pub(super) fn on_desired(&mut self, message: Result<DesiredCommand, RecvError>) {
        match message {
            Ok(DesiredCommand::StartEgress) => {
                if !self.supervisor.is_shutting_down() {
                    let _ = self.supervisor.apply_desired(DesiredCommand::StartEgress);
                    self.desired = true;
                    self.restart_at = None;
                }
            }
            Ok(DesiredCommand::StopEgress) => {
                let _ = self.supervisor.apply_desired(DesiredCommand::StopEgress);
                self.desired = false;
                self.restart_at = None;
            }
            Ok(DesiredCommand::Shutdown) | Err(_) => {
                self.desired = false;
                let _ = self.supervisor.apply_desired(DesiredCommand::Shutdown);
            }
        }
    }

    pub(super) fn on_exit(&mut self, message: Result<TaskOutcome, RecvError>) {
        let Ok(outcome) = message else { return };
        if outcome.generation != self.generation || self.task.is_none() {
            return;
        }
        self.task = None;
        self.token = None;
        self.media_time_offset = self.media_time_offset.saturating_add(outcome.produced_ticks);
        if matches!(outcome.cause, Some(StopCause::TimerExpired { .. })) {
            self.settle_timer_expired_task(outcome.cause);
        } else if self.desired && !self.supervisor.is_shutting_down() {
            handle_task_exit(
                &mut self.supervisor,
                outcome.error,
                &self.event_tx,
                &mut self.restart_at,
                &mut self.desired,
                &self.metrics,
            );
        } else {
            self.supervisor.set_actual_egress(ActualEgress::Stopped);
            publish_actual_with_cause(
                &self.event_tx,
                &self.supervisor,
                ActualEgress::Stopped,
                outcome.cause,
            );
            publish_task_stopped(&self.event_tx);
        }
    }

    pub(super) fn settle_timer_expired_task(&mut self, cause: Option<StopCause>) {
        self.desired = false;
        self.restart_at = None;
        settle_timer_expiry(&mut self.supervisor);
        publish_actual_with_cause(
            &self.event_tx,
            &self.supervisor,
            ActualEgress::Stopped,
            cause,
        );
        publish_task_stopped(&self.event_tx);
    }

    pub(super) fn on_tick(&mut self, exit_rx: &Receiver<TaskOutcome>) -> bool {
        if self.supervisor.is_shutting_down() {
            self.handle_shutdown(exit_rx);
            return true;
        }
        if self.task.as_ref().is_some_and(|handle| handle.is_finished()) {
            self.reap_finished_task(exit_rx);
        }
        self.spawn_or_cancel(exit_rx);
        false
    }

    pub(super) fn handle_shutdown(&mut self, exit_rx: &Receiver<TaskOutcome>) {
        let mut hooks = MediaShutdownHooks {
            token: &mut self.token,
            task: &mut self.task,
            exit_rx,
            generation: self.generation,
            joined: false,
            detached: false,
        };
        let report = self.supervisor.run_shutdown(
            &mut hooks,
            &DrainCoordinator::with_timeout(self.stage_timeout),
        );
        publish_actual(&self.event_tx, &self.supervisor, ActualEgress::Stopped);
        let _ = self.report_tx.send(report);
    }

    pub(super) fn reap_finished_task(&mut self, exit_rx: &Receiver<TaskOutcome>) {
        let mut current = None;
        loop {
            match exit_rx.try_recv() {
                Ok(outcome) if outcome.generation == self.generation => {
                    current = Some(outcome);
                    break;
                }
                Ok(_) => continue,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        self.task = None;
        self.token = None;
        if let Some(outcome) = &current {
            self.media_time_offset =
                self.media_time_offset.saturating_add(outcome.produced_ticks);
        }
        if matches!(
            current.as_ref().and_then(|outcome| outcome.cause),
            Some(StopCause::TimerExpired { .. })
        ) {
            self.settle_timer_expired_task(current.as_ref().and_then(|outcome| outcome.cause));
        } else if self.desired {
            let error = match current {
                Some(outcome) => outcome.error,
                None => Some(TaskError::Restartable(RestartableError::Join(
                    "media task exited without reporting an outcome".to_owned(),
                ))),
            };
            handle_task_exit(
                &mut self.supervisor,
                error,
                &self.event_tx,
                &mut self.restart_at,
                &mut self.desired,
                &self.metrics,
            );
        } else {
            self.supervisor.set_actual_egress(ActualEgress::Stopped);
            publish_actual_with_cause(
                &self.event_tx,
                &self.supervisor,
                ActualEgress::Stopped,
                current.and_then(|outcome| outcome.cause),
            );
        }
    }

    pub(super) fn spawn_or_cancel(&mut self, exit_rx: &Receiver<TaskOutcome>) {
        if self.desired && self.task.is_none() {
            let due = self.restart_at.map_or(true, |at| Instant::now() >= at);
            if due {
                self.restart_at = None;
                self.generation = self.generation.wrapping_add(1);
                let new_token = ShutdownToken::new();
                match spawn_media_task(
                    new_token.clone(),
                    self.generation,
                    self.media_time_offset,
                    self.timer_clock.clone(),
                    self.exit_tx.clone(),
                    self.resources.clone(),
                    self.source_factory.clone(),
                ) {
                    Ok(handle) => {
                        self.task = Some(handle);
                        self.token = Some(new_token);
                        let _ = self.supervisor.on_task_started(MEDIA_TASK_NAME);
                        let _ = self.event_tx.send(SupervisorEvent::task(TaskEvent {
                            name: MEDIA_TASK_NAME,
                            kind: TaskEventKind::Started,
                            error: None,
                            at: Instant::now(),
                        }));
                        publish_actual(&self.event_tx, &self.supervisor, ActualEgress::Running);
                    }
                    Err(error) => {
                        log::error!(target: "supervisor", "spawn media task: {error}");
                        self.desired = false;
                        self.supervisor.note_spawn_failed();
                        let _ = self.event_tx.send(SupervisorEvent::task(TaskEvent {
                            name: MEDIA_TASK_NAME,
                            kind: TaskEventKind::Failed,
                            error: Some(format!("spawn media task: {error}")),
                            at: Instant::now(),
                        }));
                        publish_actual(&self.event_tx, &self.supervisor, ActualEgress::Stopped);
                    }
                }
            }
        } else if !self.desired && self.task.is_some() {
            let (outcome, join_outcome) = cancel_and_join(
                &mut self.token,
                &mut self.task,
                exit_rx,
                self.generation,
                self.stage_timeout,
            );
            if join_outcome != DrainOutcome::Joined
                && join_outcome != DrainOutcome::NotRunning
            {
                log::warn!(
                    target: "supervisor",
                    "media task stop ended with {join_outcome:?}"
                );
            }
            if let Some(outcome) = &outcome {
                self.media_time_offset =
                    self.media_time_offset.saturating_add(outcome.produced_ticks);
            }
            self.supervisor.set_actual_egress(ActualEgress::Stopped);
            publish_actual_with_cause(
                &self.event_tx,
                &self.supervisor,
                ActualEgress::Stopped,
                outcome.and_then(|outcome| outcome.cause),
            );
        }
    }
}

pub(super) fn supervisor_thread(
    supervisor: Supervisor,
    desired_rx: Receiver<DesiredCommand>,
    event_tx: Sender<SupervisorEvent>,
    stage_timeout: Duration,
    report_tx: Sender<DrainReport>,
    resources: Arc<Mutex<Option<MediaTaskResources>>>,
    metrics: Arc<strimserver_v2::control::metrics::Metrics>,
    timer_clock: MediaTimerClock,
    source_factory: Arc<dyn SourceFactory + Send + Sync>,
) {
    let ticker = crossbeam_channel::tick(SUPERVISOR_SLICE);
    let (exit_tx, exit_rx) = bounded::<TaskOutcome>(4);
    let mut state = SupervisorLoop {
        supervisor,
        event_tx,
        stage_timeout,
        report_tx,
        resources,
        metrics,
        timer_clock,
        source_factory,
        exit_tx,
        task: None,
        token: None,
        generation: 0,
        media_time_offset: 0,
        desired: false,
        restart_at: None,
    };

    publish_actual(&state.event_tx, &state.supervisor, ActualEgress::Stopped);

    loop {
        crossbeam_channel::select! {
            recv(desired_rx) -> message => state.on_desired(message),
            recv(exit_rx) -> message => state.on_exit(message),
            recv(ticker) -> _ => {
                if state.on_tick(&exit_rx) {
                    return;
                }
            },
        }
    }
}

pub(super) fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

pub(super) fn run_with_media_task_resources<F, R>(
    resources: &Arc<Mutex<Option<MediaTaskResources>>>,
    body: F,
) -> Result<R, TaskError>
where
    F: FnOnce(&mut MediaTaskResources) -> Result<R, TaskError>,
{
    let mut guard = resources
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(mut owned) = guard.take() else {
        return Err(TaskError::Fatal(FatalError::Config(
            "previous media task still owns startup resources".to_owned(),
        )));
    };
    drop(guard);

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        body(&mut owned)
    }));

    let mut guard = resources
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(owned);
    drop(guard);

    match outcome {
        Ok(result) => result,
        Err(payload) => {
            let message = panic_payload_message(&payload);
            let redacted = strimserver_v2::logging::redact_error(&message);
            log::error!(target: "media", "media task panicked: {redacted}");
            Err(TaskError::Restartable(RestartableError::Join(format!(
                "media task panicked: {redacted}"
            ))))
        }
    }
}

pub(super) fn spawn_media_task(
    token: ShutdownToken,
    generation: u64,
    media_time_offset: i64,
    timer_clock: MediaTimerClock,
    exit_tx: Sender<TaskOutcome>,
    resources: Arc<Mutex<Option<MediaTaskResources>>>,
    source_factory: Arc<dyn SourceFactory + Send + Sync>,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name(MEDIA_TASK_NAME.to_owned())
        .spawn(move || {
            let context = TaskCtx::new(MEDIA_TASK_NAME, token);
            let mut report_slot = MediaRunReport::default();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_with_media_task_resources(&resources, |owned| {
                    media_task(
                        context,
                        owned,
                        media_time_offset,
                        &timer_clock,
                        &*source_factory,
                        &mut report_slot,
                    )
                })
            }));
            let (error, report) = match outcome {
                Ok(Ok(())) => (None, report_slot),
                Ok(Err(error)) => (Some(error), report_slot),
                Err(payload) => {
                    let message = panic_payload_message(&payload);
                    let redacted = strimserver_v2::logging::redact_error(&message);
                    log::error!(target: "media", "media task panicked: {redacted}");
                    (
                        Some(TaskError::Restartable(RestartableError::Join(format!(
                            "media task panicked: {redacted}"
                        )))),
                        MediaRunReport::default(),
                    )
                }
            };
            let _ = exit_tx.send(TaskOutcome {
                generation,
                error,
                produced_ticks: report.produced_ticks,
                cause: report.cause,
            });
        })
}

pub(super) fn cancel_and_join(
    token: &mut Option<ShutdownToken>,
    task: &mut Option<JoinHandle<()>>,
    exit_rx: &Receiver<TaskOutcome>,
    generation: u64,
    timeout: Duration,
) -> (Option<TaskOutcome>, DrainOutcome) {
    if let Some(token) = token.as_ref() {
        token.request_stop();
    }
    let Some(handle) = task.take() else {
        token.take();
        return (None, DrainOutcome::NotRunning);
    };
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match exit_rx.recv_timeout(remaining) {
            Ok(outcome) if outcome.generation == generation => {
                token.take();
                return (
                    Some(outcome),
                    match handle.join() {
                        Ok(()) => DrainOutcome::Joined,
                        Err(_) => DrainOutcome::Panicked,
                    },
                );
            }
            Ok(_) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                token.take();
                return (
                    None,
                    match handle.join() {
                        Ok(()) => DrainOutcome::Disconnected,
                        Err(_) => DrainOutcome::Panicked,
                    },
                );
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(token) = token.take() {
                    token.cancel();
                }
                log::warn!(target: "supervisor", "media task exceeded its stop bound; detaching");
                drop(handle);
                return (None, DrainOutcome::Detached);
            }
        }
    }
}

pub(super) fn handle_task_exit(
    supervisor: &mut Supervisor,
    error: Option<TaskError>,
    event_tx: &Sender<SupervisorEvent>,
    restart_at: &mut Option<Instant>,
    desired: &mut bool,
    metrics: &strimserver_v2::control::metrics::Metrics,
) {
    let error = error.unwrap_or_else(|| {
        TaskError::Restartable(RestartableError::Join(
            "media task exited while egress was desired".to_owned(),
        ))
    });
    let rtmp_disconnect = matches!(
        &error,
        TaskError::Restartable(RestartableError::RtmpDisconnect(_))
    );
    let action = supervisor.on_task_exit(MEDIA_TASK_NAME, error, Instant::now());
    let last_error = supervisor
        .runtime(MEDIA_TASK_NAME)
        .and_then(|runtime| runtime.last_error.clone());
    match action {
        Ok(SupervisorAction::Restart { delay, .. }) => {
            if rtmp_disconnect {
                metrics.inc_rtmp_reconnects();
            }
            let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
                name: MEDIA_TASK_NAME,
                kind: TaskEventKind::Backoff,
                error: last_error,
                at: Instant::now(),
            }));
            *restart_at = Some(Instant::now() + delay);
            publish_actual(event_tx, supervisor, ActualEgress::Stopped);
        }
        Ok(SupervisorAction::Fatal { .. }) | Ok(SupervisorAction::Exhausted { .. }) => {
            *desired = false;
            let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
                name: MEDIA_TASK_NAME,
                kind: TaskEventKind::Failed,
                error: last_error,
                at: Instant::now(),
            }));
            publish_actual(event_tx, supervisor, ActualEgress::Stopped);
        }
        Ok(SupervisorAction::Tolerated { .. }) | Ok(SupervisorAction::None) => {
            *desired = false;
            publish_actual(event_tx, supervisor, ActualEgress::Stopped);
        }
        Err(error) => {
            *desired = false;
            log::error!(target: "supervisor", "fold media exit: {error}");
            publish_actual(event_tx, supervisor, ActualEgress::Stopped);
        }
    }
}

pub(super) fn publish_task_stopped(event_tx: &Sender<SupervisorEvent>) {
    let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
        name: MEDIA_TASK_NAME,
        kind: TaskEventKind::Stopped,
        error: None,
        at: Instant::now(),
    }));
}

pub(super) fn publish_actual(
    event_tx: &Sender<SupervisorEvent>,
    supervisor: &Supervisor,
    egress: ActualEgress,
) {
    publish_actual_with_cause(event_tx, supervisor, egress, None);
}

pub(super) fn settle_timer_expiry(supervisor: &mut Supervisor) {
    let _ = supervisor.apply_desired(DesiredCommand::StopEgress);
    supervisor.set_actual_egress(ActualEgress::Stopped);
}

pub(super) fn publish_actual_with_cause(
    event_tx: &Sender<SupervisorEvent>,
    supervisor: &Supervisor,
    egress: ActualEgress,
    cause: Option<StopCause>,
) {
    let actual = ActualState {
        egress,
        desired: supervisor.egress_desired(),
        supervisor: supervisor.state(),
        cause,
    };
    let _ = event_tx.send(SupervisorEvent::Actual(actual));
}
