use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use strimserver_deploy::publish::{
    CA_CERT_PARAMETER, DEFAULT_PROFILE, PublishSettings, SERVER_CERT_PARAMETER,
    SERVER_KEY_PARAMETER,
};
use strimserver_deploy::{Env, cli};

const STRIMSERVER_ACCESS_KEY: &str = "AKIASTRIMSERVERTEST";
const OTHER_ACCESS_KEY: &str = "AKIAOTHERPROFILETEST";

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "strimserver-deploy-publish-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temporary directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    operation: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct FakeSsm {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stored: Arc<Mutex<BTreeMap<String, i64>>>,
}

impl FakeSsm {
    fn start() -> Self {
        Self::start_with(BTreeMap::new(), 0)
    }

    fn start_with(parameters: BTreeMap<String, i64>, put_failure_status: u16) -> Self {
        let stored = Arc::new(Mutex::new(parameters));
        let handler_stored = stored.clone();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake SSM listener");
        let addr = listener.local_addr().expect("fake SSM address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking fake SSM listener");
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = requests.clone();
        let handle = thread::Builder::new()
            .name("fake-ssm".to_owned())
            .spawn(move || {
                while !server_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let Some((headers, body)) = read_request(&mut stream) else {
                                continue;
                            };
                            let operation = headers
                                .iter()
                                .find(|(key, _)| key.eq_ignore_ascii_case("x-amz-target"))
                                .map(|(_, value)| {
                                    value
                                        .rsplit_once('.')
                                        .map(|(_, op)| op.to_owned())
                                        .unwrap_or_else(|| value.clone())
                                })
                                .unwrap_or_default();
                            server_requests
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .push(RecordedRequest {
                                    operation: operation.clone(),
                                    headers: headers.clone(),
                                    body: body.clone(),
                                });
                            let (status, content_type, response) = respond(
                                &operation,
                                &body,
                                &handler_stored,
                                put_failure_status,
                            );
                            let _ = write_response(&mut stream, status, content_type, &response);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
            .expect("spawn fake SSM server");
        Self {
            addr,
            stop,
            handle: Some(handle),
            requests,
            stored,
        }
    }

    fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn request_count(&self) -> usize {
        self.requests()
            .len()
    }

    fn operations(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .map(|request| request.operation)
            .collect()
    }

    fn parameters(&self) -> BTreeMap<String, i64> {
        self.stored
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for FakeSsm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn respond(
    operation: &str,
    body: &str,
    stored: &Mutex<BTreeMap<String, i64>>,
    put_failure_status: u16,
) -> (u16, &'static str, String) {
    let rejected = || {
        (
            400,
            "application/json",
            serde_json::json!({ "__type": "ValidationException" }).to_string(),
        )
    };
    let value: serde_json::Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => return rejected(),
    };
    let Some(name) = value.get("Name").and_then(|name| name.as_str()) else {
        return rejected();
    };
    match operation {
        "GetParameter" => {
            let guard = stored.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.get(name) {
                Some(version) => (
                    200,
                    "application/json",
                    serde_json::json!({
                        "Parameter": {
                            "Name": name,
                            "Type": "SecureString",
                            "Value": "ciphertext",
                            "Version": version,
                        }
                    })
                    .to_string(),
                ),
                None => (
                    400,
                    "application/json",
                    serde_json::json!({
                        "__type": "ParameterNotFound",
                        "message": "parameter not found",
                    })
                    .to_string(),
                ),
            }
        }
        "PutParameter" => {
            if put_failure_status != 0 {
                return (
                    put_failure_status,
                    "application/json",
                    serde_json::json!({
                        "__type": "InternalServerError",
                        "message": "fake put failure",
                    })
                    .to_string(),
                );
            }
            let overwrite = value
                .get("Overwrite")
                .and_then(|flag| flag.as_bool())
                .unwrap_or(false);
            let mut guard = stored.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.contains_key(name) && !overwrite {
                return (
                    400,
                    "application/json",
                    serde_json::json!({
                        "__type": "ParameterAlreadyExists",
                        "message": "parameter exists",
                    })
                    .to_string(),
                );
            }
            let version = guard.get(name).copied().unwrap_or(0) + 1;
            guard.insert(name.to_owned(), version);
            (
                200,
                "application/json",
                serde_json::json!({ "Version": version, "Tier": "Standard" }).to_string(),
            )
        }
        _ => (
            400,
            "application/json",
            serde_json::json!({ "__type": "UnknownOperationException" }).to_string(),
        ),
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(Vec<(String, String)>, String)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end;
    loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = index + 4;
            break;
        }
        if buffer.len() > 64 * 1024 {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n").skip(1);
    let mut content_length = 0usize;
    let mut headers = Vec::new();
    for line in &mut lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_owned();
            let value = value.trim().to_owned();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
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
    Some((headers, String::from_utf8_lossy(&body).into_owned()))
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    )?;
    write!(stream, "Connection: close\r\n\r\n{body}")?;
    stream.flush()
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn run_cli(args: &[String], env: &Env, settings: &PublishSettings) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = cli::run_with_settings(args, env, &mut out, &mut err, settings);
    (
        code,
        String::from_utf8(out).expect("CLI stdout is UTF-8"),
        String::from_utf8(err).expect("CLI stderr is UTF-8"),
    )
}

fn settings_for(fake: &FakeSsm) -> PublishSettings {
    PublishSettings {
        ssm_endpoint: Some(fake.endpoint()),
    }
}

fn write_credentials(path: &Path) {
    let contents = format!(
        "[strimserver]\naws_access_key_id = {STRIMSERVER_ACCESS_KEY}\n\
         aws_secret_access_key = secret-strimserver\n\n\
         [other]\naws_access_key_id = {OTHER_ACCESS_KEY}\n\
         aws_secret_access_key = secret-other\n"
    );
    fs::write(path, contents).expect("write credentials file");
}

fn base_env(credentials: &Path, region: Option<&str>) -> Env {
    Env {
        home: None,
        xdg_config_home: None,
        aws_region: region.map(OsString::from),
        aws_default_region: None,
        aws_shared_credentials_file: Some(credentials.as_os_str().to_os_string()),
    }
}

fn init_pki(pki_dir: &Path) {
    let pki_dir_string = pki_dir.display().to_string();
    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "init", "--pki-dir", &pki_dir_string]),
        &Env::default(),
        &PublishSettings::default(),
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
}

fn pki_file(pki_dir: &Path, name: &str) -> String {
    fs::read_to_string(pki_dir.join(name)).expect("read PKI file")
}

fn secret_lines(contents: &str) -> Vec<String> {
    contents
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .map(|line| line.to_owned())
        .collect()
}

fn assert_no_secret_output(stdout: &str, stderr: &str, contents: &[&str]) {
    for text in [stdout, stderr] {
        assert!(!text.contains("BEGIN CERTIFICATE"));
        assert!(!text.contains("PRIVATE KEY"));
    }
    for secret in contents {
        for line in secret_lines(secret) {
            assert!(!stdout.contains(&line));
            assert!(!stderr.contains(&line));
        }
    }
}

fn stored_parameters(names: &[&str], versions: &[i64]) -> BTreeMap<String, i64> {
    names
        .iter()
        .zip(versions)
        .map(|(name, version)| ((*name).to_owned(), *version))
        .collect()
}

#[test]
fn publish_server_writes_three_secure_strings_and_prints_versions() {
    let root = TempDir::new("first-publish");
    let credentials = root.path().join("credentials");
    write_credentials(&credentials);
    let pki_dir = root.path().join("pki");
    init_pki(&pki_dir);
    let fake = FakeSsm::start();
    let env = base_env(&credentials, Some("us-east-1"));
    let pki_dir_string = pki_dir.display().to_string();

    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]),
        &env,
        &settings_for(&fake),
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stderr.is_empty(), "stderr={stderr}");

    assert_eq!(
        fake.operations(),
        vec![
            "GetParameter",
            "GetParameter",
            "GetParameter",
            "PutParameter",
            "PutParameter",
            "PutParameter"
        ]
    );
    let requests = fake.requests();
    let server_cert = pki_file(&pki_dir, "server.crt");
    let server_key = pki_file(&pki_dir, "server.key");
    let ca_cert = pki_file(&pki_dir, "ca.crt");
    let expected = [
        (SERVER_CERT_PARAMETER, server_cert.as_str(), "server.crt"),
        (SERVER_KEY_PARAMETER, server_key.as_str(), "server.key"),
        (CA_CERT_PARAMETER, ca_cert.as_str(), "ca.crt"),
    ];
    for (offset, (name, value, file)) in expected.iter().enumerate() {
        let request = &requests[3 + offset];
        assert!(request.body.contains("\"Name\":\""));
        let parsed: serde_json::Value =
            serde_json::from_str(&request.body).expect("put body is JSON");
        assert_eq!(parsed["Name"], *name);
        assert_eq!(parsed["Type"], "SecureString");
        assert_eq!(parsed["Overwrite"], false);
        assert_eq!(parsed["Value"], *value, "published value differs from {file}");
    }
    let authorization = requests[0]
        .header("Authorization")
        .expect("signed request has Authorization header");
    assert!(authorization.contains(&format!("Credential={STRIMSERVER_ACCESS_KEY}/")));
    assert!(authorization.contains("/us-east-1/ssm/aws4_request"));

    for name in [SERVER_CERT_PARAMETER, SERVER_KEY_PARAMETER, CA_CERT_PARAMETER] {
        assert!(stdout.contains(&format!("  {name} version 1")), "stdout={stdout}");
    }
    assert!(stdout.contains("in us-east-1"));
    assert!(stdout.contains(&format!("profile {DEFAULT_PROFILE}")));
    assert_no_secret_output(&stdout, &stderr, &[&server_cert, &server_key, &ca_cert]);
}

#[test]
fn publish_server_uses_default_pki_dir_from_xdg() {
    let root = TempDir::new("default-dir");
    let credentials = root.path().join("credentials");
    write_credentials(&credentials);
    let xdg = root.path().join("xdg");
    fs::create_dir_all(&xdg).expect("create xdg directory");
    let env = Env {
        xdg_config_home: Some(xdg.as_os_str().to_os_string()),
        ..base_env(&credentials, Some("eu-west-1"))
    };
    let (code, _, stderr) = run_cli(&args(&["pki", "init"]), &env, &PublishSettings::default());
    assert_eq!(code, 0, "stderr={stderr}");
    let pki_dir = xdg.join("strimserver").join("operator-pki");
    let fake = FakeSsm::start();

    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server"]),
        &env,
        &settings_for(&fake),
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    let requests = fake.requests();
    let server_key = pki_file(&pki_dir, "server.key");
    let parsed: serde_json::Value =
        serde_json::from_str(&requests[4].body).expect("put body is JSON");
    assert_eq!(parsed["Value"], server_key);
    assert!(stdout.contains("in eu-west-1"));
}

#[test]
fn publish_server_refuses_existing_parameters_without_overwrite() {
    let root = TempDir::new("refuse");
    let credentials = root.path().join("credentials");
    write_credentials(&credentials);
    let pki_dir = root.path().join("pki");
    init_pki(&pki_dir);
    let fake = FakeSsm::start_with(
        stored_parameters(&[SERVER_KEY_PARAMETER, CA_CERT_PARAMETER], &[3, 1]),
        0,
    );
    let env = base_env(&credentials, Some("us-east-1"));
    let pki_dir_string = pki_dir.display().to_string();

    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]),
        &env,
        &settings_for(&fake),
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty(), "stdout={stdout}");
    assert!(
        stderr.contains("refusing to overwrite existing SSM parameters"),
        "stderr={stderr}"
    );
    assert!(stderr.contains(SERVER_KEY_PARAMETER), "stderr={stderr}");
    assert!(stderr.contains(CA_CERT_PARAMETER), "stderr={stderr}");
    assert!(
        !stderr.contains(SERVER_CERT_PARAMETER),
        "absent parameters must not be listed: stderr={stderr}"
    );
    assert_eq!(
        fake.operations(),
        vec!["GetParameter", "GetParameter", "GetParameter"]
    );
}

#[test]
fn publish_server_overwrite_replaces_existing_parameters() {
    let root = TempDir::new("overwrite");
    let credentials = root.path().join("credentials");
    write_credentials(&credentials);
    let pki_dir = root.path().join("pki");
    init_pki(&pki_dir);
    let fake = FakeSsm::start_with(
        stored_parameters(
            &[SERVER_CERT_PARAMETER, SERVER_KEY_PARAMETER, CA_CERT_PARAMETER],
            &[2, 2, 2],
        ),
        0,
    );
    let env = base_env(&credentials, Some("us-east-1"));
    let pki_dir_string = pki_dir.display().to_string();

    let (code, stdout, stderr) = run_cli(
        &args(&[
            "pki",
            "publish-server",
            "--pki-dir",
            &pki_dir_string,
            "--overwrite",
        ]),
        &env,
        &settings_for(&fake),
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stderr.is_empty(), "stderr={stderr}");
    assert_eq!(
        fake.operations(),
        vec![
            "GetParameter",
            "GetParameter",
            "GetParameter",
            "PutParameter",
            "PutParameter",
            "PutParameter"
        ]
    );
    for request in fake.requests().iter().filter(|r| r.operation == "PutParameter") {
        let parsed: serde_json::Value =
            serde_json::from_str(&request.body).expect("put body is JSON");
        assert_eq!(parsed["Overwrite"], true);
    }
    for name in [SERVER_CERT_PARAMETER, SERVER_KEY_PARAMETER, CA_CERT_PARAMETER] {
        assert!(stdout.contains(&format!("  {name} version 3")), "stdout={stdout}");
    }
    assert_eq!(
        fake.parameters(),
        stored_parameters(
            &[SERVER_CERT_PARAMETER, SERVER_KEY_PARAMETER, CA_CERT_PARAMETER],
            &[3, 3, 3]
        )
    );
}

#[test]
fn publish_server_requires_region_and_honours_region_sources() {
    let root = TempDir::new("region");
    let credentials = root.path().join("credentials");
    write_credentials(&credentials);
    let pki_dir = root.path().join("pki");
    init_pki(&pki_dir);
    let pki_dir_string = pki_dir.display().to_string();
    let base_args = args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]);

    let missing = FakeSsm::start();
    let (code, stdout, stderr) = run_cli(
        &base_args,
        &base_env(&credentials, None),
        &settings_for(&missing),
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty(), "stdout={stdout}");
    assert!(
        stderr.contains(
            "no AWS region configured: set --region, AWS_REGION, or AWS_DEFAULT_REGION"
        ),
        "stderr={stderr}"
    );
    assert_eq!(missing.request_count(), 0);

    let default_region = FakeSsm::start();
    let mut env = base_env(&credentials, None);
    env.aws_default_region = Some(OsString::from("eu-central-1"));
    let (code, stdout, stderr) = run_cli(&base_args, &env, &settings_for(&default_region));
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("in eu-central-1"), "stdout={stdout}");
    let authorization = default_region.requests()[0]
        .header("Authorization")
        .expect("signed request has Authorization header")
        .to_owned();
    assert!(authorization.contains("/eu-central-1/ssm/aws4_request"));

    let both = FakeSsm::start();
    let mut env = base_env(&credentials, Some("us-west-2"));
    env.aws_default_region = Some(OsString::from("eu-central-1"));
    let (code, stdout, stderr) = run_cli(&base_args, &env, &settings_for(&both));
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("in us-west-2"), "stdout={stdout}");
    let authorization = both.requests()[0]
        .header("Authorization")
        .expect("signed request has Authorization header")
        .to_owned();
    assert!(authorization.contains("/us-west-2/ssm/aws4_request"));

    let explicit = FakeSsm::start();
    let mut explicit_args = base_args.clone();
    explicit_args.push("--region".to_owned());
    explicit_args.push("ap-southeast-2".to_owned());
    let (code, stdout, stderr) = run_cli(
        &explicit_args,
        &base_env(&credentials, Some("us-west-2")),
        &settings_for(&explicit),
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("in ap-southeast-2"), "stdout={stdout}");
    let authorization = explicit.requests()[0]
        .header("Authorization")
        .expect("signed request has Authorization header")
        .to_owned();
    assert!(authorization.contains("/ap-southeast-2/ssm/aws4_request"));
}

#[test]
fn publish_server_uses_default_profile_and_honours_profile_override() {
    let root = TempDir::new("profile");
    let credentials = root.path().join("credentials");
    write_credentials(&credentials);
    let pki_dir = root.path().join("pki");
    init_pki(&pki_dir);
    let pki_dir_string = pki_dir.display().to_string();

    let default_fake = FakeSsm::start();
    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]),
        &base_env(&credentials, Some("us-east-1")),
        &settings_for(&default_fake),
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains(&format!("profile {DEFAULT_PROFILE}")));
    assert_eq!(DEFAULT_PROFILE, "strimserver");
    let authorization = default_fake.requests()[0]
        .header("Authorization")
        .expect("signed request has Authorization header")
        .to_owned();
    assert!(authorization.contains(&format!("Credential={STRIMSERVER_ACCESS_KEY}/")));

    let other_fake = FakeSsm::start();
    let (code, stdout, stderr) = run_cli(
        &args(&[
            "pki",
            "publish-server",
            "--pki-dir",
            &pki_dir_string,
            "--profile",
            "other",
        ]),
        &base_env(&credentials, Some("us-east-1")),
        &settings_for(&other_fake),
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("profile other"), "stdout={stdout}");
    let authorization = other_fake.requests()[0]
        .header("Authorization")
        .expect("signed request has Authorization header")
        .to_owned();
    assert!(authorization.contains(&format!("Credential={OTHER_ACCESS_KEY}/")));
    assert!(!authorization.contains(&format!("Credential={STRIMSERVER_ACCESS_KEY}/")));

    let unknown_profile = FakeSsm::start();
    let (code, stdout, stderr) = run_cli(
        &args(&[
            "pki",
            "publish-server",
            "--pki-dir",
            &pki_dir_string,
            "--profile",
            "absent",
        ]),
        &base_env(&credentials, Some("us-east-1")),
        &settings_for(&unknown_profile),
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty(), "stdout={stdout}");
    assert!(
        stderr.contains("failed to publish SSM parameter"),
        "stderr={stderr}"
    );
    assert!(
        unknown_profile.parameters().is_empty(),
        "unknown profile must not create parameters"
    );

    let missing_file = FakeSsm::start();
    let absent = root.path().join("absent-credentials");
    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]),
        &base_env(&absent, Some("us-east-1")),
        &settings_for(&missing_file),
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty(), "stdout={stdout}");
    assert!(
        stderr.contains("failed to access AWS credentials file"),
        "stderr={stderr}"
    );
    assert_eq!(missing_file.request_count(), 0);

    let unknown_location = FakeSsm::start();
    let env = Env {
        aws_region: Some(OsString::from("us-east-1")),
        ..Env::default()
    };
    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]),
        &env,
        &settings_for(&unknown_location),
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty(), "stdout={stdout}");
    assert!(
        stderr.contains("cannot determine AWS credentials file"),
        "stderr={stderr}"
    );
    assert_eq!(unknown_location.request_count(), 0);
}

#[test]
fn publish_server_keeps_secret_values_out_of_output() {
    let root = TempDir::new("redaction");
    let credentials = root.path().join("credentials");
    write_credentials(&credentials);
    let pki_dir = root.path().join("pki");
    init_pki(&pki_dir);
    let pki_dir_string = pki_dir.display().to_string();
    let server_cert = pki_file(&pki_dir, "server.crt");
    let server_key = pki_file(&pki_dir, "server.key");
    let ca_cert = pki_file(&pki_dir, "ca.crt");
    let secrets = [server_cert.as_str(), server_key.as_str(), ca_cert.as_str()];

    let ok_fake = FakeSsm::start();
    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]),
        &base_env(&credentials, Some("us-east-1")),
        &settings_for(&ok_fake),
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    let mut published: Vec<String> = ok_fake
        .requests()
        .into_iter()
        .filter(|request| request.operation == "PutParameter")
        .map(|request| {
            let parsed: serde_json::Value =
                serde_json::from_str(&request.body).expect("put body is JSON");
            parsed["Value"]
                .as_str()
                .expect("put body carries a value")
                .to_owned()
        })
        .collect();
    published.sort();
    let mut expected = secrets.iter().map(|secret| (*secret).to_owned()).collect::<Vec<_>>();
    expected.sort();
    assert_eq!(published, expected);
    assert_no_secret_output(&stdout, &stderr, &secrets);

    let failing_fake = FakeSsm::start_with(BTreeMap::new(), 500);
    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]),
        &base_env(&credentials, Some("us-east-1")),
        &settings_for(&failing_fake),
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty(), "stdout={stdout}");
    assert!(
        stderr.contains(&format!("failed to publish SSM parameter {SERVER_CERT_PARAMETER}")),
        "stderr={stderr}"
    );
    assert!(stderr.contains("(rc 121)"), "stderr={stderr}");
    assert_no_secret_output(&stdout, &stderr, &secrets);
}

#[test]
fn publish_server_validates_pem_inputs_before_any_ssm_request() {
    let root = TempDir::new("validation");
    let credentials = root.path().join("credentials");
    write_credentials(&credentials);
    let env = base_env(&credentials, Some("us-east-1"));

    let valid_pki = root.path().join("valid-pki");
    init_pki(&valid_pki);
    let other_pki = root.path().join("other-pki");
    init_pki(&other_pki);

    let missing_dir = root.path().join("missing-pki");
    fs::create_dir_all(&missing_dir).expect("create empty pki directory");

    let corrupt_cert = root.path().join("corrupt-cert");
    copy_pki(&valid_pki, &corrupt_cert);
    fs::write(corrupt_cert.join("server.crt"), b"not a pem").expect("corrupt server cert");

    let corrupt_key = root.path().join("corrupt-key");
    copy_pki(&valid_pki, &corrupt_key);
    fs::write(corrupt_key.join("server.key"), b"not a pem").expect("corrupt server key");

    let corrupt_ca = root.path().join("corrupt-ca");
    copy_pki(&valid_pki, &corrupt_ca);
    fs::write(corrupt_ca.join("ca.crt"), b"not a pem").expect("corrupt CA cert");

    let mismatched_key = root.path().join("mismatched-key");
    copy_pki(&valid_pki, &mismatched_key);
    fs::copy(other_pki.join("server.key"), mismatched_key.join("server.key"))
        .expect("replace server key");

    let mismatched_ca = root.path().join("mismatched-ca");
    copy_pki(&valid_pki, &mismatched_ca);
    fs::copy(other_pki.join("ca.crt"), mismatched_ca.join("ca.crt")).expect("replace CA cert");

    let cases: [(&Path, &str); 6] = [
        (&missing_dir, "failed to read server certificate"),
        (&corrupt_cert, "failed to parse server certificate"),
        (&corrupt_key, "failed to parse server key"),
        (&corrupt_ca, "failed to parse CA certificate"),
        (&mismatched_key, "does not match server key"),
        (&mismatched_ca, "does not verify against CA certificate"),
    ];
    for (pki_dir, expected) in cases {
        let fake = FakeSsm::start();
        let pki_dir_string = pki_dir.display().to_string();
        let (code, stdout, stderr) = run_cli(
            &args(&["pki", "publish-server", "--pki-dir", &pki_dir_string]),
            &env,
            &settings_for(&fake),
        );
        assert_eq!(code, 1, "pki_dir={pki_dir_string} stderr={stderr}");
        assert!(stdout.is_empty(), "pki_dir={pki_dir_string} stdout={stdout}");
        assert!(
            stderr.contains(expected),
            "pki_dir={pki_dir_string} stderr={stderr}"
        );
        assert_eq!(
            fake.request_count(),
            0,
            "pki_dir={pki_dir_string} sent SSM requests before validating inputs"
        );
    }
}

fn copy_pki(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create pki copy");
    for name in ["ca.crt", "ca.key", "server.crt", "server.key"] {
        fs::copy(from.join(name), to.join(name)).expect("copy PKI file");
    }
}

#[test]
fn publish_server_reports_usage_errors_and_help() {
    let env = Env::default();
    let settings = PublishSettings::default();

    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "publish-server", "--help"]),
        &env,
        &settings,
    );
    assert_eq!(code, 0);
    assert!(stderr.is_empty());
    for flag in ["--pki-dir", "--profile", "--region", "--overwrite"] {
        assert!(stdout.contains(flag), "stdout={stdout}");
    }
    for name in [SERVER_CERT_PARAMETER, SERVER_KEY_PARAMETER, CA_CERT_PARAMETER] {
        assert!(stdout.contains(name), "stdout={stdout}");
    }

    let (code, stdout, _) = run_cli(&args(&["--help"]), &env, &settings);
    assert_eq!(code, 0);
    assert!(stdout.contains("pki publish-server"), "stdout={stdout}");

    let (code, stdout, _) = run_cli(&args(&["pki", "--help"]), &env, &settings);
    assert_eq!(code, 0);
    assert!(stdout.contains("publish-server"), "stdout={stdout}");

    let cases: [(&[&str], &str); 6] = [
        (&["pki", "publish-server", "--bogus"], "unknown option"),
        (&["pki", "publish-server", "extra"], "unexpected argument"),
        (&["pki", "publish-server", "--region"], "requires a value"),
        (&["pki", "publish-server", "--region="], "requires a non-empty value"),
        (&["pki", "publish-server", "--profile"], "requires a value"),
        (&["pki", "publish-server", "--overwrite=yes"], "unknown option"),
    ];
    for (case, expected) in cases {
        let (code, stdout, stderr) = run_cli(&args(case), &env, &settings);
        assert_eq!(code, 2, "case={case:?} stderr={stderr}");
        assert!(stdout.is_empty(), "case={case:?}");
        assert!(stderr.contains(expected), "case={case:?} stderr={stderr}");
        assert!(
            stderr.contains("usage: strimserver-deploy pki publish-server"),
            "case={case:?} stderr={stderr}"
        );
    }
}
