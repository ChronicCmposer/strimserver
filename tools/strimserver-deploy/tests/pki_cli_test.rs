use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use strimserver_deploy::cli::USAGE;
use strimserver_deploy::pki::{CA_COMMON_NAME, DEFAULT_CLIENT_VALIDITY_DAYS};
use strimserver_deploy::{Env, cli};
use strimserver_openssl::{Certificate, Eku, Key};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "strimserver-deploy-{label}-{}-{id}",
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

fn env_with_home(home: &Path) -> Env {
    Env {
        home: Some(home.as_os_str().to_os_string()),
        ..Env::default()
    }
}

fn env_with_xdg(xdg: &Path) -> Env {
    Env {
        xdg_config_home: Some(xdg.as_os_str().to_os_string()),
        ..Env::default()
    }
}

fn env_with_home_and_xdg(home: &Path, xdg: &Path) -> Env {
    Env {
        home: Some(home.as_os_str().to_os_string()),
        xdg_config_home: Some(xdg.as_os_str().to_os_string()),
        ..Env::default()
    }
}

fn run_cli(args: &[String], env: &Env) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = cli::run(args, env, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).expect("CLI stdout is UTF-8"),
        String::from_utf8(err).expect("CLI stderr is UTF-8"),
    )
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("read path metadata")
        .permissions()
        .mode()
        & 0o777
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read directory")
        .map(|entry| {
            entry
                .expect("read directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn assert_no_pem_output(stdout: &str, stderr: &str, paths: &[&Path]) {
    for text in [stdout, stderr] {
        assert!(!text.contains("BEGIN CERTIFICATE"));
        assert!(!text.contains("BEGIN PRIVATE KEY"));
        assert!(!text.contains("PRIVATE KEY"));
    }
    for path in paths {
        let contents = fs::read_to_string(path).expect("read generated PEM");
        let marker = contents
            .lines()
            .find(|line| !line.is_empty())
            .expect("PEM has a header line");
        assert!(!stdout.contains(marker));
        assert!(!stderr.contains(marker));
    }
}

fn load(path: &Path) -> Certificate {
    Certificate::from_pem(&fs::read(path).expect("read certificate")).expect("parse certificate")
}

fn load_key(path: &Path) -> Key {
    Key::from_pem(&fs::read(path).expect("read key")).expect("parse key")
}

#[test]
fn init_uses_xdg_default_dir_and_marks_files_private() {
    let root = TempDir::new("init-xdg");
    let home = root.path().join("home");
    let xdg = root.path().join("xdg");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&xdg).expect("create xdg");
    let env = env_with_home_and_xdg(&home, &xdg);

    let (code, stdout, stderr) = run_cli(&args(&["pki", "init"]), &env);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stderr.is_empty());

    let pki_dir = xdg.join("strimserver").join("operator-pki");
    assert_eq!(mode(&pki_dir), 0o700);
    assert_eq!(
        names_in(&pki_dir),
        vec!["ca.crt", "ca.key", "server.crt", "server.key"]
    );
    for name in ["ca.crt", "ca.key", "server.crt", "server.key"] {
        assert_eq!(mode(&pki_dir.join(name)), 0o600);
    }
    assert!(!home.join(".config").exists());

    let ca_cert = load(&pki_dir.join("ca.crt"));
    let ca_key = load_key(&pki_dir.join("ca.key"));
    let server_cert = load(&pki_dir.join("server.crt"));
    let server_key = load_key(&pki_dir.join("server.key"));
    assert_eq!(ca_cert.common_name().expect("CA CN"), CA_COMMON_NAME);
    assert!(ca_cert.matches_key(&ca_key).expect("CA key match"));
    assert!(!ca_cert.has_eku(Eku::ServerAuth).expect("CA server EKU"));
    assert!(!ca_cert.has_eku(Eku::ClientAuth).expect("CA client EKU"));
    assert_eq!(
        server_cert.common_name().expect("server CN"),
        "strim.cmposer.cc"
    );
    assert!(server_cert.matches_key(&server_key).expect("server key match"));
    assert!(server_cert.verify_chain(&ca_cert).expect("server chain"));
    assert!(server_cert.has_eku(Eku::ServerAuth).expect("server EKU"));
    assert!(!server_cert.has_eku(Eku::ClientAuth).expect("server client EKU"));
    assert!(stdout.contains(&pki_dir.display().to_string()));
    assert!(stdout.contains("strim.cmposer.cc"));
    assert_no_pem_output(
        &stdout,
        &stderr,
        &[
            &pki_dir.join("ca.crt"),
            &pki_dir.join("ca.key"),
            &pki_dir.join("server.crt"),
            &pki_dir.join("server.key"),
        ],
    );
}

#[test]
fn init_falls_back_to_home_config_when_xdg_is_absent_or_empty() {
    for xdg in [None, Some(OsString::from(""))] {
        let root = TempDir::new("init-home");
        let home = root.path().join("home");
        fs::create_dir_all(&home).expect("create home");
        let env = Env {
            home: Some(home.as_os_str().to_os_string()),
            xdg_config_home: xdg,
            ..Env::default()
        };
        let (code, stdout, stderr) = run_cli(&args(&["pki", "init"]), &env);
        assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
        let pki_dir = home.join(".config").join("strimserver").join("operator-pki");
        assert_eq!(mode(&pki_dir), 0o700);
        assert_eq!(
            names_in(&pki_dir),
            vec!["ca.crt", "ca.key", "server.crt", "server.key"]
        );
        for name in ["ca.crt", "ca.key", "server.crt", "server.key"] {
            assert_eq!(mode(&pki_dir.join(name)), 0o600);
        }
        let ca_cert = load(&pki_dir.join("ca.crt"));
        let server_cert = load(&pki_dir.join("server.crt"));
        assert!(server_cert.verify_chain(&ca_cert).expect("server chain"));
        assert_no_pem_output(&stdout, &stderr, &[&pki_dir.join("ca.key")]);
    }
}

#[test]
fn init_falls_back_to_home_config_when_xdg_is_relative() {
    let root = TempDir::new("init-relative-xdg");
    let home = root.path().join("home");
    fs::create_dir_all(&home).expect("create home");
    let env = Env {
        home: Some(home.as_os_str().to_os_string()),
        xdg_config_home: Some(OsString::from("relative-config")),
        ..Env::default()
    };
    let (code, stdout, stderr) = run_cli(&args(&["pki", "init"]), &env);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    let pki_dir = home.join(".config").join("strimserver").join("operator-pki");
    assert_eq!(mode(&pki_dir), 0o700);
    assert_eq!(
        names_in(&pki_dir),
        vec!["ca.crt", "ca.key", "server.crt", "server.key"]
    );
}

#[test]
fn init_reports_missing_home_and_xdg() {
    let env = Env::default();
    let (code, stdout, stderr) = run_cli(&args(&["pki", "init"]), &env);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("cannot determine default PKI directory"));
}

#[test]
fn init_supports_pki_dir_hostname_and_validity_overrides() {
    let root = TempDir::new("init-overrides");
    let pki_dir = root.path().join("custom-pki");
    let xdg = root.path().join("xdg");
    fs::create_dir_all(&xdg).expect("create xdg");
    fs::create_dir_all(&pki_dir).expect("create custom pki dir");
    fs::set_permissions(&pki_dir, fs::Permissions::from_mode(0o755))
        .expect("widen custom pki dir mode");
    let env = env_with_xdg(&xdg);
    let pki_dir_string = pki_dir.display().to_string();
    let hostname_arg = format!("--hostname={}", "alt.example.test");
    let (code, stdout, stderr) = run_cli(
        &[
            "pki".to_owned(),
            "init".to_owned(),
            format!("--pki-dir={pki_dir_string}"),
            hostname_arg,
            "--ca-validity-days".to_owned(),
            "100".to_owned(),
            "--server-validity-days".to_owned(),
            "30".to_owned(),
        ],
        &env,
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert_eq!(mode(&pki_dir), 0o700);
    assert!(!xdg.join("strimserver").exists());
    let ca_cert = load(&pki_dir.join("ca.crt"));
    let ca_key = load_key(&pki_dir.join("ca.key"));
    let server_cert = load(&pki_dir.join("server.crt"));
    let server_key = load_key(&pki_dir.join("server.key"));
    assert_eq!(server_cert.common_name().expect("server CN"), "alt.example.test");
    assert!(server_cert.verify_chain(&ca_cert).expect("server chain"));
    assert!(server_cert.matches_key(&server_key).expect("server key match"));
    assert!(ca_cert.matches_key(&ca_key).expect("CA key match"));
    assert!(stdout.contains("alt.example.test"));
    assert!(stdout.contains("CA 100 days, server 30 days"));
    assert_no_pem_output(
        &stdout,
        &stderr,
        &[
            &pki_dir.join("ca.crt"),
            &pki_dir.join("ca.key"),
            &pki_dir.join("server.crt"),
            &pki_dir.join("server.key"),
        ],
    );
}

#[test]
fn init_refuses_to_overwrite_existing_ca() {
    let root = TempDir::new("init-refuse");
    let pki_dir = root.path().join("pki");
    let env = env_with_home(root.path());
    let pki_dir_string = pki_dir.display().to_string();
    let init_args = args(&["pki", "init", "--pki-dir", &pki_dir_string]);
    let (code, _, stderr) = run_cli(&init_args, &env);
    assert_eq!(code, 0, "stderr={stderr}");
    let before: Vec<(String, Vec<u8>)> = names_in(&pki_dir)
        .into_iter()
        .map(|name| {
            let bytes = fs::read(pki_dir.join(&name)).expect("read generated file");
            (name, bytes)
        })
        .collect();

    let (code, stdout, stderr) = run_cli(&init_args, &env);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("refusing to overwrite existing CA"));
    let after: Vec<(String, Vec<u8>)> = names_in(&pki_dir)
        .into_iter()
        .map(|name| {
            let bytes = fs::read(pki_dir.join(&name)).expect("read generated file");
            (name, bytes)
        })
        .collect();
    assert_eq!(before, after);

    let partial_dir = root.path().join("partial");
    fs::create_dir_all(&partial_dir).expect("create partial dir");
    fs::write(partial_dir.join("ca.crt"), b"marker").expect("write marker CA");
    let partial_string = partial_dir.display().to_string();
    let (code, _, stderr) = run_cli(
        &args(&["pki", "init", "--pki-dir", &partial_string]),
        &env,
    );
    assert_eq!(code, 1);
    assert!(stderr.contains("refusing to overwrite existing CA"));
    assert_eq!(names_in(&partial_dir), vec!["ca.crt"]);
    assert_eq!(
        fs::read(partial_dir.join("ca.crt")).expect("read marker"),
        b"marker"
    );

    let file_path = root.path().join("not-a-directory");
    fs::write(&file_path, b"marker").expect("write non-directory pki path");
    let file_string = file_path.display().to_string();
    let (code, _, stderr) = run_cli(
        &args(&["pki", "init", "--pki-dir", &file_string]),
        &env,
    );
    assert_eq!(code, 1);
    assert!(stderr.contains("failed to create directory"));
    assert!(!stderr.contains("refusing to overwrite existing CA"));

    let server_dir = root.path().join("server-exists");
    fs::create_dir_all(&server_dir).expect("create server dir");
    fs::write(server_dir.join("server.crt"), b"marker").expect("write marker server");
    let server_string = server_dir.display().to_string();
    let (code, _, stderr) = run_cli(
        &args(&["pki", "init", "--pki-dir", &server_string]),
        &env,
    );
    assert_eq!(code, 1);
    assert!(stderr.contains("refusing to overwrite existing server certificate"));
    assert_eq!(names_in(&server_dir), vec!["server.crt"]);
}

#[test]
fn init_rejects_invalid_validity_and_hostname_flags() {
    let root = TempDir::new("init-invalid");
    let env = env_with_home(root.path());
    let cases: [(&[&str], &str); 9] = [
        (
            &["pki", "init", "--ca-validity-days", "0"],
            "invalid --ca-validity-days value",
        ),
        (
            &["pki", "init", "--ca-validity-days", "36501"],
            "invalid --ca-validity-days value",
        ),
        (
            &["pki", "init", "--ca-validity-days", "abc"],
            "invalid --ca-validity-days value",
        ),
        (
            &["pki", "init", "--server-validity-days", "0"],
            "invalid --server-validity-days value",
        ),
        (
            &["pki", "init", "--server-validity-days", "36501"],
            "invalid --server-validity-days value",
        ),
        (
            &["pki", "init", "--ca-validity-days", "5", "--server-validity-days", "10"],
            "must not exceed CA validity days",
        ),
        (&["pki", "init", "--hostname", ""], "requires a non-empty value"),
        (&["pki", "init", "--pki-dir="], "requires a non-empty value"),
        (&["pki", "init", "--validity-days", "10"], "unknown option"),
    ];
    for (case, expected) in cases {
        let (code, stdout, stderr) = run_cli(&args(case), &env);
        assert_eq!(code, 2, "case={case:?} stderr={stderr}");
        assert!(stdout.is_empty());
        assert!(stderr.contains(expected), "case={case:?} stderr={stderr}");
        assert!(!root.path().join(".config").exists());
    }
}

#[test]
fn issue_client_writes_fixed_files_modes_and_verifiable_chain() {
    let root = TempDir::new("issue-default");
    let home = root.path().join("home");
    let xdg = root.path().join("xdg");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&xdg).expect("create xdg");
    let env = env_with_home_and_xdg(&home, &xdg);
    let (code, _, stderr) = run_cli(&args(&["pki", "init"]), &env);
    assert_eq!(code, 0, "stderr={stderr}");

    let out_dir = root.path().join("client-out");
    fs::create_dir_all(&out_dir).expect("create client out dir");
    fs::set_permissions(&out_dir, fs::Permissions::from_mode(0o755))
        .expect("widen client out dir mode");
    let out_string = out_dir.display().to_string();
    let (code, stdout, stderr) = run_cli(
        &args(&["pki", "issue-client", "streamer-mac", "--out", &out_string]),
        &env,
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stderr.is_empty());
    assert_eq!(mode(&out_dir), 0o700);
    assert_eq!(names_in(&out_dir), vec!["ca.crt", "client.crt", "client.key"]);
    for name in ["ca.crt", "client.crt", "client.key"] {
        assert_eq!(mode(&out_dir.join(name)), 0o600);
    }

    let pki_dir = xdg.join("strimserver").join("operator-pki");
    assert_eq!(
        fs::read(out_dir.join("ca.crt")).expect("read ca copy"),
        fs::read(pki_dir.join("ca.crt")).expect("read pki CA")
    );
    let ca_cert = load(&out_dir.join("ca.crt"));
    let client_cert = load(&out_dir.join("client.crt"));
    let client_key = load_key(&out_dir.join("client.key"));
    assert_eq!(client_cert.common_name().expect("client CN"), "streamer-mac");
    assert!(client_cert.verify_chain(&ca_cert).expect("client chain"));
    assert!(client_cert.matches_key(&client_key).expect("client key match"));
    assert!(client_cert.has_eku(Eku::ClientAuth).expect("client EKU"));
    assert!(!client_cert.has_eku(Eku::ServerAuth).expect("client server EKU"));
    assert!(stdout.contains("streamer-mac"));
    assert!(stdout.contains(&format!("{} days", DEFAULT_CLIENT_VALIDITY_DAYS)));
    assert_no_pem_output(
        &stdout,
        &stderr,
        &[
            &out_dir.join("ca.crt"),
            &out_dir.join("client.crt"),
            &out_dir.join("client.key"),
        ],
    );
}

#[test]
fn issue_client_supports_pki_dir_override() {
    let root = TempDir::new("issue-override");
    let env = env_with_xdg(&root.path().join("xdg"));
    let default_pki = root.path().join("default-pki");
    let custom_pki = root.path().join("custom-pki");
    let default_pki_string = default_pki.display().to_string();
    let custom_pki_string = custom_pki.display().to_string();
    let (code, _, stderr) = run_cli(
        &args(&["pki", "init", "--pki-dir", &default_pki_string]),
        &env,
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let (code, _, stderr) = run_cli(
        &args(&[
            "pki",
            "init",
            "--pki-dir",
            &custom_pki_string,
            "--hostname",
            "custom.example.test",
        ]),
        &env,
    );
    assert_eq!(code, 0, "stderr={stderr}");

    let out_dir = root.path().join("out");
    let out_string = out_dir.display().to_string();
    let (code, stdout, stderr) = run_cli(
        &args(&[
            "pki",
            "issue-client",
            "client-a",
            "--pki-dir",
            &custom_pki_string,
            "--out",
            &out_string,
        ]),
        &env,
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert_eq!(
        fs::read(out_dir.join("ca.crt")).expect("read custom CA copy"),
        fs::read(custom_pki.join("ca.crt")).expect("read custom CA")
    );
    let custom_ca = load(&custom_pki.join("ca.crt"));
    let default_ca = load(&default_pki.join("ca.crt"));
    let client_cert = load(&out_dir.join("client.crt"));
    assert!(client_cert.verify_chain(&custom_ca).expect("custom chain"));
    assert!(!client_cert.verify_chain(&default_ca).expect("default chain"));
    assert_eq!(client_cert.common_name().expect("client CN"), "client-a");
}

#[test]
fn issue_client_reports_clear_errors_without_printing_secrets() {
    let root = TempDir::new("issue-errors");
    let pki_dir = root.path().join("pki");
    let env = env_with_home(root.path());
    let pki_dir_string = pki_dir.display().to_string();
    let (code, _, stderr) = run_cli(
        &args(&["pki", "init", "--pki-dir", &pki_dir_string]),
        &env,
    );
    assert_eq!(code, 0, "stderr={stderr}");

    let missing_pki = root.path().join("missing-pki");
    let missing_pki_string = missing_pki.display().to_string();
    let missing_out = root.path().join("missing-out");
    let missing_out_string = missing_out.display().to_string();
    let (code, stdout, stderr) = run_cli(
        &args(&[
            "pki",
            "issue-client",
            "client-a",
            "--pki-dir",
            &missing_pki_string,
            "--out",
            &missing_out_string,
        ]),
        &env,
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("failed to read CA certificate"));
    assert!(stderr.contains("ca.crt"));
    assert!(!missing_out.exists());

    let existing_out = root.path().join("existing-out");
    let existing_out_string = existing_out.display().to_string();
    fs::create_dir_all(&existing_out).expect("create existing out");
    fs::write(existing_out.join("client.crt"), b"marker").expect("write marker client");
    let (code, stdout, stderr) = run_cli(
        &args(&[
            "pki",
            "issue-client",
            "client-a",
            "--pki-dir",
            &pki_dir_string,
            "--out",
            &existing_out_string,
        ]),
        &env,
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("refusing to overwrite existing file"));
    assert_eq!(
        fs::read(existing_out.join("client.crt")).expect("read marker"),
        b"marker"
    );
    assert_eq!(names_in(&existing_out), vec!["client.crt"]);
    assert!(!stderr.contains("PRIVATE KEY"));
    assert!(!stderr.contains("BEGIN"));

    let control_out = root.path().join("control-out");
    let control_out_string = control_out.display().to_string();
    let (code, stdout, stderr) = run_cli(
        &args(&[
            "pki",
            "issue-client",
            "bad\nclient",
            "--pki-dir",
            &pki_dir_string,
            "--out",
            &control_out_string,
        ]),
        &env,
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("failed to issue client certificate"));
    assert!(!control_out.exists());
    assert!(!stderr.contains("PRIVATE KEY"));

    let other_pki = root.path().join("other-pki");
    let other_pki_string = other_pki.display().to_string();
    let (code, _, stderr) = run_cli(
        &args(&["pki", "init", "--pki-dir", &other_pki_string]),
        &env,
    );
    assert_eq!(code, 0, "stderr={stderr}");
    fs::copy(other_pki.join("ca.key"), pki_dir.join("ca.key")).expect("replace CA key");
    let mismatch_out = root.path().join("mismatch-out");
    let mismatch_out_string = mismatch_out.display().to_string();
    let (code, stdout, stderr) = run_cli(
        &args(&[
            "pki",
            "issue-client",
            "client-a",
            "--pki-dir",
            &pki_dir_string,
            "--out",
            &mismatch_out_string,
        ]),
        &env,
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("failed to issue client certificate"));
    assert!(stderr.contains("does not match"));
    assert!(!mismatch_out.exists());
}

#[test]
fn cli_reports_usage_errors_and_help() {
    let root = TempDir::new("usage");
    let env = env_with_home(root.path());
    let (code, stdout, stderr) = run_cli(&[], &env);
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("missing command"));
    assert!(stderr.contains(USAGE));

    let (code, stdout, stderr) = run_cli(&args(&["--help"]), &env);
    assert_eq!(code, 0);
    assert!(stdout.contains("pki init"));
    assert!(stdout.contains("pki issue-client"));
    assert!(stderr.is_empty());

    let (code, stdout, stderr) = run_cli(&args(&["pki"]), &env);
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("missing pki command"));
    assert!(stderr.contains("pki <init|issue-client|publish-server>"));

    let (code, stdout, stderr) = run_cli(&args(&["pki", "--help"]), &env);
    assert_eq!(code, 0);
    assert!(stdout.contains("init"));
    assert!(stdout.contains("issue-client"));
    assert!(stderr.is_empty());

    let (code, stdout, stderr) = run_cli(&args(&["pki", "init", "--help"]), &env);
    assert_eq!(code, 0);
    assert!(stdout.contains("--ca-validity-days"));
    assert!(stdout.contains("--server-validity-days"));
    assert!(stderr.is_empty());

    let (code, stdout, stderr) = run_cli(&args(&["pki", "issue-client", "--help"]), &env);
    assert_eq!(code, 0);
    assert!(stdout.contains("--out DIR"));
    assert!(stderr.is_empty());

    let cases: [(&[&str], &str); 10] = [
        (&["bogus"], "unknown command"),
        (&["--bogus"], "unknown option"),
        (&["pki", "bogus"], "unknown pki command"),
        (&["pki", "init", "--bogus"], "unknown option"),
        (&["pki", "init", "extra"], "unexpected argument"),
        (&["pki", "init", "--hostname"], "requires a value"),
        (&["pki", "issue-client", "--out", "/tmp/x"], "missing client name"),
        (&["pki", "issue-client", "name"], "missing required option --out DIR"),
        (&["pki", "issue-client", "name", "--out"], "requires a value"),
        (
            &["pki", "issue-client", "name", "extra", "--out", "/tmp/x"],
            "unexpected argument",
        ),
    ];
    for (case, expected) in cases {
        let (code, stdout, stderr) = run_cli(&args(case), &env);
        assert_eq!(code, 2, "case={case:?}");
        assert!(stdout.is_empty(), "case={case:?}");
        assert!(stderr.contains(expected), "case={case:?} stderr={stderr}");
    }

    let (code, stdout, stderr) = run_cli(&args(&["pki", "issue-client", "", "--out", "/tmp/x"]), &env);
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("client name must not be empty"));
}
