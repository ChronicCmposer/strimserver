//! Control HTTP accept loop (design §4.2 `http-accept`/`http-conn-N`, §6.1).
//!
//! One accept thread owns the listener; one short-lived thread serves each
//! connection. The accept loop exits on shutdown after a wake-up connect, and
//! [`ControlServer::shutdown`] bounds the whole join with
//! [`CONTROLLER_SHUTDOWN_TIMEOUT`] so startup/shutdown never hangs (EF5).

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::bounded;

use super::{http, ControlContext, CONTROLLER_SHUTDOWN_TIMEOUT};

const WAKE_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);

type ConnectionHandles = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// A running control HTTP server. Dropping it without [`shutdown`] leaves the
/// accept thread running; callers should always shut it down explicitly.
///
/// [`shutdown`]: ControlServer::shutdown
pub struct ControlServer {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    context: Arc<ControlContext>,
    accept: Option<JoinHandle<()>>,
    connections: ConnectionHandles,
}

impl ControlServer {
    /// Bind `addr`, spawn the accept loop, and return the handle.
    pub fn start(addr: SocketAddr, context: Arc<ControlContext>) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let local_addr = listener.local_addr()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let connections: ConnectionHandles = Arc::new(Mutex::new(Vec::new()));

        let accept = {
            let shutdown = shutdown.clone();
            let connections = connections.clone();
            let context = context.clone();
            thread::Builder::new()
                .name("http-accept".to_owned())
                .spawn(move || accept_loop(listener, context, shutdown, connections))?
        };

        Ok(Self {
            local_addr,
            shutdown,
            context,
            accept: Some(accept),
            connections,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    /// Stop accepting, close subscribers (WS 1001), and join within
    /// [`CONTROLLER_SHUTDOWN_TIMEOUT`].
    pub fn shutdown(&mut self) {
        if self.shutdown.swap(true, Ordering::SeqCst) {
            return;
        }

        // Tell every WS subscriber to send 1001 and drop.
        self.context.control.close_subscribers();

        // Wake a blocking accept(2) by connecting to ourselves; the accept loop
        // observes the flag and exits without spawning a worker for it.
        let _ = TcpStream::connect_timeout(&self.local_addr, WAKE_CONNECT_TIMEOUT);

        let deadline = Instant::now() + CONTROLLER_SHUTDOWN_TIMEOUT;
        if let Some(accept) = self.accept.take() {
            join_bounded(accept, deadline);
        }

        let handles = {
            let mut guard = self
                .connections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            if Instant::now() >= deadline {
                break;
            }
            join_bounded(handle, deadline);
        }
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(
    listener: TcpListener,
    context: Arc<ControlContext>,
    shutdown: Arc<AtomicBool>,
    connections: ConnectionHandles,
) {
    loop {
        match listener.accept() {
            Ok((stream, _peer)) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                // Reap finished workers so the handle list stays small.
                {
                    let mut guard = connections
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.retain(|handle| !handle.is_finished());
                }

                let context = context.clone();
                let spawn = thread::Builder::new()
                    .name("http-conn".to_owned())
                    .spawn(move || {
                        let _ = http::serve_connection(stream, &context);
                    });
                if let Ok(handle) = spawn {
                    let mut guard = connections
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.push(handle);
                }
            }
            Err(error) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                // A transient accept failure (EMFILE, etc.) must not spin.
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Join a worker without letting it outlive the shutdown deadline.
fn join_bounded(handle: JoinHandle<()>, deadline: Instant) {
    let now = Instant::now();
    if now >= deadline {
        return;
    }
    let (done_tx, done_rx) = bounded(1);
    let joiner = thread::spawn(move || {
        let _ = handle.join();
        let _ = done_tx.send(());
    });
    let _ = done_rx.recv_timeout(deadline.saturating_duration_since(now));
    // If the deadline elapsed, dropping the joiner handle detaches it; the
    // connection is already being torn down by process shutdown.
    drop(joiner);
}
