//! Fail-closed boot-time AWS preflight for idle self-termination.
//!
//! When `INSTANCE_IDLE_TERMINATE_DURATION` is non-zero the daemon must prove
//! (before any media/control side effect) that it can read its own IMDSv2
//! instance-id/region and that `ec2:TerminateInstances` is authorized for that
//! instance via a DryRun request. Authorization errors fail fast; only bounded
//! transient failures are retried (5 attempts over roughly 60 seconds).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use libaws::{Context, ContextConfig, Ec2Client, Provider};

use crate::config::Config;
use crate::logging;

/// Upper bound on preflight attempts (initial try + 4 retries).
pub const PREFLIGHT_MAX_ATTEMPTS: u32 = 5;
/// Backoff between preflight attempts (4 delays total ~52s + jitter <= 8s).
pub const PREFLIGHT_BACKOFF_MS: [u64; 4] = [4_000, 8_000, 16_000, 24_000];
pub const PREFLIGHT_JITTER_MAX_MS: u64 = 2_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightResult {
    pub instance_id: String,
    pub region: String,
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightError {
    pub attempts: u32,
    pub rc: i32,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for PreflightError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.code.is_empty() {
            write!(
                f,
                "instance idle preflight failed after {} attempt(s): {} (rc {})",
                self.attempts, self.message, self.rc
            )
        } else {
            write!(
                f,
                "instance idle preflight failed after {} attempt(s): {}: {} (rc {})",
                self.attempts, self.code, self.message, self.rc
            )
        }
    }
}

impl std::error::Error for PreflightError {}

/// Injectable endpoint seam. Production uses `None` for both; tests point
/// these at in-process fake IMDS/EC2 servers. There are deliberately no
/// environment variables that expose these overrides.
#[derive(Debug, Clone, Default)]
pub struct PreflightSettings {
    pub imds_endpoint: Option<String>,
    pub ec2_endpoint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PreflightRetryPolicy {
    pub max_attempts: u32,
    pub backoff_ms: Vec<u64>,
    pub jitter_max_ms: u64,
}

impl Default for PreflightRetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: PREFLIGHT_MAX_ATTEMPTS,
            backoff_ms: PREFLIGHT_BACKOFF_MS.to_vec(),
            jitter_max_ms: PREFLIGHT_JITTER_MAX_MS,
        }
    }
}

struct AttemptError {
    rc: i32,
    code: String,
    message: String,
    fail_fast: bool,
}

impl AttemptError {
    fn transient(rc: i32, message: impl Into<String>) -> Self {
        Self {
            rc,
            code: String::new(),
            message: message.into(),
            fail_fast: false,
        }
    }

    fn fatal(rc: i32, message: impl Into<String>) -> Self {
        Self {
            rc,
            code: String::new(),
            message: message.into(),
            fail_fast: true,
        }
    }

    fn from_aws(rc: i32, error: libaws::AwsError) -> Self {
        let code = error.code();
        let message = error.message();
        let code_ref = code.as_str();
        let status = error.http_status;
        let permanent_status =
            status >= 400 && status < 500 && status != 408 && status != 429;
        let fail_fast = rc == 13 /* EACCES */ || is_auth_code(code_ref) || permanent_status;
        Self {
            rc,
            code,
            message,
            fail_fast,
        }
    }
}

fn is_auth_code(code: &str) -> bool {
    matches!(
        code,
        "UnauthorizedOperation"
            | "AccessDenied"
            | "AuthFailure"
            | "InvalidClientTokenId"
            | "SignatureDoesNotMatch"
            | "ExpiredToken"
            | "UnrecognizedClientException"
            | "AuthorizationError"
    )
}

fn attempt(settings: &PreflightSettings) -> Result<(String, String), AttemptError> {
    let provider = Provider::imdsv2(settings.imds_endpoint.as_deref())
        .map_err(|rc| AttemptError::transient(rc, "IMDSv2 provider setup failed"))?;
    let mut config = ContextConfig::new().provider(provider).retry(1, 0, 5, 30);
    if let Some(endpoint) = &settings.imds_endpoint {
        config = config
            .imds_endpoint(endpoint)
            .map_err(|rc| AttemptError::fatal(rc, "invalid IMDS endpoint override"))?;
    }
    if let Some(endpoint) = &settings.ec2_endpoint {
        config = config
            .endpoint_override(endpoint)
            .map_err(|rc| AttemptError::fatal(rc, "invalid EC2 endpoint override"))?;
    }
    let ctx = Context::new(config)
        .map_err(|rc| AttemptError::transient(rc, "libaws context creation failed"))?;

    let instance_id = ctx
        .imdsv2_instance_id()
        .map_err(|rc| AttemptError::transient(rc, "IMDSv2 instance-id read failed"))?;
    let instance_id = instance_id.trim().to_owned();
    if instance_id.is_empty() {
        return Err(AttemptError::transient(5, "IMDSv2 returned an empty instance-id"));
    }
    let region = ctx
        .imdsv2_region()
        .map_err(|rc| AttemptError::transient(rc, "IMDSv2 region read failed"))?;
    let region = region.trim().to_owned();
    if region.is_empty() {
        return Err(AttemptError::transient(5, "IMDSv2 returned an empty region"));
    }

    let client = Ec2Client::new(&ctx, &region)
        .map_err(|rc| AttemptError::transient(rc, "EC2 client creation failed"))?;
    client
        .terminate_instances_dry_run(&[instance_id.as_str()])
        .map_err(|(rc, error)| AttemptError::from_aws(rc, error))?;
    Ok((instance_id, region))
}

/// Run the bounded preflight with injected sleep/jitter hooks (tests pass
/// no-op sleeps and deterministic jitter). Logs only under target `preflight`.
pub fn run_preflight_with_hooks<S, J>(
    settings: &PreflightSettings,
    policy: &PreflightRetryPolicy,
    sleep: &mut S,
    jitter: &mut J,
) -> Result<PreflightResult, PreflightError>
where
    S: FnMut(Duration),
    J: FnMut(u64) -> u64,
{
    let max_attempts = policy.max_attempts.max(1);
    let mut attempt_number = 0u32;
    loop {
        attempt_number += 1;
        match attempt(settings) {
            Ok((instance_id, region)) => {
                log::info!(
                    target: "preflight",
                    "preflight succeeded instance_id={} region={} attempts={}",
                    instance_id,
                    region,
                    attempt_number
                );
                return Ok(PreflightResult {
                    instance_id,
                    region,
                    attempts: attempt_number,
                });
            }
            Err(error) => {
                let redacted = logging::redact_error(&error.message);
                let retryable = !error.fail_fast && attempt_number < max_attempts;
                if retryable {
                    let index = (attempt_number - 1) as usize;
                    let base = policy
                        .backoff_ms
                        .get(index)
                        .or_else(|| policy.backoff_ms.last())
                        .copied()
                        .unwrap_or(4_000);
                    let jitter_ms = if policy.jitter_max_ms == 0 {
                        0
                    } else {
                        jitter(policy.jitter_max_ms).min(policy.jitter_max_ms)
                    };
                    let delay = Duration::from_millis(base.saturating_add(jitter_ms));
                    log::warn!(
                        target: "preflight",
                        "preflight attempt {}/{} failed retryable rc={} code={} message={} retry_in_ms={}",
                        attempt_number,
                        max_attempts,
                        error.rc,
                        if error.code.is_empty() { "-" } else { &error.code },
                        redacted,
                        delay.as_millis()
                    );
                    sleep(delay);
                } else {
                    log::error!(
                        target: "preflight",
                        "preflight failed attempt {}/{} rc={} code={} message={} fail_fast={}",
                        attempt_number,
                        max_attempts,
                        error.rc,
                        if error.code.is_empty() { "-" } else { &error.code },
                        redacted,
                        error.fail_fast
                    );
                    return Err(PreflightError {
                        attempts: attempt_number,
                        rc: error.rc,
                        code: error.code,
                        message: redacted,
                    });
                }
            }
        }
    }
}

/// Production entry point used by `run_daemon`: disabled terminate duration
/// skips preflight entirely (Ok(None)); enabled runs the bounded fail-closed
/// check with real sleeps and jitter.
pub fn run_startup_preflight(
    config: &Config,
    settings: &PreflightSettings,
) -> Result<Option<PreflightResult>, PreflightError> {
    if config.instance_idle_terminate.is_zero() {
        log::info!(
            target: "preflight",
            "preflight skipped: INSTANCE_IDLE_TERMINATE_DURATION=0s (auto-termination disabled)"
        );
        return Ok(None);
    }
    let policy = PreflightRetryPolicy::default();
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let mut sleep = |duration: Duration| std::thread::sleep(duration);
    let mut jitter = move |max_ms: u64| -> u64 {
        if max_ms == 0 {
            return 0;
        }
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 33) % (max_ms + 1)) as u64
    };
    run_preflight_with_hooks(settings, &policy, &mut sleep, &mut jitter).map(Some)
}

/// Testable variant of `run_startup_preflight` with injected hooks.
pub fn run_startup_preflight_with_hooks<S, J>(
    config: &Config,
    settings: &PreflightSettings,
    policy: &PreflightRetryPolicy,
    sleep: &mut S,
    jitter: &mut J,
) -> Result<Option<PreflightResult>, PreflightError>
where
    S: FnMut(Duration),
    J: FnMut(u64) -> u64,
{
    if config.instance_idle_terminate.is_zero() {
        log::info!(
            target: "preflight",
            "preflight skipped: INSTANCE_IDLE_TERMINATE_DURATION=0s (auto-termination disabled)"
        );
        return Ok(None);
    }
    run_preflight_with_hooks(settings, policy, sleep, jitter).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_codes_are_recognized() {
        for code in [
            "UnauthorizedOperation",
            "AccessDenied",
            "AuthFailure",
            "InvalidClientTokenId",
            "SignatureDoesNotMatch",
            "ExpiredToken",
            "UnrecognizedClientException",
            "AuthorizationError",
        ] {
            assert!(is_auth_code(code), "{code}");
        }
        assert!(!is_auth_code("ServiceUnavailable"));
        assert!(!is_auth_code("DryRunOperation"));
    }
}
