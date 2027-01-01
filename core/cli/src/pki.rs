use std::env;
use std::fmt::Display;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const PKI_DIR_ENV: &str = "STRIMSERVER_PKI_DIR";
pub const CLIENT_CERT_FILE: &str = "client.crt";
pub const CLIENT_KEY_FILE: &str = "client.key";
pub const CA_CERT_FILE: &str = "ca.crt";

const PEM_MARKER: &[u8] = b"-----BEGIN ";
const PEM_SNIFF_BYTES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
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
    override_dir: Option<&Path>,
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(dir) = override_dir {
        if dir.as_os_str().is_empty() {
            return Err(format!("{PKI_DIR_ENV} is empty"));
        }
        return Ok(dir.to_path_buf());
    }
    if let Some(xdg) = xdg_config_home {
        if !xdg.as_os_str().is_empty() {
            return Ok(xdg.join("strimserver").join("pki"));
        }
    }
    if let Some(home) = home {
        if !home.as_os_str().is_empty() {
            return Ok(home.join(".config").join("strimserver").join("pki"));
        }
    }
    Err("cannot resolve client PKI directory: set XDG_CONFIG_HOME or HOME".to_owned())
}

fn system_pki_dir() -> Result<PathBuf, String> {
    let override_dir = env::var_os(PKI_DIR_ENV).map(PathBuf::from);
    let xdg = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let home = env::var_os("HOME").map(PathBuf::from);
    resolve_pki_dir(override_dir.as_deref(), xdg.as_deref(), home.as_deref())
}

pub fn load_pki_paths(override_dir: Option<&Path>) -> Result<PkiPaths, String> {
    let dir = match override_dir {
        Some(dir) => resolve_pki_dir(Some(dir), None, None)?,
        None => system_pki_dir()?,
    };
    let paths = PkiPaths::in_dir(&dir);
    validate_pki(&paths)?;
    Ok(paths)
}

pub fn validate_pki(paths: &PkiPaths) -> Result<(), String> {
    validate_pem_file("certificate", &paths.cert)?;
    validate_pem_file("key", &paths.key)?;
    validate_pem_file("CA", &paths.ca)
}

fn validate_pem_file(label: &str, path: &Path) -> Result<(), String> {
    let mut file = File::open(path).map_err(|error| unreadable(label, path, &error))?;
    let mut header = [0u8; PEM_SNIFF_BYTES];
    let read = file
        .read(&mut header)
        .map_err(|error| unreadable(label, path, &error))?;
    let sniffed = &header[..read];
    let is_pem = sniffed
        .windows(PEM_MARKER.len())
        .any(|window| window == PEM_MARKER);
    if !is_pem {
        return Err(format!(
            "client {label} file is not PEM data: {}",
            path.display()
        ));
    }
    Ok(())
}

fn unreadable(label: &str, path: &Path, error: &impl Display) -> String {
    format!(
        "client {label} file is missing or unreadable: {} ({error})",
        path.display()
    )
}
