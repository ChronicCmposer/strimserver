use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use strimserver_openssl::{
    Certificate, Eku, Key, Pem, create_ca, issue_client_cert, issue_server_cert,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "strimserver-openssl-{label}-{}-{id}",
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

fn write_pem(dir: &TempDir, name: &str, pem: &Pem) {
    fs::write(dir.path().join(name), pem.as_bytes()).expect("write PEM file");
}

fn read_pem(dir: &TempDir, name: &str) -> Vec<u8> {
    fs::read(dir.path().join(name)).expect("read PEM file")
}

#[test]
fn ca_server_client_round_trip() {
    let dir = TempDir::new("round-trip");
    let ca = create_ca("Strimserver Test CA", 365).expect("create CA");
    let ca_key_pem = ca.key.to_pem().expect("encode CA key");
    let ca_cert_pem = ca.cert.to_pem().expect("encode CA cert");
    assert!(ca_key_pem.as_str().contains("PRIVATE KEY"));
    assert!(ca_cert_pem.as_str().contains("BEGIN CERTIFICATE"));
    assert_eq!(format!("{:?}", ca_key_pem), "Pem(REDACTED)");
    assert_eq!(format!("{:?}", ca.key), "Key(REDACTED)");
    assert_eq!(format!("{:?}", ca.cert), "Certificate");
    write_pem(&dir, "ca.key", &ca_key_pem);
    write_pem(&dir, "ca.crt", &ca_cert_pem);

    let loaded_ca_key = Key::from_pem(&read_pem(&dir, "ca.key")).expect("load CA key");
    let loaded_ca_cert =
        Certificate::from_pem(&read_pem(&dir, "ca.crt")).expect("load CA cert");
    assert_eq!(
        loaded_ca_cert.common_name().expect("CA common name"),
        "Strimserver Test CA"
    );
    assert!(loaded_ca_cert.matches_key(&loaded_ca_key).expect("CA match"));
    assert!(!loaded_ca_cert.has_eku(Eku::ServerAuth).expect("CA server EKU"));
    assert!(!loaded_ca_cert.has_eku(Eku::ClientAuth).expect("CA client EKU"));

    let server = issue_server_cert(
        &loaded_ca_cert,
        &loaded_ca_key,
        "strim.test.local",
        &["strim.test.local", "alt.test.local"],
        30,
    )
    .expect("issue server certificate");
    let client = issue_client_cert(&loaded_ca_cert, &loaded_ca_key, "streamer-mac", 30)
        .expect("issue client certificate");
    write_pem(&dir, "server.key", &server.key.to_pem().expect("encode server key"));
    write_pem(&dir, "server.crt", &server.cert.to_pem().expect("encode server cert"));
    write_pem(&dir, "client.key", &client.key.to_pem().expect("encode client key"));
    write_pem(&dir, "client.crt", &client.cert.to_pem().expect("encode client cert"));

    let loaded_server_key =
        Key::from_pem(&read_pem(&dir, "server.key")).expect("load server key");
    let loaded_server_cert =
        Certificate::from_pem(&read_pem(&dir, "server.crt")).expect("load server cert");
    let loaded_client_key =
        Key::from_pem(&read_pem(&dir, "client.key")).expect("load client key");
    let loaded_client_cert =
        Certificate::from_pem(&read_pem(&dir, "client.crt")).expect("load client cert");

    assert_eq!(
        loaded_server_cert.common_name().expect("server common name"),
        "strim.test.local"
    );
    assert_eq!(
        loaded_client_cert.common_name().expect("client common name"),
        "streamer-mac"
    );
    assert!(loaded_server_cert.verify_chain(&loaded_ca_cert).expect("server chain"));
    assert!(loaded_client_cert.verify_chain(&loaded_ca_cert).expect("client chain"));
    assert!(loaded_server_cert.has_eku(Eku::ServerAuth).expect("server EKU"));
    assert!(!loaded_server_cert.has_eku(Eku::ClientAuth).expect("server EKU"));
    assert!(loaded_client_cert.has_eku(Eku::ClientAuth).expect("client EKU"));
    assert!(!loaded_client_cert.has_eku(Eku::ServerAuth).expect("client EKU"));
    assert!(loaded_server_cert.matches_key(&loaded_server_key).expect("server match"));
    assert!(loaded_client_cert.matches_key(&loaded_client_key).expect("client match"));
    assert!(!loaded_server_cert.matches_key(&loaded_client_key).expect("mismatch"));
    assert!(!loaded_client_cert.matches_key(&loaded_server_key).expect("mismatch"));

    let other_ca = create_ca("Other Test CA", 365).expect("create other CA");
    assert!(!loaded_server_cert.verify_chain(&other_ca.cert).expect("untrusted CA"));
    assert!(!loaded_client_cert.verify_chain(&other_ca.cert).expect("untrusted CA"));
    assert!(!format!("{:?}", server).contains("PRIVATE KEY"));
    assert!(!format!("{:?}", client).contains("PRIVATE KEY"));
}

#[test]
fn errors_and_mismatches() {
    let ca = create_ca("Test CA", 365).expect("create CA");
    let other = create_ca("Other CA", 365).expect("create other CA");
    let ca_key_pem = ca.key.to_pem().expect("encode CA key");
    let ca_cert_pem = ca.cert.to_pem().expect("encode CA cert");

    assert!(create_ca("", 365).is_err());
    assert!(create_ca("Test CA", 0).is_err());
    assert!(create_ca("Test CA", 36501).is_err());
    assert!(create_ca("Test\0CA", 365).is_err());

    let parse_error = Key::from_pem(b"garbage").expect_err("reject invalid key PEM");
    assert!(!parse_error.message().is_empty());
    assert!(!parse_error.to_string().contains("garbage"));
    assert!(Key::from_pem(b"").is_err());
    assert!(Certificate::from_pem(b"garbage").is_err());
    assert!(Certificate::from_pem(b"").is_err());
    assert!(Key::from_pem(ca_cert_pem.as_bytes()).is_err());
    assert!(Certificate::from_pem(ca_key_pem.as_bytes()).is_err());
    let malformed_key = Key::from_pem(
        b"-----BEGIN PRIVATE KEY-----\nmalformed\n-----END PRIVATE KEY-----\n",
    )
    .expect_err("reject malformed key PEM");
    assert!(!malformed_key.message().contains("BEGIN PRIVATE KEY"));

    assert!(issue_server_cert(&ca.cert, &ca.key, "strim.test.local", &[], 30).is_err());
    assert!(
        issue_server_cert(
            &ca.cert,
            &ca.key,
            "strim.test.local",
            &["bad name"],
            30
        )
        .is_err()
    );
    assert!(
        issue_server_cert(
            &ca.cert,
            &ca.key,
            "",
            &["strim.test.local"],
            30
        )
        .is_err()
    );
    assert!(
        issue_server_cert(
            &ca.cert,
            &other.key,
            "strim.test.local",
            &["strim.test.local"],
            30
        )
        .is_err()
    );
    assert!(issue_client_cert(&ca.cert, &other.key, "client", 30).is_err());
    assert!(issue_client_cert(&ca.cert, &ca.key, "client", 0).is_err());

    let client = issue_client_cert(&ca.cert, &ca.key, "client", 30).expect("issue client");
    assert!(
        issue_server_cert(
            &client.cert,
            &client.key,
            "strim.test.local",
            &["strim.test.local"],
            30
        )
        .is_err()
    );
    assert!(!client.cert.matches_key(&ca.key).expect("mismatched key"));
    assert!(!client.cert.verify_chain(&other.cert).expect("untrusted CA"));
}
