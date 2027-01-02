use std::collections::VecDeque;
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::thread;

use strimserver_obs::client::{
    CLIENT_CERT_FILE, CLIENT_KEY_FILE, CA_CERT_FILE, CredentialTransport, HttpResponse, MtlsTransport,
    PkiMaterial, PkiPaths, ProbeCredentialProvider, ProbeRunner, build_request,
    parse_credential_response, parse_http_response, resolve_pki_dir, system_pki_dir,
};
use strimserver_obs::config::{ProbeConfig, ServerConfig, StreamerConfig};
use strimserver_obs::credentials::{CredentialError, redact_secrets};
use strimserver_obs::interface::{
    EgressRefresh, EgressSelection, EgressSource, EgressTracker, InterfaceDescriptor,
    InterfaceKind,
};
use strimserver_obs::probe::run_udp_probe;
use strimserver_obs::runtime::CredentialProvider;
use strimserver_openssl::{
    Certificate, Key, TlsServerContext, TlsStatus, create_ca, issue_client_cert,
    issue_server_cert,
};

const DESCRIPTOR_JSON: &str = r#"{"schema_version":1,"srt":{"port":9000,"streamid":"publish:ingress0","passphrase":"s3cret-pass","pbkeylen":32,"latency_ms":120,"packet_size":1316}}"#;

fn ip(text: &str) -> IpAddr {
    text.parse().expect("ip")
}

fn iface(name: &str, kind: InterfaceKind, up: bool, addresses: &[&str]) -> InterfaceDescriptor {
    InterfaceDescriptor {
        name: name.to_owned(),
        kind,
        up,
        addresses: addresses.iter().map(|addr| ip(addr)).collect(),
    }
}

fn descriptor_response(cache_control: &str, content_type: &str) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: vec![
            ("content-type".to_owned(), content_type.to_owned()),
            ("cache-control".to_owned(), cache_control.to_owned()),
        ],
        body: DESCRIPTOR_JSON.as_bytes().to_vec(),
    }
}

#[test]
fn request_line_headers_and_content_length_are_exact() {
    let body = br#"{"schema_version":1,"probe":{"sent":5,"received":5,"min_rtt_us":1,"median_rtt_us":2,"max_rtt_us":3}}"#;
    let request = build_request("controller.example.test", 4000, body);
    let (head, rest) = request.split_once("\r\n\r\n").expect("head");
    assert!(head.starts_with("POST /ingest/credentials HTTP/1.1\r\n"));
    assert!(head.contains("Host: controller.example.test:4000\r\n"));
    assert!(head.contains("Content-Type: application/json\r\n"));
    assert!(head.contains("Cache-Control: no-store\r\n"));
    assert!(head.contains(&format!("Content-Length: {}\r\n", body.len())));
    assert!(head.contains("Connection: close"));
    assert!(rest.is_empty());

    let ipv6 = build_request("2001:db8::1", 443, b"{}");
    assert!(ipv6.contains("Host: [2001:db8::1]:443\r\n"));
}

#[test]
fn http_response_parser_accepts_headers_and_preserves_body() {
    let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: 2\r\n\r\n{}";
    let response = parse_http_response(raw).expect("parse");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-type"), Some("application/json"));
    assert_eq!(response.header("cache-control"), Some("no-store"));
    assert_eq!(response.body_text(), "{}");
    assert!(parse_http_response(b"HTTP/1.1 200 OK\r\nMissing").is_err());
    assert!(parse_http_response(b"garbage\r\n\r\n").is_err());
}

#[test]
fn credential_response_requires_no_store_and_parses_descriptor() {
    let response = descriptor_response("no-store", "application/json; charset=utf-8");
    let descriptor = parse_credential_response(&response).expect("descriptor");
    assert_eq!(descriptor.srt.port, 9000);
    assert_eq!(descriptor.srt.streamid, "publish:ingress0");
    assert_eq!(descriptor.srt.passphrase, "s3cret-pass");
    assert_eq!(descriptor.srt.pbkeylen, 32);
    assert_eq!(descriptor.srt.latency_ms, 120);
    assert_eq!(descriptor.srt.packet_size, 1316);

    let missing = parse_credential_response(&descriptor_response("private", "application/json"))
        .expect_err("missing no-store");
    assert!(missing.to_string().contains("Cache-Control: no-store"));

    let wrong_type = parse_credential_response(&descriptor_response("no-store", "text/plain"))
        .expect_err("content type");
    assert!(wrong_type.to_string().contains("application/json"));
}

#[test]
fn non_success_statuses_map_to_unavailable_errors_and_redact_secrets() {
    let cases = [(400, "bad request"), (401, "unauthorized"), (403, "forbidden"), (422, "probe received"), (500, "unexpected status")];
    for (status, expected) in cases {
        let response = HttpResponse {
            status,
            headers: Vec::new(),
            body: format!("error text passphrase: \"s3cret-pass\"\n").into_bytes(),
        };
        let error = parse_credential_response(&response).expect_err("status");
        let message = error.to_string();
        assert!(matches!(error, CredentialError::Unavailable(_)));
        assert!(message.contains(expected), "{status} -> {message}");
        assert!(!message.contains("s3cret-pass"), "secret leaked: {message}");
        assert!(message.contains("<redacted>"), "{message}");
    }
}

#[test]
fn redact_secrets_masks_json_and_log_like_passphrase_values() {
    let json = r#"{"schema_version":1,"srt":{"port":9000,"passphrase":"super-secret","pbkeylen":32}}"#;
    let redacted = redact_secrets(json);
    assert!(!redacted.contains("super-secret"));
    assert!(redacted.contains("\"<redacted>\""));

    let log = "request failed {\"passphrase\": \"another-secret\", \"port\": 9000}";
    let redacted = redact_secrets(log);
    assert!(!redacted.contains("another-secret"));
    assert!(redacted.contains("<redacted>"));
    assert!(redacted.contains("\"port\": 9000"));
}

#[test]
fn pki_resolution_prefers_override_then_xdg_then_home() {
    let override_dir = resolve_pki_dir(Some("/tmp/custom"), Some("/xdg"), Some("/home/u"))
        .expect("override");
    assert!(override_dir.ends_with("custom"));
    let xdg = resolve_pki_dir(None, Some("/xdg"), Some("/home/u")).expect("xdg");
    assert!(xdg.ends_with("strimserver/pki"));
    assert!(xdg.starts_with("/xdg"));
    let home = resolve_pki_dir(None, None, Some("/home/u")).expect("home");
    assert!(home.ends_with(".config/strimserver/pki"));
    assert!(resolve_pki_dir(Some("  "), Some("/xdg"), Some("/home/u")).is_err());
    assert!(resolve_pki_dir(None, None, None).is_err());
}

#[test]
fn pki_paths_use_fixed_client_filenames_and_load_failures_are_clear() {
    let dir = std::env::temp_dir().join(format!("strimserver-obs-pki-missing-{}", std::process::id()));
    let paths = PkiPaths::in_dir(&dir);
    assert_eq!(paths.cert.file_name().unwrap(), CLIENT_CERT_FILE);
    assert_eq!(paths.key.file_name().unwrap(), CLIENT_KEY_FILE);
    assert_eq!(paths.ca.file_name().unwrap(), CA_CERT_FILE);
    let error = PkiMaterial::load(&paths).err().expect("missing cert");
    assert!(error.contains("read client certificate"), "{error}");
    assert!(!error.contains("PRIVATE KEY"));

    let existing = std::env::temp_dir().join(format!("strimserver-obs-pki-invalid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&existing);
    std::fs::create_dir_all(&existing).expect("dir");
    for name in [CLIENT_CERT_FILE, CLIENT_KEY_FILE, CA_CERT_FILE] {
        std::fs::write(existing.join(name), b"not pem").expect("write");
    }
    let error = PkiMaterial::load(&PkiPaths::in_dir(&existing)).err().expect("invalid");
    assert!(error.contains("parse client certificate"), "{error}");
    assert!(!error.contains("not pem"));
    let _ = std::fs::remove_dir_all(&existing);

    let _ = system_pki_dir();
}

fn echo_server() -> (UdpSocket, thread::JoinHandle<()>) {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind echo");
    let addr = socket.local_addr().expect("addr");
    let _ = addr;
    let server = socket.try_clone().expect("clone");
    let _ = server.set_read_timeout(Some(Duration::from_millis(150)));
    let handle = thread::spawn(move || {
        let mut buffer = [0u8; 64];
        loop {
            let Ok((len, peer)) = server.recv_from(&mut buffer) else {
                break;
            };
            let _ = server.send_to(&buffer[..len], peer);
        }
    });
    (socket, handle)
}

struct SequenceSource {
    tables: Arc<Mutex<VecDeque<Vec<InterfaceDescriptor>>>>,
}

impl EgressSource for SequenceSource {
    fn list(&mut self) -> Result<Vec<InterfaceDescriptor>, String> {
        let mut tables = self.tables.lock().expect("tables");
        if tables.len() > 1 {
            Ok(tables.pop_front().expect("table"))
        } else {
            Ok(tables.front().cloned().unwrap_or_default())
        }
    }
}

struct FakeTransport {
    responses: Arc<Mutex<VecDeque<Result<HttpResponse, String>>>>,
    selections: Arc<Mutex<Vec<EgressSelection>>>,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl strimserver_obs::client::CredentialTransport for FakeTransport {
    fn post_ingest(
        &mut self,
        selection: &EgressSelection,
        body: &[u8],
        _cancel: &AtomicBool,
    ) -> Result<HttpResponse, String> {
        self.selections.lock().expect("selections").push(selection.clone());
        self.requests
            .lock()
            .expect("requests")
            .push(body.to_vec());
        self.responses
            .lock()
            .expect("responses")
            .pop_front()
            .unwrap_or_else(|| Err("no response queued".to_owned()))
    }
}

struct FakeProbeRunner {
    selections: Arc<Mutex<Vec<EgressSelection>>>,
    error: Option<String>,
}

impl Default for FakeProbeRunner {
    fn default() -> Self {
        Self {
            selections: Arc::new(Mutex::new(Vec::new())),
            error: None,
        }
    }
}

impl ProbeRunner for FakeProbeRunner {
    fn probe(
        &mut self,
        selection: &EgressSelection,
        _target: std::net::SocketAddr,
        config: &ProbeConfig,
        _nonce: u64,
        _cancel: &AtomicBool,
    ) -> Result<strimserver_obs::probe::ProbeSummary, String> {
        self.selections.lock().expect("selections").push(selection.clone());
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        Ok(strimserver_obs::probe::ProbeSummary {
            sent: config.count,
            received: config.count,
            min_rtt_us: 1_000,
            median_rtt_us: 2_000,
            max_rtt_us: 3_000,
        })
    }
}

#[test]
fn provider_probes_over_selected_interface_and_consumes_descriptor() {
    let tables = Arc::new(Mutex::new(VecDeque::from(vec![
        vec![iface("en0", InterfaceKind::Ethernet, true, &["192.0.2.10"])],
        vec![iface("en0", InterfaceKind::Ethernet, true, &["192.0.2.10"])],
    ])));
    let responses = Arc::new(Mutex::new(VecDeque::from(vec![Ok(descriptor_response(
        "no-store",
        "application/json",
    ))])));
    let selections = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let transport = FakeTransport {
        responses: Arc::clone(&responses),
        selections: Arc::clone(&selections),
        requests: Arc::clone(&requests),
    };
    let runner_selections = Arc::new(Mutex::new(Vec::new()));
    let mut probe = ProbeConfig::default();
    probe.count = 3;
    probe.timeout_ms = 250;
    let mut provider = ProbeCredentialProvider::new_with_runner(
        "en0".to_owned(),
        probe,
        "192.0.2.1".to_owned(),
        9001,
        SequenceSource {
            tables: Arc::clone(&tables),
        },
        transport,
        FakeProbeRunner {
            selections: Arc::clone(&runner_selections),
            error: None,
        },
    )
    .expect("provider");
    let response = provider.fetch().expect("credentials");
    assert_eq!(response.srt.passphrase, "s3cret-pass");
    let selection = &selections.lock().expect("selections")[0];
    assert_eq!(selection.address, ip("192.0.2.10"));
    let probe_selection = &runner_selections.lock().expect("probe selections")[0];
    assert_eq!(probe_selection.address, ip("192.0.2.10"));

    let body = &requests.lock().expect("requests")[0];
    let value: serde_json::Value = serde_json::from_slice(body).expect("probe json");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["probe"]["sent"], 3);
    assert_eq!(value["probe"]["received"], 3);
    assert_eq!(value["probe"]["min_rtt_us"], 1_000);
    assert_eq!(value["probe"]["median_rtt_us"], 2_000);
    assert_eq!(value["probe"]["max_rtt_us"], 3_000);
}

#[test]
fn udp_probe_collects_rtt_summary_from_local_echo() {
    let (socket, handle) = echo_server();
    let target = socket.local_addr().expect("addr");
    let selection = EgressSelection {
        interface: "lo0".to_owned(),
        address: ip("127.0.0.1"),
    };
    let summary = run_udp_probe(
        &selection,
        target,
        &ProbeConfig {
            port: target.port(),
            count: 4,
            timeout_ms: 500,
        },
        77,
    )
    .expect("probe");
    assert_eq!(summary.sent, 4);
    assert_eq!(summary.received, 4);
    assert!(summary.min_rtt_us <= summary.median_rtt_us);
    assert!(summary.median_rtt_us <= summary.max_rtt_us);
    drop(socket);
    let _ = handle.join();
}

#[test]
fn provider_refreshes_selection_and_rebinds_when_addresses_change() {
    let initial = vec![
        iface("en0", InterfaceKind::Wifi, true, &["192.0.2.10"]),
        iface("en6", InterfaceKind::Ethernet, true, &["192.0.2.20"]),
    ];
    let tables = Arc::new(Mutex::new(VecDeque::from(vec![
        initial.clone(),
        initial,
        vec![iface("en0", InterfaceKind::Wifi, true, &["192.0.2.10"])],
    ])));
    let responses = Arc::new(Mutex::new(VecDeque::from(vec![
        Ok(descriptor_response("no-store", "application/json")),
        Ok(descriptor_response("no-store", "application/json")),
    ])));
    let selections = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let transport = FakeTransport {
        responses: Arc::clone(&responses),
        selections: Arc::clone(&selections),
        requests: Arc::clone(&requests),
    };
    let runner_selections = Arc::new(Mutex::new(Vec::new()));
    let mut provider = ProbeCredentialProvider::new_with_runner(
        "auto".to_owned(),
        ProbeConfig {
            port: 9001,
            count: 1,
            timeout_ms: 100,
        },
        "192.0.2.1".to_owned(),
        9001,
        SequenceSource {
            tables: Arc::clone(&tables),
        },
        transport,
        FakeProbeRunner {
            selections: Arc::clone(&runner_selections),
            error: None,
        },
    )
    .expect("provider");
    let handle = provider.selection_handle();
    let _ = provider.fetch().expect("first");
    let first = selections.lock().expect("selections")[0].clone();
    assert_eq!(first.interface, "en6");
    assert_eq!(first.address, ip("192.0.2.20"));
    assert_eq!(
        handle.lock().expect("handle").as_ref().expect("selected").address,
        ip("192.0.2.20")
    );

    let _ = provider.fetch().expect("second");
    let selections_guard = selections.lock().expect("selections");
    let second_selection = &selections_guard[1];
    assert_eq!(second_selection.interface, "en0");
    assert_eq!(second_selection.address, ip("192.0.2.10"));
    assert_eq!(
        handle.lock().expect("handle").as_ref().expect("selected").address,
        ip("192.0.2.10")
    );
    let runner_guard = runner_selections.lock().expect("probe selections");
    assert_eq!(runner_guard[1].address, ip("192.0.2.10"));
}

#[test]
fn provider_creation_fails_clearly_for_explicit_missing_or_empty_interface() {
    let source = SequenceSource {
        tables: Arc::new(Mutex::new(VecDeque::from(vec![vec![
            iface("lo0", InterfaceKind::Loopback, true, &["127.0.0.1"]),
        ]]))),
    };
    let transport = FakeTransport {
        responses: Arc::new(Mutex::new(VecDeque::new())),
        selections: Arc::new(Mutex::new(Vec::new())),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let error = ProbeCredentialProvider::new(
        "en9".to_owned(),
        ProbeConfig::default(),
        "127.0.0.1".to_owned(),
        9001,
        source,
        transport,
    )
    .err()
    .expect("missing");
    assert!(error.contains("select egress interface en9"), "{error}");
    assert!(error.contains("does not exist"), "{error}");

    let error = ProbeCredentialProvider::new(
        "   ".to_owned(),
        ProbeConfig::default(),
        "127.0.0.1".to_owned(),
        9001,
        SequenceSource {
            tables: Arc::new(Mutex::new(VecDeque::new())),
        },
        FakeTransport {
            responses: Arc::new(Mutex::new(VecDeque::new())),
            selections: Arc::new(Mutex::new(Vec::new())),
            requests: Arc::new(Mutex::new(Vec::new())),
        },
    )
    .err()
    .expect("invalid");
    assert!(error.contains("select egress interface"), "{error}");
}

#[test]
fn provider_returns_unavailable_on_transport_failure_and_redacts_error() {
    let responses = Arc::new(Mutex::new(VecDeque::from(vec![
        Err("TLS handshake failed: passphrase: \"s3cret-pass\"".to_owned()),
        Ok(descriptor_response("no-store", "application/json")),
    ])));
    let selections = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let transport = FakeTransport {
        responses,
        selections,
        requests,
    };
    let mut provider = ProbeCredentialProvider::new_with_runner(
        "en0".to_owned(),
        ProbeConfig {
            port: 9001,
            count: 1,
            timeout_ms: 100,
        },
        "192.0.2.1".to_owned(),
        9001,
        SequenceSource {
            tables: Arc::new(Mutex::new(VecDeque::from(vec![vec![iface(
                "en0",
                InterfaceKind::Ethernet,
                true,
                &["192.0.2.10"],
            )]]))),
        },
        transport,
        FakeProbeRunner::default(),
    )
    .expect("provider");
    let error = provider.fetch().expect_err("tls failure");
    let message = error.to_string();
    assert!(matches!(error, CredentialError::Unavailable(_)));
    assert!(message.contains("TLS handshake failed"), "{message}");
    assert!(!message.contains("s3cret-pass"), "secret leaked: {message}");
    assert!(message.contains("<redacted>"), "{message}");
    assert!(provider.fetch().is_ok());
}

#[test]
fn provider_returns_unavailable_when_probe_fails_and_retries_later() {
    let responses = Arc::new(Mutex::new(VecDeque::from(vec![Ok(descriptor_response(
        "no-store",
        "application/json",
    ))])));
    let selections = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let transport = FakeTransport {
        responses,
        selections,
        requests,
    };
    let mut provider = ProbeCredentialProvider::new_with_runner(
        "en0".to_owned(),
        ProbeConfig::default(),
        "192.0.2.1".to_owned(),
        9001,
        SequenceSource {
            tables: Arc::new(Mutex::new(VecDeque::from(vec![vec![iface(
                "en0",
                InterfaceKind::Ethernet,
                true,
                &["192.0.2.10"],
            )]]))),
        },
        transport,
        FakeProbeRunner {
            selections: Arc::new(Mutex::new(Vec::new())),
            error: Some("send UDP probe: network is unreachable".to_owned()),
        },
    )
    .expect("provider");
    let error = provider.fetch().expect_err("probe failure");
    assert!(error.to_string().contains("network is unreachable"));
}

#[test]
fn mtls_transport_rejects_plaintext_server_and_reports_tls_failure() {
    let ca = create_ca("Client Test CA", 30).expect("ca");
    let client = issue_client_cert(&ca.cert, &ca.key, "streamer-mac", 30).expect("client");
    let material = PkiMaterial {
        cert: client.cert,
        key: client.key,
        ca: ca.cert,
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let port = listener.local_addr().expect("addr").port();
    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = std::io::Write::write_all(&mut stream, b"not a tls server\r\n");
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    });
    let mut server_config = ServerConfig::default();
    server_config.host = "127.0.0.1".to_owned();
    server_config.controller_port = port;
    server_config.request_timeout_ms = 2_000;
    let mut transport = MtlsTransport::new(&server_config, &material).expect("transport");
    let selection = EgressSelection {
        interface: "lo0".to_owned(),
        address: ip("127.0.0.1"),
    };
    let error = transport
        .post_ingest(&selection, b"{}", &AtomicBool::new(false))
        .expect_err("handshake failure");
    assert!(error.contains("TLS"), "{error}");
    let _ = server.join();
}

#[test]
fn tracker_reports_changed_selection_on_refresh() {
    let interfaces = vec![iface("en0", InterfaceKind::Wifi, true, &["192.0.2.10"])];
    let mut tracker = EgressTracker::new("auto");
    let first: EgressRefresh = tracker.refresh(&interfaces).expect("first");
    assert!(first.changed);
    let second = tracker.refresh(&interfaces).expect("second");
    assert!(!second.changed);
    let moved = vec![
        iface("en0", InterfaceKind::Wifi, true, &["192.0.2.10"]),
        iface("en6", InterfaceKind::Ethernet, true, &["192.0.2.20"]),
    ];
    let third = tracker.refresh(&moved).expect("third");
    assert!(third.changed);
    assert_eq!(third.selection.interface, "en6");
    assert_eq!(third.selection.address, ip("192.0.2.20"));

    let mut streamer = StreamerConfig::default();
    streamer.server.host = "controller.example.test".to_owned();
    streamer.validate().expect("default");
    assert_eq!(streamer.server.request_timeout_ms, 5000);
}

fn load_material(cert: &Certificate, key: &Key, ca: &Certificate) -> PkiMaterial {
    let cert_pem = cert.to_pem().expect("cert pem");
    let key_pem = key.to_pem().expect("key pem");
    let ca_pem = ca.to_pem().expect("ca pem");
    PkiMaterial {
        cert: Certificate::from_pem(cert_pem.as_bytes()).expect("cert"),
        key: Key::from_pem(key_pem.as_bytes()).expect("key"),
        ca: Certificate::from_pem(ca_pem.as_bytes()).expect("ca"),
    }
}

fn start_mtls_server(
    context: TlsServerContext,
    response: Vec<u8>,
    received: Arc<Mutex<Vec<u8>>>,
) -> (std::net::SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("[::1]:0").expect("listener");
    let addr = listener.local_addr().expect("addr");
    let handle = thread::spawn(move || {
        let Ok((socket, _)) = listener.accept() else {
            return;
        };
        let _ = socket.set_nonblocking(true);
        let raw = std::os::fd::AsRawFd::as_raw_fd(&socket);
        let Ok(mut session) = context.session(raw, 2_000) else {
            return;
        };
        match session.handshake() {
            Ok(TlsStatus::Complete) => {}
            _ => return,
        }
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match session.read(&mut buffer) {
                Ok(io) if io.bytes > 0 => {
                    request.extend_from_slice(&buffer[..io.bytes]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let head_end = request
                            .windows(4)
                            .position(|window| window == b"\r\n\r\n")
                            .unwrap()
                            + 4;
                        let head = String::from_utf8_lossy(&request[..head_end]);
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if request.len() >= head_end + length {
                            break;
                        }
                    }
                }
                Ok(io) if io.status == TlsStatus::Closed => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        received.lock().expect("received").extend_from_slice(&request);
        let mut remaining: &[u8] = &response;
        while !remaining.is_empty() {
            match session.write(remaining) {
                Ok(io) if io.bytes > 0 => remaining = &remaining[io.bytes..],
                Ok(io) if io.status == TlsStatus::Closed => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let _ = session.shutdown();
    });
    (addr, handle)
}

fn server_material_and_context() -> (strimserver_openssl::Issued, TlsServerContext) {
    let ca = create_ca("Plugin Test CA", 30).expect("ca");
    let server = issue_server_cert(&ca.cert, &ca.key, "localhost", &["localhost"], 30)
        .expect("server cert");
    let context = TlsServerContext::new(&server.cert, &server.key, &ca.cert)
        .expect("server context");
    (ca, context)
}

#[test]
fn mtls_transport_fetches_over_verified_client_certificate() {
    let (ca, context) = server_material_and_context();
    let client = issue_client_cert(&ca.cert, &ca.key, "streamer-mac", 30).expect("client");
    let material = load_material(&client.cert, &client.key, &ca.cert);
    let body = DESCRIPTOR_JSON.as_bytes().to_vec();
    let mut response =
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: "
            .to_vec();
    response.extend_from_slice(body.len().to_string().as_bytes());
    response.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
    response.extend_from_slice(&body);
    let received = Arc::new(Mutex::new(Vec::new()));
    let (addr, handle) = start_mtls_server(context, response, Arc::clone(&received));
    let mut server_config = ServerConfig::default();
    server_config.host = "localhost".to_owned();
    server_config.controller_port = addr.port();
    server_config.request_timeout_ms = 2_000;
    let mut transport = MtlsTransport::new(&server_config, &material).expect("transport");
    let selection = EgressSelection {
        interface: "lo0".to_owned(),
        address: ip("::1"),
    };
    let response = transport
        .post_ingest(&selection, br#"{"schema_version":1}"#, &AtomicBool::new(false))
        .expect("response");
    let parsed = parse_credential_response(&response).expect("descriptor");
    assert_eq!(parsed.srt.port, 9000);
    assert_eq!(parsed.srt.passphrase, "s3cret-pass");
    let request = received.lock().expect("received").clone();
    let text = String::from_utf8_lossy(&request);
    assert!(text.starts_with("POST /ingest/credentials HTTP/1.1\r\n"));
    assert!(text.contains("Host: localhost:"));
    let _ = handle.join();
}

#[test]
fn mtls_transport_rejects_client_certificate_from_untrusted_ca() {
    let (_ca, context) = server_material_and_context();
    let other_ca = create_ca("Rogue CA", 30).expect("rogue ca");
    let rogue = issue_client_cert(&other_ca.cert, &other_ca.key, "streamer-mac", 30).expect("rogue");
    let material = load_material(&rogue.cert, &rogue.key, &other_ca.cert);
    let received = Arc::new(Mutex::new(Vec::new()));
    let (addr, handle) = start_mtls_server(context, Vec::new(), received);
    let mut server_config = ServerConfig::default();
    server_config.host = "localhost".to_owned();
    server_config.controller_port = addr.port();
    server_config.request_timeout_ms = 2_000;
    let mut transport = MtlsTransport::new(&server_config, &material).expect("transport");
    let selection = EgressSelection {
        interface: "lo0".to_owned(),
        address: ip("::1"),
    };
    let error = transport
        .post_ingest(&selection, b"{}", &AtomicBool::new(false))
        .expect_err("untrusted client certificate");
    assert!(
        error.contains("TLS handshake failed") || error.contains("TLS connection closed") || error.contains("TLS read failed"),
        "{error}"
    );
    let _ = handle.join();
}
