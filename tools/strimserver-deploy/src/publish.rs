use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use libaws::{Context, ContextConfig, Provider, SsmClient};
use strimserver_openssl::{Certificate, Key};
use zeroize::Zeroizing;

use crate::pki::{CA_CERT_FILE, SERVER_CERT_FILE, SERVER_KEY_FILE, resolve_pki_dir};
use crate::Env;

pub const DEFAULT_PROFILE: &str = "strimserver";
pub const SERVER_CERT_PARAMETER: &str = "/strimserver/tls/server-cert";
pub const SERVER_KEY_PARAMETER: &str = "/strimserver/tls/server-key";
pub const CA_CERT_PARAMETER: &str = "/strimserver/tls/ca-cert";

const SECURE_STRING_TYPE: &str = "SecureString";
const ERR_NOT_FOUND: i32 = 2;
const ERR_ALREADY_EXISTS: i32 = 17;

#[derive(Debug, Clone, Default)]
pub struct PublishSettings {
    pub ssm_endpoint: Option<String>,
}

pub struct PublishOptions {
    pub pki_dir: Option<PathBuf>,
    pub profile: String,
    pub region: Option<String>,
    pub overwrite: bool,
}

pub struct PublishedParameter {
    pub name: String,
    pub version: i64,
}

pub struct PublishSummary {
    pub profile: String,
    pub region: String,
    pub parameters: Vec<PublishedParameter>,
}

struct ServerMaterial {
    server_cert: String,
    server_key: Zeroizing<String>,
    ca_cert: String,
}

pub fn publish_server(
    options: PublishOptions,
    env: &Env,
    settings: &PublishSettings,
) -> Result<PublishSummary, String> {
    let pki_dir = resolve_pki_dir(options.pki_dir.as_deref(), env)?;
    let material = load_material(&pki_dir)?;
    let region = resolve_region(options.region.as_deref(), env)?;
    let credentials_path = resolve_credentials_path(env)?;
    let credentials_str = require_credentials_file(&credentials_path)?;

    let provider = Provider::profile(credentials_str, &options.profile).map_err(|rc| {
        format!(
            "failed to configure AWS profile {} (rc {rc})",
            options.profile
        )
    })?;
    let mut config = ContextConfig::new().provider(provider).retry(1, 0, 5, 30);
    if let Some(endpoint) = settings.ssm_endpoint.as_deref() {
        config = config
            .endpoint_override(endpoint)
            .map_err(|rc| format!("invalid SSM endpoint override (rc {rc})"))?;
    }
    let ctx = Context::new(config)
        .map_err(|rc| format!("failed to create AWS context (rc {rc})"))?;
    let client = SsmClient::new(&ctx, &region)
        .map_err(|rc| format!("failed to create SSM client for region {region} (rc {rc})"))?;

    let parameters: [(&str, &str); 3] = [
        (SERVER_CERT_PARAMETER, material.server_cert.as_str()),
        (SERVER_KEY_PARAMETER, material.server_key.as_str()),
        (CA_CERT_PARAMETER, material.ca_cert.as_str()),
    ];

    let mut existing: Vec<&str> = Vec::new();
    for (name, _) in parameters {
        match client.get_parameter(name, false) {
            Ok(_) => existing.push(name),
            Err(rc) if rc == ERR_NOT_FOUND => {}
            Err(rc) => {
                return Err(format!(
                    "failed to read SSM parameter {name} in {region} with profile {} (rc {rc})",
                    options.profile
                ));
            }
        }
    }
    if !existing.is_empty() && !options.overwrite {
        return Err(format!(
            "refusing to overwrite existing SSM parameters in {region} \
             (pass --overwrite to replace): {}",
            existing.join(", ")
        ));
    }

    let mut published = Vec::with_capacity(parameters.len());
    for (name, value) in parameters {
        match client.put_parameter(name, value, SECURE_STRING_TYPE, options.overwrite) {
            Ok(result) => published.push(PublishedParameter {
                name: name.to_owned(),
                version: result.version,
            }),
            Err(rc) if rc == ERR_ALREADY_EXISTS => {
                return Err(format!(
                    "refusing to overwrite existing SSM parameter {name} in {region} \
                     (pass --overwrite to replace)"
                ));
            }
            Err(rc) => {
                return Err(format!(
                    "failed to publish SSM parameter {name} in {region} with profile {} (rc {rc})",
                    options.profile
                ));
            }
        }
    }

    Ok(PublishSummary {
        profile: options.profile,
        region,
        parameters: published,
    })
}

fn load_material(pki_dir: &Path) -> Result<ServerMaterial, String> {
    let server_cert_path = pki_dir.join(SERVER_CERT_FILE);
    let server_key_path = pki_dir.join(SERVER_KEY_FILE);
    let ca_cert_path = pki_dir.join(CA_CERT_FILE);
    let server_cert_pem = read_pem(&server_cert_path, "server certificate")?;
    let server_key_pem = Zeroizing::new(read_pem(&server_key_path, "server key")?);
    let ca_cert_pem = read_pem(&ca_cert_path, "CA certificate")?;

    let server_cert = Certificate::from_pem(server_cert_pem.as_bytes()).map_err(|error| {
        format!(
            "failed to parse server certificate {}: {error}",
            server_cert_path.display()
        )
    })?;
    let server_key = Key::from_pem(server_key_pem.as_bytes()).map_err(|error| {
        format!(
            "failed to parse server key {}: {error}",
            server_key_path.display()
        )
    })?;
    let ca_cert = Certificate::from_pem(ca_cert_pem.as_bytes()).map_err(|error| {
        format!(
            "failed to parse CA certificate {}: {error}",
            ca_cert_path.display()
        )
    })?;

    let matches = server_cert.matches_key(&server_key).map_err(|error| {
        format!(
            "failed to check server certificate {} against server key {}: {error}",
            server_cert_path.display(),
            server_key_path.display()
        )
    })?;
    if !matches {
        return Err(format!(
            "server certificate {} does not match server key {}",
            server_cert_path.display(),
            server_key_path.display()
        ));
    }

    let verified = server_cert.verify_chain(&ca_cert).map_err(|error| {
        format!(
            "failed to verify server certificate {} against CA certificate {}: {error}",
            server_cert_path.display(),
            ca_cert_path.display()
        )
    })?;
    if !verified {
        return Err(format!(
            "server certificate {} does not verify against CA certificate {}",
            server_cert_path.display(),
            ca_cert_path.display()
        ));
    }

    Ok(ServerMaterial {
        server_cert: server_cert_pem,
        server_key: server_key_pem,
        ca_cert: ca_cert_pem,
    })
}

fn read_pem(path: &Path, label: &str) -> Result<String, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("failed to read {label} {}: {error}", path.display()))?;
    String::from_utf8(bytes)
        .map_err(|_| format!("{label} {} is not valid UTF-8", path.display()))
}

fn resolve_region(requested: Option<&str>, env: &Env) -> Result<String, String> {
    if let Some(region) = requested {
        return Ok(region.to_owned());
    }
    if let Some(region) = env_text(env.aws_region.as_deref()) {
        return Ok(region.to_owned());
    }
    if let Some(region) = env_text(env.aws_default_region.as_deref()) {
        return Ok(region.to_owned());
    }
    Err("no AWS region configured: set --region, AWS_REGION, or AWS_DEFAULT_REGION".to_owned())
}

fn env_text(value: Option<&OsStr>) -> Option<&str> {
    value?.to_str().filter(|text| !text.is_empty())
}

fn resolve_credentials_path(env: &Env) -> Result<PathBuf, String> {
    if let Some(path) = env
        .aws_shared_credentials_file
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        return Ok(PathBuf::from(path));
    }
    if let Some(home) = env.home.as_ref().filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(home).join(".aws").join("credentials"));
    }
    Err(
        "cannot determine AWS credentials file: set AWS_SHARED_CREDENTIALS_FILE or HOME"
            .to_owned(),
    )
}

fn require_credentials_file(path: &Path) -> Result<&str, String> {
    let metadata = fs::metadata(path).map_err(|error| {
        format!(
            "failed to access AWS credentials file {}: {error}",
            path.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "AWS credentials file {} is not a regular file",
            path.display()
        ));
    }
    path.to_str().ok_or_else(|| {
        format!(
            "AWS credentials file path is not valid UTF-8: {}",
            path.display()
        )
    })
}
