use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use strimserver_v2::config::Config;
use strimserver_v2::preflight::{
    run_startup_preflight_with_hooks, run_preflight_with_hooks, PreflightRetryPolicy,
    PreflightSettings,
};

const INSTANCE_ID: &str = "i-0123456789abcdef0";
const REGION: &str = "us-east-1";

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    body: String,
}

struct FakeServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl FakeServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> (u16, &'static str, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake server");
        let addr = listener.local_addr().expect("fake server addr");
        listener
            .set_nonblocking(true)
            .expect("nonblocking fake listener");
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_stop = stop.clone();
        let server_requests = requests.clone();
        let handler = Arc::new(handler);
        let handle = thread::Builder::new()
            .name("fake-http".to_owned())
            .spawn(move || {
                while !server_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let request = match read_request(&mut stream) {
                                Some(request) => request,
                                None => continue,
                            };
                            server_requests
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .push(request.clone());
                            let (status, content_type, body) = handler(&request);
                            let _ = write_response(&mut stream, status, content_type, &body);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
            .expect("spawn fake http server");
        Self {
            addr,
            stop,
            handle: Some(handle),
            requests,
        }
    }

    fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end;
    loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(index) = find_bytes(&buffer, b"\r\n\r\n") {
            header_end = index + 4;
            break;
        }
        if buffer.len() > 64 * 1024 {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&buffer[..header_end]);
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    Some(RecordedRequest {
        method,
        target,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        412 => "Precondition Failed",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Status",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

fn path_of(target: &str) -> &str {
    target.split('?').next().unwrap_or(target)
}

fn fake_imds() -> FakeServer {
    FakeServer::start(|request| {
        let path = path_of(&request.target);
        match (request.method.as_str(), path) {
            ("PUT", "/latest/api/token") => (200, "text/plain", "test-token".to_owned()),
            ("GET", "/latest/meta-data/instance-id") => {
                (200, "text/plain", INSTANCE_ID.to_owned())
            }
            ("GET", "/latest/meta-data/placement/region") => {
                (200, "text/plain", REGION.to_owned())
            }
            ("GET", "/latest/meta-data/iam/security-credentials/") => {
                (200, "text/plain", "fake-role".to_owned())
            }
            ("GET", "/latest/meta-data/iam/security-credentials/fake-role") => (
                200,
                "application/json",
                r#"{"Code":"Success","AccessKeyId":"AKIAFAKE","SecretAccessKey":"secret-fake","Token":"token-fake","Expiration":"2099-01-01T00:00:00Z"}"#.to_owned(),
            ),
            _ => (404, "text/plain", "not found".to_owned()),
        }
    })
}

const DRY_RUN_OK: &str = "<Response><Errors><Error><Code>DryRunOperation</Code><Message>Request would have succeeded, but DryRun flag is set.</Message></Error></Errors><RequestID>req-ok</RequestID></Response>";
const UNAUTHORIZED: &str = "<Response><Errors><Error><Code>UnauthorizedOperation</Code><Message>You are not authorized to perform this operation.</Message></Error></Errors><RequestID>req-denied</RequestID></Response>";
const SERVICE_UNAVAILABLE: &str = "<Response><Errors><Error><Code>ServiceUnavailable</Code><Message>try again</Message></Error></Errors><RequestID>req-busy</RequestID></Response>";
const INVALID_PARAMETER: &str = "<Response><Errors><Error><Code>InvalidParameterValue</Code><Message>bad request</Message></Error></Errors><RequestID>req-bad</RequestID></Response>";
const THROTTLED: &str = "<Response><Errors><Error><Code>RequestLimitExceeded</Code><Message>slow down</Message></Error></Errors><RequestID>req-slow</RequestID></Response>";

fn settings(imds: &FakeServer, ec2: &FakeServer) -> PreflightSettings {
    PreflightSettings {
        imds_endpoint: Some(imds.endpoint()),
        ec2_endpoint: Some(ec2.endpoint()),
    }
}

fn enabled_config() -> Config {
    let mut env = HashMap::new();
    env.insert(
        "TWITCH_INGEST_SERVER".to_owned(),
        "ingest.global-contribute.live-video.net".to_owned(),
    );
    env.insert("TWITCH_STREAM_KEY".to_owned(), "secret-key".to_owned());
    env.insert("BANDWIDTH_TEST".to_owned(), "false".to_owned());
    env.insert("SRT_PUBLISH_PASSPHRASE".to_owned(), "pass".to_owned());
    Config::from_map(&env).expect("valid config")
}

fn quick_policy() -> PreflightRetryPolicy {
    PreflightRetryPolicy {
        max_attempts: 5,
        backoff_ms: vec![10, 20, 30, 40],
        jitter_max_ms: 0,
    }
}

#[test]
fn preflight_success_dry_run_reads_identity_and_sends_exact_terminate_form() {
    let imds = fake_imds();
    let ec2 = FakeServer::start(|_request| (412, "text/xml", DRY_RUN_OK.to_owned()));
    let settings = settings(&imds, &ec2);
    let config = enabled_config();
    let policy = quick_policy();
    let mut sleeps = Vec::new();
    let mut sleep = |duration: Duration| sleeps.push(duration);
    let mut jitter = |_| 0u64;

    let result = run_startup_preflight_with_hooks(
        &config,
        &settings,
        &policy,
        &mut sleep,
        &mut jitter,
    )
    .expect("preflight succeeds")
    .expect("enabled preflight returns a result");

    assert_eq!(result.instance_id, INSTANCE_ID);
    assert_eq!(result.region, REGION);
    assert_eq!(result.attempts, 1);
    assert!(sleeps.is_empty(), "success must not sleep: {sleeps:?}");

    let ec2_requests = ec2.requests();
    assert_eq!(ec2_requests.len(), 1);
    let request = &ec2_requests[0];
    assert_eq!(request.method, "POST");
    assert!(
        request.body.contains("Action=TerminateInstances"),
        "body: {}",
        request.body
    );
    assert!(
        request.body.contains(&format!("InstanceId.1={INSTANCE_ID}")),
        "body: {}",
        request.body
    );
    assert!(
        request.body.contains("DryRun=true"),
        "dry run flag missing: {}",
        request.body
    );

    let imds_paths: Vec<String> = imds
        .requests()
        .into_iter()
        .map(|request| path_of(&request.target).to_owned())
        .collect();
    assert!(
        imds_paths.contains(&"/latest/meta-data/instance-id".to_owned()),
        "{imds_paths:?}"
    );
    assert!(
        imds_paths.contains(&"/latest/meta-data/placement/region".to_owned()),
        "{imds_paths:?}"
    );
}

#[test]
fn preflight_retries_transient_failures_then_succeeds() {
    let imds = fake_imds();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let ec2 = FakeServer::start(move |_request| {
        let call = server_calls.fetch_add(1, Ordering::SeqCst);
        if call < 2 {
            (503, "text/xml", SERVICE_UNAVAILABLE.to_owned())
        } else {
            (412, "text/xml", DRY_RUN_OK.to_owned())
        }
    });
    let settings = settings(&imds, &ec2);
    let policy = quick_policy();
    let mut sleeps = Vec::new();
    let mut sleep = |duration: Duration| sleeps.push(duration);
    let mut jitter = |_| 0u64;

    let result = run_preflight_with_hooks(&settings, &policy, &mut sleep, &mut jitter)
        .expect("third attempt succeeds");
    assert_eq!(result.attempts, 3);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(sleeps, vec![Duration::from_millis(10), Duration::from_millis(20)]);
}

#[test]
fn preflight_unauthorized_operation_fails_fast_without_retry() {
    let imds = fake_imds();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let ec2 = FakeServer::start(move |_request| {
        server_calls.fetch_add(1, Ordering::SeqCst);
        (403, "text/xml", UNAUTHORIZED.to_owned())
    });
    let settings = settings(&imds, &ec2);
    let policy = quick_policy();
    let mut sleeps = Vec::new();
    let mut sleep = |duration: Duration| sleeps.push(duration);
    let mut jitter = |_| 0u64;

    let error = run_preflight_with_hooks(&settings, &policy, &mut sleep, &mut jitter)
        .expect_err("authorization errors are fatal");
    assert_eq!(error.attempts, 1);
    assert_eq!(error.code, "UnauthorizedOperation");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "fail-fast must not retry");
    assert!(sleeps.is_empty(), "fail-fast must not sleep: {sleeps:?}");
}

#[test]
fn preflight_permanent_4xx_fails_fast_without_retry() {
    let imds = fake_imds();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let ec2 = FakeServer::start(move |_request| {
        server_calls.fetch_add(1, Ordering::SeqCst);
        (400, "text/xml", INVALID_PARAMETER.to_owned())
    });
    let settings = settings(&imds, &ec2);
    let policy = quick_policy();
    let mut sleeps = Vec::new();
    let mut sleep = |duration: Duration| sleeps.push(duration);
    let mut jitter = |_| 0u64;

    let error = run_preflight_with_hooks(&settings, &policy, &mut sleep, &mut jitter)
        .expect_err("validation errors are fatal");
    assert_eq!(error.attempts, 1);
    assert_eq!(error.code, "InvalidParameterValue");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "permanent 4xx must not retry");
    assert!(sleeps.is_empty(), "permanent 4xx must not sleep: {sleeps:?}");
}

#[test]
fn preflight_throttled_429_retries() {
    let imds = fake_imds();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let ec2 = FakeServer::start(move |_request| {
        let call = server_calls.fetch_add(1, Ordering::SeqCst);
        if call < 1 {
            (429, "text/xml", THROTTLED.to_owned())
        } else {
            (412, "text/xml", DRY_RUN_OK.to_owned())
        }
    });
    let settings = settings(&imds, &ec2);
    let policy = quick_policy();
    let mut sleeps = Vec::new();
    let mut sleep = |duration: Duration| sleeps.push(duration);
    let mut jitter = |_| 0u64;

    let result = run_preflight_with_hooks(&settings, &policy, &mut sleep, &mut jitter)
        .expect("429 is transient and retried");
    assert_eq!(result.attempts, 2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn preflight_retry_exhaustion_returns_startup_error() {
    let imds = fake_imds();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let ec2 = FakeServer::start(move |_request| {
        server_calls.fetch_add(1, Ordering::SeqCst);
        (503, "text/xml", SERVICE_UNAVAILABLE.to_owned())
    });
    let settings = settings(&imds, &ec2);
    let config = enabled_config();
    let policy = PreflightRetryPolicy {
        max_attempts: 3,
        backoff_ms: vec![10, 20, 30, 40],
        jitter_max_ms: 0,
    };
    let mut sleeps = Vec::new();
    let mut sleep = |duration: Duration| sleeps.push(duration);
    let mut jitter = |_| 0u64;

    let error = run_startup_preflight_with_hooks(
        &config,
        &settings,
        &policy,
        &mut sleep,
        &mut jitter,
    )
    .expect_err("exhausted retry budget is a startup error");
    assert_eq!(error.attempts, 3);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(sleeps, vec![Duration::from_millis(10), Duration::from_millis(20)]);
    assert!(
        error.to_string().contains("preflight failed"),
        "startup error text: {error}"
    );
}

#[test]
fn preflight_disabled_mode_skips_all_aws_calls() {
    let imds = fake_imds();
    let ec2 = FakeServer::start(|_request| (412, "text/xml", DRY_RUN_OK.to_owned()));
    let settings = settings(&imds, &ec2);
    let mut env = HashMap::new();
    env.insert(
        "TWITCH_INGEST_SERVER".to_owned(),
        "ingest.global-contribute.live-video.net".to_owned(),
    );
    env.insert("TWITCH_STREAM_KEY".to_owned(), "secret-key".to_owned());
    env.insert("BANDWIDTH_TEST".to_owned(), "false".to_owned());
    env.insert("SRT_PUBLISH_PASSPHRASE".to_owned(), "pass".to_owned());
    env.insert("INSTANCE_IDLE_TERMINATE_DURATION".to_owned(), "0s".to_owned());
    let config = Config::from_map(&env).expect("valid disabled config");
    let policy = quick_policy();
    let mut sleeps = Vec::new();
    let mut sleep = |duration: Duration| sleeps.push(duration);
    let mut jitter = |_| 0u64;

    let result = run_startup_preflight_with_hooks(
        &config,
        &settings,
        &policy,
        &mut sleep,
        &mut jitter,
    )
    .expect("disabled preflight is not an error");
    assert!(result.is_none(), "disabled mode must skip preflight");
    assert!(sleeps.is_empty());
    assert!(imds.requests().is_empty(), "disabled mode must not call IMDS");
    assert!(ec2.requests().is_empty(), "disabled mode must not call EC2");
}
