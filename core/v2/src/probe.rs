use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::ffi::epoll::{Epoll, EpollEvent, EventFd};
use crate::supervisor::lifecycle::{BoundedJoin, DrainOutcome};

pub const PROBE_MAGIC: [u8; 4] = *b"STRP";
pub const PROBE_HEADER_BYTES: usize = 16;
pub const MAX_PROBE_DATAGRAM_BYTES: usize = 1316;
pub const PROBE_RATE_LIMIT_BURST: u32 = 64;
pub const PROBE_RATE_LIMIT_PER_SECOND: u32 = 64;

const MAX_TRACKED_SOURCES: usize = 1024;
const SOURCE_IDLE_TTL: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const TOKEN_SOCKET: u64 = 1;
const TOKEN_WAKE: u64 = 2;
const EPOLL_WAIT_SLICE: Duration = Duration::from_millis(25);

struct Bucket {
    tokens: u32,
    updated: Instant,
}

pub(crate) struct RateLimiter {
    capacity: u32,
    refill_per_second: u32,
    max_sources: usize,
    buckets: HashMap<IpAddr, Bucket>,
}

impl RateLimiter {
    pub(crate) fn new(capacity: u32, refill_per_second: u32, max_sources: usize) -> Self {
        Self {
            capacity,
            refill_per_second,
            max_sources,
            buckets: HashMap::new(),
        }
    }

    pub(crate) fn allow(&mut self, source: IpAddr, now: Instant) -> bool {
        if !self.buckets.contains_key(&source) {
            if self.buckets.len() >= self.max_sources {
                self.buckets.retain(|_, bucket| {
                    now.saturating_duration_since(bucket.updated) < SOURCE_IDLE_TTL
                });
                if self.buckets.len() >= self.max_sources {
                    return false;
                }
            }
            self.buckets.insert(
                source,
                Bucket {
                    tokens: self.capacity,
                    updated: now,
                },
            );
        }
        let bucket = self
            .buckets
            .get_mut(&source)
            .expect("source bucket is present after lookup or insert");
        let elapsed_ns = now.saturating_duration_since(bucket.updated).as_nanos();
        let gained = elapsed_ns.saturating_mul(u128::from(self.refill_per_second)) / 1_000_000_000;
        if gained > 0 {
            let added = u32::try_from(gained).unwrap_or(u32::MAX);
            bucket.tokens = bucket.tokens.saturating_add(added).min(self.capacity);
            bucket.updated = now;
        }
        if bucket.tokens == 0 {
            return false;
        }
        bucket.tokens -= 1;
        true
    }
}

pub struct UdpProbeEcho {
    local_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    wake: Arc<EventFd>,
    handle: Option<JoinHandle<()>>,
}

impl UdpProbeEcho {
    pub fn start(addr: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        let local_addr = socket.local_addr()?;
        socket.set_nonblocking(true)?;
        let epoll = Epoll::new()?;
        epoll.add(socket.as_raw_fd(), TOKEN_SOCKET, true, false)?;
        let wake = Arc::new(EventFd::new()?);
        epoll.add(wake.as_raw_fd(), TOKEN_WAKE, true, false)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let handle = {
            let shutdown = shutdown.clone();
            let wake = wake.clone();
            thread::Builder::new()
                .name("udp-probe-echo".to_owned())
                .spawn(move || run_echo(socket, epoll, wake, shutdown))?
        };
        Ok(Self {
            local_addr,
            shutdown,
            wake,
            handle: Some(handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(&mut self) {
        if self.shutdown.swap(true, Ordering::SeqCst) {
            return;
        }
        self.wake.notify();
        if let Some(handle) = self.handle.take() {
            let outcome = BoundedJoin::with_budget(SHUTDOWN_TIMEOUT).join_thread(handle);
            if outcome != DrainOutcome::Joined {
                log::warn!(
                    target: "probe",
                    "UDP probe echo loop stop ended with {outcome:?}; detached at the shutdown bound"
                );
            }
        }
    }
}

impl Drop for UdpProbeEcho {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_echo(socket: UdpSocket, epoll: Epoll, wake: Arc<EventFd>, shutdown: Arc<AtomicBool>) {
    let mut limiter = RateLimiter::new(
        PROBE_RATE_LIMIT_BURST,
        PROBE_RATE_LIMIT_PER_SECOND,
        MAX_TRACKED_SOURCES,
    );
    let mut buffer = [0u8; MAX_PROBE_DATAGRAM_BYTES + 1];
    let mut events = [EpollEvent {
        token: 0,
        readable: false,
        writable: false,
        error: false,
        hangup: false,
    }; 4];
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match epoll.wait(&mut events, Some(EPOLL_WAIT_SLICE)) {
            Ok(count) => {
                for event in &events[..count] {
                    match event.token {
                        TOKEN_WAKE => {
                            let _ = wake.drain();
                        }
                        TOKEN_SOCKET => {
                            if event.readable || event.error {
                                drain_socket(&socket, &mut buffer, &mut limiter);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Err(error) => {
                log::warn!(target: "probe", "epoll_wait: {error}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn drain_socket(socket: &UdpSocket, buffer: &mut [u8], limiter: &mut RateLimiter) {
    loop {
        match socket.recv_from(buffer) {
            Ok((len, source)) => {
                if !limiter.allow(source.ip(), Instant::now()) {
                    continue;
                }
                if !valid_probe(&buffer[..len]) {
                    continue;
                }
                let _ = socket.send_to(&buffer[..len], source);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                log::warn!(target: "probe", "udp recv: {error}");
                break;
            }
        }
    }
}

fn valid_probe(datagram: &[u8]) -> bool {
    datagram.len() >= PROBE_HEADER_BYTES
        && datagram.len() <= MAX_PROBE_DATAGRAM_BYTES
        && datagram[..PROBE_MAGIC.len()] == PROBE_MAGIC
}

#[cfg(test)]
#[path = "probe_test.rs"]
mod probe_test;
