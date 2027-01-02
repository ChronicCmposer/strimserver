use std::io::{Read, Write};
use std::net::{Shutdown as SocketShutdown, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use strimserver_cli::curl::{
    CURLINFO_RESPONSE_CODE, CURLOPT_ACCEPT_ENCODING, CURLOPT_CAINFO, CURLOPT_CONNECTTIMEOUT_MS,
    CURLOPT_CUSTOMREQUEST, CURLOPT_ERRORBUFFER, CURLOPT_FOLLOWLOCATION, CURLOPT_HEADERDATA,
    CURLOPT_HEADERFUNCTION, CURLOPT_HTTPGET, CURLOPT_HTTPHEADER, CURLOPT_NOPROGRESS,
    CURLOPT_NOSIGNAL, CURLOPT_POSTFIELDS, CURLOPT_POSTFIELDSIZE, CURLOPT_SSLCERT, CURLOPT_SSLKEY,
    CURLOPT_TIMEOUT_MS, CURLOPT_URL, CURLOPT_WRITEDATA, CURLOPT_WRITEFUNCTION,
    CURLOPT_XFERINFODATA, CURLOPT_XFERINFOFUNCTION, ClientCertificate, HttpClient, HttpRequest,
    TransportKind,
};
use strimserver_cli::signal::Shutdown;
use strimserver_cli_test_mtls::{
    accept_tls, pki_paths, tls_listener, untrusted_pki_paths, write_response as write_tls_response,
};

struct Captured {
    head: String,
    body: Vec<u8>,
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(head: &str) -> usize {
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            return value.trim().parse().unwrap_or(0);
        }
    }
    0
}

fn read_request(stream: &mut TcpStream) -> Captured {
    let mut buffer = Vec::new();
    let mut temp = [0u8; 1024];
    loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..position]).to_string();
            let expected = content_length(&head);
            let mut body = buffer[position + 4..].to_vec();
            while body.len() < expected {
                match stream.read(&mut temp) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => body.extend_from_slice(&temp[..read]),
                }
            }
            body.truncate(expected);
            return Captured { head, body };
        }
        match stream.read(&mut temp) {
            Ok(0) | Err(_) => {
                return Captured {
                    head: String::from_utf8_lossy(&buffer).to_string(),
                    body: Vec::new(),
                };
            }
            Ok(read) => buffer.extend_from_slice(&temp[..read]),
        }
    }
}

fn write_response(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
    let mut output = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        output.push_str(&format!("{name}: {value}\r\n"));
    }
    output.push_str("\r\n");
    let _ = stream.write_all(output.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn serve_once<F>(handler: F) -> (String, thread::JoinHandle<Captured>)
where
    F: FnOnce(&Captured, &mut TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let captured = read_request(&mut stream);
        handler(&captured, &mut stream);
        let _ = stream.shutdown(SocketShutdown::Write);
        captured
    });
    (format!("http://{address}"), handle)
}

#[test]
fn option_constants_match_curl_header() {
    assert_eq!(CURLOPT_URL, 10002);
    assert_eq!(CURLOPT_WRITEDATA, 10001);
    assert_eq!(CURLOPT_WRITEFUNCTION, 20011);
    assert_eq!(CURLOPT_ERRORBUFFER, 10010);
    assert_eq!(CURLOPT_POSTFIELDS, 10015);
    assert_eq!(CURLOPT_HTTPHEADER, 10023);
    assert_eq!(CURLOPT_HEADERDATA, 10029);
    assert_eq!(CURLOPT_CUSTOMREQUEST, 10036);
    assert_eq!(CURLOPT_NOPROGRESS, 43);
    assert_eq!(CURLOPT_FOLLOWLOCATION, 52);
    assert_eq!(CURLOPT_XFERINFODATA, 10057);
    assert_eq!(CURLOPT_POSTFIELDSIZE, 60);
    assert_eq!(CURLOPT_HEADERFUNCTION, 20079);
    assert_eq!(CURLOPT_HTTPGET, 80);
    assert_eq!(CURLOPT_NOSIGNAL, 99);
    assert_eq!(CURLOPT_SSLCERT, 10025);
    assert_eq!(CURLOPT_SSLKEY, 10087);
    assert_eq!(CURLOPT_CAINFO, 10065);
    assert_eq!(CURLOPT_ACCEPT_ENCODING, 10102);
    assert_eq!(CURLOPT_TIMEOUT_MS, 155);
    assert_eq!(CURLOPT_CONNECTTIMEOUT_MS, 156);
    assert_eq!(CURLOPT_XFERINFOFUNCTION, 20219);
    assert_eq!(CURLINFO_RESPONSE_CODE, 0x200002);
}

#[test]
fn get_sends_headers_and_captures_response() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "200 OK", &[("X-Test", "yes")], b"hello");
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/status"))
        .header("X-Client", "abc")
        .timeout_ms(2000);
    let response = client.send(&request).expect("response");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("x-test"), Some("yes"));
    assert_eq!(response.body, b"hello");
    assert!(!response.truncated);
    let captured = server.join().expect("server");
    assert!(captured.head.starts_with("GET /status HTTP/1.1"));
    assert!(captured.head.to_ascii_lowercase().contains("x-client: abc"));
}

#[test]
fn post_sends_body_and_content_type() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "204 No Content", &[], b"");
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::post(format!("{base}/control"), b"{\"a\":1}".to_vec())
        .header("Content-Type", "application/json")
        .timeout_ms(2000);
    let response = client.send(&request).expect("response");
    assert_eq!(response.status, 204);
    let captured = server.join().expect("server");
    assert!(captured.head.starts_with("POST /control HTTP/1.1"));
    assert!(
        captured
            .head
            .to_ascii_lowercase()
            .contains("content-type: application/json")
    );
    assert_eq!(captured.body, b"{\"a\":1}");
}

#[test]
fn body_cap_truncates_response() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "200 OK", &[], &vec![b'x'; 256]);
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/big"))
        .timeout_ms(2000)
        .max_body_bytes(Some(10));
    let response = client.send(&request).expect("response");
    assert_eq!(response.status, 200);
    assert_eq!(response.body.len(), 10);
    assert!(response.truncated);
    let _ = server.join();
}

#[test]
fn timeout_is_classified() {
    let (base, server) = serve_once(|_captured, stream| {
        thread::sleep(Duration::from_millis(300));
        write_response(stream, "200 OK", &[], b"late");
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/slow")).timeout_ms(50);
    let error = client.send(&request).expect_err("timeout");
    assert_eq!(error.transport_kind(), Some(TransportKind::Timeout));
    let _ = server.join();
}

#[test]
fn connection_refused_is_transport_error() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    drop(listener);
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("http://{address}/status")).timeout_ms(1000);
    let error = client.send(&request).expect_err("refused");
    assert_eq!(error.transport_kind(), Some(TransportKind::Connect));
}

#[test]
fn shutdown_aborts_before_request() {
    let shutdown = Shutdown::new();
    shutdown.trigger();
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get("http://127.0.0.1:1/status")
        .timeout_ms(1000)
        .abort(shutdown);
    let error = client.send(&request).expect_err("aborted");
    assert_eq!(error.transport_kind(), Some(TransportKind::Aborted));
}

#[test]
fn streaming_receives_chunks() {
    let (base, server) = serve_once(|_captured, stream| {
        write_response(stream, "200 OK", &[("Content-Type", "text/event-stream")], b"data: one\n\n");
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/subscribe"))
        .timeout_ms(2000)
        .max_body_bytes(None);
    let mut received = Vec::new();
    let response = client
        .stream(&request, &mut |chunk| {
            received.extend_from_slice(chunk);
            Ok(())
        })
        .expect("stream");
    assert_eq!(response.status, 200);
    assert_eq!(received, b"data: one\n\n");
    let _ = server.join();
}

#[test]
fn streaming_aborts_when_shutdown_is_triggered() {
    let shutdown = Shutdown::new();
    let trigger = shutdown.clone();
    let (base, server) = serve_once(move |_captured, stream| {
        let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", 5000);
        if stream.write_all(header.as_bytes()).is_err() {
            return;
        }
        for _ in 0..50 {
            if stream.write_all(b"0123456789").is_err() {
                return;
            }
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(10));
        }
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/subscribe"))
        .timeout_ms(3000)
        .max_body_bytes(None)
        .abort(shutdown);
    let mut chunks = 0usize;
    let error = client
        .stream(&request, &mut |_chunk| {
            chunks += 1;
            if chunks == 1 {
                trigger.trigger();
            }
            Ok(())
        })
        .expect_err("aborted");
    assert_eq!(error.transport_kind(), Some(TransportKind::Aborted));
    let _ = server.join();
}

fn client_certificate_from(paths: &strimserver_cli::pki::PkiPaths) -> ClientCertificate {
    ClientCertificate {
        cert_path: paths.cert.to_str().expect("cert path").to_owned(),
        key_path: paths.key.to_str().expect("key path").to_owned(),
        ca_path: paths.ca.to_str().expect("ca path").to_owned(),
    }
}

fn serve_once_tls<F>(handler: F) -> (String, thread::JoinHandle<Option<Captured>>)
where
    F: FnOnce(&Captured, &mut strimserver_cli_test_mtls::TlsConnection) + Send + 'static,
{
    let (listener, base) = tls_listener();
    let handle = thread::spawn(move || {
        let connection = accept_tls(&listener).expect("accept");
        let mut connection = connection?;
        let (head, body) = connection.read_request();
        let captured = Captured { head, body };
        handler(&captured, &mut connection);
        Some(captured)
    });
    (base, handle)
}

#[test]
fn https_request_with_client_certificate_succeeds() {
    let (base, server) = serve_once_tls(|_captured, connection| {
        write_tls_response(connection, "200 OK", &[("X-Test", "yes")], b"secure");
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/status"))
        .timeout_ms(5000)
        .client_certificate(client_certificate_from(&pki_paths()));
    let response = client.send(&request).expect("response");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("x-test"), Some("yes"));
    assert_eq!(response.body, b"secure");
    let captured = server.join().expect("server").expect("captured");
    assert!(captured.head.starts_with("GET /status HTTP/1.1"));
}

#[test]
fn https_request_without_client_certificate_is_tls_error() {
    let (base, server) = serve_once_tls(|_captured, connection| {
        write_tls_response(connection, "200 OK", &[], b"unexpected");
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/status")).timeout_ms(5000);
    let error = client.send(&request).expect_err("client certificate required");
    assert_eq!(error.transport_kind(), Some(TransportKind::Tls));
    let _ = server.join();
}

#[test]
fn https_request_with_untrusted_certificate_is_tls_error() {
    let (base, server) = serve_once_tls(|_captured, connection| {
        write_tls_response(connection, "200 OK", &[], b"unexpected");
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/status"))
        .timeout_ms(5000)
        .client_certificate(client_certificate_from(&untrusted_pki_paths()));
    let error = client.send(&request).expect_err("untrusted certificate");
    assert_eq!(error.transport_kind(), Some(TransportKind::Tls));
    let _ = server.join();
}

#[test]
fn https_request_to_plaintext_listener_is_tls_error() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.write_all(b"not a tls server\r\n");
            let _ = stream.flush();
        }
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("https://{address}/status"))
        .timeout_ms(5000)
        .client_certificate(client_certificate_from(&pki_paths()));
    let error = client.send(&request).expect_err("handshake failure");
    assert_eq!(error.transport_kind(), Some(TransportKind::Tls));
    let _ = server.join();
}

#[test]
fn missing_client_certificate_file_is_tls_error() {
    let (base, server) = serve_once_tls(|_captured, connection| {
        write_tls_response(connection, "200 OK", &[], b"unexpected");
    });
    let client = HttpClient::new().expect("client");
    let request = HttpRequest::get(format!("{base}/status"))
        .timeout_ms(5000)
        .client_certificate(ClientCertificate {
            cert_path: "/nonexistent/strimserver/client.crt".to_owned(),
            key_path: "/nonexistent/strimserver/client.key".to_owned(),
            ca_path: "/nonexistent/strimserver/ca.crt".to_owned(),
        });
    let error = client.send(&request).expect_err("missing certificate");
    assert_eq!(error.transport_kind(), Some(TransportKind::Tls));
    let _ = server.join();
}
