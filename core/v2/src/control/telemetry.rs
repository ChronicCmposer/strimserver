//! Best-effort SSE fan-out bus for telemetry.
//!
//! The telemetry writer serializes an event once and offers the bytes here.  A
//! bounded channel isolates disk persistence from the network: if the epoll
//! loop cannot keep up, the event is dropped and counted.  The media thread and
//! the writer never wait on a socket.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};

use crate::ffi::epoll::EventFd;

/// One pre-serialized SSE event (`event: ...\ndata: ...\n\n`).
pub type TelemetryEvent = Arc<[u8]>;

/// Bounded bus between the telemetry writer and the epoll control loop.
pub struct TelemetryBus {
    tx: Sender<TelemetryEvent>,
    rx: Receiver<TelemetryEvent>,
    notifier: Mutex<Option<Arc<EventFd>>>,
    dropped: AtomicU64,
    active_clients: AtomicU64,
    max_clients: usize,
}

impl TelemetryBus {
    pub fn new(capacity: usize, max_clients: usize) -> Self {
        let (tx, rx) = bounded(capacity.max(1));
        Self {
            tx,
            rx,
            notifier: Mutex::new(None),
            dropped: AtomicU64::new(0),
            active_clients: AtomicU64::new(0),
            max_clients: max_clients.max(1),
        }
    }

    /// Reserve one SSE client slot; `false` means the cap is reached.
    pub fn try_acquire_client(&self) -> bool {
        let mut current = self.active_clients.load(Ordering::Relaxed);
        loop {
            if current as usize >= self.max_clients {
                return false;
            }
            match self.active_clients.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }

    pub fn release_client(&self) {
        let _ = self
            .active_clients
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |current| {
                Some(current.saturating_sub(1))
            });
    }

    pub fn active_clients(&self) -> u64 {
        self.active_clients.load(Ordering::Relaxed)
    }

    pub fn set_notifier(&self, notifier: Arc<EventFd>) {
        *self
            .notifier
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(notifier);
    }

    /// Offer one serialized event; a full bus drops it and wakes the counter.
    pub fn publish(&self, bytes: Vec<u8>) {
        let event: TelemetryEvent = bytes.into();
        match self.tx.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(notifier) = self
            .notifier
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            notifier.notify();
        }
    }

    /// Non-blocking drain step for the epoll loop.
    pub fn try_recv(&self) -> Option<TelemetryEvent> {
        match self.rx.try_recv() {
            Ok(event) => Some(event),
            Err(_) => None,
        }
    }

    pub fn notify_pending(&self) {
        if self.rx.is_empty() {
            return;
        }
        if let Some(notifier) = self
            .notifier
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            notifier.notify();
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn max_clients(&self) -> usize {
        self.max_clients
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_bus_drops_and_counts_when_full() {
        let bus = TelemetryBus::new(1, 8);
        bus.publish(b"one".to_vec());
        bus.publish(b"two".to_vec());
        assert_eq!(bus.dropped(), 1);
        assert_eq!(bus.try_recv().as_deref(), Some(&b"one"[..]));
        assert!(bus.try_recv().is_none());
    }

    #[test]
    fn client_slots_enforce_the_cap_and_release() {
        let bus = TelemetryBus::new(4, 2);
        assert!(bus.try_acquire_client());
        assert!(bus.try_acquire_client());
        assert!(!bus.try_acquire_client());
        bus.release_client();
        assert!(bus.try_acquire_client());
        assert_eq!(bus.active_clients(), 2);
    }
}
