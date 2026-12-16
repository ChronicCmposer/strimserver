#![allow(dead_code)]

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub target: String,
    pub body: String,
}

pub struct FakeServer {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl FakeServer {
    pub fn start<F>(handler: F) -> Self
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

    pub fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn request_count(&self) -> usize {
        self.requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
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
        if let Some(index) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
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

pub fn path_of(target: &str) -> &str {
    target.split('?').next().unwrap_or(target)
}

pub const INSTANCE_ID: &str = "i-0123456789abcdef0";
pub const REGION: &str = "us-east-1";

pub fn fake_imds() -> FakeServer {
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

pub const TERMINATE_OK: &str = "<TerminateInstancesResponse><instancesSet><item><instanceId>i-0123456789abcdef0</instanceId><currentState><name>shutting-down</name></currentState></item></instancesSet></TerminateInstancesResponse>";
pub const SERVICE_UNAVAILABLE: &str = "<Response><Errors><Error><Code>ServiceUnavailable</Code><Message>try again</Message></Error></Errors><RequestID>req-busy</RequestID></Response>";
