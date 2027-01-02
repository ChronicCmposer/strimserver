use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use strimserver_cli::pki::{
    CA_CERT_FILE, CLIENT_CERT_FILE, CLIENT_KEY_FILE, PKI_DIR_ENV, PkiPaths, load_pki_paths,
    resolve_pki_dir, validate_pki,
};

const CERT_PEM: &str = "-----BEGIN CERTIFICATE-----\nZmFrZQ==\n-----END CERTIFICATE-----\n";
const KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nZmFrZQ==\n-----END PRIVATE KEY-----\n";

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "strimserver-cli-pki-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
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

fn write_pki(dir: &Path, cert: &str, key: &str, ca: &str) -> PkiPaths {
    fs::write(dir.join(CLIENT_CERT_FILE), cert).expect("write cert");
    fs::write(dir.join(CLIENT_KEY_FILE), key).expect("write key");
    fs::write(dir.join(CA_CERT_FILE), ca).expect("write ca");
    PkiPaths::in_dir(dir)
}

#[test]
fn pki_constants_match_shared_conventions() {
    assert_eq!(PKI_DIR_ENV, "STRIMSERVER_PKI_DIR");
    assert_eq!(CLIENT_CERT_FILE, "client.crt");
    assert_eq!(CLIENT_KEY_FILE, "client.key");
    assert_eq!(CA_CERT_FILE, "ca.crt");
}

#[test]
fn pki_paths_use_fixed_names() {
    let paths = PkiPaths::in_dir(Path::new("/tmp/pki"));
    assert_eq!(paths.cert, PathBuf::from("/tmp/pki/client.crt"));
    assert_eq!(paths.key, PathBuf::from("/tmp/pki/client.key"));
    assert_eq!(paths.ca, PathBuf::from("/tmp/pki/ca.crt"));
}

#[test]
fn pki_dir_prefers_override_then_xdg_then_home() {
    let override_dir = resolve_pki_dir(
        Some(Path::new("/tmp/override")),
        Some(Path::new("/tmp/xdg")),
        Some(Path::new("/home/user")),
    )
    .expect("override dir");
    assert_eq!(override_dir, PathBuf::from("/tmp/override"));

    let xdg_dir = resolve_pki_dir(None, Some(Path::new("/tmp/xdg")), Some(Path::new("/home/user")))
        .expect("xdg dir");
    assert_eq!(xdg_dir, PathBuf::from("/tmp/xdg/strimserver/pki"));

    let home_dir = resolve_pki_dir(None, None, Some(Path::new("/home/user"))).expect("home dir");
    assert_eq!(home_dir, PathBuf::from("/home/user/.config/strimserver/pki"));
}

#[test]
fn pki_dir_skips_empty_xdg_and_rejects_empty_override() {
    let home_dir = resolve_pki_dir(None, Some(Path::new("")), Some(Path::new("/home/user")))
        .expect("empty xdg falls back to home");
    assert_eq!(home_dir, PathBuf::from("/home/user/.config/strimserver/pki"));

    let error = resolve_pki_dir(Some(Path::new("")), Some(Path::new("/tmp/xdg")), None)
        .expect_err("empty override rejected");
    assert!(error.contains(PKI_DIR_ENV), "{error}");

    let missing = resolve_pki_dir(None, None, None).expect_err("no env rejected");
    assert!(missing.contains("XDG_CONFIG_HOME"), "{missing}");
    assert!(missing.contains("HOME"), "{missing}");
}

#[test]
fn valid_pki_files_pass_validation() {
    let temp = TempDir::new("valid");
    let paths = write_pki(temp.path(), CERT_PEM, KEY_PEM, CERT_PEM);
    validate_pki(&paths).expect("valid pki");
}

#[test]
fn missing_pki_files_are_reported_per_file() {
    let temp = TempDir::new("missing");
    let dir = temp.path();

    let paths = write_pki(dir, CERT_PEM, KEY_PEM, CERT_PEM);
    fs::remove_file(&paths.cert).expect("remove cert");
    let error = validate_pki(&paths).expect_err("missing cert");
    assert!(error.contains("client certificate file is missing or unreadable"), "{error}");
    assert!(error.contains("client.crt"), "{error}");

    let paths = write_pki(dir, CERT_PEM, KEY_PEM, CERT_PEM);
    fs::remove_file(&paths.key).expect("remove key");
    let error = validate_pki(&paths).expect_err("missing key");
    assert!(error.contains("client key file is missing or unreadable"), "{error}");
    assert!(error.contains("client.key"), "{error}");

    let paths = write_pki(dir, CERT_PEM, KEY_PEM, CERT_PEM);
    fs::remove_file(&paths.ca).expect("remove ca");
    let error = validate_pki(&paths).expect_err("missing ca");
    assert!(error.contains("client CA file is missing or unreadable"), "{error}");
    assert!(error.contains("ca.crt"), "{error}");
}

#[test]
fn non_pem_files_are_rejected_without_echoing_key_material() {
    let temp = TempDir::new("non-pem");
    let paths = write_pki(
        temp.path(),
        CERT_PEM,
        "SECRET-KEY-MATERIAL-9f3a2b\n",
        CERT_PEM,
    );
    let error = validate_pki(&paths).expect_err("non-pem key");
    assert!(error.contains("client key file is not PEM data"), "{error}");
    assert!(error.contains("client.key"), "{error}");
    assert!(!error.contains("SECRET-KEY-MATERIAL"), "{error}");

    let paths = write_pki(temp.path(), "not a certificate\n", KEY_PEM, CERT_PEM);
    let error = validate_pki(&paths).expect_err("non-pem cert");
    assert!(error.contains("client certificate file is not PEM data"), "{error}");

    let paths = write_pki(temp.path(), CERT_PEM, KEY_PEM, "not a ca\n");
    let error = validate_pki(&paths).expect_err("non-pem ca");
    assert!(error.contains("client CA file is not PEM data"), "{error}");
}

#[test]
fn directory_in_place_of_file_is_unreadable() {
    let temp = TempDir::new("directory");
    let paths = write_pki(temp.path(), CERT_PEM, KEY_PEM, CERT_PEM);
    fs::remove_file(&paths.key).expect("remove key");
    fs::create_dir(&paths.key).expect("create key directory");
    let error = validate_pki(&paths).expect_err("directory key");
    assert!(error.contains("client key file is missing or unreadable"), "{error}");
}

#[test]
fn empty_files_are_not_pem() {
    let temp = TempDir::new("empty");
    let paths = write_pki(temp.path(), "", KEY_PEM, CERT_PEM);
    let error = validate_pki(&paths).expect_err("empty cert");
    assert!(error.contains("client certificate file is not PEM data"), "{error}");
}

#[test]
fn load_pki_paths_uses_override_directory() {
    let temp = TempDir::new("override");
    write_pki(temp.path(), CERT_PEM, KEY_PEM, CERT_PEM);
    let paths = load_pki_paths(Some(temp.path())).expect("override paths");
    assert_eq!(paths, PkiPaths::in_dir(temp.path()));
}

#[test]
fn load_pki_paths_reports_empty_override_and_missing_files() {
    let error = load_pki_paths(Some(Path::new(""))).expect_err("empty override");
    assert!(error.contains(PKI_DIR_ENV), "{error}");

    let temp = TempDir::new("override-missing");
    let error = load_pki_paths(Some(temp.path())).expect_err("missing files");
    assert!(error.contains("client certificate file is missing or unreadable"), "{error}");
}
