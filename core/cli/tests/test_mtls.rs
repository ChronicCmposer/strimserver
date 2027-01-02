use std::fs;
use std::io;
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use strimserver_cli::pki::PkiPaths;
use strimserver_openssl::{
    Pem, TlsServerContext, TlsSession, TlsStatus, create_ca, issue_client_cert, issue_server_cert,
};

pub const TEST_HOST: &str = "127.0.0.1";
const HANDSHAKE_TIMEOUT_MS: u32 = 5_000;

struct Fixture {
    trusted_dir: PathBuf,
    untrusted_dir: PathBuf,
    context: TlsServerContext,
}

static FIXTURE: OnceLock<Fixture> = OnceLock::new();

fn fixture() -> &'static Fixture {
    FIXTURE.get_or_init(|| {
        let ca = create_ca("strimserver-cli test CA", 30).expect("create test CA");
        let server = issue_server_cert(&ca.cert, &ca.key, TEST_HOST, &[TEST_HOST, "localhost"], 30)
            .expect("issue test server certificate");
        let client = issue_client_cert(&ca.cert, &ca.key, "strimserver-cli", 30)
            .expect("issue test client certificate");
        let context = TlsServerContext::new(&server.cert, &server.key, &ca.cert)
            .expect("build test server TLS context");
        let rogue_ca = create_ca("strimserver-cli rogue CA", 30).expect("create rogue CA");
        let rogue_client = issue_client_cert(&rogue_ca.cert, &rogue_ca.key, "strimserver-cli", 30)
            .expect("issue rogue client certificate");
        let root = std::env::temp_dir().join(format!(
            "strimserver-cli-mtls-{}",
            std::process::id()
        ));
        let trusted_dir = root.join("trusted");
        let untrusted_dir = root.join("untrusted");
        fs::create_dir_all(&trusted_dir).expect("create trusted pki dir");
        fs::create_dir_all(&untrusted_dir).expect("create untrusted pki dir");
        write_cert(&trusted_dir.join("client.crt"), &client.cert);
        write_key(&trusted_dir.join("client.key"), &client.key);
        write_cert(&trusted_dir.join("ca.crt"), &ca.cert);
        write_cert(&untrusted_dir.join("client.crt"), &rogue_client.cert);
        write_key(&untrusted_dir.join("client.key"), &rogue_client.key);
        write_cert(&untrusted_dir.join("ca.crt"), &rogue_ca.cert);
        Fixture {
            trusted_dir,
            untrusted_dir,
            context,
        }
    })
}

fn write_cert(path: &Path, certificate: &strimserver_openssl::Certificate) {
    write_pem(path, &certificate.to_pem().expect("certificate pem"));
}

fn write_key(path: &Path, key: &strimserver_openssl::Key) {
    write_pem(path, &key.to_pem().expect("key pem"));
}

fn write_pem(path: &Path, pem: &Pem) {
    fs::write(path, pem.as_bytes()).expect("write test pem file");
}

pub fn pki_dir() -> PathBuf {
    fixture().trusted_dir.clone()
}

pub fn pki_paths() -> PkiPaths {
    PkiPaths::in_dir(&fixture().trusted_dir)
}

pub fn untrusted_pki_paths() -> PkiPaths {
    PkiPaths::in_dir(&fixture().untrusted_dir)
}

pub fn untrusted_pki_dir() -> PathBuf {
    fixture().untrusted_dir.clone()
}

pub fn tls_listener() -> (TcpListener, String) {
    let listener = TcpListener::bind((TEST_HOST, 0)).expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    (listener, format!("https://{address}"))
}

pub fn accept_tls(listener: &TcpListener) -> io::Result<Option<TlsConnection>> {
    let (stream, _) = listener.accept()?;
    Ok(handshake(stream))
}

fn handshake(stream: TcpStream) -> Option<TlsConnection> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut session = fixture()
        .context
        .session(stream.as_raw_fd(), HANDSHAKE_TIMEOUT_MS)
        .ok()?;
    match session.handshake() {
        Ok(TlsStatus::Complete) => Some(TlsConnection {
            _stream: stream,
            session,
        }),
        _ => None,
    }
}

pub struct TlsConnection {
    _stream: TcpStream,
    session: TlsSession,
}

impl TlsConnection {
    pub fn read_request(&mut self) -> (String, Vec<u8>) {
        let mut buffer = Vec::new();
        let mut temp = [0u8; 1024];
        loop {
            if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..position]).to_string();
                let expected = content_length(&head);
                let mut body = buffer[position + 4..].to_vec();
                while body.len() < expected {
                    match self.session.read(&mut temp) {
                        Ok(io) if io.bytes > 0 => body.extend_from_slice(&temp[..io.bytes]),
                        _ => break,
                    }
                }
                body.truncate(expected);
                return (head, body);
            }
            match self.session.read(&mut temp) {
                Ok(io) if io.bytes > 0 => buffer.extend_from_slice(&temp[..io.bytes]),
                _ => {
                    return (String::from_utf8_lossy(&buffer).to_string(), Vec::new());
                }
            }
        }
    }

    pub fn write_all(&mut self, bytes: &[u8]) {
        let mut remaining = bytes;
        while !remaining.is_empty() {
            match self.session.write(remaining) {
                Ok(io) if io.bytes > 0 => remaining = &remaining[io.bytes..],
                _ => break,
            }
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.session.shutdown();
    }
}

pub fn write_response(
    connection: &mut TlsConnection,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut output = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        output.push_str(&format!("{name}: {value}\r\n"));
    }
    output.push_str("\r\n");
    connection.write_all(output.as_bytes());
    connection.write_all(body);
    connection.shutdown();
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
