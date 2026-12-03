//! CONTRACT §2 media queues: `DropQueue`'s never-block drop policy and
//! `BlockingQueue`'s PTS-span/byte backpressure, close/drain semantics, and
//! exactly-once release of queued values.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use strimserver_v2::media::queues::{BlockingQueue, DropItem, DropQueue, QueueItem};

const WAIT: Duration = Duration::from_secs(2);

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct Frame {
    key: bool,
    id: usize,
    _counter: DropCounter,
}

impl DropItem for Frame {
    fn is_key(&self) -> bool {
        self.key
    }
}

fn frame(key: bool, id: usize, released: &Arc<AtomicUsize>) -> Frame {
    Frame {
        key,
        id,
        _counter: DropCounter(released.clone()),
    }
}

struct Packet {
    pts_us: i64,
    bytes: usize,
    _counter: DropCounter,
}

impl QueueItem for Packet {
    fn pts_us(&self) -> i64 {
        self.pts_us
    }

    fn byte_len(&self) -> usize {
        self.bytes
    }
}

fn packet(pts_us: i64, bytes: usize, released: &Arc<AtomicUsize>) -> Packet {
    Packet {
        pts_us,
        bytes,
        _counter: DropCounter(released.clone()),
    }
}

#[test]
fn drop_queue_admits_until_full_then_evicts_oldest_non_key() {
    let released = Arc::new(AtomicUsize::new(0));
    let queue = DropQueue::new(3);

    for (key, id) in [(true, 0), (false, 1), (true, 2)] {
        let outcome = queue.push(frame(key, id, &released));
        assert!(!outcome.evicted);
        assert!(!outcome.force_idr);
    }
    assert_eq!(queue.len(), 3);
    assert_eq!(queue.cap(), 3);

    // The oldest *non-key* frame (id 1) is evicted even though a keyframe sits
    // in front of it, so the decoder is not forced to resync.
    let outcome = queue.push(frame(false, 3, &released));
    assert!(outcome.evicted);
    assert!(!outcome.force_idr);
    assert_eq!(queue.dropped(), 1);
    assert_eq!(released.load(Ordering::SeqCst), 1, "evicted frame released once");

    let ids: Vec<usize> = std::iter::from_fn(|| queue.try_pop())
        .map(|frame| frame.id)
        .collect();
    assert_eq!(ids, vec![0, 2, 3]);
    assert!(queue.try_pop().is_none());
}

#[test]
fn drop_queue_all_key_overflow_evicts_oldest_and_requests_idr() {
    let released = Arc::new(AtomicUsize::new(0));
    let queue = DropQueue::new(1);
    queue.push(frame(true, 0, &released));

    let outcome = queue.push(frame(true, 1, &released));
    assert!(outcome.evicted);
    assert!(outcome.force_idr, "breaking a GOP must force a fresh IDR");
    assert_eq!(queue.dropped(), 1);

    assert_eq!(queue.try_pop().map(|frame| frame.id), Some(1));
}

#[test]
fn drop_queue_releases_every_frame_exactly_once() {
    let released = Arc::new(AtomicUsize::new(0));
    {
        let queue = DropQueue::new(2);
        for id in 0..5 {
            queue.push(frame(false, id, &released));
        }
        assert_eq!(queue.dropped(), 3);
        assert_eq!(released.load(Ordering::SeqCst), 3);
    }
    assert_eq!(
        released.load(Ordering::SeqCst),
        5,
        "the two survivors release on queue drop"
    );
}

#[test]
fn drop_queue_close_wakes_a_blocked_consumer() {
    let released = Arc::new(AtomicUsize::new(0));
    let queue = Arc::new(DropQueue::new(1));
    let (tx, rx) = mpsc::channel();

    let consumer = {
        let queue = queue.clone();
        thread::spawn(move || {
            let item = queue.pop();
            tx.send(item.is_none()).expect("test receiver alive");
        })
    };

    thread::sleep(Duration::from_millis(50));
    queue.close();
    assert!(queue.is_closed());
    assert!(
        rx.recv_timeout(WAIT).expect("pop must wake on close"),
        "closed empty queue yields None"
    );
    consumer.join().expect("consumer thread");

    queue.push(frame(false, 1, &released));
    assert_eq!(queue.len(), 1, "push after close still buffers by design");
}

#[test]
fn blocking_queue_enforces_byte_bound_with_first_item_always_admitted() {
    let released = Arc::new(AtomicUsize::new(0));
    let queue = BlockingQueue::new(10_000, 10);

    // An empty queue always admits its first item, even oversized.
    assert!(queue.try_push(packet(0, 20, &released)).is_none());
    assert_eq!(queue.len(), 1);

    let oversized = BlockingQueue::new(10_000, 5);
    assert!(oversized.try_push(packet(0, 6, &released)).is_none());

    // Subsequent items must fit the remaining byte budget.
    let queue = BlockingQueue::new(10_000, 10);
    assert!(queue.try_push(packet(0, 6, &released)).is_none());
    let rejected = queue.try_push(packet(1_000, 6, &released));
    assert!(rejected.is_some(), "byte overflow is rejected");
    assert!(queue.try_push(packet(1_000, 4, &released)).is_none());
    assert_eq!(queue.bytes(), 10);
    assert_eq!(queue.len(), 2);
}

#[test]
fn blocking_queue_enforces_pts_span_exactly() {
    let released = Arc::new(AtomicUsize::new(0));
    let queue = BlockingQueue::new(100, 1_000);
    assert!(queue.try_push(packet(0, 1, &released)).is_none());
    assert!(
        queue.try_push(packet(100_000, 1, &released)).is_none(),
        "exactly at the span bound is admitted"
    );
    assert!(
        queue.try_push(packet(200_001, 1, &released)).is_some(),
        "one microsecond past the bound is rejected"
    );
    assert_eq!(queue.span_ms(), 100);
}

#[test]
fn blocking_queue_push_blocks_until_a_consumer_frees_space() {
    let released = Arc::new(AtomicUsize::new(0));
    let queue = Arc::new(BlockingQueue::new(1_000, 4));
    assert!(queue.try_push(packet(0, 4, &released)).is_none());

    let (tx, rx) = mpsc::channel();
    let producer = {
        let queue = queue.clone();
        let released = released.clone();
        thread::spawn(move || {
            let pushed = queue.push(packet(1_000, 4, &released));
            tx.send(pushed).expect("test receiver alive");
        })
    };

    thread::sleep(Duration::from_millis(50));
    assert!(
        matches!(rx.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout)),
        "producer must block while the byte budget is full"
    );

    let popped = queue.try_pop().expect("first packet");
    assert_eq!(popped.pts_us, 0);
    assert!(
        rx.recv_timeout(WAIT).expect("producer unblocks after pop"),
        "push succeeds once space is freed"
    );
    assert_eq!(queue.len(), 1);
    producer.join().expect("producer thread");
}

#[test]
fn blocking_queue_close_wakes_producer_with_false_and_drains_consumers() {
    let released = Arc::new(AtomicUsize::new(0));
    let queue = Arc::new(BlockingQueue::new(1_000, 4));
    assert!(queue.try_push(packet(0, 4, &released)).is_none());

    let (tx, rx) = mpsc::channel();
    let producer = {
        let queue = queue.clone();
        let released = released.clone();
        thread::spawn(move || {
            tx.send(queue.push(packet(1_000, 4, &released)))
                .expect("test receiver alive");
        })
    };
    thread::sleep(Duration::from_millis(50));
    queue.close();
    assert!(!rx.recv_timeout(WAIT).expect("producer wakes on close"));
    producer.join().expect("producer thread");

    // Consumers drain what was already queued, then see None.
    assert_eq!(queue.pop().map(|packet| packet.pts_us), Some(0));
    assert!(queue.pop().is_none());
    assert!(queue.try_push(packet(2_000, 1, &released)).is_some());
}

#[test]
fn blocking_queue_bytes_are_released_on_pop() {
    let released = Arc::new(AtomicUsize::new(0));
    let queue = BlockingQueue::new(1_000, 10);
    assert!(queue.try_push(packet(0, 6, &released)).is_none());
    assert!(queue.try_push(packet(1_000, 4, &released)).is_none());
    assert_eq!(queue.bytes(), 10);
    assert_eq!(queue.span_ms(), 1);

    let first = queue.try_pop().expect("first");
    assert_eq!(first.bytes, 6);
    assert_eq!(queue.bytes(), 4);
    assert!(queue.try_pop().is_some());
    assert_eq!(queue.bytes(), 0);
    assert!(queue.try_pop().is_none());
}
