#[path = "fake_http.rs"]
mod fake_http;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use fake_http::{fake_imds, FakeServer, INSTANCE_ID, REGION, SERVICE_UNAVAILABLE, TERMINATE_OK};
use strimserver_v2::termination::{RetryPolicy, TerminationSettings, TerminationWorker};

fn fast_retry(base_ms: u64, max_ms: u64) -> RetryPolicy {
    RetryPolicy {
        base_delay: Duration::from_millis(base_ms),
        max_delay: Duration::from_millis(max_ms),
        jitter_max: Duration::ZERO,
        log_interval: Duration::from_millis(10),
    }
}

fn termination_settings(
    imds: &FakeServer,
    ec2: &FakeServer,
    retry: RetryPolicy,
) -> TerminationSettings {
    TerminationSettings {
        imds_endpoint: Some(imds.endpoint()),
        ec2_endpoint: Some(ec2.endpoint()),
        retry_policy: Some(retry),
    }
}

fn wait_until<F>(mut predicate: F, timeout: Duration, what: &str)
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn worker_terminates_only_its_own_instance_id() {
    let imds = fake_imds();
    let ec2 = FakeServer::start(|_request| (200, "text/xml", TERMINATE_OK.to_owned()));
    let settings = termination_settings(&imds, &ec2, fast_retry(20, 80));
    let mut worker = TerminationWorker::spawn(INSTANCE_ID.to_owned(), REGION.to_owned(), settings)
        .expect("spawn termination worker");

    worker.request_attempt();
    wait_until(
        || ec2.request_count() >= 1,
        Duration::from_secs(3),
        "terminate request",
    );
    let requests = ec2.requests();
    assert_eq!(requests.len(), 1, "success must not be retried: {requests:?}");
    let body = &requests[0].body;
    assert!(
        body.contains("Action=TerminateInstances"),
        "body: {body}"
    );
    assert!(
        body.contains(&format!("InstanceId.1={INSTANCE_ID}")),
        "own instance id missing: {body}"
    );
    assert!(
        !body.contains("InstanceId.2"),
        "must not include any other instance id: {body}"
    );
    assert!(
        !body.contains("DryRun=true"),
        "real termination must not be a dry run: {body}"
    );
    worker.shutdown(Duration::from_secs(1));
}

#[test]
fn worker_retries_a_transient_failure_then_succeeds() {
    let imds = fake_imds();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let ec2 = FakeServer::start(move |_request| {
        let call = server_calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            (503, "text/xml", SERVICE_UNAVAILABLE.to_owned())
        } else {
            (200, "text/xml", TERMINATE_OK.to_owned())
        }
    });
    let settings = termination_settings(&imds, &ec2, fast_retry(20, 80));
    let mut worker = TerminationWorker::spawn(INSTANCE_ID.to_owned(), REGION.to_owned(), settings)
        .expect("spawn termination worker");

    worker.request_attempt();
    wait_until(
        || ec2.request_count() >= 2,
        Duration::from_secs(3),
        "retry then success requests",
    );
    let requests = ec2.requests();
    assert_eq!(requests.len(), 2, "retry count: {requests:?}");
    for request in &requests {
        assert!(
            request.body.contains(&format!("InstanceId.1={INSTANCE_ID}")),
            "every retry must use own id: {}",
            request.body
        );
    }
    worker.shutdown(Duration::from_secs(1));
}

#[test]
fn egress_restart_aborts_pending_retry_before_the_next_attempt() {
    let imds = fake_imds();
    let ec2 = FakeServer::start(|_request| (503, "text/xml", SERVICE_UNAVAILABLE.to_owned()));
    let settings = termination_settings(&imds, &ec2, fast_retry(200, 200));
    let mut worker = TerminationWorker::spawn(INSTANCE_ID.to_owned(), REGION.to_owned(), settings)
        .expect("spawn termination worker");

    worker.request_attempt();
    wait_until(
        || ec2.request_count() >= 1,
        Duration::from_secs(3),
        "first failed attempt",
    );
    // While the worker sleeps between retries, egress becomes active.
    worker.set_egress_active(true);
    thread::sleep(Duration::from_millis(350));
    assert_eq!(
        ec2.request_count(),
        1,
        "egress restart must cancel pending retries before the next call"
    );
    worker.shutdown(Duration::from_secs(1));
}

#[test]
fn egress_active_prevents_the_worker_from_attempting_termination() {
    let imds = fake_imds();
    let ec2 = FakeServer::start(|_request| (200, "text/xml", TERMINATE_OK.to_owned()));
    let settings = termination_settings(&imds, &ec2, fast_retry(20, 80));
    let mut worker = TerminationWorker::spawn(INSTANCE_ID.to_owned(), REGION.to_owned(), settings)
        .expect("spawn termination worker");

    worker.set_egress_active(true);
    worker.request_attempt();
    thread::sleep(Duration::from_millis(150));
    assert_eq!(ec2.request_count(), 0, "no attempt while egress is active");

    worker.set_egress_active(false);
    worker.request_attempt();
    wait_until(
        || ec2.request_count() >= 1,
        Duration::from_secs(3),
        "attempt after egress stops",
    );
    worker.shutdown(Duration::from_secs(1));
}
