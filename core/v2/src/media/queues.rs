//! Bounded media queues with the design's exact drop/backpressure policy.
//!
//! Two shapes are needed because `crossbeam_channel::bounded` cannot express
//! "drop the oldest non-key frame" or a millisecond/byte capacity bound
//! (§4.4, §5.14):
//!
//! * [`DropQueue`] — pre-encode video.  `push` never blocks: on overflow it
//!   evicts the oldest non-key frame; if every queued frame is a keyframe it
//!   evicts the oldest frame and reports `force_idr`.  The evicted value is
//!   dropped in the producer, releasing its `AVFrame` exactly once.
//! * [`BlockingQueue`] — audio and encoded-mux queues.  `push` blocks until
//!   both the PTS-span (`cap_ms`) and byte (`cap_bytes`) bounds admit the
//!   item; consumers signal `not_full` on every pop.
//!
//! Both queues support `close`, which wakes every waiter and makes `pop`
//! return `None` once the queue is drained.  Ownership of the queued value
//! moves into the queue; no value is ever shared between threads.

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard};

/// An item that knows whether it is a keyframe, for [`DropQueue`] eviction.
pub trait DropItem {
    fn is_key(&self) -> bool;
}

/// The cost model for [`BlockingQueue`] capacity checks.
pub trait QueueItem {
    /// Presentation timestamp in microseconds (may be any monotonic clock;
    /// only differences against the queue front matter).
    fn pts_us(&self) -> i64;
    /// Bytes accounted against `cap_bytes`.
    fn byte_len(&self) -> usize;
}

/// What a [`DropQueue::push`] did to make room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PushOutcome {
    /// A frame was evicted, so the caller lost one input frame.
    pub evicted: bool,
    /// No non-keyframe was available; the evicted frame was a keyframe and the
    /// encoder must be asked for an IDR on the next input.
    pub force_idr: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding a queue lock cannot leave a torn value: the only
    // mutation is a VecDeque push/pop.  Recover instead of cascading panics.
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct DropQueueInner<T> {
    items: VecDeque<T>,
    closed: bool,
}

/// Drop-on-push queue.  See the module docs and §5.14 rule 1.
pub struct DropQueue<T> {
    inner: Mutex<DropQueueInner<T>>,
    not_empty: Condvar,
    cap: usize,
    dropped: AtomicU64,
}

impl<T: DropItem> DropQueue<T> {
    /// `cap` is a hard element count; it must be at least one.
    pub fn new(cap: usize) -> Self {
        assert!(cap > 0, "DropQueue capacity must be at least one");
        Self {
            inner: Mutex::new(DropQueueInner {
                items: VecDeque::with_capacity(cap),
                closed: false,
            }),
            not_empty: Condvar::new(),
            cap,
            dropped: AtomicU64::new(0),
        }
    }

    /// Push without ever blocking.  Returns what was evicted, if anything.
    pub fn push(&self, item: T) -> PushOutcome {
        let mut inner = lock(&self.inner);
        let mut evicted = None;
        let mut force_idr = false;

        if inner.items.len() < self.cap {
            inner.items.push_back(item);
        } else {
            // Prefer evicting the oldest non-key frame anywhere in the queue.
            let victim = inner
                .items
                .iter()
                .position(|queued| !queued.is_key());
            match victim {
                Some(index) => {
                    evicted = inner.items.remove(index);
                    inner.items.push_back(item);
                }
                None => {
                    // All queued frames are keyframes: keep the newest and ask
                    // the encoder for a fresh IDR to recover the broken GOP.
                    evicted = inner.items.pop_front();
                    inner.items.push_back(item);
                    force_idr = true;
                }
            }
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }

        let was_evicted = evicted.is_some();
        drop(inner);
        self.not_empty.notify_one();
        // Dropping the evicted value *here*, in the producer, releases its
        // AVFrame exactly once and never hands it to the consumer.
        drop(evicted);

        PushOutcome {
            evicted: was_evicted,
            force_idr,
        }
    }

    /// Non-blocking pop; `None` when empty.
    pub fn try_pop(&self) -> Option<T> {
        lock(&self.inner).items.pop_front()
    }

    /// Block until an item is available or the queue is closed and drained.
    pub fn pop(&self) -> Option<T> {
        let mut inner = lock(&self.inner);
        loop {
            if let Some(item) = inner.items.pop_front() {
                return Some(item);
            }
            if inner.closed {
                return None;
            }
            inner = self
                .not_empty
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Wake all consumers and make future `pop`s return `None` when drained.
    pub fn close(&self) {
        let mut inner = lock(&self.inner);
        inner.closed = true;
        drop(inner);
        self.not_empty.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.inner).closed
    }

    pub fn len(&self) -> usize {
        lock(&self.inner).items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Total frames dropped since construction.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

struct BlockingInner<T> {
    items: VecDeque<(T, usize)>,
    bytes: usize,
    closed: bool,
}

/// Blocking bounded queue with a PTS-span and a byte bound.
pub struct BlockingQueue<T> {
    inner: Mutex<BlockingInner<T>>,
    not_empty: Condvar,
    not_full: Condvar,
    cap_ms: u64,
    cap_bytes: usize,
}

impl<T: QueueItem> BlockingQueue<T> {
    /// `cap_ms` bounds the span between the oldest and newest queued PTS;
    /// `cap_bytes` bounds the sum of [`QueueItem::byte_len`] values.
    pub fn new(cap_ms: u64, cap_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(BlockingInner {
                items: VecDeque::new(),
                bytes: 0,
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            cap_ms,
            cap_bytes,
        }
    }

    fn admits(inner: &BlockingInner<T>, item: &T, cap_ms: u64, cap_bytes: usize) -> bool {
        // An empty queue always admits its first item, even if that single item
        // exceeds a bound; otherwise a single oversized packet would deadlock
        // the producer forever.
        let Some((front, _)) = inner.items.front() else {
            return true;
        };
        let span_us = item.pts_us().saturating_sub(front.pts_us()).max(0) as u128;
        if span_us > u128::from(cap_ms) * 1_000 {
            return false;
        }
        inner.bytes.saturating_add(item.byte_len()) <= cap_bytes
    }

    /// Blocking push.  Returns `false` only when the queue is closed.
    pub fn push(&self, item: T) -> bool {
        let mut inner = lock(&self.inner);
        loop {
            if inner.closed {
                return false;
            }
            if Self::admits(&inner, &item, self.cap_ms, self.cap_bytes) {
                break;
            }
            inner = self
                .not_full
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        let cost = item.byte_len();
        inner.bytes = inner.bytes.saturating_add(cost);
        inner.items.push_back((item, cost));
        drop(inner);
        self.not_empty.notify_one();
        true
    }

    /// Non-blocking push.  Returns the item back if it does not fit or the
    /// queue is closed.
    pub fn try_push(&self, item: T) -> Option<T> {
        let mut inner = lock(&self.inner);
        if inner.closed || !Self::admits(&inner, &item, self.cap_ms, self.cap_bytes) {
            return Some(item);
        }
        let cost = item.byte_len();
        inner.bytes = inner.bytes.saturating_add(cost);
        inner.items.push_back((item, cost));
        drop(inner);
        self.not_empty.notify_one();
        None
    }

    /// Non-blocking pop; `None` when empty.
    pub fn try_pop(&self) -> Option<T> {
        let mut inner = lock(&self.inner);
        let popped = inner.items.pop_front();
        if let Some((_, cost)) = popped.as_ref() {
            inner.bytes = inner.bytes.saturating_sub(*cost);
        }
        let item = popped.map(|(item, _)| item);
        if item.is_some() {
            drop(inner);
            self.not_full.notify_one();
        }
        item
    }

    /// Block until an item is available or the queue is closed and drained.
    pub fn pop(&self) -> Option<T> {
        let mut inner = lock(&self.inner);
        loop {
            if let Some((item, cost)) = inner.items.pop_front() {
                inner.bytes = inner.bytes.saturating_sub(cost);
                drop(inner);
                self.not_full.notify_one();
                return Some(item);
            }
            if inner.closed {
                return None;
            }
            inner = self
                .not_empty
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Wake all waiters; producers get `false`, consumers drain then `None`.
    pub fn close(&self) {
        let mut inner = lock(&self.inner);
        inner.closed = true;
        drop(inner);
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.inner).closed
    }

    pub fn len(&self) -> usize {
        lock(&self.inner).items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn bytes(&self) -> usize {
        lock(&self.inner).bytes
    }

    /// Current PTS span in milliseconds (0 when fewer than two items).
    pub fn span_ms(&self) -> u64 {
        let inner = lock(&self.inner);
        let (Some((front, _)), Some((back, _))) = (inner.items.front(), inner.items.back()) else {
            return 0;
        };
        back.pts_us()
            .saturating_sub(front.pts_us())
            .max(0)
            .unsigned_abs()
            / 1_000
    }

    pub fn cap_ms(&self) -> u64 {
        self.cap_ms
    }

    pub fn cap_bytes(&self) -> usize {
        self.cap_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeFrame {
        key: bool,
        _counter: DropCounter,
    }

    impl DropItem for FakeFrame {
        fn is_key(&self) -> bool {
            self.key
        }
    }

    struct FakePacket {
        pts: i64,
        bytes: usize,
        _counter: DropCounter,
    }

    impl QueueItem for FakePacket {
        fn pts_us(&self) -> i64 {
            self.pts
        }

        fn byte_len(&self) -> usize {
            self.bytes
        }
    }

    #[test]
    fn drop_queue_evicts_oldest_non_key() {
        let dropped = Arc::new(AtomicUsize::new(0));
        let queue = DropQueue::new(3);
        for key in [true, false, true] {
            let outcome = queue.push(FakeFrame {
                key,
                _counter: DropCounter(dropped.clone()),
            });
            assert!(!outcome.evicted);
        }
        let outcome = queue.push(FakeFrame {
            key: false,
            _counter: DropCounter(dropped.clone()),
        });
        assert!(outcome.evicted);
        assert!(!outcome.force_idr);
        assert_eq!(queue.len(), 3);
        assert_eq!(queue.dropped(), 1);
        // Only the evicted non-key frame has been released so far.
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn drop_queue_all_key_requests_idr() {
        let dropped = Arc::new(AtomicUsize::new(0));
        let queue = DropQueue::new(1);
        queue.push(FakeFrame {
            key: true,
            _counter: DropCounter(dropped.clone()),
        });
        let outcome = queue.push(FakeFrame {
            key: true,
            _counter: DropCounter(dropped.clone()),
        });
        assert!(outcome.evicted);
        assert!(outcome.force_idr);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn drop_queue_releases_each_frame_once() {
        let dropped = Arc::new(AtomicUsize::new(0));
        {
            let queue = DropQueue::new(2);
            for _ in 0..5 {
                queue.push(FakeFrame {
                    key: false,
                    _counter: DropCounter(dropped.clone()),
                });
            }
            assert_eq!(queue.dropped(), 3);
            assert_eq!(dropped.load(Ordering::SeqCst), 3);
        }
        // Dropping the queue releases the two survivors exactly once.
        assert_eq!(dropped.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn blocking_queue_enforces_byte_bound() {
        let dropped = Arc::new(AtomicUsize::new(0));
        let queue = BlockingQueue::new(10_000, 10);
        let first = queue.try_push(FakePacket {
            pts: 0,
            bytes: 6,
            _counter: DropCounter(dropped.clone()),
        });
        assert!(first.is_none());
        let rejected = queue.try_push(FakePacket {
            pts: 1_000,
            bytes: 6,
            _counter: DropCounter(dropped.clone()),
        });
        assert!(rejected.is_some());
        let accepted = queue.try_push(FakePacket {
            pts: 1_000,
            bytes: 4,
            _counter: DropCounter(dropped.clone()),
        });
        assert!(accepted.is_none());
        assert_eq!(queue.bytes(), 10);
        assert_eq!(queue.len(), 2);
        drop(rejected);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn blocking_queue_enforces_pts_span() {
        let dropped = Arc::new(AtomicUsize::new(0));
        let queue = BlockingQueue::new(100, 1_000);
        assert!(queue
            .try_push(FakePacket {
                pts: 0,
                bytes: 1,
                _counter: DropCounter(dropped.clone()),
            })
            .is_none());
        // Exactly at the bound: 100 ms span is admitted.
        assert!(queue
            .try_push(FakePacket {
                pts: 100_000,
                bytes: 1,
                _counter: DropCounter(dropped.clone()),
            })
            .is_none());
        // One microsecond past the bound is rejected.
        assert!(queue
            .try_push(FakePacket {
                pts: 200_001,
                bytes: 1,
                _counter: DropCounter(dropped.clone()),
            })
            .is_some());
        assert_eq!(queue.span_ms(), 100);
    }

    #[test]
    fn blocking_queue_close_wakes_and_drains() {
        let queue: BlockingQueue<FakePacket> = BlockingQueue::new(1_000, 1_000);
        let popped = queue.try_pop();
        assert!(popped.is_none());
        queue.close();
        assert!(queue.is_closed());
        assert!(queue.pop().is_none());
    }
}
