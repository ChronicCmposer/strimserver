use std::io;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownState {
    Running,
    ShuttingDown,
    ForceExit,
}

#[derive(Debug, Clone)]
pub struct Shutdown {
    state: Arc<AtomicU8>,
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

impl Shutdown {
    pub fn new() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(0)),
        }
    }

    pub fn install() -> io::Result<Self> {
        let shutdown = Self::new();
        let mut signals = Signals::new([SIGINT, SIGTERM])?;
        let handle = shutdown.clone();
        std::thread::spawn(move || {
            for _signal in signals.forever() {
                if handle.trigger() == ShutdownState::ForceExit {
                    std::process::exit(130);
                }
            }
        });
        Ok(shutdown)
    }

    pub fn trigger(&self) -> ShutdownState {
        loop {
            let current = self.state.load(Ordering::SeqCst);
            match current {
                0 => {
                    if self
                        .state
                        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        return ShutdownState::ShuttingDown;
                    }
                }
                1 => {
                    if self
                        .state
                        .compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        return ShutdownState::ForceExit;
                    }
                }
                _ => return ShutdownState::ForceExit,
            }
        }
    }

    pub fn state(&self) -> ShutdownState {
        match self.state.load(Ordering::SeqCst) {
            0 => ShutdownState::Running,
            1 => ShutdownState::ShuttingDown,
            _ => ShutdownState::ForceExit,
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        self.state() != ShutdownState::Running
    }

    pub fn force_exit_requested(&self) -> bool {
        self.state() == ShutdownState::ForceExit
    }
}
