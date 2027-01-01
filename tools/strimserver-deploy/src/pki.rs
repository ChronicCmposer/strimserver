use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use strimserver_openssl::{Certificate, Key, create_ca, issue_client_cert, issue_server_cert};
use zeroize::Zeroize;

use crate::Env;

pub const DEFAULT_HOSTNAME: &str = "strim.cmposer.cc";
pub const CA_COMMON_NAME: &str = "Strimserver Operator CA";
pub const DEFAULT_CA_VALIDITY_DAYS: u32 = 3650;
pub const DEFAULT_SERVER_VALIDITY_DAYS: u32 = 825;
pub const DEFAULT_CLIENT_VALIDITY_DAYS: u32 = 825;
pub const MAX_VALIDITY_DAYS: u32 = 36500;

pub(crate) const CA_CERT_FILE: &str = "ca.crt";
const CA_KEY_FILE: &str = "ca.key";
pub(crate) const SERVER_CERT_FILE: &str = "server.crt";
pub(crate) const SERVER_KEY_FILE: &str = "server.key";
pub(crate) const CLIENT_CERT_FILE: &str = "client.crt";
pub(crate) const CLIENT_KEY_FILE: &str = "client.key";

pub struct InitOptions {
    pub pki_dir: Option<PathBuf>,
    pub hostname: String,
    pub ca_validity_days: u32,
    pub server_validity_days: u32,
}

pub struct InitSummary {
    pub pki_dir: PathBuf,
    pub hostname: String,
    pub ca_validity_days: u32,
    pub server_validity_days: u32,
}

pub struct IssueClientOptions {
    pub name: String,
    pub out_dir: PathBuf,
    pub pki_dir: Option<PathBuf>,
}

pub struct IssueClientSummary {
    pub out_dir: PathBuf,
    pub name: String,
    pub validity_days: u32,
}

pub fn resolve_pki_dir(requested: Option<&Path>, env: &Env) -> Result<PathBuf, String> {
    if let Some(path) = requested {
        return Ok(path.to_path_buf());
    }
    if let Some(xdg) = env
        .xdg_config_home
        .as_ref()
        .filter(|value| !value.is_empty() && Path::new(value).is_absolute())
    {
        return Ok(PathBuf::from(xdg).join("strimserver").join("operator-pki"));
    }
    if let Some(home) = env.home.as_ref().filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(home)
            .join(".config")
            .join("strimserver")
            .join("operator-pki"));
    }
    Err(
        "cannot determine default PKI directory: set --pki-dir, XDG_CONFIG_HOME, or HOME"
            .to_owned(),
    )
}

pub fn init(options: InitOptions, env: &Env) -> Result<InitSummary, String> {
    let pki_dir = resolve_pki_dir(options.pki_dir.as_deref(), env)?;
    let ca_cert_path = pki_dir.join(CA_CERT_FILE);
    let ca_key_path = pki_dir.join(CA_KEY_FILE);
    let server_cert_path = pki_dir.join(SERVER_CERT_FILE);
    let server_key_path = pki_dir.join(SERVER_KEY_FILE);

    if entry_exists(&ca_cert_path) || entry_exists(&ca_key_path) {
        return Err(format!(
            "refusing to overwrite existing CA in {}",
            pki_dir.display()
        ));
    }
    if entry_exists(&server_cert_path) || entry_exists(&server_key_path) {
        return Err(format!(
            "refusing to overwrite existing server certificate in {}",
            pki_dir.display()
        ));
    }
    if options.server_validity_days > options.ca_validity_days {
        return Err(format!(
            "server validity days ({}) must not exceed CA validity days ({})",
            options.server_validity_days, options.ca_validity_days
        ));
    }

    ensure_private_dir(&pki_dir)?;

    let ca = create_ca(CA_COMMON_NAME, options.ca_validity_days)
        .map_err(|error| format!("failed to create CA: {error}"))?;
    let server = issue_server_cert(
        &ca.cert,
        &ca.key,
        &options.hostname,
        &[options.hostname.as_str()],
        options.server_validity_days,
    )
    .map_err(|error| format!("failed to issue server certificate: {error}"))?;

    let ca_key_pem = ca
        .key
        .to_pem()
        .map_err(|error| format!("failed to encode CA key: {error}"))?;
    let ca_cert_pem = ca
        .cert
        .to_pem()
        .map_err(|error| format!("failed to encode CA certificate: {error}"))?;
    let server_key_pem = server
        .key
        .to_pem()
        .map_err(|error| format!("failed to encode server key: {error}"))?;
    let server_cert_pem = server
        .cert
        .to_pem()
        .map_err(|error| format!("failed to encode server certificate: {error}"))?;

    let files: [(&Path, &[u8]); 4] = [
        (&ca_key_path, ca_key_pem.as_bytes()),
        (&ca_cert_path, ca_cert_pem.as_bytes()),
        (&server_key_path, server_key_pem.as_bytes()),
        (&server_cert_path, server_cert_pem.as_bytes()),
    ];
    write_private_files(&files)?;

    Ok(InitSummary {
        pki_dir,
        hostname: options.hostname,
        ca_validity_days: options.ca_validity_days,
        server_validity_days: options.server_validity_days,
    })
}

pub fn issue_client(
    options: IssueClientOptions,
    env: &Env,
) -> Result<IssueClientSummary, String> {
    let pki_dir = resolve_pki_dir(options.pki_dir.as_deref(), env)?;
    let ca_cert_path = pki_dir.join(CA_CERT_FILE);
    let ca_key_path = pki_dir.join(CA_KEY_FILE);
    let ca_cert_pem = read_pki_file(&ca_cert_path, "CA certificate")?;
    let mut ca_key_pem = read_pki_file(&ca_key_path, "CA key")?;
    let ca_key_result = Key::from_pem(&ca_key_pem)
        .map_err(|error| format!("failed to parse CA key {}: {error}", ca_key_path.display()));
    ca_key_pem.zeroize();
    let ca_key = ca_key_result?;
    let ca_cert = Certificate::from_pem(&ca_cert_pem).map_err(|error| {
        format!(
            "failed to parse CA certificate {}: {error}",
            ca_cert_path.display()
        )
    })?;

    let client = issue_client_cert(
        &ca_cert,
        &ca_key,
        &options.name,
        DEFAULT_CLIENT_VALIDITY_DAYS,
    )
    .map_err(|error| format!("failed to issue client certificate: {error}"))?;
    let client_key_pem = client
        .key
        .to_pem()
        .map_err(|error| format!("failed to encode client key: {error}"))?;
    let client_cert_pem = client
        .cert
        .to_pem()
        .map_err(|error| format!("failed to encode client certificate: {error}"))?;

    let out_dir = options.out_dir;
    ensure_private_dir(&out_dir)?;
    let client_cert_path = out_dir.join(CLIENT_CERT_FILE);
    let client_key_path = out_dir.join(CLIENT_KEY_FILE);
    let ca_cert_out_path = out_dir.join(CA_CERT_FILE);
    for path in [&client_cert_path, &client_key_path, &ca_cert_out_path] {
        if entry_exists(path) {
            return Err(format!(
                "refusing to overwrite existing file: {}",
                path.display()
            ));
        }
    }

    let files: [(&Path, &[u8]); 3] = [
        (&client_cert_path, client_cert_pem.as_bytes()),
        (&client_key_path, client_key_pem.as_bytes()),
        (&ca_cert_out_path, ca_cert_pem.as_slice()),
    ];
    write_private_files(&files)?;

    Ok(IssueClientSummary {
        out_dir,
        name: options.name,
        validity_days: DEFAULT_CLIENT_VALIDITY_DAYS,
    })
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(path)
        .map_err(|error| format!("failed to create directory {}: {error}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("failed to set permissions on {}: {error}", path.display()))
}

fn read_pki_file(path: &Path, label: &str) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("failed to read {label} {}: {error}", path.display()))
}

fn entry_exists(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => !matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        ),
    }
}

fn write_private_files(files: &[(&Path, &[u8])]) -> Result<(), String> {
    let mut written: Vec<&Path> = Vec::new();
    for (path, bytes) in files {
        if let Err(error) = write_private_file(path, bytes) {
            for created in written {
                let _ = fs::remove_file(created);
            }
            return Err(error);
        }
        written.push(path);
    }
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(format!(
                "refusing to overwrite existing file: {}",
                path.display()
            ));
        }
        Err(error) => {
            return Err(format!("failed to create {}: {error}", path.display()));
        }
    };
    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(format!("failed to write {}: {error}", path.display()));
    }
    if let Err(error) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(format!(
            "failed to set permissions on {}: {error}",
            path.display()
        ));
    }
    Ok(())
}
