#![allow(dead_code)]

use std::fs;
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use strimserver_openssl::{
    Certificate, Issued, Key, TlsClientContext, TlsServerContext, TlsSession, TlsStatus, create_ca,
    issue_client_cert, issue_server_cert,
};
use strimserver_v2::control::tls::load_server_context;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub struct TestPki {
    pub ca: Issued,
    pub server: Issued,
    pub client: Issued,
    pub rogue: Issued,
    dir: PathBuf,
    cert_file: PathBuf,
    key_file: PathBuf,
    ca_file: PathBuf,
}

impl TestPki {
    pub fn new() -> Self {
        let ca = create_ca("Control Test CA", 30).expect("create test CA");
        let server = issue_server_cert(
            &ca.cert,
            &ca.key,
            "localhost",
            &["localhost"],
            30,
        )
        .expect("issue test server certificate");
        let client = issue_client_cert(&ca.cert, &ca.key, "test-controller", 30)
            .expect("issue test client certificate");
        let other_ca = create_ca("Rogue Test CA", 30).expect("create rogue test CA");
        let rogue = issue_client_cert(&other_ca.cert, &other_ca.key, "rogue-client", 30)
            .expect("issue rogue client certificate");

        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "strimserver-control-tls-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create test certificate directory");
        let cert_file = dir.join("server-cert.pem");
        let key_file = dir.join("server-key.pem");
        let ca_file = dir.join("ca-cert.pem");
        fs::write(&cert_file, server.cert.to_pem().expect("server cert pem").as_bytes())
            .expect("write server cert");
        fs::write(&key_file, server.key.to_pem().expect("server key pem").as_bytes())
            .expect("write server key");
        fs::write(&ca_file, ca.cert.to_pem().expect("ca cert pem").as_bytes())
            .expect("write ca cert");
        Self {
            ca,
            server,
            client,
            rogue,
            dir,
            cert_file,
            key_file,
            ca_file,
        }
    }

    pub fn server_context(&self) -> Arc<TlsServerContext> {
        Arc::new(
            load_server_context(&self.cert_file, &self.key_file, &self.ca_file)
                .expect("load test server TLS context"),
        )
    }

    pub fn client_identity(&self) -> (&Certificate, &Key) {
        (&self.client.cert, &self.client.key)
    }

    pub fn client_context(&self) -> TlsClientContext {
        TlsClientContext::new(Some(self.client_identity()), &self.ca.cert, "localhost")
            .expect("build test client TLS context")
    }

    pub fn rogue_client_context(&self) -> TlsClientContext {
        TlsClientContext::new(
            Some((&self.rogue.cert, &self.rogue.key)),
            &self.ca.cert,
            "localhost",
        )
        .expect("build rogue client TLS context")
    }

    pub fn anonymous_client_context(&self) -> TlsClientContext {
        TlsClientContext::new(None, &self.ca.cert, "localhost")
            .expect("build anonymous client TLS context")
    }
}

impl Drop for TestPki {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub struct TestClient {
    session: TlsSession,
    _socket: TcpStream,
    timeout: Duration,
}

impl TestClient {
    pub fn connect(
        addr: SocketAddr,
        context: &TlsClientContext,
        timeout: Duration,
    ) -> io::Result<Self> {
        let socket = TcpStream::connect(addr)?;
        let _ = socket.set_nodelay(true);
        socket.set_nonblocking(true)?;
        let session = context
            .session(socket.as_raw_fd(), 0)
            .map_err(tls_error)?;
        let mut client = Self {
            session,
            _socket: socket,
            timeout,
        };
        client.handshake()?;
        Ok(client)
    }

    fn handshake(&mut self) -> io::Result<()> {
        let deadline = Instant::now() + self.timeout;
        loop {
            match self.session.handshake().map_err(tls_error)? {
                TlsStatus::Complete => return Ok(()),
                TlsStatus::WantRead | TlsStatus::WantWrite => {
                    if Instant::now() >= deadline {
                        return Err(timeout_error());
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                TlsStatus::Closed => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "TLS closed during handshake",
                    ));
                }
            }
        }
    }

    pub fn write_all(&mut self, mut data: &[u8]) -> io::Result<()> {
        let deadline = Instant::now() + self.timeout;
        while !data.is_empty() {
            let io = self.session.write(data).map_err(tls_error)?;
            match io.status {
                TlsStatus::Complete => {
                    if io.bytes == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "TLS write made no progress",
                        ));
                    }
                    data = &data[io.bytes..];
                }
                TlsStatus::WantRead | TlsStatus::WantWrite => {
                    data = &data[io.bytes..];
                    if Instant::now() >= deadline {
                        return Err(timeout_error());
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                TlsStatus::Closed => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "TLS connection closed during write",
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn read_some(&mut self, buffer: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let deadline = Instant::now() + timeout;
        loop {
            let io = self.session.read(buffer).map_err(tls_error)?;
            match io.status {
                TlsStatus::Complete => return Ok(io.bytes),
                TlsStatus::Closed => return Ok(0),
                TlsStatus::WantRead | TlsStatus::WantWrite => {
                    if Instant::now() >= deadline {
                        return Err(timeout_error());
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    pub fn read_to_end(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut output = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timeout_error());
            }
            let read = self.read_some(&mut buffer, remaining)?;
            if read == 0 {
                return Ok(output);
            }
            output.extend_from_slice(&buffer[..read]);
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.session.shutdown();
    }
}

fn tls_error(error: strimserver_openssl::Error) -> io::Error {
    io::Error::new(io::ErrorKind::Other, error.to_string())
}

fn timeout_error() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "TLS client timeout")
}
