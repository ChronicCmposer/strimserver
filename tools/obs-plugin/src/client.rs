use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use strimserver_openssl::{Certificate, Key, TlsClientContext, TlsSession, TlsStatus};
use zeroize::Zeroize;

use crate::config::{ProbeConfig, ServerConfig};
use crate::credentials::{
    CredentialError, CredentialRequest, CredentialResponse, endpoint_authority, redact_secrets,
};
use crate::interface::{EgressRefresh, EgressSelection, EgressSource, EgressTracker};
use crate::probe::{ProbeSummary, run_udp_probe_cancellable};

pub const PKI_DIR_ENV: &str = "STRIMSERVER_PKI_DIR";
pub const CLIENT_CERT_FILE: &str = "client.crt";
pub const CLIENT_KEY_FILE: &str = "client.key";
pub const CA_CERT_FILE: &str = "ca.crt";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PkiPaths {
    pub cert: PathBuf,
    pub key: PathBuf,
    pub ca: PathBuf,
}

impl PkiPaths {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            cert: dir.join(CLIENT_CERT_FILE),
            key: dir.join(CLIENT_KEY_FILE),
            ca: dir.join(CA_CERT_FILE),
        }
    }
}

pub fn resolve_pki_dir(
    override_dir: Option<&str>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(value) = override_dir {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(format!("{PKI_DIR_ENV} is empty"));
        }
        return Ok(PathBuf::from(trimmed));
    }
    if let Some(xdg) = xdg_config_home {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed).join("strimserver").join("pki"));
        }
    }
    if let Some(home) = home {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed)
                .join(".config")
                .join("strimserver")
                .join("pki"));
        }
    }
    Err("cannot resolve client PKI directory: set XDG_CONFIG_HOME or HOME".to_owned())
}

pub fn system_pki_dir() -> Result<PathBuf, String> {
    let override_dir = std::env::var(PKI_DIR_ENV).ok();
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    resolve_pki_dir(
        override_dir.as_deref(),
        xdg.as_deref(),
        home.as_deref(),
    )
}

pub struct PkiMaterial {
    pub cert: Certificate,
    pub key: Key,
    pub ca: Certificate,
}

impl PkiMaterial {
    pub fn load(paths: &PkiPaths) -> Result<Self, String> {
        let cert_pem = fs::read(&paths.cert)
            .map_err(|error| format!("read client certificate {}: {error}", paths.cert.display()))?;
        let cert = Certificate::from_pem(&cert_pem)
            .map_err(|error| format!("parse client certificate {}: {error}", paths.cert.display()))?;
        let mut key_pem = fs::read(&paths.key)
            .map_err(|error| format!("read client key {}: {error}", paths.key.display()))?;
        let key_result = Key::from_pem(&key_pem);
        key_pem.zeroize();
        let key = key_result
            .map_err(|error| format!("parse client key {}: {error}", paths.key.display()))?;
        let ca_pem = fs::read(&paths.ca).map_err(|error| {
            format!("read client CA {}: {error}", paths.ca.display())
        })?;
        let ca = Certificate::from_pem(&ca_pem)
            .map_err(|error| format!("parse client CA {}: {error}", paths.ca.display()))?;
        Ok(Self { cert, key, ca })
    }

}

impl std::fmt::Debug for PkiMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PkiMaterial")
            .field("cert", &"<redacted>")
            .field("key", &"<redacted>")
            .field("ca", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub trait CredentialTransport {
    fn post_ingest(
        &mut self,
        selection: &EgressSelection,
        body: &[u8],
        cancel: &AtomicBool,
    ) -> Result<HttpResponse, String>;
}

pub struct MtlsTransport {
    host: String,
    port: u16,
    timeout_ms: u64,
    context: TlsClientContext,
}

impl MtlsTransport {
    pub fn new(config: &ServerConfig, material: &PkiMaterial) -> Result<Self, String> {
        let context = TlsClientContext::new(
            Some((&material.cert, &material.key)),
            &material.ca,
            &config.host,
        )
        .map_err(|error| format!("build client TLS context: {error}"))?;
        Ok(Self {
            host: config.host.clone(),
            port: config.controller_port,
            timeout_ms: config.request_timeout_ms,
            context,
        })
    }

    fn exchange(
        &self,
        selection: &EgressSelection,
        body: &[u8],
        cancel: &AtomicBool,
    ) -> Result<HttpResponse, String> {
        if cancel.load(Ordering::Acquire) {
            return Err("credential request cancelled".to_owned());
        }
        let target = crate::interface::resolve_target_address(&self.host, self.port, selection.address)
            .map_err(|error| format!("resolve controller {}: {error}", self.host))?;
        if cancel.load(Ordering::Acquire) {
            return Err("credential request cancelled".to_owned());
        }
        let socket = crate::interface::connect_tcp_socket(
            selection,
            target,
            std::time::Duration::from_millis(self.timeout_ms),
            cancel,
        )
            .map_err(|error| format!("connect controller {}: {error}", target))?;
        let timeout = u32::try_from(self.timeout_ms)
            .map_err(|_| "request timeout exceeds supported range".to_owned())?;
        let mut session = self
            .context
            .session(std::os::fd::AsRawFd::as_raw_fd(&socket), timeout)
            .map_err(|error| format!("create TLS session: {error}"))?;
        if cancel.load(Ordering::Acquire) {
            return Err("credential request cancelled".to_owned());
        }
        handshake(&mut session)?;
        if cancel.load(Ordering::Acquire) {
            return Err("credential request cancelled".to_owned());
        }
        let request = build_request(&self.host, self.port, body);
        write_all(&mut session, request.as_bytes())?;
        write_all(&mut session, body)?;
        let response = read_response(&mut session)?;
        let _ = session.shutdown();
        parse_http_response(&response)
    }
}

impl CredentialTransport for MtlsTransport {
    fn post_ingest(
        &mut self,
        selection: &EgressSelection,
        body: &[u8],
        cancel: &AtomicBool,
    ) -> Result<HttpResponse, String> {
        self.exchange(selection, body, cancel)
    }
}

fn handshake(session: &mut TlsSession) -> Result<(), String> {
    loop {
        match session.handshake() {
            Ok(TlsStatus::Complete) => return Ok(()),
            Ok(TlsStatus::Closed) => return Err("TLS connection closed during handshake".to_owned()),
            Ok(TlsStatus::WantRead | TlsStatus::WantWrite) => continue,
            Err(error) => return Err(format!("TLS handshake failed: {error}")),
        }
    }
}

fn write_all(session: &mut TlsSession, mut bytes: &[u8]) -> Result<(), String> {
    while !bytes.is_empty() {
        match session.write(bytes) {
            Ok(io) => match io.status {
                TlsStatus::Complete => {
                    if io.bytes == 0 {
                        return Err("TLS write made no progress".to_owned());
                    }
                    bytes = &bytes[io.bytes..];
                }
                TlsStatus::WantRead | TlsStatus::WantWrite if io.bytes > 0 => {
                    bytes = &bytes[io.bytes..];
                }
                TlsStatus::WantRead | TlsStatus::WantWrite => continue,
                TlsStatus::Closed => return Err("TLS connection closed during write".to_owned()),
            },
            Err(error) => return Err(format!("TLS write failed: {error}")),
        }
    }
    Ok(())
}

fn read_response(session: &mut TlsSession) -> Result<Vec<u8>, String> {
    let mut response = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match session.read(&mut buffer) {
            Ok(io) => match io.status {
                TlsStatus::Complete => {
                    if io.bytes == 0 {
                        break;
                    }
                    response.extend_from_slice(&buffer[..io.bytes]);
                    if response_complete(&response) {
                        break;
                    }
                }
                TlsStatus::Closed => break,
                TlsStatus::WantRead | TlsStatus::WantWrite => continue,
            },
            Err(error) => {
                if response_complete(&response) {
                    break;
                }
                return Err(format!("TLS read failed: {error}"));
            }
        }
    }
    if response.is_empty() {
        return Err("controller closed before sending a response".to_owned());
    }
    Ok(response)
}

fn response_complete(response: &[u8]) -> bool {
    let Some(head_end) = find_head_end(response) else {
        return false;
    };
    let head = String::from_utf8_lossy(&response[..head_end]);
    let Some(length) = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            value.trim().parse::<usize>().ok()
        } else {
            None
        }
    }) else {
        return false;
    };
    response.len() >= head_end + 4 + length
}

fn find_head_end(response: &[u8]) -> Option<usize> {
    response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
}

pub fn build_request(host: &str, port: u16, body: &[u8]) -> String {
    let authority = endpoint_authority(host, port);
    format!(
        "POST /ingest/credentials HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nAccept: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
}

pub fn parse_http_response(bytes: &[u8]) -> Result<HttpResponse, String> {
    let head_end = find_head_end(bytes)
        .ok_or_else(|| "malformed HTTP response: missing header terminator".to_owned())?;
    let head = String::from_utf8_lossy(&bytes[..head_end]);
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "malformed HTTP response: missing status line".to_owned())?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(format!("malformed HTTP response status line: {status_line}"));
    }
    let status = parts
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status code: {status_line}"))?;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err("malformed HTTP response header".to_owned());
        };
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    Ok(HttpResponse {
        status,
        headers,
        body: bytes[head_end + 4..].to_vec(),
    })
}

pub fn parse_credential_response(response: &HttpResponse) -> Result<CredentialResponse, CredentialError> {
    let status = response.status;
    if status != 200 {
        let detail = redact_secrets(&response.body_text());
        let detail = detail.trim();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        let label = match status {
            400 => "bad request",
            401 => "unauthorized",
            403 => "forbidden (client certificate common name is not allowlisted)",
            422 => "probe received must be nonzero",
            _ => "unexpected status",
        };
        return Err(CredentialError::Unavailable(format!(
            "ingest credentials status {status} ({label}){suffix}"
        )));
    }
    let content_type = response.header("content-type").unwrap_or("");
    if !content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("application/json")
    {
        return Err(CredentialError::Invalid(
            "ingest credentials response is not application/json".to_owned(),
        ));
    }
    let cache_control = response.header("cache-control").unwrap_or("");
    if !cache_control
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case("no-store"))
    {
        return Err(CredentialError::Invalid(
            "ingest credentials response is missing Cache-Control: no-store".to_owned(),
        ));
    }
    CredentialResponse::parse(&response.body_text())
}

pub trait ProbeRunner: Send {
    fn probe(
        &mut self,
        selection: &EgressSelection,
        target: SocketAddr,
        config: &ProbeConfig,
        nonce: u64,
        cancel: &AtomicBool,
    ) -> Result<ProbeSummary, String>;
}

pub struct UdpProbeRunner;

impl Default for UdpProbeRunner {
    fn default() -> Self {
        Self
    }
}

impl ProbeRunner for UdpProbeRunner {
    fn probe(
        &mut self,
        selection: &EgressSelection,
        target: SocketAddr,
        config: &ProbeConfig,
        nonce: u64,
        cancel: &AtomicBool,
    ) -> Result<ProbeSummary, String> {
        run_udp_probe_cancellable(selection, target, config, nonce, cancel)
    }
}

pub struct ProbeCredentialProvider<S: EgressSource, T: CredentialTransport, R: ProbeRunner = UdpProbeRunner> {
    requested_interface: String,
    tracker: EgressTracker,
    selection: Arc<Mutex<Option<EgressSelection>>>,
    source: S,
    transport: T,
    runner: R,
    probe: ProbeConfig,
    host: String,
    probe_port: u16,
    nonce_counter: u64,
    cancel: Arc<AtomicBool>,
}

impl<S: EgressSource, T: CredentialTransport>
    ProbeCredentialProvider<S, T, UdpProbeRunner>
{
    pub fn new(
        requested_interface: String,
        probe: ProbeConfig,
        host: String,
        probe_port: u16,
        source: S,
        transport: T,
    ) -> Result<Self, String> {
        Self::new_with_runner(
            requested_interface,
            probe,
            host,
            probe_port,
            source,
            transport,
            UdpProbeRunner,
        )
    }
}

impl<S: EgressSource, T: CredentialTransport, R: ProbeRunner>
    ProbeCredentialProvider<S, T, R>
{
    pub fn new_with_runner(
        requested_interface: String,
        probe: ProbeConfig,
        host: String,
        probe_port: u16,
        mut source: S,
        transport: T,
        runner: R,
    ) -> Result<Self, String> {
        let mut tracker = EgressTracker::new(requested_interface.clone());
        let interfaces = source
            .list()
            .map_err(|error| format!("list egress interfaces for {requested_interface}: {error}"))?;
        let initial = tracker
            .refresh(&interfaces)
            .map_err(|error| format!("select egress interface {requested_interface}: {error}"))?
            .selection;
        let selection = Arc::new(Mutex::new(Some(initial)));
        Ok(Self {
            requested_interface,
            tracker,
            selection,
            source,
            transport,
            runner,
            probe,
            host,
            probe_port,
            nonce_counter: 0,
            cancel: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn selection_handle(&self) -> Arc<Mutex<Option<EgressSelection>>> {
        Arc::clone(&self.selection)
    }

    fn refresh_selection(&mut self) -> Result<EgressRefresh, CredentialError> {
        let interfaces = self.source.list().map_err(|error| {
            CredentialError::Unavailable(format!(
                "list egress interfaces for {}: {error}",
                self.requested_interface
            ))
        })?;
        let refresh = self.tracker.refresh(&interfaces).map_err(|error| {
            CredentialError::Unavailable(format!(
                "select egress interface {}: {error}",
                self.requested_interface
            ))
        })?;
        if let Ok(mut guard) = self.selection.lock() {
            *guard = Some(refresh.selection.clone());
        }
        Ok(refresh)
    }
}

impl<S: EgressSource, T: CredentialTransport, R: ProbeRunner> crate::runtime::CredentialProvider
    for ProbeCredentialProvider<S, T, R>
{
    fn set_cancel_token(&mut self, cancel: Arc<AtomicBool>) {
        self.cancel = cancel;
    }

    fn fetch(&mut self) -> Result<CredentialResponse, CredentialError> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(CredentialError::Unavailable("credential fetch cancelled".to_owned()));
        }
        let refresh = self.refresh_selection()?;
        let selection = refresh.selection;
        let target = resolve_probe_target(&self.host, self.probe_port, selection.address)?;
        self.nonce_counter = self.nonce_counter.wrapping_add(1);
        let summary = self
            .runner
            .probe(&selection, target, &self.probe, self.nonce_counter, self.cancel.as_ref())
            .map_err(CredentialError::Unavailable)?;
        if self.cancel.load(Ordering::Acquire) {
            return Err(CredentialError::Unavailable("credential fetch cancelled".to_owned()));
        }
        let request = CredentialRequest::new(summary);
        let body = request
            .to_json()
            .map_err(|error| CredentialError::Json(redact_secrets(&error.to_string())))?;
        let response = self.transport.post_ingest(&selection, body.as_bytes(), self.cancel.as_ref()).map_err(|error| {
            CredentialError::Unavailable(redact_secrets(&error))
        })?;
        parse_credential_response(&response)
    }
}

fn resolve_probe_target(
    host: &str,
    port: u16,
    local: std::net::IpAddr,
) -> Result<SocketAddr, CredentialError> {
    crate::interface::resolve_target_address(host, port, local).map_err(|error| {
        CredentialError::Unavailable(format!("resolve probe target {host}:{port}: {error}"))
    })
}


#[cfg(target_os = "macos")]
pub fn create_system_provider(
    config: &crate::config::StreamerConfig,
) -> Result<
    ProbeCredentialProvider<crate::interface::SystemEgressSource, MtlsTransport>,
    String,
> {
    let pki_dir = system_pki_dir()?;
    let paths = PkiPaths::in_dir(&pki_dir);
    let material = PkiMaterial::load(&paths)?;
    let transport = MtlsTransport::new(&config.server, &material)?;
    drop(material);
    ProbeCredentialProvider::new(
        config.egress_interface.clone(),
        config.probe.clone(),
        config.server.host.clone(),
        config.probe.port,
        crate::interface::SystemEgressSource::new(),
        transport,
    )
}
