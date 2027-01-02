use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::OnceLock;

use crate::signal::Shutdown;

pub const CURLOPT_WRITEDATA: c_int = 10001;
pub const CURLOPT_URL: c_int = 10002;
pub const CURLOPT_ERRORBUFFER: c_int = 10010;
pub const CURLOPT_WRITEFUNCTION: c_int = 20011;
pub const CURLOPT_POSTFIELDS: c_int = 10015;
pub const CURLOPT_USERAGENT: c_int = 10018;
pub const CURLOPT_HTTPHEADER: c_int = 10023;
pub const CURLOPT_HEADERDATA: c_int = 10029;
pub const CURLOPT_CUSTOMREQUEST: c_int = 10036;
pub const CURLOPT_NOPROGRESS: c_int = 43;
pub const CURLOPT_POST: c_int = 47;
pub const CURLOPT_FOLLOWLOCATION: c_int = 52;
pub const CURLOPT_XFERINFODATA: c_int = 10057;
pub const CURLOPT_POSTFIELDSIZE: c_int = 60;
pub const CURLOPT_SSL_VERIFYPEER: c_int = 64;
pub const CURLOPT_SSLCERT: c_int = 10025;
pub const CURLOPT_CAINFO: c_int = 10065;
pub const CURLOPT_HEADERFUNCTION: c_int = 20079;
pub const CURLOPT_HTTPGET: c_int = 80;
pub const CURLOPT_SSL_VERIFYHOST: c_int = 81;
pub const CURLOPT_HTTP_VERSION: c_int = 84;
pub const CURLOPT_SSLKEY: c_int = 10087;
pub const CURLOPT_CAPATH: c_int = 10097;
pub const CURLOPT_NOSIGNAL: c_int = 99;
pub const CURLOPT_ACCEPT_ENCODING: c_int = 10102;
pub const CURLOPT_TIMEOUT_MS: c_int = 155;
pub const CURLOPT_CONNECTTIMEOUT_MS: c_int = 156;
pub const CURLOPT_XFERINFOFUNCTION: c_int = 20219;
pub const CURLOPT_PROTOCOLS_STR: c_int = 10318;
pub const CURLINFO_RESPONSE_CODE: c_int = 0x200002;

pub const CURL_GLOBAL_DEFAULT: c_long = 3;
pub const CURL_ERROR_SIZE: usize = 256;
pub const DEFAULT_MAX_BODY_BYTES: usize = 1_048_576;

const CURLOPT_LONG_MAX: u64 = c_long::MAX as u64;

type Curl = c_void;
type CurlSlist = c_void;
unsafe extern "C" {
    fn curl_global_init(flags: c_long) -> c_int;
    fn curl_easy_init() -> *mut Curl;
    fn curl_easy_cleanup(handle: *mut Curl);
    fn curl_easy_setopt(handle: *mut Curl, option: c_int, ...) -> c_int;
    fn curl_easy_perform(handle: *mut Curl) -> c_int;
    fn curl_easy_getinfo(handle: *mut Curl, info: c_int, ...) -> c_int;
    fn curl_easy_strerror(code: c_int) -> *const c_char;
    fn curl_slist_append(list: *mut CurlSlist, value: *const c_char) -> *mut CurlSlist;
    fn curl_slist_free_all(list: *mut CurlSlist);
}

static CURL_INIT: OnceLock<Result<(), String>> = OnceLock::new();

fn ensure_global_init() -> Result<(), CurlError> {
    let result = CURL_INIT.get_or_init(|| {
        let code = unsafe { curl_global_init(CURL_GLOBAL_DEFAULT) };
        if code == 0 {
            Ok(())
        } else {
            Err(format!(
                "curl_global_init failed ({code}): {}",
                curl_error_text(code)
            ))
        }
    });
    match result {
        Ok(()) => Ok(()),
        Err(message) => Err(CurlError::Setup(message.clone())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Timeout,
    Reset,
    Connect,
    Dns,
    Tls,
    Aborted,
    Other,
}

impl TransportKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Reset => "reset",
            Self::Connect => "connect",
            Self::Dns => "dns",
            Self::Tls => "tls",
            Self::Aborted => "aborted",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurlError {
    Setup(String),
    InvalidRequest(String),
    Transport {
        kind: TransportKind,
        message: String,
    },
    Sink(String),
}

impl fmt::Display for CurlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Setup(message) => f.write_str(message),
            Self::InvalidRequest(message) => f.write_str(message),
            Self::Transport { message, .. } => f.write_str(message),
            Self::Sink(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CurlError {}

impl CurlError {
    pub fn transport_kind(&self) -> Option<TransportKind> {
        match self {
            Self::Transport { kind, .. } => Some(*kind),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientCertificate {
    pub cert_path: String,
    pub key_path: String,
    pub ca_path: String,
}

#[derive(Clone)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub follow_redirects: bool,
    pub max_body_bytes: Option<usize>,
    pub abort: Option<Shutdown>,
    pub client_certificate: Option<ClientCertificate>,
}

impl HttpRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: None,
            connect_timeout_ms: None,
            follow_redirects: false,
            max_body_bytes: Some(DEFAULT_MAX_BODY_BYTES),
            abort: None,
            client_certificate: None,
        }
    }

    pub fn post(url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: Vec::new(),
            body: Some(body.into()),
            timeout_ms: None,
            connect_timeout_ms: None,
            follow_redirects: false,
            max_body_bytes: Some(DEFAULT_MAX_BODY_BYTES),
            abort: None,
            client_certificate: None,
        }
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn connect_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.connect_timeout_ms = Some(timeout_ms);
        self
    }

    pub fn follow_redirects(mut self, follow: bool) -> Self {
        self.follow_redirects = follow;
        self
    }

    pub fn max_body_bytes(mut self, max: Option<usize>) -> Self {
        self.max_body_bytes = max;
        self
    }

    pub fn abort(mut self, shutdown: Shutdown) -> Self {
        self.abort = Some(shutdown);
        self
    }

    pub fn client_certificate(mut self, certificate: ClientCertificate) -> Self {
        self.client_certificate = Some(certificate);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub truncated: bool,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn body_lossy(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HttpClient;

impl HttpClient {
    pub fn new() -> Result<Self, CurlError> {
        ensure_global_init()?;
        Ok(Self)
    }

    pub fn send(&self, request: &HttpRequest) -> Result<HttpResponse, CurlError> {
        self.execute(request, None)
    }

    pub fn stream(
        &self,
        request: &HttpRequest,
        on_chunk: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<HttpResponse, CurlError> {
        self.execute(request, Some(on_chunk))
    }

    fn execute(
        &self,
        request: &HttpRequest,
        on_chunk: Option<&mut dyn FnMut(&[u8]) -> Result<(), String>>,
    ) -> Result<HttpResponse, CurlError> {
        ensure_global_init()?;
        if request.url.is_empty() {
            return Err(CurlError::InvalidRequest(
                "request URL must not be empty".to_owned(),
            ));
        }
        if request
            .abort
            .as_ref()
            .is_some_and(|shutdown| shutdown.is_shutting_down())
        {
            return Err(CurlError::Transport {
                kind: TransportKind::Aborted,
                message: "request aborted by shutdown".to_owned(),
            });
        }

        let url = CString::new(request.url.as_str()).map_err(|_| {
            CurlError::InvalidRequest("request URL contains a NUL byte".to_owned())
        })?;
        let user_agent = CString::new("strimserver-cli")
            .map_err(|_| CurlError::Setup("invalid user agent".to_owned()))?;
        let accept_encoding = CString::new("")
            .map_err(|_| CurlError::Setup("invalid accept encoding".to_owned()))?;
        let protocols = CString::new("http,https")
            .map_err(|_| CurlError::Setup("invalid protocols".to_owned()))?;
        let client_tls = match request.client_certificate.as_ref() {
            Some(certificate) => Some(ClientTlsPaths::new(certificate)?),
            None => None,
        };

        let handle = EasyHandle::new()?;
        let mut error_buffer = [0u8; CURL_ERROR_SIZE];

        let mut header_list = HeaderList::new();
        for (name, value) in &request.headers {
            header_list.append(name, value)?;
        }

        let mut sink_slot = on_chunk;
        let stream = if let Some(callback) = sink_slot.as_mut() {
            Some(StreamSink {
                data: ptr::from_mut(callback).cast(),
                call: call_stream_sink,
            })
        } else {
            None
        };

        let mut context = CallbackContext {
            headers_raw: Vec::new(),
            body: Vec::new(),
            max_body_bytes: request.max_body_bytes,
            truncated: false,
            stream,
            stream_error: None,
            shutdown: request.abort.clone(),
        };
        let context_ptr = ptr::from_mut(&mut context).cast::<c_void>();

        unsafe {
            set_ptr(handle.ptr, CURLOPT_URL, url.as_ptr().cast())?;
            set_ptr(
                handle.ptr,
                CURLOPT_ERRORBUFFER,
                error_buffer.as_mut_ptr().cast(),
            )?;
            set_ptr(handle.ptr, CURLOPT_USERAGENT, user_agent.as_ptr().cast())?;
            set_ptr(
                handle.ptr,
                CURLOPT_ACCEPT_ENCODING,
                accept_encoding.as_ptr().cast(),
            )?;
            set_ptr(
                handle.ptr,
                CURLOPT_PROTOCOLS_STR,
                protocols.as_ptr().cast(),
            )?;
            set_long(handle.ptr, CURLOPT_NOSIGNAL, 1)?;
            set_long(handle.ptr, CURLOPT_SSL_VERIFYPEER, 1)?;
            set_long(handle.ptr, CURLOPT_SSL_VERIFYHOST, 2)?;
            if let Some(paths) = &client_tls {
                set_ptr(handle.ptr, CURLOPT_SSLCERT, paths.cert.as_ptr().cast())?;
                set_ptr(handle.ptr, CURLOPT_SSLKEY, paths.key.as_ptr().cast())?;
                set_ptr(handle.ptr, CURLOPT_CAINFO, paths.ca.as_ptr().cast())?;
            }
            set_long(
                handle.ptr,
                CURLOPT_FOLLOWLOCATION,
                if request.follow_redirects { 1 } else { 0 },
            )?;
            set_ptr(
                handle.ptr,
                CURLOPT_WRITEFUNCTION,
                write_callback as *const c_void,
            )?;
            set_ptr(handle.ptr, CURLOPT_WRITEDATA, context_ptr)?;
            set_ptr(
                handle.ptr,
                CURLOPT_HEADERFUNCTION,
                header_callback as *const c_void,
            )?;
            set_ptr(handle.ptr, CURLOPT_HEADERDATA, context_ptr)?;

            if !header_list.is_empty() {
                set_ptr(handle.ptr, CURLOPT_HTTPHEADER, header_list.raw())?;
            }

            match request.method {
                HttpMethod::Get => {
                    set_long(handle.ptr, CURLOPT_HTTPGET, 1)?;
                }
                HttpMethod::Post => {
                    set_long(handle.ptr, CURLOPT_POST, 1)?;
                    if let Some(body) = &request.body {
                        set_ptr(handle.ptr, CURLOPT_POSTFIELDS, body.as_ptr().cast())?;
                        set_long(handle.ptr, CURLOPT_POSTFIELDSIZE, body.len() as c_long)?;
                    }
                }
            }

            if let Some(timeout_ms) = request.timeout_ms {
                set_long(
                    handle.ptr,
                    CURLOPT_TIMEOUT_MS,
                    clamp_timeout(timeout_ms),
                )?;
            }
            if let Some(timeout_ms) = request.connect_timeout_ms {
                set_long(
                    handle.ptr,
                    CURLOPT_CONNECTTIMEOUT_MS,
                    clamp_timeout(timeout_ms),
                )?;
            }
            if request.abort.is_some() {
                set_long(handle.ptr, CURLOPT_NOPROGRESS, 0)?;
                set_ptr(
                    handle.ptr,
                    CURLOPT_XFERINFOFUNCTION,
                    progress_callback as *const c_void,
                )?;
                set_ptr(handle.ptr, CURLOPT_XFERINFODATA, context_ptr)?;
            }
        }

        let perform_code = unsafe { curl_easy_perform(handle.ptr) };

        if let Some(message) = context.stream_error {
            return Err(CurlError::Sink(message));
        }
        if perform_code != 0 && !(perform_code == 23 && context.truncated) {
            return Err(classify_perform_error(perform_code, &error_buffer));
        }

        let mut status_code: c_long = 0;
        let info_code = unsafe {
            curl_easy_getinfo(
                handle.ptr,
                CURLINFO_RESPONSE_CODE,
                &mut status_code as *mut c_long,
            )
        };
        if info_code != 0 {
            return Err(CurlError::Transport {
                kind: TransportKind::Other,
                message: format!(
                    "curl_easy_getinfo failed ({info_code}): {}",
                    curl_error_text(info_code)
                ),
            });
        }

        let status = u16::try_from(status_code).unwrap_or(0);
        Ok(HttpResponse {
            status,
            headers: parse_headers(&context.headers_raw),
            body: context.body,
            truncated: context.truncated,
        })
    }
}

struct ClientTlsPaths {
    cert: CString,
    key: CString,
    ca: CString,
}

impl ClientTlsPaths {
    fn new(certificate: &ClientCertificate) -> Result<Self, CurlError> {
        Ok(Self {
            cert: path_cstring(&certificate.cert_path, "client certificate")?,
            key: path_cstring(&certificate.key_path, "client key")?,
            ca: path_cstring(&certificate.ca_path, "client CA")?,
        })
    }
}

fn path_cstring(path: &str, label: &str) -> Result<CString, CurlError> {
    CString::new(path)
        .map_err(|_| CurlError::InvalidRequest(format!("{label} path contains a NUL byte")))
}

fn clamp_timeout(timeout_ms: u64) -> c_long {
    timeout_ms.min(CURLOPT_LONG_MAX) as c_long
}

struct EasyHandle {
    ptr: *mut Curl,
}

impl EasyHandle {
    fn new() -> Result<Self, CurlError> {
        let ptr = unsafe { curl_easy_init() };
        if ptr.is_null() {
            return Err(CurlError::Setup("curl_easy_init failed".to_owned()));
        }
        Ok(Self { ptr })
    }
}

impl Drop for EasyHandle {
    fn drop(&mut self) {
        unsafe { curl_easy_cleanup(self.ptr) };
    }
}

struct HeaderList {
    head: *mut CurlSlist,
}

impl HeaderList {
    fn new() -> Self {
        Self {
            head: ptr::null_mut(),
        }
    }

    fn is_empty(&self) -> bool {
        self.head.is_null()
    }

    fn raw(&self) -> *mut c_void {
        self.head.cast()
    }

    fn append(&mut self, name: &str, value: &str) -> Result<(), CurlError> {
        if name.contains(['\r', '\n', '\0']) || value.contains(['\r', '\n', '\0']) {
            return Err(CurlError::InvalidRequest(
                "request header contains a forbidden character".to_owned(),
            ));
        }
        if name.trim().is_empty() {
            return Err(CurlError::InvalidRequest(
                "request header name must not be empty".to_owned(),
            ));
        }
        let line = CString::new(format!("{name}: {value}"))
            .map_err(|_| CurlError::InvalidRequest("invalid request header".to_owned()))?;
        let next = unsafe { curl_slist_append(self.head, line.as_ptr()) };
        if next.is_null() {
            return Err(CurlError::Setup("curl_slist_append failed".to_owned()));
        }
        self.head = next;
        Ok(())
    }
}

impl Drop for HeaderList {
    fn drop(&mut self) {
        if !self.head.is_null() {
            unsafe { curl_slist_free_all(self.head) };
        }
    }
}

#[derive(Clone, Copy)]
struct StreamSink {
    data: *mut c_void,
    call: unsafe fn(*mut c_void, &[u8]) -> Result<(), String>,
}

struct CallbackContext {
    headers_raw: Vec<u8>,
    body: Vec<u8>,
    max_body_bytes: Option<usize>,
    truncated: bool,
    stream: Option<StreamSink>,
    stream_error: Option<String>,
    shutdown: Option<Shutdown>,
}

unsafe fn call_stream_sink(data: *mut c_void, chunk: &[u8]) -> Result<(), String> {
    let slot = unsafe { &mut *(data as *mut &mut dyn FnMut(&[u8]) -> Result<(), String>) };
    let callback = &mut **slot;
    catch_unwind(AssertUnwindSafe(|| callback(chunk)))
        .unwrap_or_else(|_| Err("stream callback panicked".to_owned()))
}

unsafe extern "C" fn header_callback(
    buffer: *mut c_char,
    size: usize,
    nitems: usize,
    userdata: *mut c_void,
) -> usize {
    let Some(total) = size.checked_mul(nitems) else {
        return 0;
    };
    if buffer.is_null() || userdata.is_null() {
        return 0;
    }
    let context = unsafe { &mut *(userdata as *mut CallbackContext) };
    let bytes = unsafe { std::slice::from_raw_parts(buffer as *const u8, total) };
    context.headers_raw.extend_from_slice(bytes);
    total
}

unsafe extern "C" fn write_callback(
    buffer: *mut c_char,
    size: usize,
    nitems: usize,
    userdata: *mut c_void,
) -> usize {
    let Some(total) = size.checked_mul(nitems) else {
        return 0;
    };
    if buffer.is_null() || userdata.is_null() {
        return 0;
    }
    let context = unsafe { &mut *(userdata as *mut CallbackContext) };
    let chunk = unsafe { std::slice::from_raw_parts(buffer as *const u8, total) };

    if let Some(stream) = context.stream {
        let result = unsafe { (stream.call)(stream.data, chunk) };
        return match result {
            Ok(()) => total,
            Err(message) => {
                context.stream_error = Some(message);
                0
            }
        };
    }

    if let Some(max) = context.max_body_bytes {
        if context.body.len() >= max {
            context.truncated = true;
            return 0;
        }
        let remaining = max - context.body.len();
        if chunk.len() > remaining {
            context.body.extend_from_slice(&chunk[..remaining]);
            context.truncated = true;
            return 0;
        }
    }
    context.body.extend_from_slice(chunk);
    total
}

unsafe extern "C" fn progress_callback(
    userdata: *mut c_void,
    _dltotal: i64,
    _dlnow: i64,
    _ultotal: i64,
    _ulnow: i64,
) -> c_int {
    if userdata.is_null() {
        return 0;
    }
    let context = unsafe { &*(userdata as *const CallbackContext) };
    match &context.shutdown {
        Some(shutdown) if shutdown.is_shutting_down() => 1,
        _ => 0,
    }
}

unsafe fn set_long(handle: *mut Curl, option: c_int, value: c_long) -> Result<(), CurlError> {
    let code = unsafe { curl_easy_setopt(handle, option, value) };
    check_setopt(code, option)
}

unsafe fn set_ptr(
    handle: *mut Curl,
    option: c_int,
    value: *const c_void,
) -> Result<(), CurlError> {
    let code = unsafe { curl_easy_setopt(handle, option, value) };
    check_setopt(code, option)
}

fn check_setopt(code: c_int, option: c_int) -> Result<(), CurlError> {
    if code == 0 {
        Ok(())
    } else {
        Err(CurlError::Setup(format!(
            "curl_easy_setopt({option}) failed ({code}): {}",
            curl_error_text(code)
        )))
    }
}

fn curl_error_text(code: c_int) -> String {
    let message = unsafe { curl_easy_strerror(code) };
    if message.is_null() {
        return format!("curl error {code}");
    }
    unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned()
}

fn classify_perform_error(code: c_int, error_buffer: &[u8; CURL_ERROR_SIZE]) -> CurlError {
    let kind = classify_curl_code(code);
    let message = error_buffer_message(error_buffer).unwrap_or_else(|| curl_error_text(code));
    CurlError::Transport { kind, message }
}

fn error_buffer_message(buffer: &[u8; CURL_ERROR_SIZE]) -> Option<String> {
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
    if end == 0 {
        return None;
    }
    let text = String::from_utf8_lossy(&buffer[..end]).trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}

fn classify_curl_code(code: c_int) -> TransportKind {
    match code {
        28 => TransportKind::Timeout,
        42 => TransportKind::Aborted,
        5 | 6 => TransportKind::Dns,
        7 => TransportKind::Connect,
        18 | 52 | 55 | 56 => TransportKind::Reset,
        35 | 53 | 54 | 58 | 59 | 60 | 64 | 66 | 77 | 80 | 82 | 83 | 90 | 91 | 98 => {
            TransportKind::Tls
        }
        _ => TransportKind::Other,
    }
}

fn parse_headers(raw: &[u8]) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in raw.split(|byte| *byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        if line.starts_with(b"HTTP/") {
            headers.clear();
            continue;
        }
        if line[0] == b' ' || line[0] == b'\t' {
            if let Some((_, value)) = headers.last_mut() {
                let continuation = String::from_utf8_lossy(line).trim().to_owned();
                if !continuation.is_empty() {
                    if !value.is_empty() {
                        value.push(' ');
                    }
                    value.push_str(&continuation);
                }
            }
            continue;
        }
        let Some(colon) = line.iter().position(|byte| *byte == b':') else {
            continue;
        };
        let name = String::from_utf8_lossy(&line[..colon]).trim().to_owned();
        let value = String::from_utf8_lossy(&line[colon + 1..])
            .trim()
            .to_owned();
        if !name.is_empty() {
            headers.push((name, value));
        }
    }
    headers
}
