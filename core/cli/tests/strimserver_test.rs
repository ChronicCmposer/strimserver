use std::net::TcpListener;
use std::path::Path;
use std::thread;

use serde_json::json;
use strimserver_cli::config::Config;
use strimserver_cli::strimserver::{
    ErrorClass, EXCERPT_BYTES, REQUEST_TIMEOUT_MS, StrimserverClient, redact_text, strip_userinfo,
};
use strimserver_cli::curl::TransportKind;
use strimserver_cli_test_mtls::{
    TlsConnection, accept_tls, pki_dir, pki_paths, tls_listener, untrusted_pki_dir,
    write_response as write_tls_response,
};
use strimserver_control_types::ControlRequest;
use strimserver_status_types::TimerState;

struct Captured {
    head: String,
    body: Vec<u8>,
}

fn write_response(
    connection: &mut TlsConnection,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) {
    write_tls_response(connection, status, headers, body);
}

fn serve_once<F>(handler: F) -> (String, thread::JoinHandle<Captured>)
where
    F: FnOnce(&Captured, &mut TlsConnection) + Send + 'static,
{
    let (listener, base) = tls_listener();
    let handle = thread::spawn(move || {
        let Some(mut connection) = accept_tls(&listener).expect("accept") else {
            return Captured {
                head: String::new(),
                body: Vec::new(),
            };
        };
        let (head, body) = connection.read_request();
        let captured = Captured { head, body };
        handler(&captured, &mut connection);
        captured
    });
    (base, handle)
}

fn snapshot_json() -> String {
    json!({
        "paths": {"ingress0": "ready", "normalized": "unknown"},
        "stages": {
            "mediamtx": {"desired": "stopped", "actual": "stopped"},
            "normalize": {"desired": "stopped", "actual": "stopped"},
            "scale_and_egress": {"desired": "stopped", "actual": "stopped"},
            "single_stage_egress": {
                "desired": "stopped",
                "actual": "stopped",
                "restartCount": 0,
                "lastError": null,
                "lastExit": null,
                "droppedFrames": 0,
                "reconnectCount": 0
            }
        },
        "timer": {"state": "running", "targetSec": 60, "remainingSec": 42},
        "health": {
            "status": "ok",
            "supervisor": "healthy",
            "gpu": "ok",
            "srt": "listening",
            "control": "listening",
            "reason": null
        },
        "instanceIdle": {
            "state": "egress_running",
            "remainingSec": 0,
            "idleSec": 0,
            "graceRemainingSec": 0,
            "warnAfterSec": 1200,
            "terminateAfterSec": 1800
        }
    })
    .to_string()
}

#[test]
fn client_defaults_to_ten_second_timeout() {
    let client =
        StrimserverClient::new("https://127.0.0.1:4000/", None, &pki_paths()).expect("client");
    assert_eq!(client.timeout_ms(), REQUEST_TIMEOUT_MS);
    assert_eq!(client.timeout_ms(), 10_000);
    assert_eq!(client.base_url(), "https://127.0.0.1:4000");
}

#[test]
fn client_from_config_normalizes_base_url() {
    let config = Config::with_required(
        "opencode-token".to_owned(),
        "https://127.0.0.1:4000///".to_owned(),
    );
    let client = StrimserverClient::from_config(&config, Some(&pki_dir())).expect("client");
    assert_eq!(client.base_url(), "https://127.0.0.1:4000");
}

#[test]
fn client_rejects_plaintext_base_url() {
    let error = StrimserverClient::new("http://127.0.0.1:4000", None, &pki_paths())
        .expect_err("plaintext rejected");
    assert_eq!(error.class, ErrorClass::InvalidRequest);
    assert!(error.message.contains("https"), "{}", error.message);
}

#[test]
fn status_success_decodes_snapshot_and_sends_bearer() {
    let body = snapshot_json();
    let (base, server) = serve_once(move |_captured, stream| {
        write_response(stream, "200 OK", &[("Content-Type", "application/json")], body.as_bytes());
    });
    let client = StrimserverClient::new(&base, Some("secret-token"), &pki_paths()).expect("client");
    let snapshot = client.status().expect("status");
    assert_eq!(snapshot.timer.state, TimerState::Running);
    assert_eq!(snapshot.timer.target_sec, 60);
    assert_eq!(snapshot.timer.remaining_sec, 42);
    let captured = server.join().expect("server");
    assert!(captured.head.starts_with("GET /status HTTP/1.1"));
    assert!(
        captured
            .head
            .to_ascii_lowercase()
            .contains("authorization: bearer secret-token")
    );
}

#[test]
fn status_without_token_has_no_authorization_header() {
    let body = snapshot_json();
    let (base, server) = serve_once(move |_captured, stream| {
        write_response(stream, "200 OK", &[], body.as_bytes());
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let _ = client.status().expect("status");
    let captured = server.join().expect("server");
    assert!(!captured.head.to_ascii_lowercase().contains("authorization:"));
}

#[test]
fn control_success_posts_control_request_json() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "200 OK", &[], b"ok\n");
    });
    let client = StrimserverClient::new(&base, Some("secret-token"), &pki_paths()).expect("client");
    let request = ControlRequest {
        component: "timer".to_owned(),
        action: "arm".to_owned(),
        duration_secs: Some(60),
    };
    client.control(&request).expect("control");
    let captured = server.join().expect("server");
    assert!(captured.head.starts_with("POST /control HTTP/1.1"));
    let lower = captured.head.to_ascii_lowercase();
    assert!(lower.contains("content-type: application/json"));
    assert!(lower.contains("authorization: bearer secret-token"));
    assert_eq!(
        captured.body,
        br#"{"component":"timer","action":"arm","durationSec":60}"#
    );
}

#[test]
fn healthz_requires_200_and_omits_bearer() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "200 OK", &[], b"ok\n");
    });
    let client = StrimserverClient::new(&base, Some("secret-token"), &pki_paths()).expect("client");
    client.healthz().expect("healthz");
    let captured = server.join().expect("server");
    assert!(captured.head.starts_with("GET /healthz HTTP/1.1"));
    assert!(!captured.head.to_ascii_lowercase().contains("authorization:"));
}

#[test]
fn healthz_non_200_is_classified() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "503 Service Unavailable", &[], b"starting\n");
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.healthz().expect_err("healthz");
    assert!(error.reachable);
    assert_eq!(error.class, ErrorClass::Http5xx);
    assert_eq!(error.http_status, Some(503));
    assert!(error.message.contains("starting"));
    let _ = server.join();
}

#[test]
fn status_redirect_is_refused() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "302 Found", &[("Location", "http://elsewhere/status")], b"");
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.status().expect_err("redirect");
    assert!(error.reachable);
    assert_eq!(error.class, ErrorClass::Redirect);
    assert_eq!(error.http_status, Some(302));
    assert!(error.message.contains("refusing to follow"));
    let _ = server.join();
}

#[test]
fn status_404_and_400_and_500_are_classified() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "404 Not Found", &[], b"missing\n");
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.status().expect_err("404");
    assert_eq!(error.class, ErrorClass::Http404);
    assert_eq!(error.http_status, Some(404));
    assert!(error.message.contains("/status"));
    let _ = server.join();

    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "400 Bad Request", &[], b"bad json\n");
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.status().expect_err("400");
    assert_eq!(error.class, ErrorClass::Http400);
    assert_eq!(error.http_status, Some(400));
    assert!(error.message.contains("bad json"));
    let _ = server.join();

    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "500 Internal Server Error", &[], b"boom\n");
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.status().expect_err("500");
    assert_eq!(error.class, ErrorClass::Http5xx);
    assert_eq!(error.http_status, Some(500));
    assert!(error.message.contains("boom"));
    let _ = server.join();
}

#[test]
fn status_malformed_json_and_shape_are_classified() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "200 OK", &[], b"not json at all");
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.status().expect_err("malformed");
    assert!(error.reachable);
    assert_eq!(error.class, ErrorClass::InvalidStatus);
    assert!(error.message.contains("not JSON"));
    let _ = server.join();

    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "200 OK", &[], br#"{"timer":{"state":"running"}}"#);
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.status().expect_err("shape");
    assert_eq!(error.class, ErrorClass::InvalidStatus);
    assert!(error.message.contains("invalid shape"));
    let _ = server.join();
}

#[test]
fn status_response_over_body_cap_is_rejected() {
    let (base, server) = serve_once(|_captured, stream| {
        let body = vec![b' '; 1_048_577];
        write_response(stream, "200 OK", &[], &body);
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.status().expect_err("oversized");
    assert!(error.reachable);
    assert_eq!(error.class, ErrorClass::InvalidStatus);
    assert!(error.message.contains("exceeded 1 MiB cap"));
    let _ = server.join();
}

#[test]
fn transport_failure_is_classified_and_redacted() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    drop(listener);
    let client =
        StrimserverClient::new(&format!("https://{address}"), Some("secret-token"), &pki_paths())
        .expect("client");
    let error = client.status().expect_err("transport");
    assert!(!error.reachable);
    assert_eq!(error.class, ErrorClass::Transport);
    assert!(error.is_transport());
    assert_eq!(error.transport_kind, Some(TransportKind::Connect));
    assert!(error.message.contains("controller unreachable at"));
    assert!(!error.message.contains("secret-token"));
}

#[test]
fn token_in_error_body_is_redacted() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(
            stream,
            "500 Internal Server Error",
            &[],
            b"failure with secret-token inside",
        );
    });
    let client = StrimserverClient::new(&base, Some("secret-token"), &pki_paths()).expect("client");
    let error = client.status().expect_err("error");
    assert!(error.message.contains("***"));
    assert!(!error.message.contains("secret-token"));
    let _ = server.join();
}

#[test]
fn large_error_body_excerpt_is_truncated() {
    let (base, server) = serve_once(|_captured, stream| {
        let body = vec![b'a'; EXCERPT_BYTES + 100];
        write_response(stream, "502 Bad Gateway", &[], &body);
    });
    let client = StrimserverClient::new(&base, None, &pki_paths()).expect("client");
    let error = client.status().expect_err("error");
    assert_eq!(error.class, ErrorClass::Http5xx);
    assert!(error.message.len() < EXCERPT_BYTES + 100);
    let _ = server.join();
}

#[test]
fn redaction_helpers_remove_tokens_and_userinfo() {
    assert_eq!(
        redact_text("token secret-token and secret-token", Some("secret-token")),
        "token *** and ***"
    );
    assert_eq!(redact_text("unchanged", None), "unchanged");
    assert_eq!(
        strip_userinfo("http://user:pass@host:4000/status"),
        "http://host:4000/status"
    );
    assert_eq!(
        strip_userinfo("failed at https://a:b@h1/x and http://c@h2/y"),
        "failed at https://h1/x and http://h2/y"
    );
}

#[test]
fn client_rejects_userinfo_without_echoing_it() {
    let error = StrimserverClient::new("https://user:secret@127.0.0.1:4000", None, &pki_paths())
        .expect_err("userinfo");
    assert_eq!(error.class, ErrorClass::InvalidRequest);
    assert!(!error.message.contains("secret"));
    assert!(!error.message.contains("user:"));
}

#[test]
fn client_control_connection_refused_is_transport_error() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    drop(listener);
    let client = StrimserverClient::new(&format!("https://{address}"), None, &pki_paths())
        .expect("client");
    let request = ControlRequest {
        component: "egress".to_owned(),
        action: "stop".to_owned(),
        duration_secs: None,
    };
    let error = client.control(&request).expect_err("transport");
    assert_eq!(error.class, ErrorClass::Transport);
    assert!(!error.reachable);
}

#[test]
fn client_from_config_reports_missing_pki() {
    let config = Config::with_required(
        "opencode-token".to_owned(),
        "https://127.0.0.1:4000".to_owned(),
    );
    let missing = Path::new("/nonexistent/strimserver-pki");
    let error = StrimserverClient::from_config(&config, Some(missing)).expect_err("missing pki");
    assert_eq!(error.class, ErrorClass::InvalidRequest);
    assert!(!error.reachable);
    assert!(
        error
            .message
            .contains("client certificate file is missing or unreadable"),
        "{}",
        error.message
    );
}

#[test]
fn client_new_reports_missing_pki() {
    let missing = strimserver_cli::pki::PkiPaths::in_dir(Path::new("/nonexistent/strimserver-pki"));
    let error = StrimserverClient::new("https://127.0.0.1:4000", None, &missing)
        .expect_err("missing pki");
    assert_eq!(error.class, ErrorClass::InvalidRequest);
    assert!(!error.reachable);
    assert!(
        error
            .message
            .contains("client certificate file is missing or unreadable"),
        "{}",
        error.message
    );
}

#[test]
fn client_handshake_with_untrusted_pki_is_tls_transport_error() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "200 OK", &[], b"unexpected");
    });
    let mut config = Config::with_required("opencode-token".to_owned(), base);
    config.strimserver_auth_token = Some("secret-token".to_owned());
    let client =
        StrimserverClient::from_config(&config, Some(&untrusted_pki_dir())).expect("client");
    let error = client.status().expect_err("handshake failure");
    assert!(!error.reachable);
    assert_eq!(error.class, ErrorClass::Transport);
    assert_eq!(error.transport_kind, Some(TransportKind::Tls));
    assert!(error.message.contains("controller TLS handshake failed at"), "{}", error.message);
    assert!(!error.message.contains("secret-token"), "{}", error.message);
    assert!(!error.message.contains("PRIVATE KEY"), "{}", error.message);
    let _ = server.join();
}
