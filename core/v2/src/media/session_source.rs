//! Accepted-publisher ownership: continuous discard drain and handoff (D120).
//!
//! The SRT listener accepts a publisher whether or not egress is running. If
//! egress is stopped there is no media task reading the socket, so an undrained
//! [`SrtSession`] would let libsrt's receive buffer fill and eventually break
//! the connection with a sequence discrepancy. This module closes that gap:
//!
//! 1. every accepted publisher is opened off the accept thread and moved into
//!    a per-session drain worker that reads and validates/discards its packets
//!    until either the publisher ends or egress claims the session;
//! 2. [`SessionSource::take`] requests the **same open demuxer** at a
//!    packet boundary; a timed-out request is withdrawn, so the worker keeps
//!    draining instead of parking the socket (D124);
//! 3. a newer publisher retires the old worker (cancelling its bounded read)
//!    before installing itself, so each [`SrtSession`] still has exactly one
//!    owner and is closed exactly once;
//! 4. on egress end the media task returns the live demuxer via
//!    [`SessionSource::return_source`], which re-arms the Discard drain on the
//!    same connection so a later start reuses the publisher's SRT socket
//!    (D132);
//! 5. [`SessionSource::shutdown`] cancels every worker and joins them under a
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

use crate::control::metrics::Metrics;
use crate::control::state::{PathEvent, PathStatus};
use crate::ffi::srt::{SrtAccept, SrtListener};
use crate::media::av::InputDemuxer;
use crate::media::demux::{
    select_streams, DemuxError, DemuxRouter, DemuxSource, DemuxedPacket,
};
use crate::supervisor::lifecycle::{BoundedJoin, DrainOutcome};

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
    /// Accept-order sequence of the publisher this worker owns (D130).
    sequence: u64,
    handoff: Arc<Mutex<Handoff<T>>>,
    cancel: Arc<AtomicBool>,
    response: Mutex<Receiver<T>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

struct Inner<T> {
    next_id: u64,
    next_accept_seq: u64,
    /// Highest sequence merely *accepted* (D130). A probe install compares
    /// against this so an older late probe can never displace a newer accept.
    newest_accept_seq: Option<u64>,
    /// Highest sequence the media task confirmed after a successful live
    /// install ([`SessionSource::confirm_authority`], D141). Returns compare
    /// against this, not [`Self::newest_accept_seq`] or
    /// [`Self::installed_seq`]: a newer publisher that was only accepted, or
    /// only probe-installed into the drain and then failed to reconfigure, never
    /// overrides the live authority.
    authority_seq: Option<u64>,
    /// Highest sequence installed into the drain by a probe (D130/D141). A
    /// failed accept rolls [`Self::newest_accept_seq`] back to this rather than
    /// to [`Self::authority_seq`], so the last probe-installed accept is not
    /// lost (D140).
    installed_seq: Option<u64>,
    /// Accept sequence of a healthy publisher held in the drain after a local
    /// reconfigure failure (D135). Kept here, not in a `run_media` local, so it
    /// survives supervisor restarts (D140). `take*` will not re-claim this
    /// sequence until a newer accept either installs or fails to materialize.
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

/// Why a source is being installed into the drain (D141/D135).
#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallIntent {
    /// A probe result becoming the current drain owner: compare against the
    /// newest accept so a stale late probe never overrides a newer accept
    /// (D130). Probe installs never advance media authority (D141).
    Probe,
    /// A still-live, healthy session returning at egress end: compare against
    /// media-confirmed authority so a merely-accepted or probe-installed newer
    /// publisher cannot make it stale (D141).
    Return,
    /// A healthy session whose local reconfigure failed: like [`Self::Return`]
    /// but remembered as rejected so `take*` does not immediately re-claim it
    /// (D135).
    ReturnRejected,
}

/// The single owner of accepted-publisher drain workers.
pub struct SessionSource<T: DrainSource> {
    inner: Mutex<Inner<T>>,
    /// Set by [`SessionSource::shutdown`]. Once process shutdown has drained
    /// the set, a late `return_source` from a detached media task must close
    /// its source instead of re-arming a new drain worker past the shutdown
    /// bound (D136).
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

    /// True when a publisher is already installed in the drain. A successful
    /// offer from a newer accept while this is true is an SRT override.
    pub fn has_current(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .current
            .is_some()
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
        self.offer_at_sequence(source, cancel, sequence, InstallIntent::Probe)
            .map(|_| ())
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
        self.offer_at_sequence(source, cancel, sequence, InstallIntent::Probe)
    }

    /// Record that the probe for `sequence` failed to produce a usable
    /// publisher (the accept did not materialize).
    ///
    /// The failed accept must never keep the previous publisher stale, whether
    /// that publisher is rejected-and-draining (D135/D140) or still live in the
    /// media guard (D141). Restore the last probe-installed accept as the
    /// accept high-water mark; a rejected publisher older than the failed
    /// accept becomes claimable again.
    pub fn probe_failed(&self, sequence: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.newest_accept_seq != Some(sequence) {
            return;
        }
        // The newest accept never materialized. Drop back to the last
        // publisher that actually installed into the drain, not to media
        // authority, so a probe-installed accept that has not yet reached the
        // media task is not lost (D140/D141).
        inner.newest_accept_seq = inner.installed_seq;
        if inner
            .rejected
            .is_some_and(|rejected| sequence > rejected)
        {
            inner.rejected = None;
        }
    }

    /// Record that the media task successfully installed `sequence` as the live
    /// publisher (D141).
    ///
    /// This is the **only** path that advances media authority: a listener
    /// probe install, or a returning session, merely materializes a publisher
    /// into the drain. It is called after `install_live_source` and
    /// `reset_epoch` succeed, immediately before the session is adopted into
    /// the live guard, so a newer publisher that fails validation or
    /// reconfiguration never supersedes the healthy authority.
    pub fn confirm_authority(&self, sequence: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The media task installs in take order, but never let a late confirm
        // downgrade authority if a newer one was already confirmed.
        if inner.authority_seq.is_some_and(|current| sequence < current) {
            return;
        }
        inner.authority_seq = Some(sequence);
        inner.rejected = None;
    }

    /// The media-confirmed authority sequence, if any (diagnostic/test access).
    ///
    /// A publisher only appears here after the media task successfully
    /// installed it via [`Self::confirm_authority`].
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
        // Fast path: a source returned after process shutdown must not spawn a
        // drain worker. The authoritative latch is the re-check under `inner`
        // below; this avoids a pointless `set_cancel` on the common case.
        if self.stopped.load(Ordering::Acquire) {
            drop(source);
            return Ok(false);
        }
        source.set_cancel(cancel.clone());

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The latch and worker collection share `inner` (see `shutdown`), so an
        // offer that observed `stopped == false` above can still lose the race.
        // Re-check while holding `inner`, immediately before installing, and
        // drop the source iff shutdown already drained the set (D136).
        if self.stopped.load(Ordering::Acquire) {
            drop(inner);
            drop(source);
            return Ok(false);
        }
        // Accept-order authority: a probe result older than the newest accept
        // is stale (D130). A returning live session instead compares against
        // the publisher that actually installed, so a newer accept that never
        // materialized cannot make it stale (D141).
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
            // The worker observes this between bounded SRT reads and drops its
            // own source, which closes the replaced publisher's socket.
            previous.cancel.store(true, Ordering::Release);
            inner.retired.push(previous);
        }
        match intent {
            InstallIntent::Probe => {
                // A probe install only materializes the drain owner. Media
                // authority is confirmed later by `confirm_authority` after a
                // successful live install (D141).
                inner.installed_seq = Some(match inner.installed_seq {
                    Some(installed) => installed.max(sequence),
                    None => sequence,
                });
                inner.rejected = None;
            }
            InstallIntent::Return => {
                // A healthy returning session is still authoritative; do not
                // advance or clear the media-confirmed authority (D141).
                inner.rejected = None;
            }
            InstallIntent::ReturnRejected => {
                inner.rejected = Some(sequence);
            }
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
        self.take_with_sequence(media_cancel, timeout)
            .map(|(source, _sequence)| source)
    }

    /// Like [`Self::take`], also returning the accept-order sequence of the
    /// claimed publisher so [`Self::return_source`] can reject it if a newer
    /// publisher was media-installed while egress owned it (D130/D141).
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
                // A publisher rejected after a local reconfigure failure keeps
                // draining but must not be re-claimed until a newer accept
                // resolves (D135/D140). `probe_failed` clears this once the
                // newer accept cannot materialize.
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
            // A newer publisher replaced this worker while it was handing off:
            // drop the stale source and try the winner.
            drop(source);
            if Instant::now() >= deadline {
                return None;
            }
        }
    }

    /// Return a live source taken by [`Self::take_with_sequence`] to the
    /// listener-owned Discard drain (D132).
    ///
    /// This re-arms a drain worker on the **same open connection**, so the next
    /// [`Self::take`] reuses the publisher's SRT socket without a reconnect.
    /// `cancel` must be a fresh drain flag: the media task's own flag is already
    /// set when egress stops, and the worker would exit immediately. `take`
    /// installs the media task's flag again on the next handoff.
    ///
    /// The returned source is stale only if a newer publisher was **media
    /// installed** while egress owned it; it is then dropped (closing its old
    /// socket) and `Ok(false)` is returned so the newer publisher keeps
    /// authority (D130/D141). A newer publisher that was merely accepted, was
    /// only probe-installed into the drain, or whose probe or live reconfigure
    /// failed, does not close this one: the healthy source keeps serving.
    pub fn return_source(
        &self,
        source: T,
        sequence: u64,
        cancel: Arc<AtomicBool>,
    ) -> Result<bool, String> {
        self.offer_at_sequence(source, cancel, sequence, InstallIntent::Return)
    }

    /// Return a healthy source whose local reconfigure failed to the drain and
    /// remember it as rejected (D135/D140).
    ///
    /// Unlike [`Self::return_source`] this records `sequence` in the shared
    /// session state, so `take*` skips it until a newer accept resolves and the
    /// skip survives a `run_media` restart.
    pub fn return_rejected(
        &self,
        source: T,
        sequence: u64,
        cancel: Arc<AtomicBool>,
    ) -> Result<bool, String> {
        self.offer_at_sequence(source, cancel, sequence, InstallIntent::ReturnRejected)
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
    pub fn shutdown(&self, timeout: Duration) -> DrainOutcome {
        let workers = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // Latch and drain under the same lock the offer path re-checks, so
            // no drain worker can be installed after this critical section
            // (D136). A late `return_source` either sees `stopped` here or its
            // worker is collected below.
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

/// Why a live read ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveReadEnd {
    /// The media task's shutdown token was set while the read was in flight;
    /// this is a graceful egress stop, not publisher loss (D134).
    GracefulStop,
    /// The publisher's stream actually failed; the session may be closed.
    PublisherLost,
}

/// One live publisher handed to egress, together with its accept-order
/// sequence (D139).
///
/// The demuxer and sequence are a single value, so the illegal `(Some(demux),
/// None)` split cannot be represented. Read the demuxer through `Deref`/
/// `DerefMut`; the sequence, needed to return it without displacing a newer
/// accept, cannot be lost.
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

/// RAII ownership of the session egress took from [`SessionSource`] (D132).
///
/// While egress owns a publisher the guard holds it. `Drop` returns it to the
/// listener-owned Discard drain **unless the guard is already empty**, so the
/// end-of-run retention cannot be forgotten: deleting an explicit
/// [`Self::return_to_drain`] call leaves the session for `Drop` to retain
/// rather than dropping and closing it.
///
/// A held session is closed (dropped without retention) only by the three
/// intentional paths that clear it without returning it to the drain: a newer
/// [`Self::install`] returning the old value to the caller, publisher loss in
/// [`Self::end_read_on_error`], and a clean end of stream in
/// [`Self::publisher_ended`].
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

    /// Adopt a newly handed-off session, returning the previous one for the
    /// caller to drop (which closes it on override).
    pub fn install(&mut self, session: LiveSession<T>) -> Option<LiveSession<T>> {
        self.session.replace(session)
    }

    /// Classify a failed live read (D134).
    ///
    /// The side effect is authoritative: a cancellation-driven error keeps the
    /// session (for `Drop`/`return_to_drain` to retain), and only publisher loss
    /// clears it. Ignoring the return value cannot close a gracefully-stopped
    /// publisher because there is no other way to clear the guard.
    pub fn end_read_on_error(&mut self, cancelled: &AtomicBool) -> LiveReadEnd {
        if cancelled.load(Ordering::Acquire) {
            return LiveReadEnd::GracefulStop;
        }
        self.session = None;
        LiveReadEnd::PublisherLost
    }

    /// Return the held session to the drain early, leaving the guard empty so
    /// `Drop` is a no-op.
    pub fn return_to_drain(&mut self) {
        self.return_held();
    }

    /// Close the held session because the publisher itself ended the stream.
    ///
    /// One of the three guard-clearing closes (with [`Self::install`] and the
    /// publisher-loss arm of [`Self::end_read_on_error`]); it is used for a
    /// clean end of stream, where retaining the ended session would be
    /// pointless.
    pub fn publisher_ended(&mut self) {
        self.session = None;
    }

    /// Retain a freshly handed-off healthy session whose local
    /// validate/install/reset failed, and remember it as rejected so it is not
    /// immediately re-claimed (D135/D140).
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
                // Shutdown or a newer accepted publisher already owns the
                // connection; the returned source has been closed by the source.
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

/// RAII ownership of a fresh handoff between [`SessionSource::take_with_sequence`]
/// and the [`LiveSessionGuard`] (D138).
///
/// `run_media` wraps every taken session in this guard immediately. If any
/// validate/install/reset branch drops the guard without moving the session
/// into the live guard, `Drop` returns it to the drain **as rejected** (D135):
/// an unreachable or forgotten explicit retain call therefore cannot close the
/// publisher or busy-loop on the same accept. The only way to disarm the guard
/// is [`Self::install_into`], which consumes it.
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

    /// The handed-off session. The guard always owns it until [`Self::install_into`].
    pub fn session(&self) -> &LiveSession<T> {
        self.session
            .as_ref()
            .expect("a HandoffGuard owns its session until installed")
    }

    /// The handed-off demuxer for validation/installation.
    pub fn source(&self) -> &T {
        &self.session()
    }

    /// Move the session into the live guard, disarming this guard. Consuming
    /// `self` means there is no way to leave both guards holding the session.
    pub fn install_into(mut self, live: &mut LiveSessionGuard<'_, T>) {
        if let Some(session) = self.session.take() {
            live.install(session);
        }
    }
}

impl<T: DrainSource> Drop for HandoffGuard<'_, T> {
    fn drop(&mut self) {
        // `install_into` consumes and empties the guard, so anything left here
        // is a session whose local reconfigure did not complete. Retain it in
        // the Discard drain as rejected; never close a live publisher (D135).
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
                // Shutdown or a media-installed newer publisher already owns
                // the connection; returning it dropped and closed the stale
                // source.
            }
            Err(error) => log::warn!(
                target: "srt",
                "failed to retain discarded handoff publisher: {error}"
            ),
        }
    }
}

/// The drain loop owns `source` until the publisher ends, cancellation, or a
/// handoff request. It reads whole demuxed packets and counts them through the
/// production [`DemuxRouter`], which validates and drops in-thread without
/// allocating a queue.
fn drain_loop<T: DrainSource>(
    mut source: T,
    handoff: Arc<Mutex<Handoff<T>>>,
    cancel: Arc<AtomicBool>,
) {
    let mut router = DemuxRouter::new();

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

fn join_probe(join: JoinHandle<()>, clock: BoundedJoin) {
    let outcome = clock.join_thread(join);
    if outcome != DrainOutcome::Joined {
        // Cancellation is already set; a stuck probe is detached by the
        // bounded join so it cannot outlive shutdown.
        log::warn!(target: "srt", "probe shutdown ended with {outcome:?}");
    }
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

/// Listener loop with a dedicated path-readiness channel (MAJ-04). The SRT
/// listener owns `ingress0` and `normalized`; `/event` never mutates them.
pub fn run_srt_listener_with_paths(
    listener: SrtListener,
    source: Arc<SessionSource<InputDemuxer>>,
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
                // Authoritative accept order: stamp the sequence here, before
                // the probe can block, so a slower older probe that finishes
                // later is rejected by `offer_sequenced` (D130).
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
                        match InputDemuxer::open_srt(
                            session,
                            worker_cancel.clone(),
                            demux_timeout,
                        ) {
                            Ok(demux) => {
                                // AAC-only gate on the real live open path,
                                // before the demuxer is offered to media and
                                // therefore before any `Decoder::new("aac")`.
                                if let Err(error) =
                                    select_streams(&demux.stream_descriptors())
                                {
                                    if let Some(metrics) = &worker_metrics {
                                        if let Some(reason) = error.metric_reason() {
                                            metrics.inc_srt_rejected(reason);
                                        }
                                    }
                                    log::warn!(
                                        target: "srt",
                                        "live source rejected by codec gate: {error}"
                                    );
                                    if let Some(path_events) = &worker_paths {
                                        let _ = path_events.try_send(PathEvent {
                                            ingress0: Some(PathStatus::NotReady),
                                            normalized: Some(PathStatus::NotReady),
                                        });
                                    }
                                    worker_source.probe_failed(sequence);
                                } else {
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
                                // The newest accept did not materialize: let a
                                // healthy publisher held behind it become
                                // claimable again (D140).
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
                        // The reserved accept never became a probe: roll the
                        // high-water mark back so an older healthy/rejected
                        // publisher can be claimed again (D140). The closure
                        // owned `worker_source`; the outer `source` is the same
                        // handle.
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

    // Make every in-flight probe's blocking read observe cancellation, then
    // join the probes within the shutdown budget. A probe that already handed
    // its source to `SessionSource` is reaped by `SessionSource::shutdown`.
    for probe in &probes {
        probe.cancel.store(true, Ordering::Release);
    }
    let clock = BoundedJoin::with_budget(shutdown_timeout);
    for probe in probes {
        join_probe(probe.join, clock);
    }
}

/// The accepted-session type the binary's listener produces.
pub type LiveSessionSource = SessionSource<InputDemuxer>;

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

    /// D-06: the override metric is driven by the drain owner actually being
    /// replaced, which `has_current` exposes to the listener's offer path.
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
}
