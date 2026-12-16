//! In-process instance self-termination after the final idle grace.
//!
//! The pure retry loop is deterministic and injectable (sleep, jitter, gate,
//! log) so tests never sleep. The production worker owns its libaws context
//! per attempt *inside the worker thread*: no libaws `Context` is ever shared
//! across threads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{unbounded, Receiver, Sender};

use libaws::{Context, ContextConfig, Ec2Client, Provider};

use crate::logging;
use crate::supervisor::lifecycle::{BoundedJoin, DrainOutcome};

#[derive(Debug, Clone, Default)]
pub struct TerminationSettings {
    pub imds_endpoint: Option<String>,
    pub ec2_endpoint: Option<String>,
    /// Test seam only: production uses `RetryPolicy::default()`.
    pub retry_policy: Option<RetryPolicy>,
}

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub base_delay: Duration,
    pub max_delay: Duration,
    pub jitter_max: Duration,
    pub log_interval: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(60),
            jitter_max: Duration::from_millis(1_000),
            log_interval: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminationFailure {
    pub rc: i32,
    pub code: String,
    pub message: String,
}

impl TerminationFailure {
    fn message(&self) -> String {
        if self.code.is_empty() {
            format!("{} (rc {})", self.message, self.rc)
        } else {
            format!("{}: {} (rc {})", self.code, self.message, self.rc)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminationLogKind {
    Failure,
    Success,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryLoopOutcome {
    Success,
    Aborted,
    Stopped,
}

/// Retry `api(instance_id)` forever with bounded exponential backoff + jitter
/// until success, abort (egress restarted / gate closed), or explicit stop.
///
/// `gate()` is re-checked before every attempt and before every retry. An
/// in-flight `api` call is always awaited; if it fails after the gate closed,
/// the loop stops retrying and returns `Aborted`.
pub fn terminate_with_retry<A, G, S, J, L>(
    api: &mut A,
    gate: &G,
    instance_id: &str,
    policy: &RetryPolicy,
    sleep: &mut S,
    jitter: &mut J,
    log: &mut L,
) -> RetryLoopOutcome
where
    A: FnMut(&str) -> Result<(), TerminationFailure>,
    G: Fn() -> bool,
    S: FnMut(Duration) -> bool,
    J: FnMut(u64) -> u64,
    L: FnMut(TerminationLogKind, &str),
{
    let mut attempt: u32 = 0;
    let mut elapsed_ms: u64 = 0;
    let mut last_log_ms: Option<u64> = None;

    loop {
        if !gate() {
            return RetryLoopOutcome::Aborted;
        }
        attempt = attempt.saturating_add(1);
        match api(instance_id) {
            Ok(()) => {
                log(
                    TerminationLogKind::Success,
                    &format!(
                        "termination succeeded instance_id={} attempts={}",
                        instance_id, attempt
                    ),
                );
                return RetryLoopOutcome::Success;
            }
            Err(failure) => {
                // An individual call is committed; once it returns an error,
                // stop retrying immediately if egress restarted or we stopped.
                if !gate() {
                    return RetryLoopOutcome::Aborted;
                }
                let delay = next_backoff(policy, attempt - 1, jitter);
                let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
                let due_for_log = match last_log_ms {
                    None => true,
                    Some(last) => elapsed_ms.saturating_sub(last)
                        >= u64::try_from(policy.log_interval.as_millis()).unwrap_or(u64::MAX),
                };
                if due_for_log {
                    last_log_ms = Some(elapsed_ms);
                    let redacted = logging::redact_error(&failure.message());
                    log(
                        TerminationLogKind::Failure,
                        &format!(
                            "termination attempt={} failed rc={} code={} message={} next_retry_in_ms={}",
                            attempt,
                            failure.rc,
                            if failure.code.is_empty() { "-" } else { &failure.code },
                            redacted,
                            delay_ms
                        ),
                    );
                }
                if !sleep(delay) {
                    return RetryLoopOutcome::Stopped;
                }
                elapsed_ms = elapsed_ms.saturating_add(delay_ms);
            }
        }
    }
}

fn next_backoff<J>(policy: &RetryPolicy, attempt: u32, jitter: &mut J) -> Duration
where
    J: FnMut(u64) -> u64,
{
    let shift = attempt.min(32);
    let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
    let base_ms = u64::try_from(policy.base_delay.as_millis())
        .unwrap_or(u64::MAX)
        .saturating_mul(factor);
    let capped = base_ms.min(u64::try_from(policy.max_delay.as_millis()).unwrap_or(u64::MAX));
    let jitter_max = u64::try_from(policy.jitter_max.as_millis()).unwrap_or(0);
    let jitter_ms = if jitter_max == 0 {
        0
    } else {
        jitter(jitter_max).min(jitter_max)
    };
    Duration::from_millis(capped.saturating_add(jitter_ms))
}

enum WorkerCommand {
    Attempt,
    Shutdown,
}

pub struct TerminationWorker {
    commands: Sender<WorkerCommand>,
    stop: Arc<AtomicBool>,
    egress_active: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TerminationWorker {
    /// Spawn the dedicated termination thread. It creates and drops a fresh
    /// libaws context+client inside the thread for each attempt, so no libaws
    /// context is shared between the preflight and worker threads.
    pub fn spawn(
        instance_id: String,
        region: String,
        settings: TerminationSettings,
    ) -> Result<Self, String> {
        let (commands, command_rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let egress_active = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_egress = egress_active.clone();
        let handle = thread::Builder::new()
            .name("termination".to_owned())
            .spawn(move || {
                run_worker(
                    instance_id,
                    region,
                    settings,
                    command_rx,
                    worker_stop,
                    worker_egress,
                )
            })
            .map_err(|error| format!("spawn termination worker: {error}"))?;
        Ok(Self {
            commands,
            stop,
            egress_active,
            handle: Some(handle),
        })
    }

    pub fn request_attempt(&self) {
        let _ = self.commands.send(WorkerCommand::Attempt);
    }

    pub fn set_egress_active(&self, active: bool) {
        self.egress_active.store(active, Ordering::SeqCst);
    }

    pub fn shutdown(&mut self, bound: Duration) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.commands.send(WorkerCommand::Shutdown);
        if let Some(handle) = self.handle.take() {
            let outcome = BoundedJoin::with_budget(bound).join_thread(handle);
            if outcome != DrainOutcome::Joined {
                log::warn!(
                    target: "instance_idle",
                    "termination worker stop ended with {outcome:?}; detached at the {}ms bound",
                    bound.as_millis()
                );
            }
        }
    }
}

impl Drop for TerminationWorker {
    fn drop(&mut self) {
        if self.handle.is_some() {
            self.shutdown(Duration::from_secs(1));
        }
    }
}

fn run_worker(
    instance_id: String,
    region: String,
    settings: TerminationSettings,
    commands: Receiver<WorkerCommand>,
    stop: Arc<AtomicBool>,
    egress_active: Arc<AtomicBool>,
) {
    let policy = settings.retry_policy.clone().unwrap_or_default();
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x2545_f491_4f6c_dd1d);

    loop {
        match commands.recv() {
            Ok(WorkerCommand::Attempt) => {
                if stop.load(Ordering::SeqCst) || egress_active.load(Ordering::SeqCst) {
                    continue;
                }
                let gate = || {
                    !stop.load(Ordering::SeqCst) && !egress_active.load(Ordering::SeqCst)
                };
                let mut api = |id: &str| -> Result<(), TerminationFailure> {
                    terminate_once(id, &region, &settings)
                };
                let mut sleep = |duration: Duration| -> bool {
                    let deadline = Instant::now() + duration;
                    loop {
                        if stop.load(Ordering::SeqCst) || egress_active.load(Ordering::SeqCst) {
                            return false;
                        }
                        let now = Instant::now();
                        if now >= deadline {
                            return true;
                        }
                        let remaining = deadline.saturating_duration_since(now);
                        thread::sleep(remaining.min(Duration::from_millis(100)));
                    }
                };
                let mut jitter = |max_ms: u64| -> u64 {
                    if max_ms == 0 {
                        return 0;
                    }
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    ((seed >> 33) % (max_ms + 1)) as u64
                };
                let mut log = |kind: TerminationLogKind, message: &str| match kind {
                    TerminationLogKind::Success => {
                        log::info!(target: "instance_idle", "{message}");
                    }
                    TerminationLogKind::Failure => {
                        log::warn!(target: "instance_idle", "{message}");
                    }
                };
                let _ = terminate_with_retry(
                    &mut api,
                    &gate,
                    &instance_id,
                    &policy,
                    &mut sleep,
                    &mut jitter,
                    &mut log,
                );
            }
            Ok(WorkerCommand::Shutdown) | Err(_) => break,
        }
    }
}

fn terminate_once(
    instance_id: &str,
    region: &str,
    settings: &TerminationSettings,
) -> Result<(), TerminationFailure> {
    let provider = Provider::imdsv2(settings.imds_endpoint.as_deref()).map_err(|rc| {
        TerminationFailure {
            rc,
            code: String::new(),
            message: "IMDSv2 provider setup failed".to_owned(),
        }
    })?;
    let mut config = ContextConfig::new().provider(provider).retry(1, 0, 5, 30);
    if let Some(endpoint) = &settings.imds_endpoint {
        config = config.imds_endpoint(endpoint).map_err(|rc| TerminationFailure {
            rc,
            code: String::new(),
            message: "invalid IMDS endpoint override".to_owned(),
        })?;
    }
    if let Some(endpoint) = &settings.ec2_endpoint {
        config = config
            .endpoint_override(endpoint)
            .map_err(|rc| TerminationFailure {
                rc,
                code: String::new(),
                message: "invalid EC2 endpoint override".to_owned(),
            })?;
    }
    let context = Context::new(config).map_err(|rc| TerminationFailure {
        rc,
        code: String::new(),
        message: "libaws context creation failed".to_owned(),
    })?;
    let client = Ec2Client::new(&context, region).map_err(|rc| TerminationFailure {
        rc,
        code: String::new(),
        message: "EC2 client creation failed".to_owned(),
    })?;
    client
        .terminate_instances(&[instance_id], false)
        .map(|_| ())
        .map_err(|rc| TerminationFailure {
            rc,
            code: String::new(),
            message: "TerminateInstances failed".to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> RetryPolicy {
        RetryPolicy {
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(8),
            jitter_max: Duration::from_secs(0),
            log_interval: Duration::from_secs(10),
        }
    }

    #[test]
    fn success_calls_own_instance_id_and_logs_once() {
        let mut ids = Vec::new();
        let mut api = |id: &str| {
            ids.push(id.to_owned());
            Ok(())
        };
        let gate = || true;
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            true
        };
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-own123",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Success);
        assert_eq!(ids, vec!["i-own123".to_owned()]);
        assert!(sleeps.is_empty());
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].0, TerminationLogKind::Success);
        assert!(logs[0].1.contains("i-own123"));
    }

    #[test]
    fn failure_then_success_retries_once() {
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            if calls == 1 {
                Err(TerminationFailure {
                    rc: 121,
                    code: "ServiceUnavailable".to_owned(),
                    message: "try again".to_owned(),
                })
            } else {
                Ok(())
            }
        };
        let gate = || true;
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            true
        };
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-1",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Success);
        assert_eq!(calls, 2);
        assert_eq!(sleeps, vec![Duration::from_secs(1)]);
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].0, TerminationLogKind::Failure);
        assert_eq!(logs[1].0, TerminationLogKind::Success);
    }

    #[test]
    fn backoff_is_bounded_exponential_and_rate_limits_logs() {
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            Err(TerminationFailure {
                rc: 121,
                code: "X".to_owned(),
                message: "boom".to_owned(),
            })
        };
        let gate = || true;
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            sleeps.len() < 8
        };
        let mut jitter = |max: u64| max; // always max jitter
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let mut p = policy();
        p.jitter_max = Duration::from_millis(250);
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-2",
            &p,
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Stopped);
        let expected = vec![
            Duration::from_millis(1_250),
            Duration::from_millis(2_250),
            Duration::from_millis(4_250),
            Duration::from_millis(8_250),
            Duration::from_millis(8_250),
            Duration::from_millis(8_250),
            Duration::from_millis(8_250),
            Duration::from_millis(8_250),
        ];
        assert_eq!(sleeps, expected);
        assert_eq!(calls, 8);
        // Rate-limited: first failure logs at elapsed 0, next only at >=10s.
        assert!(logs.len() < calls, "logs={} calls={}", logs.len(), calls);
        assert_eq!(logs[0].0, TerminationLogKind::Failure);
        assert!(logs[0].1.contains("next_retry_in_ms=1250"));
    }

    #[test]
    fn egress_restart_before_retry_aborts_without_sleeping() {
        use std::cell::Cell;
        let armed = Cell::new(true);
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            armed.set(false); // egress restarts while the in-flight call runs
            Err(TerminationFailure {
                rc: 121,
                code: String::new(),
                message: "failed".to_owned(),
            })
        };
        let gate = || armed.get();
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            true
        };
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-3",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Aborted);
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn gate_false_before_attempt_makes_no_call() {
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            Ok(())
        };
        let gate = || false;
        let mut sleeps = Vec::new();
        let mut sleep = |d: Duration| {
            sleeps.push(d);
            true
        };
        let mut jitter = |_| 0;
        let mut log = |_k, _m: &str| {};
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-4",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Aborted);
        assert_eq!(calls, 0);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn in_flight_success_is_committed_even_if_gate_closes() {
        use std::cell::Cell;
        let gate_open = Cell::new(true);
        let mut calls = 0;
        let mut api = |_id: &str| {
            calls += 1;
            gate_open.set(false);
            Ok(())
        };
        let gate = || gate_open.get();
        let mut sleep = |_d: Duration| true;
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-5",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Success);
        assert_eq!(calls, 1);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].0, TerminationLogKind::Success);
    }

    #[test]
    fn failure_logs_are_redacted() {
        logging::add_secret("super-secret-token-value");
        let mut api = |_id: &str| {
            Err(TerminationFailure {
                rc: 121,
                code: "Err".to_owned(),
                message: "secret=super-secret-token-value".to_owned(),
            })
        };
        let gate = || true;
        let mut sleep = |_d: Duration| false;
        let mut jitter = |_| 0;
        let mut logs = Vec::new();
        let mut log = |kind, message: &str| logs.push((kind, message.to_owned()));
        let outcome = terminate_with_retry(
            &mut api,
            &gate,
            "i-6",
            &policy(),
            &mut sleep,
            &mut jitter,
            &mut log,
        );
        assert_eq!(outcome, RetryLoopOutcome::Stopped);
        let joined = logs
            .iter()
            .map(|(_, m)| m.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!joined.contains("super-secret-token-value"), "{joined}");
        assert!(joined.contains("REDACTED"), "{joined}");
    }
}
