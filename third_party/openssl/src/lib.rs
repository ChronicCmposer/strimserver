use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::fmt;
use std::os::fd::RawFd;
use std::ptr;
use std::slice;

use zeroize::Zeroize;

const ERROR_SIZE: usize = 512;
const COMMON_NAME_SIZE: usize = 512;

#[repr(C)]
struct StrimPkiKey {
    _private: [u8; 0],
}

#[repr(C)]
struct StrimPkiCert {
    _private: [u8; 0],
}

#[repr(C)]
struct StrimTlsContext {
    _private: [u8; 0],
}

#[repr(C)]
struct StrimTlsSession {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn strim_pki_generate_key(
        out: *mut *mut StrimPkiKey,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_key_free(key: *mut StrimPkiKey);
    fn strim_pki_key_to_pem(
        key: *const StrimPkiKey,
        out_pem: *mut *mut c_char,
        out_len: *mut usize,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_key_from_pem(
        pem: *const c_char,
        pem_len: usize,
        out: *mut *mut StrimPkiKey,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_pem_free(pem: *mut c_char, pem_len: usize);
    fn strim_pki_create_ca(
        common_name: *const c_char,
        validity_days: c_int,
        out_key: *mut *mut StrimPkiKey,
        out_cert: *mut *mut StrimPkiCert,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_issue_server_cert(
        ca_cert: *const StrimPkiCert,
        ca_key: *const StrimPkiKey,
        common_name: *const c_char,
        dns_names: *const *const c_char,
        dns_name_count: usize,
        validity_days: c_int,
        out_key: *mut *mut StrimPkiKey,
        out_cert: *mut *mut StrimPkiCert,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_issue_client_cert(
        ca_cert: *const StrimPkiCert,
        ca_key: *const StrimPkiKey,
        common_name: *const c_char,
        validity_days: c_int,
        out_key: *mut *mut StrimPkiKey,
        out_cert: *mut *mut StrimPkiCert,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_cert_free(cert: *mut StrimPkiCert);
    fn strim_pki_cert_to_pem(
        cert: *const StrimPkiCert,
        out_pem: *mut *mut c_char,
        out_len: *mut usize,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_cert_from_pem(
        pem: *const c_char,
        pem_len: usize,
        out: *mut *mut StrimPkiCert,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_cert_key_match(
        cert: *const StrimPkiCert,
        key: *const StrimPkiKey,
        out_match: *mut c_int,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_verify_chain(
        leaf: *const StrimPkiCert,
        ca: *const StrimPkiCert,
        out_verified: *mut c_int,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_cert_common_name(
        cert: *const StrimPkiCert,
        out: *mut c_char,
        out_size: usize,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_pki_cert_has_eku(
        cert: *const StrimPkiCert,
        eku: c_int,
        out_has: *mut c_int,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_context_new_server(
        cert: *const StrimPkiCert,
        key: *const StrimPkiKey,
        ca_cert: *const StrimPkiCert,
        out: *mut *mut StrimTlsContext,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_context_new_client(
        cert: *const StrimPkiCert,
        key: *const StrimPkiKey,
        ca_cert: *const StrimPkiCert,
        server_name: *const c_char,
        out: *mut *mut StrimTlsContext,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_context_free(context: *mut StrimTlsContext);
    fn strim_tls_session_new(
        context: *const StrimTlsContext,
        fd: c_int,
        timeout_ms: c_uint,
        out: *mut *mut StrimTlsSession,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_session_free(session: *mut StrimTlsSession);
    fn strim_tls_session_handshake(
        session: *mut StrimTlsSession,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_session_read(
        session: *mut StrimTlsSession,
        buf: *mut c_void,
        buf_size: usize,
        out_read: *mut usize,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_session_write(
        session: *mut StrimTlsSession,
        buf: *const c_void,
        buf_size: usize,
        out_written: *mut usize,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_session_shutdown(
        session: *mut StrimTlsSession,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_session_peer_verified(
        session: *const StrimTlsSession,
        out_verified: *mut c_int,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
    fn strim_tls_session_peer_common_name(
        session: *const StrimTlsSession,
        out: *mut c_char,
        out_size: usize,
        error: *mut c_char,
        error_size: usize,
    ) -> c_int;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eku {
    ServerAuth,
    ClientAuth,
}

impl Eku {
    fn raw(self) -> c_int {
        match self {
            Self::ServerAuth => 1,
            Self::ClientAuth => 2,
        }
    }
}

pub struct Pem {
    bytes: Vec<u8>,
}

impl Pem {
    fn from_vec(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes).expect("PEM is valid UTF-8")
    }
}

impl fmt::Debug for Pem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pem(REDACTED)")
    }
}

impl Drop for Pem {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

pub struct Key {
    raw: *mut StrimPkiKey,
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(REDACTED)")
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { strim_pki_key_free(self.raw) };
        }
    }
}

impl Key {
    pub fn generate() -> Result<Self, Error> {
        let mut raw = ptr::null_mut();
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_generate_key(&mut raw, error.as_mut_ptr(), ERROR_SIZE)
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        if raw.is_null() {
            return Err(Error::new("OpenSSL bridge returned an empty key handle"));
        }
        Ok(Self { raw })
    }

    pub fn from_pem(pem: &[u8]) -> Result<Self, Error> {
        if pem.is_empty() {
            return Err(Error::new("PEM data is empty"));
        }
        let mut raw = ptr::null_mut();
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_key_from_pem(
                pem.as_ptr().cast::<c_char>(),
                pem.len(),
                &mut raw,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        if raw.is_null() {
            return Err(Error::new("OpenSSL bridge returned an empty key handle"));
        }
        Ok(Self { raw })
    }

    pub fn to_pem(&self) -> Result<Pem, Error> {
        let mut raw_pem = ptr::null_mut();
        let mut len = 0usize;
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_key_to_pem(
                self.raw,
                &mut raw_pem,
                &mut len,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        take_pem(raw_pem, len)
    }
}

pub struct Certificate {
    raw: *mut StrimPkiCert,
}

impl fmt::Debug for Certificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Certificate")
    }
}

impl Drop for Certificate {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { strim_pki_cert_free(self.raw) };
        }
    }
}

impl Certificate {
    pub fn from_pem(pem: &[u8]) -> Result<Self, Error> {
        if pem.is_empty() {
            return Err(Error::new("PEM data is empty"));
        }
        let mut raw = ptr::null_mut();
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_cert_from_pem(
                pem.as_ptr().cast::<c_char>(),
                pem.len(),
                &mut raw,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        if raw.is_null() {
            return Err(Error::new("OpenSSL bridge returned an empty certificate handle"));
        }
        Ok(Self { raw })
    }

    pub fn to_pem(&self) -> Result<Pem, Error> {
        let mut raw_pem = ptr::null_mut();
        let mut len = 0usize;
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_cert_to_pem(
                self.raw,
                &mut raw_pem,
                &mut len,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        take_pem(raw_pem, len)
    }

    pub fn matches_key(&self, key: &Key) -> Result<bool, Error> {
        let mut matched: c_int = 0;
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_cert_key_match(
                self.raw,
                key.raw,
                &mut matched,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        Ok(matched == 1)
    }

    pub fn verify_chain(&self, ca: &Certificate) -> Result<bool, Error> {
        let mut verified: c_int = 0;
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_verify_chain(
                self.raw,
                ca.raw,
                &mut verified,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        Ok(verified == 1)
    }

    pub fn common_name(&self) -> Result<String, Error> {
        let mut buffer = [0 as c_char; COMMON_NAME_SIZE];
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_cert_common_name(
                self.raw,
                buffer.as_mut_ptr(),
                buffer.len(),
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        let value = unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_str()
            .map_err(|_| Error::new("certificate common name is not valid UTF-8"))?;
        Ok(value.to_owned())
    }

    pub fn has_eku(&self, eku: Eku) -> Result<bool, Error> {
        let mut has: c_int = 0;
        let mut error = error_buffer();
        let rc = unsafe {
            strim_pki_cert_has_eku(
                self.raw,
                eku.raw(),
                &mut has,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        Ok(has == 1)
    }
}

pub struct Issued {
    pub key: Key,
    pub cert: Certificate,
}

impl fmt::Debug for Issued {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Issued")
            .field("key", &"REDACTED")
            .field("cert", &"Certificate")
            .finish()
    }
}

pub fn create_ca(common_name: &str, validity_days: u32) -> Result<Issued, Error> {
    let common_name = c_string(common_name, "common name")?;
    let validity_days = validity_days_arg(validity_days)?;
    let mut key_raw = ptr::null_mut();
    let mut cert_raw = ptr::null_mut();
    let mut error = error_buffer();
    let rc = unsafe {
        strim_pki_create_ca(
            common_name.as_ptr(),
            validity_days,
            &mut key_raw,
            &mut cert_raw,
            error.as_mut_ptr(),
            ERROR_SIZE,
        )
    };
    if rc != 0 {
        return Err(take_error(&error));
    }
    wrap_issued(key_raw, cert_raw)
}

pub fn issue_server_cert(
    ca_cert: &Certificate,
    ca_key: &Key,
    common_name: &str,
    dns_names: &[&str],
    validity_days: u32,
) -> Result<Issued, Error> {
    let common_name = c_string(common_name, "common name")?;
    let validity_days = validity_days_arg(validity_days)?;
    let mut dns_strings = Vec::with_capacity(dns_names.len());
    for name in dns_names {
        dns_strings.push(c_string(name, "DNS name")?);
    }
    let dns_pointers: Vec<*const c_char> =
        dns_strings.iter().map(|name| name.as_ptr()).collect();
    let (dns_pointer, dns_count) = if dns_pointers.is_empty() {
        (ptr::null(), 0)
    } else {
        (dns_pointers.as_ptr(), dns_pointers.len())
    };
    let mut key_raw = ptr::null_mut();
    let mut cert_raw = ptr::null_mut();
    let mut error = error_buffer();
    let rc = unsafe {
        strim_pki_issue_server_cert(
            ca_cert.raw,
            ca_key.raw,
            common_name.as_ptr(),
            dns_pointer,
            dns_count,
            validity_days,
            &mut key_raw,
            &mut cert_raw,
            error.as_mut_ptr(),
            ERROR_SIZE,
        )
    };
    if rc != 0 {
        return Err(take_error(&error));
    }
    wrap_issued(key_raw, cert_raw)
}

pub fn issue_client_cert(
    ca_cert: &Certificate,
    ca_key: &Key,
    common_name: &str,
    validity_days: u32,
) -> Result<Issued, Error> {
    let common_name = c_string(common_name, "common name")?;
    let validity_days = validity_days_arg(validity_days)?;
    let mut key_raw = ptr::null_mut();
    let mut cert_raw = ptr::null_mut();
    let mut error = error_buffer();
    let rc = unsafe {
        strim_pki_issue_client_cert(
            ca_cert.raw,
            ca_key.raw,
            common_name.as_ptr(),
            validity_days,
            &mut key_raw,
            &mut cert_raw,
            error.as_mut_ptr(),
            ERROR_SIZE,
        )
    };
    if rc != 0 {
        return Err(take_error(&error));
    }
    wrap_issued(key_raw, cert_raw)
}

fn error_buffer() -> [c_char; ERROR_SIZE] {
    [0 as c_char; ERROR_SIZE]
}

fn take_error(buffer: &[c_char; ERROR_SIZE]) -> Error {
    let message = unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .trim()
        .to_owned();
    if message.is_empty() {
        Error::new("OpenSSL bridge operation failed")
    } else {
        Error::new(message)
    }
}

fn c_string(value: &str, label: &str) -> Result<CString, Error> {
    CString::new(value).map_err(|_| Error::new(format!("{label} contains a NUL byte")))
}

fn validity_days_arg(value: u32) -> Result<c_int, Error> {
    c_int::try_from(value).map_err(|_| Error::new("validity_days is out of range"))
}

fn take_pem(raw: *mut c_char, len: usize) -> Result<Pem, Error> {
    let result = if raw.is_null() || len == 0 {
        Err(Error::new("OpenSSL bridge returned an empty PEM buffer"))
    } else {
        let bytes = unsafe { slice::from_raw_parts(raw.cast::<u8>(), len) }.to_vec();
        Ok(Pem::from_vec(bytes))
    };
    unsafe { strim_pki_pem_free(raw, len) };
    result
}

fn wrap_issued(
    key_raw: *mut StrimPkiKey,
    cert_raw: *mut StrimPkiCert,
) -> Result<Issued, Error> {
    if key_raw.is_null() || cert_raw.is_null() {
        if !key_raw.is_null() {
            unsafe { strim_pki_key_free(key_raw) };
        }
        if !cert_raw.is_null() {
            unsafe { strim_pki_cert_free(cert_raw) };
        }
        return Err(Error::new("OpenSSL bridge returned an empty handle"));
    }
    Ok(Issued {
        key: Key { raw: key_raw },
        cert: Certificate { raw: cert_raw },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsStatus {
    Complete,
    WantRead,
    WantWrite,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlsIo {
    pub status: TlsStatus,
    pub bytes: usize,
}

pub struct TlsServerContext {
    raw: *mut StrimTlsContext,
}

impl fmt::Debug for TlsServerContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TlsServerContext")
    }
}

unsafe impl Send for TlsServerContext {}
unsafe impl Sync for TlsServerContext {}

impl Drop for TlsServerContext {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { strim_tls_context_free(self.raw) };
        }
    }
}

impl TlsServerContext {
    pub fn new(cert: &Certificate, key: &Key, ca: &Certificate) -> Result<Self, Error> {
        let mut raw = ptr::null_mut();
        let mut error = error_buffer();
        let rc = unsafe {
            strim_tls_context_new_server(
                cert.raw,
                key.raw,
                ca.raw,
                &mut raw,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        if raw.is_null() {
            return Err(Error::new("OpenSSL bridge returned an empty TLS context"));
        }
        Ok(Self { raw })
    }

    pub fn session(&self, fd: RawFd, timeout_ms: u32) -> Result<TlsSession, Error> {
        open_session(self.raw, fd, timeout_ms)
    }
}

pub struct TlsClientContext {
    raw: *mut StrimTlsContext,
}

impl fmt::Debug for TlsClientContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TlsClientContext")
    }
}

unsafe impl Send for TlsClientContext {}
unsafe impl Sync for TlsClientContext {}

impl Drop for TlsClientContext {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { strim_tls_context_free(self.raw) };
        }
    }
}

impl TlsClientContext {
    pub fn new(
        cert: Option<(&Certificate, &Key)>,
        ca: &Certificate,
        server_name: &str,
    ) -> Result<Self, Error> {
        let server_name = c_string(server_name, "server name")?;
        let (cert_raw, key_raw): (*const StrimPkiCert, *const StrimPkiKey) = match cert {
            Some((cert, key)) => (cert.raw, key.raw),
            None => (ptr::null(), ptr::null()),
        };
        let mut raw = ptr::null_mut();
        let mut error = error_buffer();
        let rc = unsafe {
            strim_tls_context_new_client(
                cert_raw,
                key_raw,
                ca.raw,
                server_name.as_ptr(),
                &mut raw,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        if raw.is_null() {
            return Err(Error::new("OpenSSL bridge returned an empty TLS context"));
        }
        Ok(Self { raw })
    }

    pub fn session(&self, fd: RawFd, timeout_ms: u32) -> Result<TlsSession, Error> {
        open_session(self.raw, fd, timeout_ms)
    }
}

pub struct TlsSession {
    raw: *mut StrimTlsSession,
}

impl fmt::Debug for TlsSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TlsSession")
    }
}

unsafe impl Send for TlsSession {}

impl Drop for TlsSession {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { strim_tls_session_free(self.raw) };
        }
    }
}

impl TlsSession {
    pub fn handshake(&mut self) -> Result<TlsStatus, Error> {
        let mut error = error_buffer();
        let rc = unsafe {
            strim_tls_session_handshake(self.raw, error.as_mut_ptr(), ERROR_SIZE)
        };
        tls_status(rc, &error)
    }

    pub fn read(&mut self, buf: &mut [u8]) -> Result<TlsIo, Error> {
        if buf.is_empty() {
            return Err(Error::new("TLS read buffer must not be empty"));
        }
        let mut read = 0usize;
        let mut error = error_buffer();
        let rc = unsafe {
            strim_tls_session_read(
                self.raw,
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len(),
                &mut read,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        let status = tls_status(rc, &error)?;
        Ok(TlsIo {
            status,
            bytes: read,
        })
    }

    pub fn write(&mut self, buf: &[u8]) -> Result<TlsIo, Error> {
        if buf.is_empty() {
            return Ok(TlsIo {
                status: TlsStatus::Complete,
                bytes: 0,
            });
        }
        let mut written = 0usize;
        let mut error = error_buffer();
        let rc = unsafe {
            strim_tls_session_write(
                self.raw,
                buf.as_ptr().cast::<c_void>(),
                buf.len(),
                &mut written,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        let status = tls_status(rc, &error)?;
        Ok(TlsIo {
            status,
            bytes: written,
        })
    }

    pub fn shutdown(&mut self) -> Result<TlsStatus, Error> {
        let mut error = error_buffer();
        let rc = unsafe {
            strim_tls_session_shutdown(self.raw, error.as_mut_ptr(), ERROR_SIZE)
        };
        tls_status(rc, &error)
    }

    pub fn peer_verified(&self) -> Result<bool, Error> {
        let mut verified: c_int = 0;
        let mut error = error_buffer();
        let rc = unsafe {
            strim_tls_session_peer_verified(
                self.raw,
                &mut verified,
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        Ok(verified == 1)
    }

    pub fn peer_common_name(&self) -> Result<String, Error> {
        let mut buffer = [0 as c_char; COMMON_NAME_SIZE];
        let mut error = error_buffer();
        let rc = unsafe {
            strim_tls_session_peer_common_name(
                self.raw,
                buffer.as_mut_ptr(),
                buffer.len(),
                error.as_mut_ptr(),
                ERROR_SIZE,
            )
        };
        if rc != 0 {
            return Err(take_error(&error));
        }
        let value = unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_str()
            .map_err(|_| Error::new("peer common name is not valid UTF-8"))?;
        Ok(value.to_owned())
    }
}

fn tls_status(raw: c_int, error: &[c_char; ERROR_SIZE]) -> Result<TlsStatus, Error> {
    match raw {
        0 => Ok(TlsStatus::Complete),
        1 => Ok(TlsStatus::WantRead),
        2 => Ok(TlsStatus::WantWrite),
        3 => Ok(TlsStatus::Closed),
        _ if raw < 0 => Err(take_error(error)),
        other => Err(Error::new(format!("unexpected TLS status {other}"))),
    }
}

fn open_session(
    context: *const StrimTlsContext,
    fd: RawFd,
    timeout_ms: u32,
) -> Result<TlsSession, Error> {
    let mut raw = ptr::null_mut();
    let mut error = error_buffer();
    let rc = unsafe {
        strim_tls_session_new(
            context,
            fd,
            timeout_ms,
            &mut raw,
            error.as_mut_ptr(),
            ERROR_SIZE,
        )
    };
    if rc != 0 {
        return Err(take_error(&error));
    }
    if raw.is_null() {
        return Err(Error::new("OpenSSL bridge returned an empty TLS session"));
    }
    Ok(TlsSession { raw })
}
