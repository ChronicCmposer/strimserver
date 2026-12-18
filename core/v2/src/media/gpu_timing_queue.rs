use std::collections::VecDeque;

use crate::telemetry::{FrameTrace, GpuResolution, PendingTrace};

/// Maximum number of unresolved traces held on the media thread before the
/// oldest entry is emitted without GPU timings.
pub const GPU_TIMING_QUEUE_CAPACITY: usize = 64;
/// Maximum age of a pending trace before it is emitted without GPU timings.
pub const GPU_TIMING_QUEUE_MAX_AGE_NS: u64 = 1_000_000_000;

struct GpuTimingEntry {
    pending: PendingTrace,
    enqueued_at_ns: u64,
}

/// Media-thread deferred GPU timing queue. Entries are emitted strictly from
/// the front (FIFO head-only) so per-stream trace order is preserved even when
/// later events complete first. All queries are non-blocking; the queue never
/// synchronizes an event.
pub struct GpuTimingQueue {
    entries: VecDeque<GpuTimingEntry>,
    capacity: usize,
    max_age_ns: u64,
}

impl Default for GpuTimingQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuTimingQueue {
    pub fn new() -> Self {
        Self::with_limits(GPU_TIMING_QUEUE_CAPACITY, GPU_TIMING_QUEUE_MAX_AGE_NS)
    }

    /// Test seam for deterministic bounds; production uses `new`.
    pub fn with_limits(capacity: usize, max_age_ns: u64) -> Self {
        assert!(capacity > 0, "GPU timing queue capacity must be positive");
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
            max_age_ns,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Append a pending trace. At capacity, the oldest trace is emitted
    /// without GPU timings (and its events destroyed) before accepting the new
    /// entry.
    pub fn push<F: FnMut(FrameTrace)>(
        &mut self,
        pending: PendingTrace,
        now_ns: u64,
        emit: &mut F,
    ) {
        while self.entries.len() >= self.capacity {
            let oldest = self
                .entries
                .pop_front()
                .expect("len >= capacity and capacity > 0");
            emit(oldest.pending.finish_without_gpu());
        }
        self.entries.push_back(GpuTimingEntry {
            pending,
            enqueued_at_ns: now_ns,
        });
    }

    /// Resolve and emit ready head entries. A not-ready head stops the poll so
    /// later entries cannot overtake it. Expired heads and entries with query
    /// or elapsed errors are emitted without GPU timings.
    pub fn poll<F: FnMut(FrameTrace)>(&mut self, now_ns: u64, emit: &mut F) {
        loop {
            let Some(head) = self.entries.front_mut() else {
                break;
            };
            let expired =
                now_ns.saturating_sub(head.enqueued_at_ns) >= self.max_age_ns;
            if expired {
                let entry = self.entries.pop_front().expect("head exists");
                emit(entry.pending.finish_without_gpu());
                continue;
            }
            match head.pending.resolve_gpu_timings() {
                GpuResolution::Pending => break,
                GpuResolution::Error => {
                    let entry = self.entries.pop_front().expect("head exists");
                    emit(entry.pending.finish_without_gpu());
                }
                GpuResolution::Ready => {
                    let entry = self.entries.pop_front().expect("head exists");
                    emit(entry.pending.finish_resolved());
                }
            }
        }
    }

    /// Emit every pending trace in FIFO order, using any timings that resolve
    /// now and dropping GPU fields for entries still pending or errored. All
    /// owned events are destroyed exactly once.
    pub fn force_flush<F: FnMut(FrameTrace)>(&mut self, emit: &mut F) {
        while let Some(mut entry) = self.entries.pop_front() {
            match entry.pending.resolve_gpu_timings() {
                GpuResolution::Ready => emit(entry.pending.finish_resolved()),
                GpuResolution::Pending | GpuResolution::Error => {
                    emit(entry.pending.finish_without_gpu())
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "gpu_timing_queue_test.rs"]
mod tests;
