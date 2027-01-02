use std::fs;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;

use strimserver_openssl::{
    Certificate, Key, TlsServerContext, TlsSession, TlsStatus,
};
use zeroize::Zeroize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TlsWants {
    pub read: bool,
    pub write: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub common_name: String,
}

pub fn load_server_context(
    cert_file: &Path,
    key_file: &Path,
    ca_file: &Path,
) -> Result<TlsServerContext, String> {
    let cert_pem = fs::read(cert_file)
        .map_err(|error| format!("read TLS certificate {}: {error}", cert_file.display()))?;
    let cert = Certificate::from_pem(&cert_pem)
        .map_err(|error| format!("parse TLS certificate {}: {error}", cert_file.display()))?;

    let mut key_pem = fs::read(key_file)
        .map_err(|error| format!("read TLS key {}: {error}", key_file.display()))?;
    let key_result = Key::from_pem(&key_pem);
    key_pem.zeroize();
    let key = key_result
        .map_err(|error| format!("parse TLS key {}: {error}", key_file.display()))?;

    let ca_pem = fs::read(ca_file)
        .map_err(|error| format!("read TLS CA {}: {error}", ca_file.display()))?;
    let ca = Certificate::from_pem(&ca_pem)
        .map_err(|error| format!("parse TLS CA {}: {error}", ca_file.display()))?;

    TlsServerContext::new(&cert, &key, &ca).map_err(|error| format!("build TLS context: {error}"))
}

pub(crate) struct TlsStream {
    session: TlsSession,
    socket: TcpStream,
    wants: TlsWants,
}

impl TlsStream {
    pub(crate) fn new(context: &TlsServerContext, socket: TcpStream) -> Result<Self, String> {
        let session = context
            .session(socket.as_raw_fd(), 0)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            session,
            socket,
            wants: TlsWants::default(),
        })
    }

    pub(crate) fn raw_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }

    pub(crate) fn wants(&self) -> TlsWants {
        self.wants
    }

    pub(crate) fn handshake(&mut self) -> Result<TlsStatus, String> {
        let status = self.session.handshake().map_err(|error| error.to_string())?;
        self.update_wants(status);
        Ok(status)
    }

    pub(crate) fn peer_verified(&self) -> Result<bool, String> {
        self.session
            .peer_verified()
            .map_err(|error| error.to_string())
    }

    pub(crate) fn peer_common_name(&self) -> Result<String, String> {
        self.session
            .peer_common_name()
            .map_err(|error| error.to_string())
    }

    pub(crate) fn shutdown(&mut self) {
        let _ = self.session.shutdown();
        self.wants = TlsWants::default();
    }

    fn update_wants(&mut self, status: TlsStatus) {
        self.wants = match status {
            TlsStatus::WantRead => TlsWants {
                read: true,
                write: false,
            },
            TlsStatus::WantWrite => TlsWants {
                read: false,
                write: true,
            },
            TlsStatus::Complete | TlsStatus::Closed => TlsWants::default(),
        };
    }
}

impl Read for TlsStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        match self.session.read(buffer) {
            Ok(io) => {
                self.update_wants(io.status);
                match io.status {
                    TlsStatus::Complete => Ok(io.bytes),
                    TlsStatus::Closed => Ok(0),
                    TlsStatus::WantRead | TlsStatus::WantWrite => {
                        Err(io::Error::from(io::ErrorKind::WouldBlock))
                    }
                }
            }
            Err(error) => {
                self.wants = TlsWants::default();
                Err(io::Error::new(io::ErrorKind::Other, error))
            }
        }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        match self.session.write(buffer) {
            Ok(io) => {
                self.update_wants(io.status);
                match io.status {
                    TlsStatus::Complete => Ok(io.bytes),
                    TlsStatus::WantRead | TlsStatus::WantWrite if io.bytes > 0 => Ok(io.bytes),
                    TlsStatus::WantRead | TlsStatus::WantWrite => {
                        Err(io::Error::from(io::ErrorKind::WouldBlock))
                    }
                    TlsStatus::Closed => Ok(0),
                }
            }
            Err(error) => {
                self.wants = TlsWants::default();
                Err(io::Error::new(io::ErrorKind::Other, error))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
