//! Accepted-publisher ownership: continuous discard drain and handoff (D120).
//!
//! The SRT listener accepts a publisher whether or not egress is running. If
//! egress is stopped there is no media task reading the socket, so an undrained
//! [`SrtSession`] would let libsrt's receive buffer fill and eventually break
//! the connection with a sequence discrepancy. This module closes that gap:
//!
//! 1. every accepted publisher is opened off the accept thread and moved into
//!    a per-session drain worker that reads and validates/discards its packets
//!    in [`IngestMode::Discard`] until either the publisher ends or egress
//!    claims the session;
//! 2. [`SessionSource::take`] requests the **same open demuxer** at a
//!    packet boundary; a timed-out request is withdrawn, so the worker keeps
//!    draining instead of parking the socket (D124);
//! 3. a newer publisher retires the old worker (cancelling its bounded read)
//!    before installing itself, so each [`SrtSession`] still has exactly one
//!    owner and is closed exactly once;
//! 4. [`SessionSource::shutdown`] cancels every worker and joins them under a
//!    caller-supplied deadline (EF5), detaching only if the bound is exceeded.
//!
//! The production listener lives here too ([`run_srt_listener`]) so the
//! integration test drives the same accept → probe → drain path the binary
//! uses. Probing runs on a worker, never the accept loop (D122/D123).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::ffi::srt::{SrtAccept, SrtListener};
use crate::media::av::InputDemuxer;
use crate::media::demux::{
    bounded_channels, DemuxError, DemuxRouter, DemuxSource, DemuxedPacket, IngestMode,
};

/// A source that can be read and discarded while egress is stopped.
///
/// Production is [`InputDemuxer`]; tests use deterministic fakes. The trait is
/// deliberately packet-oriented: handoff happens between whole demuxed packets,
/// never in the middle of an MPEG-TS packet.
pub trait DrainSource: Send + 'static {
    /// Read the next packet, or `Ok(None)` at end of stream.
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError>;

    /// Install the cancellation flag the source's blocking read observes.
    ///
    /// A drain worker is cancelled with its own flag; on handoff
    /// [`SessionSource::take`] swaps in the media task's flag.
    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>);
}

impl DrainSource for InputDemuxer {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        DemuxSource::next_packet(self)
    }

    fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        InputDemuxer::set_cancelled(self, cancelled);
    }
}

/// The rendezvous between a drain worker and one [`SessionSource::take`].
///
/// `requested` is set by `take` and cleared either by the worker after it
/// moves the source into the channel or by a timed-out `take`. Both sides hold
/// this mutex across the decision, so a timeout can never race a send and leave
/// a live socket parked in the channel (D124).
struct Handoff<T> {
    requested: bool,
    sender: SyncSender<T>,
}

/// One in-flight drain worker.
struct Worker<T> {
    id: u64,
    handoff: Arc<Mutex<Handoff<T>>>,
    cancel: Arc<AtomicBool>,
    response: Mutex<Receiver<T>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

struct Inner<T> {
    next_id: u64,
    next_accept_seq: u64,
    newest_accept_seq: Option<u64>,
    current: Option<Arc<Worker<T>>>,
    retired: Vec<Arc<Worker<T>>>,
}

impl<T> Default for Inner<T> {
    fn default() -> Self {
        Self {
            next_id: 0,
            next_accept_seq: 0,
            newest_accept_seq: None,
            current: None,
            retired: Vec::new(),
        }
    }
}

/// The single owner of accepted-publisher drain workers.
pub struct SessionSource<T: DrainSource> {
    inner: Mutex<Inner<T>>,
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
        }
    }

    /// Reserve the next accept-order sequence for a publisher accepted by the
    /// listener (D130).
    ///
    /// The sequence is stamped at *accept* time, before the possibly slow
    /// probe runs. It is what makes accept order authoritative: a probe from an
    /// older accept can never displace a newer one even if it completes last.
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

    /// Install a publisher offered directly (tests and callers that own the
    /// accept order themselves).
    ///
    /// This reserves the next accept sequence, so it always supersedes the
    /// previous offer. The listener instead calls [`Self::accept`] when it
    /// accepts and then [`Self::offer_sequenced`] from the probe.
    ///
    /// Any current worker is cancelled and retired first: its socket is closed
    /// by the drain thread that owns it, so this never double-closes or blocks
    /// the accept loop on a join. A spawn failure drops `source` (closing the
    /// session) and reports the error.
    pub fn offer(&self, source: T, cancel: Arc<AtomicBool>) -> Result<(), String> {
        let sequence = self.accept();
        self.offer_at_sequence(source, cancel, sequence).map(|_| ())
    }

    /// Install a probe result that carries the sequence reserved by
    /// [`Self::accept`].
    ///
    /// Returns `Ok(false)` and drops `source` (closing its SRT socket) when a
    /// newer publisher was accepted while this probe was in flight, so an
    /// older late probe can never override the newest accepted publisher
    /// (D130).
    pub fn offer_sequenced(
        &self,
        source: T,
        cancel: Arc<AtomicBool>,
        sequence: u64,
    ) -> Result<bool, String> {
        self.offer_at_sequence(source, cancel, sequence)
    }

    fn offer_at_sequence(
        &self,
        mut source: T,
        cancel: Arc<AtomicBool>,
        sequence: u64,
    ) -> Result<bool, String> {
        source.set_cancel(cancel.clone());

        let (response_tx, response_rx) = sync_channel(1);
        let handoff = Arc::new(Mutex::new(Handoff {
            requested: false,
            sender: response_tx,
        }));
        let worker_handoff = handoff.clone();
        let worker_cancel = cancel.clone();

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Accept-order authority: once a newer publisher has been accepted,
        // an older probe's completion is stale. Drop the demuxer here so its
        // socket closes without ever becoming current.
        if inner
            .newest_accept_seq
            .is_some_and(|newest| sequence < newest)
        {
            drop(inner);
            drop(source);
            return Ok(false);
        }

        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1);

        let join = thread::Builder::new()
            .name(format!("srt-drain-{id}"))
            .spawn(move || drain_loop(source, worker_handoff, worker_cancel))
            .map_err(|error| format!("spawn SRT drain worker: {error}"))?;

        let worker = Arc::new(Worker {
            id,
            handoff,
            cancel,
            response: Mutex::new(response_rx),
            join: Mutex::new(Some(join)),
        });

        if let Some(previous) = inner.current.replace(worker) {
            // The worker observes this between bounded SRT reads and drops its
            // own source, which closes the replaced publisher's socket.
            previous.cancel.store(true, Ordering::Release);
            inner.retired.push(previous);
        }
        prune_retired(&mut inner);
        Ok(true)
    }

    /// Hand the current open source to the media task, if egress has one.
    ///
    /// Blocks at most `timeout` for the drain worker to finish its current
    /// whole-packet read. On timeout the request is withdrawn and the worker
    /// keeps draining; a later call can still claim it. A publisher replaced
    /// while waiting is dropped and the newer one is tried, so
    /// `overridePublisher` always wins.
    pub fn take(&self, media_cancel: Arc<AtomicBool>, timeout: Duration) -> Option<T> {
        let deadline = Instant::now() + timeout;
        loop {
            let worker = {
                let inner = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inner.current.clone()?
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
                    // Close the send/claim race: under the handoff lock, clear
                    // the request and take any source the worker managed to
                    // queue at the same instant. If none, the worker keeps
                    // draining (D124).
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
                    let _ = join.join();
                }
                return Some(source);
            }
            drop(inner);
            // A newer publisher replaced this worker while it was handing off:
            // drop the stale source and try the winner.
            drop(source);
            if Instant::now() >= deadline {
                return None;
            }
        }
    }

    /// Whether the current worker has an outstanding `take` request (test and
    /// diagnostic accessor used to make the handoff race deterministic).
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

    /// Cancel every current and retired worker and join them under `timeout`.
    ///
    /// Workers whose blocking read has not yet observed cancellation by the
    /// deadline are detached; the media task no longer owns their sources, so
    /// this cannot hang egress shutdown.
    pub fn shutdown(&self, timeout: Duration) {
        let workers = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut workers: Vec<Arc<Worker<T>>> = inner.retired.drain(..).collect();
            if let Some(current) = inner.current.take() {
                workers.push(current);
            }
            workers
        };

        for worker in &workers {
            worker.cancel.store(true, Ordering::Release);
        }

        let deadline = Instant::now() + timeout;
        for worker in workers {
            let join = worker
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(join) = join {
                join_until(join, deadline);
            }
        }
    }

    /// Number of workers currently tracked (current plus not-yet-reaped).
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

/// The drain loop owns `source` until the publisher ends, cancellation, or a
/// handoff request. It always reads whole demuxed packets and discards them
/// through the production [`DemuxRouter`] in [`IngestMode::Discard`].
fn drain_loop<T: DrainSource>(
    mut source: T,
    handoff: Arc<Mutex<Handoff<T>>>,
    cancel: Arc<AtomicBool>,
) {
    let (channels, _receivers) = bounded_channels();
    let mut router = DemuxRouter::new(IngestMode::Discard, channels);

    loop {
        // The handoff check runs before cancellation so a packet boundary that
        // completed just as the publisher was retired still yields the source
        // as a stale handoff, which `take` discards before retrying the winner.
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
                // Discard mode validates/counts and never enqueues or blocks.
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

fn join_until(join: JoinHandle<()>, deadline: Instant) {
    while !join.is_finished() {
        let now = Instant::now();
        if now >= deadline {
            // Detach: cancellation is already set, so the worker exits as soon
            // as its bounded read returns.
            return;
        }
        thread::sleep(Duration::from_millis(2).min(deadline - now));
    }
    let _ = join.join();
}

/// Observable probe counts so a test can prove the accept loop is probing on a
/// worker rather than blocking accept (D122/D123). Production passes `None`.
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

    /// Number of publisher probes started so far.
    pub fn probes_started(&self) -> usize {
        self.started.load(Ordering::Acquire)
    }

    /// Number of publisher probes that have finished (open succeeded/failed).
    pub fn probes_finished(&self) -> usize {
        self.finished.load(Ordering::Acquire)
    }

    /// Number of probe results installed as the current publisher.
    pub fn offers_installed(&self) -> usize {
        self.installed.load(Ordering::Acquire)
    }

    /// Number of probe results dropped because a newer accept had already
    /// happened (D130).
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

/// A probe worker owns one accepted session until it hands it to `source`.
struct Probe {
    cancel: Arc<AtomicBool>,
    join: JoinHandle<()>,
}

/// Production listener loop: accept publishers, probe them as MPEG-TS demuxers
/// on a worker, and hand each to a continuously-draining [`SessionSource`].
///
/// The accept loop never blocks in `open_srt`: while publisher A is being
/// probed, a newer publisher B is still accepted, probed, and drained, so
/// `overridePublisher` is not starved and B cannot fill the listen backlog
/// (D122/D123). On cancellation every in-flight probe is cancelled and joined
/// within `shutdown_timeout`, so no SRT socket outlives shutdown (EF5).
pub fn run_srt_listener(
    listener: SrtListener,
    source: Arc<SessionSource<InputDemuxer>>,
    cancelled: Arc<AtomicBool>,
    demux_timeout: Duration,
    shutdown_timeout: Duration,
    observer: Option<Arc<ListenerObserver>>,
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
                // Authoritative accept order: stamp the sequence here, before
                // the probe can block, so a slower older probe that finishes
                // later is rejected by `offer_sequenced` (D130).
                let sequence = worker_source.accept();
                if let Some(observer) = &worker_observer {
                    observer.mark_started();
                }
                let spawned = thread::Builder::new()
                    .name("srt-probe".to_owned())
                    .spawn(move || {
                        match InputDemuxer::open_srt(
                            session,
                            worker_cancel.clone(),
                            demux_timeout,
                        ) {
                            Ok(demux) => {
                                match worker_source.offer_sequenced(
                                    demux,
                                    worker_cancel,
                                    sequence,
                                ) {
                                    Ok(installed) => {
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
                            Err(error) => {
                                log::warn!(target: "srt", "live input open failed: {error}");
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
                        log::warn!(target: "srt", "spawn live probe failed: {error}");
                    }
                }
            }
            Ok(SrtAccept::Rejected) => {
                log::warn!(target: "srt", "rejected publisher: streamid != publish:ingress0");
            }
            Ok(SrtAccept::Pending) => {}
            Err(error) => {
                log::warn!(target: "srt", "listener accept failed: {error}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    // Make every in-flight probe's blocking read observe cancellation, then
    // join the probes within the shutdown budget. A probe that already handed
    // its source to `SessionSource` is reaped by `SessionSource::shutdown`.
    for probe in &probes {
        probe.cancel.store(true, Ordering::Release);
    }
    let deadline = Instant::now() + shutdown_timeout;
    for probe in probes {
        join_until(probe.join, deadline);
    }
}

/// The accepted-session type the binary's listener produces.
pub type LiveSessionSource = SessionSource<InputDemuxer>;
