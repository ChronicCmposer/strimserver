use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{
    sync_channel, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError,
};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::control::metrics::Metrics;
use crate::control::state::{PathEvent, PathStatus};
use crate::ffi::srt::{SrtAccept, SrtListener};
use crate::media::av::InputDemuxer;
use crate::media::demux::{DemuxError, DemuxRouter, DemuxedPacket};
use crate::media::source::{
    open_live_demux, select_streams, PacketSource, TaggedDemuxer,
};
use crate::supervisor::lifecycle::{BoundedJoin, DrainOutcome};

const TRY_TAKE_JOIN_BUDGET: Duration = Duration::from_millis(100);

pub trait DrainSource: Send + 'static {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError>;

    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>);
}

impl DrainSource for TaggedDemuxer<InputDemuxer> {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        PacketSource::next_packet(self)
    }

    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        TaggedDemuxer::set_cancel(self, cancelled);
    }
}

struct Handoff<T> {
    requested: bool,
    sender: SyncSender<T>,
}

struct Worker<T> {
    id: u64,
    sequence: u64,
    handoff: Arc<Mutex<Handoff<T>>>,
    cancel: Arc<AtomicBool>,
    response: Mutex<Receiver<T>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

struct Inner<T> {
    next_id: u64,
    next_accept_seq: u64,
    newest_accept_seq: Option<u64>,
    authority_seq: Option<u64>,
    installed_seq: Option<u64>,
    rejected: Option<u64>,
    current: Option<Arc<Worker<T>>>,
    retired: Vec<Arc<Worker<T>>>,
}

impl<T> Default for Inner<T> {
    fn default() -> Self {
        Self {
            next_id: 0,
            next_accept_seq: 0,
            newest_accept_seq: None,
            authority_seq: None,
            installed_seq: None,
            rejected: None,
            current: None,
            retired: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallIntent {
    Probe,
    Return,
    ReturnRejected,
}

pub struct SessionSource<T: DrainSource> {
    inner: Mutex<Inner<T>>,
    stopped: AtomicBool,
}

impl<T: DrainSource> Default for SessionSource<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: DrainSource> SessionSource<T> {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            stopped: AtomicBool::new(false),
        }
    }

    pub fn accept(&self) -> u64 {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sequence = inner.next_accept_seq;
        inner.next_accept_seq = inner.next_accept_seq.wrapping_add(1);
        inner.newest_accept_seq = Some(sequence);
        sequence
    }

    pub fn has_current(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .current
            .is_some()
    }

    pub fn offer(&self, source: T, cancel: Arc<AtomicBool>) -> Result<(), String> {
        let sequence = self.accept();
        self.offer_at_sequence(source, cancel, sequence, InstallIntent::Probe)
            .map(|_| ())
    }

    pub fn offer_sequenced(
        &self,
        source: T,
        cancel: Arc<AtomicBool>,
        sequence: u64,
    ) -> Result<bool, String> {
        self.offer_at_sequence(source, cancel, sequence, InstallIntent::Probe)
    }

    pub fn probe_failed(&self, sequence: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.newest_accept_seq != Some(sequence) {
            return;
        }
        inner.newest_accept_seq = inner.installed_seq;
        if inner
            .rejected
            .is_some_and(|rejected| sequence > rejected)
        {
            inner.rejected = None;
        }
    }

    pub fn confirm_authority(&self, sequence: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.authority_seq.is_some_and(|current| sequence < current) {
            return;
        }
        inner.authority_seq = Some(sequence);
        inner.rejected = None;
    }

    pub fn authority_sequence(&self) -> Option<u64> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .authority_seq
    }

    fn offer_at_sequence(
        &self,
        mut source: T,
        cancel: Arc<AtomicBool>,
        sequence: u64,
        intent: InstallIntent,
    ) -> Result<bool, String> {
        if self.stopped.load(Ordering::Acquire) {
            drop(source);
            return Ok(false);
        }
        source.set_cancel(cancel.clone());

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.stopped.load(Ordering::Acquire) {
            drop(inner);
            drop(source);
            return Ok(false);
        }
        let stale = match intent {
            InstallIntent::Probe => inner
                .newest_accept_seq
                .is_some_and(|newest| sequence < newest),
            InstallIntent::Return | InstallIntent::ReturnRejected => inner
                .authority_seq
                .is_some_and(|authority| sequence < authority),
        };
        if stale {
            drop(inner);
            drop(source);
            return Ok(false);
        }

        let (response_tx, response_rx) = sync_channel(1);
        let handoff = Arc::new(Mutex::new(Handoff {
            requested: false,
            sender: response_tx,
        }));
        let worker_handoff = handoff.clone();
        let worker_cancel = cancel.clone();

        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1);

        let join = thread::Builder::new()
            .name(format!("srt-drain-{id}"))
            .spawn(move || drain_loop(source, worker_handoff, worker_cancel))
            .map_err(|error| format!("spawn SRT drain worker: {error}"))?;

        let worker = Arc::new(Worker {
            id,
            sequence,
            handoff,
            cancel,
            response: Mutex::new(response_rx),
            join: Mutex::new(Some(join)),
        });

        if let Some(previous) = inner.current.replace(worker) {
            previous.cancel.store(true, Ordering::Release);
            inner.retired.push(previous);
        }
        match intent {
            InstallIntent::Probe => {
                inner.installed_seq = Some(match inner.installed_seq {
                    Some(installed) => installed.max(sequence),
                    None => sequence,
                });
                inner.rejected = None;
            }
            InstallIntent::Return => {
                inner.rejected = None;
            }
            InstallIntent::ReturnRejected => {
                inner.rejected = Some(sequence);
            }
        }
        prune_retired(&mut inner);
        Ok(true)
    }

    pub fn take(&self, media_cancel: Arc<AtomicBool>, timeout: Duration) -> Option<T> {
        self.take_with_sequence(media_cancel, timeout)
            .map(|(source, _sequence)| source)
    }

    pub fn take_with_sequence(
        &self,
        media_cancel: Arc<AtomicBool>,
        timeout: Duration,
    ) -> Option<(T, u64)> {
        let deadline = Instant::now() + timeout;
        loop {
            let worker = {
                let inner = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let current = inner.current.clone()?;
                if inner.rejected == Some(current.sequence) {
                    return None;
                }
                current
            };
            {
                let mut handoff = worker
                    .handoff
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                handoff.requested = true;
            }

            let received = {
                let response = worker
                    .response
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let remaining = deadline.saturating_duration_since(Instant::now());
                response.recv_timeout(remaining)
            };

            let source = match received {
                Ok(source) => source,
                Err(RecvTimeoutError::Timeout) => {
                    let mut handoff = worker
                        .handoff
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    handoff.requested = false;
                    let response = worker
                        .response
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match response.try_recv() {
                        Ok(source) => source,
                        Err(_) => return None,
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let mut inner = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let is_current = inner
                        .current
                        .as_ref()
                        .is_some_and(|current| current.id == worker.id);
                    if is_current {
                        inner.current = None;
                    }
                    drop(inner);
                    if Instant::now() >= deadline {
                        return None;
                    }
                    continue;
                }
            };

            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let is_current = inner
                .current
                .as_ref()
                .is_some_and(|current| current.id == worker.id);
            if is_current {
                inner.current = None;
                let join = worker
                    .join
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                drop(inner);
                let mut source = source;
                source.set_cancel(media_cancel);
                if let Some(join) = join {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let outcome = BoundedJoin::with_budget(remaining).join_thread(join);
                    if outcome != DrainOutcome::Joined {
                        log::warn!(
                            target: "srt",
                            "handoff worker join ended with {outcome:?}"
                        );
                    }
                }
                return Some((source, worker.sequence));
            }
            drop(inner);
            drop(source);
            if Instant::now() >= deadline {
                return None;
            }
        }
    }

    pub fn try_take(&self) -> Option<(T, u64)> {
        let worker = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let current = inner.current.clone()?;
            if inner.rejected == Some(current.sequence) {
                return None;
            }
            current
        };

        let source = {
            let mut handoff = worker
                .handoff
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            handoff.requested = true;
            let response = worker
                .response
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match response.try_recv() {
                Ok(source) => source,
                Err(TryRecvError::Empty) => {
                    handoff.requested = false;
                    match response.try_recv() {
                        Ok(source) => source,
                        Err(TryRecvError::Empty) => return None,
                        Err(TryRecvError::Disconnected) => {
                            drop(response);
                            drop(handoff);
                            self.forget_disconnected(&worker);
                            return None;
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    drop(response);
                    drop(handoff);
                    self.forget_disconnected(&worker);
                    return None;
                }
            }
        };

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let is_current = inner
            .current
            .as_ref()
            .is_some_and(|current| current.id == worker.id);
        if !is_current {
            drop(inner);
            drop(source);
            return None;
        }
        inner.current = None;
        let join = worker
            .join
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(inner);
        if let Some(join) = join {
            let outcome = BoundedJoin::with_budget(TRY_TAKE_JOIN_BUDGET).join_thread(join);
            if outcome != DrainOutcome::Joined {
                log::warn!(target: "srt", "try_take worker join ended with {outcome:?}");
            }
        }
        Some((source, worker.sequence))
    }

    fn forget_disconnected(&self, worker: &Arc<Worker<T>>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner
            .current
            .as_ref()
            .is_some_and(|current| current.id == worker.id)
        {
            inner.current = None;
        }
    }

    pub fn return_source(
        &self,
        source: T,
        sequence: u64,
        cancel: Arc<AtomicBool>,
    ) -> Result<bool, String> {
        self.offer_at_sequence(source, cancel, sequence, InstallIntent::Return)
    }

    pub fn return_rejected(
        &self,
        source: T,
        sequence: u64,
        cancel: Arc<AtomicBool>,
    ) -> Result<bool, String> {
        self.offer_at_sequence(source, cancel, sequence, InstallIntent::ReturnRejected)
    }

    #[doc(hidden)]
    pub fn handoff_requested(&self) -> bool {
        let worker = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match inner.current.as_ref() {
                Some(worker) => worker.clone(),
                None => return false,
            }
        };
        worker
            .handoff
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .requested
    }

    pub fn shutdown(&self, timeout: Duration) -> DrainOutcome {
        let workers = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.stopped.store(true, Ordering::Release);
            let mut workers: Vec<Arc<Worker<T>>> = inner.retired.drain(..).collect();
            if let Some(current) = inner.current.take() {
                workers.push(current);
            }
            workers
        };

        for worker in &workers {
            worker.cancel.store(true, Ordering::Release);
        }

        let clock = BoundedJoin::with_budget(timeout);
        let mut outcome = DrainOutcome::NotRunning;
        for worker in workers {
            let join = worker
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(join) = join {
                let joined = clock.join_thread(join);
                if joined != DrainOutcome::Joined {
                    log::warn!(target: "srt", "drain worker shutdown ended with {joined:?}");
                    outcome = joined;
                } else if outcome == DrainOutcome::NotRunning {
                    outcome = DrainOutcome::Joined;
                }
            }
        }
        outcome
    }

    pub fn len(&self) -> usize {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_retired(&mut inner);
        inner.current.is_some() as usize + inner.retired.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveReadEnd {
    GracefulStop,
    PublisherLost,
}

pub struct LiveSession<T> {
    source: T,
    sequence: u64,
}

impl<T> LiveSession<T> {
    pub fn new(source: T, sequence: u64) -> Self {
        Self { source, sequence }
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn into_parts(self) -> (T, u64) {
        (self.source, self.sequence)
    }
}

impl<T> std::ops::Deref for LiveSession<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.source
    }
}

impl<T> std::ops::DerefMut for LiveSession<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.source
    }
}

pub struct LiveSessionGuard<'a, T: DrainSource> {
    sessions: &'a SessionSource<T>,
    session: Option<LiveSession<T>>,
}

impl<'a, T: DrainSource> LiveSessionGuard<'a, T> {
    pub fn new(sessions: &'a SessionSource<T>) -> Self {
        Self {
            sessions,
            session: None,
        }
    }

    pub fn is_live(&self) -> bool {
        self.session.is_some()
    }

    pub fn session_mut(&mut self) -> Option<&mut LiveSession<T>> {
        self.session.as_mut()
    }

    pub fn install(&mut self, session: LiveSession<T>) -> Option<LiveSession<T>> {
        self.session.replace(session)
    }

    pub fn end_read_on_error(&mut self, cancelled: &AtomicBool) -> LiveReadEnd {
        if cancelled.load(Ordering::Acquire) {
            return LiveReadEnd::GracefulStop;
        }
        self.session = None;
        LiveReadEnd::PublisherLost
    }

    pub fn return_to_drain(&mut self) {
        self.return_held();
    }

    pub fn publisher_ended(&mut self) {
        self.session = None;
    }

    pub fn reject_for_retry(&self, session: LiveSession<T>) {
        let (source, sequence) = session.into_parts();
        let drain_cancel = Arc::new(AtomicBool::new(false));
        match self
            .sessions
            .return_rejected(source, sequence, drain_cancel)
        {
            Ok(true) => log::warn!(
                target: "srt",
                "live reconfigure failed; publisher retained in discard drain"
            ),
            Ok(false) => {
            }
            Err(error) => {
                log::warn!(
                    target: "srt",
                    "failed to retain rejected live publisher: {error}"
                );
            }
        }
    }

    fn return_held(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let (source, sequence) = session.into_parts();
        let drain_cancel = Arc::new(AtomicBool::new(false));
        match self.sessions.return_source(source, sequence, drain_cancel) {
            Ok(true) => log::info!(
                target: "srt",
                "live publisher retained for the next egress run"
            ),
            Ok(false) => log::info!(
                target: "srt",
                "stale live publisher dropped in favor of a newer accept"
            ),
            Err(error) => {
                log::warn!(target: "srt", "failed to re-arm live drain: {error}");
            }
        }
    }
}

impl<T: DrainSource> Drop for LiveSessionGuard<'_, T> {
    fn drop(&mut self) {
        self.return_held();
    }
}

pub struct HandoffGuard<'a, T: DrainSource> {
    sessions: &'a SessionSource<T>,
    session: Option<LiveSession<T>>,
}

impl<'a, T: DrainSource> HandoffGuard<'a, T> {
    pub fn new(sessions: &'a SessionSource<T>, session: LiveSession<T>) -> Self {
        Self {
            sessions,
            session: Some(session),
        }
    }

    pub fn session(&self) -> &LiveSession<T> {
        self.session
            .as_ref()
            .expect("a HandoffGuard owns its session until installed")
    }

    pub fn source(&self) -> &T {
        &self.session()
    }

    pub fn install_into(mut self, live: &mut LiveSessionGuard<'_, T>) {
        if let Some(session) = self.session.take() {
            live.install(session);
        }
    }
}

impl<T: DrainSource> Drop for HandoffGuard<'_, T> {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let (source, sequence) = session.into_parts();
        let drain_cancel = Arc::new(AtomicBool::new(false));
        match self
            .sessions
            .return_rejected(source, sequence, drain_cancel)
        {
            Ok(true) => log::warn!(
                target: "srt",
                "handoff discarded before install; publisher retained in discard drain"
            ),
            Ok(false) => {
            }
            Err(error) => log::warn!(
                target: "srt",
                "failed to retain discarded handoff publisher: {error}"
            ),
        }
    }
}

fn drain_loop<T: DrainSource>(
    mut source: T,
    handoff: Arc<Mutex<Handoff<T>>>,
    cancel: Arc<AtomicBool>,
) {
    let mut router = DemuxRouter::new();

    loop {
        {
            let mut state = handoff
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.requested {
                state.requested = false;
                match state.sender.try_send(source) {
                    Ok(()) => return,
                    Err(TrySendError::Full(returned)) => source = returned,
                    Err(TrySendError::Disconnected(returned)) => {
                        drop(returned);
                        return;
                    }
                }
            }
        }
        if cancel.load(Ordering::Acquire) {
            return;
        }
        match source.next_packet() {
            Ok(Some(item)) => {
                let _ = router.dispatch(item);
            }
            Ok(None) | Err(_) => return,
        }
    }
}

fn prune_retired<T>(inner: &mut Inner<T>) {
    inner.retired.retain(|worker| !is_finished(worker));
}

fn is_finished<T>(worker: &Worker<T>) -> bool {
    match worker
        .join
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
    {
        Some(join) => join.is_finished(),
        None => true,
    }
}

fn join_probe(join: JoinHandle<()>, clock: BoundedJoin) {
    let outcome = clock.join_thread(join);
    if outcome != DrainOutcome::Joined {
        log::warn!(target: "srt", "probe shutdown ended with {outcome:?}");
    }
}

#[derive(Default)]
pub struct ListenerObserver {
    started: AtomicUsize,
    finished: AtomicUsize,
    installed: AtomicUsize,
    rejected_stale: AtomicUsize,
}

impl ListenerObserver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn probes_started(&self) -> usize {
        self.started.load(Ordering::Acquire)
    }

    pub fn probes_finished(&self) -> usize {
        self.finished.load(Ordering::Acquire)
    }

    pub fn offers_installed(&self) -> usize {
        self.installed.load(Ordering::Acquire)
    }

    pub fn offers_rejected_stale(&self) -> usize {
        self.rejected_stale.load(Ordering::Acquire)
    }

    fn mark_started(&self) {
        self.started.fetch_add(1, Ordering::AcqRel);
    }

    fn mark_finished(&self) {
        self.finished.fetch_add(1, Ordering::AcqRel);
    }

    fn mark_offer(&self, installed: bool) {
        if installed {
            self.installed.fetch_add(1, Ordering::AcqRel);
        } else {
            self.rejected_stale.fetch_add(1, Ordering::AcqRel);
        }
    }
}

struct Probe {
    cancel: Arc<AtomicBool>,
    join: JoinHandle<()>,
}

pub fn run_srt_listener(
    listener: SrtListener,
    source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>>,
    cancelled: Arc<AtomicBool>,
    demux_timeout: Duration,
    shutdown_timeout: Duration,
    observer: Option<Arc<ListenerObserver>>,
) {
    run_srt_listener_with_paths(
        listener,
        source,
        cancelled,
        demux_timeout,
        shutdown_timeout,
        observer,
        None,
        None,
    )
}

pub fn run_srt_listener_with_paths(
    listener: SrtListener,
    source: Arc<SessionSource<TaggedDemuxer<InputDemuxer>>>,
    cancelled: Arc<AtomicBool>,
    demux_timeout: Duration,
    shutdown_timeout: Duration,
    observer: Option<Arc<ListenerObserver>>,
    path_events: Option<crossbeam_channel::Sender<PathEvent>>,
    metrics: Option<Arc<Metrics>>,
) {
    let mut probes: Vec<Probe> = Vec::new();

    while !cancelled.load(Ordering::Acquire) {
        probes.retain(|probe| !probe.join.is_finished());
        match listener.accept(&cancelled) {
            Ok(SrtAccept::Publisher(session)) => {
                let session_cancel = Arc::new(AtomicBool::new(false));
                let worker_cancel = session_cancel.clone();
                let worker_source = source.clone();
                let worker_observer = observer.clone();
                let worker_metrics = metrics.clone();
                let worker_paths = path_events.clone();
                let sequence = worker_source.accept();
                if let Some(metrics) = &metrics {
                    metrics.inc_srt_connections();
                }
                if let Some(path_events) = &path_events {
                    let _ = path_events.try_send(PathEvent {
                        ingress0: Some(PathStatus::Ready),
                        normalized: Some(PathStatus::Ready),
                    });
                }
                if let Some(observer) = &worker_observer {
                    observer.mark_started();
                }
                let spawned = thread::Builder::new()
                    .name("srt-probe".to_owned())
                    .spawn(move || {
                        match open_live_demux(
                            session,
                            worker_cancel.clone(),
                            demux_timeout,
                            &[],
                        ) {
                            Ok(demux) => {
                                match select_streams(&demux.stream_descriptors()) {
                                    Err(error) => {
                                        if let Some(metrics) = &worker_metrics {
                                            if let Some(reason) = error.metric_reason() {
                                                metrics.inc_srt_rejected(reason);
                                            }
                                        }
                                        log::warn!(
                                            target: "srt",
                                            "live source rejected by stream-selector gate: {error}"
                                        );
                                        if let Some(path_events) = &worker_paths {
                                            let _ = path_events.try_send(PathEvent {
                                                ingress0: Some(PathStatus::NotReady),
                                                normalized: Some(PathStatus::NotReady),
                                            });
                                        }
                                        worker_source.probe_failed(sequence);
                                    }
                                    Ok(selection) => {
                                        let deadline = demux.deadline();
                                        let demux = TaggedDemuxer::with_deadline(
                                            demux, selection, deadline,
                                        );
                                        let replacing = worker_source.has_current();
                                        match worker_source.offer_sequenced(
                                            demux,
                                            worker_cancel,
                                            sequence,
                                        ) {
                                            Ok(installed) => {
                                                if installed && replacing {
                                                    if let Some(metrics) = &worker_metrics {
                                                        metrics.inc_srt_override();
                                                    }
                                                }
                                                if let Some(observer) = &worker_observer {
                                                    observer.mark_offer(installed);
                                                }
                                                if !installed {
                                                    log::debug!(
                                                        target: "srt",
                                                        "dropping stale probe for accept sequence {sequence}; a newer publisher was accepted"
                                                    );
                                                }
                                            }
                                            Err(error) => {
                                                log::warn!(target: "srt", "drain worker failed: {error}");
                                            }
                                        }
                                    }
                                }
                            }
                            Err(error) => {
                                log::warn!(target: "srt", "live input open failed: {error}");
                                if let Some(metrics) = &worker_metrics {
                                    metrics.inc_srt_rejected("probe");
                                }
                                if let Some(path_events) = &worker_paths {
                                    let _ = path_events.try_send(PathEvent {
                                        ingress0: Some(PathStatus::NotReady),
                                        normalized: Some(PathStatus::NotReady),
                                    });
                                }
                                worker_source.probe_failed(sequence);
                            }
                        }
                        if let Some(observer) = &worker_observer {
                            observer.mark_finished();
                        }
                    });
                match spawned {
                    Ok(join) => probes.push(Probe {
                        cancel: session_cancel,
                        join,
                    }),
                    Err(error) => {
                        source.probe_failed(sequence);
                        log::warn!(target: "srt", "spawn live probe failed: {error}");
                    }
                }
            }
            Ok(SrtAccept::Rejected) => {
                if let Some(metrics) = &metrics {
                    metrics.inc_srt_rejected("streamid");
                }
                if let Some(path_events) = &path_events {
                    let _ = path_events.try_send(PathEvent {
                        ingress0: Some(PathStatus::NotReady),
                        normalized: Some(PathStatus::NotReady),
                    });
                }
                log::warn!(target: "srt", "rejected publisher: streamid != publish:ingress0");
            }
            Ok(SrtAccept::Pending) => {}
            Err(error) => {
                log::warn!(target: "srt", "listener accept failed: {error}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    for probe in &probes {
        probe.cancel.store(true, Ordering::Release);
    }
    let clock = BoundedJoin::with_budget(shutdown_timeout);
    for probe in probes {
        join_probe(probe.join, clock);
    }
}

pub type LiveSessionSource = SessionSource<TaggedDemuxer<InputDemuxer>>;

#[cfg(test)]
mod tests {
    use super::*;

    struct IdleSource;

    impl DrainSource for IdleSource {
        fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
            Ok(None)
        }

        fn set_cancel(&mut self, _cancelled: Arc<AtomicBool>) {}
    }

    #[test]
    fn installing_a_second_publisher_reports_an_existing_owner() {
        let source: SessionSource<IdleSource> = SessionSource::new();
        assert!(!source.has_current());
        source
            .offer(IdleSource, Arc::new(AtomicBool::new(false)))
            .expect("first offer installs");
        assert!(source.has_current());
        source
            .offer(IdleSource, Arc::new(AtomicBool::new(false)))
            .expect("second offer overrides");
        assert!(source.has_current());
        source.shutdown(Duration::from_millis(100));
    }

    #[test]
    fn try_take_is_none_without_a_current_publisher() {
        let source: SessionSource<IdleSource> = SessionSource::new();
        assert!(source.try_take().is_none());
        source.shutdown(Duration::from_millis(50));
    }
}
