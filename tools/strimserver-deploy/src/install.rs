use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};
use strimserver_obs_config::config::{StreamerConfig, fill_missing_keys};
use strimserver_openssl::{Certificate, Eku, Key};
use zeroize::Zeroizing;

use crate::Env;
use crate::macho;
use crate::restart::RestartSettings;
use crate::pki::{CA_CERT_FILE, CLIENT_CERT_FILE, CLIENT_KEY_FILE};

pub const STREAMER_CONFIG_FILE: &str = "streamer.json";
pub const OBS_PLUGIN_BUNDLE: &str = "strimserver-output.plugin";
pub const STREAMDECK_PLUGIN_BUNDLE: &str = "cc.cmposer.strimserver.sdPlugin";
pub const OLD_STREAMDECK_PLUGIN_BUNDLE: &str = "com.chroniccmposer.strimserver.sdPlugin";
pub const OLD_STREAMDECK_PLUGIN_ID: &str = "com.chroniccmposer.strimserver";
pub const NEW_STREAMDECK_PLUGIN_ID: &str = "cc.cmposer.strimserver";
pub const LEGACY_LAUNCH_AGENT: &str = "com.chroniccmposer.strimserver.streamdeck.plist";
pub const LEGACY_WRAPPER: &str = "launch-streamdeck.zsh";
pub const LEGACY_ENV_FILE: &str = "local-encoder.env";
pub const LEGACY_HOME_ENV_FILE: &str = ".strimserver-local-encoder.env";
const STREAMDECK_DIR: &str = "com.elgato.StreamDeck";
const STREAMDECK_PROFILE_DIRS: [&str; 3] = ["ProfilesV3", "ProfilesV2", "Profiles"];

#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    pub pki_dir: Option<PathBuf>,
    pub host: Option<String>,
}

#[derive(Debug, Clone)]
pub struct InstallSettings {
    pub macos: bool,
    pub arch: Option<String>,
    pub app_support_dir: Option<PathBuf>,
    pub system_bin_dir: Option<PathBuf>,
    pub source_root: Option<PathBuf>,
    pub restart: RestartSettings,
}

impl Default for InstallSettings {
    fn default() -> Self {
        Self {
            macos: cfg!(target_os = "macos"),
            arch: Some(std::env::consts::ARCH.to_owned()),
            app_support_dir: None,
            system_bin_dir: None,
            source_root: None,
            restart: RestartSettings::default(),
        }
    }
}

pub struct InstallSummary {
    pub config_path: PathBuf,
    pub pki_dir: PathBuf,
    pub pki_installed: bool,
    pub config_created: bool,
    pub config_updated: bool,
    pub added_config_keys: Vec<String>,
    pub legacy_host_migrated: Option<String>,
    pub obs_plugin_path: PathBuf,
    pub streamdeck_plugin_path: PathBuf,
    pub removed_artifacts: Vec<PathBuf>,
    pub migrated_profiles: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

struct ClientPkiMaterial {
    cert: Vec<u8>,
    key: Zeroizing<Vec<u8>>,
    ca: Vec<u8>,
}

struct LegacyHost {
    value: Option<String>,
    warnings: Vec<String>,
}

struct ConfigPlan {
    rendered: Option<Vec<u8>>,
    created: bool,
    updated: bool,
    added_keys: Vec<String>,
    legacy_host: Option<String>,
}

struct ProfileMigration {
    migrated: Vec<PathBuf>,
    warnings: Vec<String>,
}

pub fn install(
    options: InstallOptions,
    env: &Env,
    settings: &InstallSettings,
) -> Result<InstallSummary, String> {
    validate_platform(settings)?;

    let home = resolve_home(env)?;
    let config_dir = resolve_config_dir(env, &home);
    let pki_dir = config_dir.join("pki");
    let app_support = settings
        .app_support_dir
        .clone()
        .unwrap_or_else(|| home.join("Library").join("Application Support"));
    let system_bin = settings
        .system_bin_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("/usr/local/bin"));
    let source_root = match settings.source_root.as_ref() {
        Some(path) => path.clone(),
        None => default_source_root()?,
    };

    let source_pki_dir = options.pki_dir.clone().unwrap_or_else(|| pki_dir.clone());
    let pki_material = load_client_pki(&source_pki_dir)?;

    let source_obs = source_root.join(OBS_PLUGIN_BUNDLE);
    if !source_obs.is_dir() {
        return Err(format!(
            "missing OBS plugin bundle in deployment directory: {}",
            source_obs.display()
        ));
    }
    verify_obs_bundle(&source_obs)?;
    let source_streamdeck = source_root.join(STREAMDECK_PLUGIN_BUNDLE);
    if !source_streamdeck.is_dir() {
        return Err(format!(
            "missing Stream Deck plugin bundle in deployment directory: {}",
            source_streamdeck.display()
        ));
    }

    let legacy_env_paths = legacy_env_paths(&home);
    let legacy = read_legacy_host(&legacy_env_paths);
    let config_path = config_dir.join(STREAMER_CONFIG_FILE);
    let config_plan = plan_config(&config_path, &legacy, options.host.as_deref())?;

    ensure_private_dir(&config_dir)?;
    ensure_private_dir(&pki_dir)?;
    let pki_installed = if source_pki_dir != pki_dir {
        write_pki_files(&pki_dir, &pki_material)?
    } else {
        ensure_pki_modes(&pki_dir)?;
        false
    };
    apply_config(&config_path, &config_plan)?;

    let obs_target = app_support
        .join("obs-studio")
        .join("plugins")
        .join(OBS_PLUGIN_BUNDLE);
    install_bundle(&source_obs, &obs_target)?;
    strip_quarantine(&obs_target)?;

    let streamdeck_plugins = app_support.join(STREAMDECK_DIR).join("Plugins");
    let old_bundle = streamdeck_plugins.join(OLD_STREAMDECK_PLUGIN_BUNDLE);
    let streamdeck_target = streamdeck_plugins.join(STREAMDECK_PLUGIN_BUNDLE);
    let mut removed_artifacts = Vec::new();
    if remove_path_if_exists(&old_bundle)? {
        removed_artifacts.push(old_bundle);
    }
    install_bundle(&source_streamdeck, &streamdeck_target)?;
    strip_quarantine(&streamdeck_target)?;

    for path in retire_paths(&home, &system_bin, &legacy_env_paths) {
        if remove_path_if_exists(&path)? {
            removed_artifacts.push(path);
        }
    }
    remove_empty_legacy_dir(&home);

    let profile_migration = migrate_profiles(&app_support);
    let mut warnings = legacy.warnings;
    warnings.extend(profile_migration.warnings);

    Ok(InstallSummary {
        config_path,
        pki_dir,
        pki_installed,
        config_created: config_plan.created,
        config_updated: config_plan.updated,
        added_config_keys: config_plan.added_keys,
        legacy_host_migrated: config_plan.legacy_host,
        obs_plugin_path: obs_target,
        streamdeck_plugin_path: streamdeck_target,
        removed_artifacts,
        migrated_profiles: profile_migration.migrated,
        warnings,
    })
}

fn validate_platform(settings: &InstallSettings) -> Result<(), String> {
    if !settings.macos {
        return Err("install is only supported on macOS".to_owned());
    }
    let arch = settings
        .arch
        .as_deref()
        .unwrap_or(std::env::consts::ARCH);
    if !matches!(arch, "aarch64" | "arm64") {
        return Err(format!(
            "install is only supported on arm64 macOS (detected architecture: {arch})"
        ));
    }
    Ok(())
}

fn verify_obs_bundle(bundle: &Path) -> Result<(), String> {
    let plist_path = bundle.join("Contents").join("Info.plist");
    let plist = fs::read_to_string(&plist_path).map_err(|error| {
        format!(
            "failed to read OBS plugin Info.plist {}: {error}",
            plist_path.display()
        )
    })?;
    for required in [
        "<key>CFBundleExecutable</key>",
        "<string>strimserver-output</string>",
        "<string>cc.cmposer.strimserver.output</string>",
        "<string>BNDL</string>",
    ] {
        if !plist.contains(required) {
            return Err(format!(
                "OBS plugin bundle {} has an incompatible Info.plist: missing {}",
                bundle.display(),
                required
            ));
        }
    }
    let binary = bundle
        .join("Contents")
        .join("MacOS")
        .join("strimserver-output");
    macho::verify_arm64(&binary, macho::FILETYPE_BUNDLE, "OBS plugin binary")?;
    Ok(())
}

pub fn quarantine_args(path: &Path) -> Vec<String> {
    vec![
        "-dr".to_owned(),
        "com.apple.quarantine".to_owned(),
        path.display().to_string(),
    ]
}

#[cfg(target_os = "macos")]
fn strip_quarantine(path: &Path) -> Result<(), String> {
    let output = std::process::Command::new("/usr/bin/xattr")
        .args(quarantine_args(path))
        .output()
        .map_err(|error| format!("failed to strip quarantine attributes from {}: {error}", path.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "failed to strip quarantine attributes from {}: {}",
            path.display(),
            stderr.trim()
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn strip_quarantine(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn resolve_home(env: &Env) -> Result<PathBuf, String> {
    env.home
        .as_ref()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "cannot determine home directory: set HOME".to_owned())
}

fn resolve_config_dir(env: &Env, home: &Path) -> PathBuf {
    if let Some(xdg) = env
        .xdg_config_home
        .as_ref()
        .filter(|value| !value.is_empty() && Path::new(value).is_absolute())
    {
        return PathBuf::from(xdg).join("strimserver");
    }
    home.join(".config").join("strimserver")
}

fn default_source_root() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("failed to determine executable path: {error}"))?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "executable path has no parent directory".to_owned())
}

fn load_client_pki(dir: &Path) -> Result<ClientPkiMaterial, String> {
    let cert_path = dir.join(CLIENT_CERT_FILE);
    let key_path = dir.join(CLIENT_KEY_FILE);
    let ca_path = dir.join(CA_CERT_FILE);
    let cert = fs::read(&cert_path)
        .map_err(|error| format!("failed to read client certificate {}: {error}", cert_path.display()))?;
    let key = Zeroizing::new(
        fs::read(&key_path).map_err(|error| {
            format!("failed to read client key {}: {error}", key_path.display())
        })?,
    );
    let ca = fs::read(&ca_path)
        .map_err(|error| format!("failed to read CA certificate {}: {error}", ca_path.display()))?;

    let cert_object = Certificate::from_pem(&cert).map_err(|error| {
        format!(
            "failed to parse client certificate {}: {error}",
            cert_path.display()
        )
    })?;
    let key_object = Key::from_pem(&key).map_err(|error| {
        format!("failed to parse client key {}: {error}", key_path.display())
    })?;
    let ca_object = Certificate::from_pem(&ca).map_err(|error| {
        format!(
            "failed to parse CA certificate {}: {error}",
            ca_path.display()
        )
    })?;
    let matches = cert_object.matches_key(&key_object).map_err(|error| {
        format!(
            "failed to check client certificate {} against client key {}: {error}",
            cert_path.display(),
            key_path.display()
        )
    })?;
    if !matches {
        return Err(format!(
            "client certificate {} does not match client key {}",
            cert_path.display(),
            key_path.display()
        ));
    }
    let verified = cert_object.verify_chain(&ca_object).map_err(|error| {
        format!(
            "failed to verify client certificate {} against CA certificate {}: {error}",
            cert_path.display(),
            ca_path.display()
        )
    })?;
    if !verified {
        return Err(format!(
            "client certificate {} does not verify against CA certificate {}",
            cert_path.display(),
            ca_path.display()
        ));
    }
    let client_auth = cert_object.has_eku(Eku::ClientAuth).map_err(|error| {
        format!(
            "failed to check clientAuth extended key usage on {}: {error}",
            cert_path.display()
        )
    })?;
    if !client_auth {
        return Err(format!(
            "client certificate {} is missing clientAuth extended key usage",
            cert_path.display()
        ));
    }
    Ok(ClientPkiMaterial { cert, key, ca })
}

fn write_pki_files(target_dir: &Path, material: &ClientPkiMaterial) -> Result<bool, String> {
    let files: [(&str, &[u8]); 3] = [
        (CLIENT_CERT_FILE, material.cert.as_slice()),
        (CLIENT_KEY_FILE, material.key.as_slice()),
        (CA_CERT_FILE, material.ca.as_slice()),
    ];
    let mut changed = false;
    for (name, bytes) in files {
        let path = target_dir.join(name);
        if existing_bytes_equal(&path, bytes)? {
            set_file_mode(&path, 0o600)?;
            continue;
        }
        atomic_write(&path, bytes, 0o600)?;
        changed = true;
    }
    Ok(changed)
}

fn ensure_pki_modes(pki_dir: &Path) -> Result<(), String> {
    for name in [CLIENT_CERT_FILE, CLIENT_KEY_FILE, CA_CERT_FILE] {
        let path = pki_dir.join(name);
        if entry_exists(&path)? {
            set_file_mode(&path, 0o600)?;
        }
    }
    Ok(())
}

fn legacy_env_paths(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".config").join("local-encoder").join(LEGACY_ENV_FILE),
        home.join(LEGACY_HOME_ENV_FILE),
    ]
}

fn retire_paths(home: &Path, system_bin: &Path, legacy_env_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = vec![
        home.join("Library")
            .join("LaunchAgents")
            .join(LEGACY_LAUNCH_AGENT),
        system_bin.join(LEGACY_WRAPPER),
    ];
    paths.extend(legacy_env_paths.iter().cloned());
    paths
}

fn read_legacy_host(paths: &[PathBuf]) -> LegacyHost {
    let mut warnings = Vec::new();
    for path in paths {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => {
                warnings.push(format!(
                    "warning: could not read legacy env file {}: {error}",
                    path.display()
                ));
                continue;
            }
        };
        let mut host_value = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(value) = trimmed.strip_prefix("STRIMSERVER_HOST=") {
                host_value = Some(value.trim().trim_matches('"').trim_matches('\'').to_owned());
            }
        }
        let Some(host_value) = host_value else {
            continue;
        };
        if host_value.is_empty() {
            continue;
        }
        if is_valid_hostname(&host_value) {
            return LegacyHost {
                value: Some(host_value),
                warnings,
            };
        }
        warnings.push(format!(
            "warning: ignoring invalid STRIMSERVER_HOST in {}",
            path.display()
        ));
    }
    LegacyHost {
        value: None,
        warnings,
    }
}

fn is_valid_hostname(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    value.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.as_bytes().first().is_some_and(|byte| byte.is_ascii_alphanumeric())
            && label.as_bytes().last().is_some_and(|byte| byte.is_ascii_alphanumeric())
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn plan_config(
    path: &Path,
    legacy: &LegacyHost,
    requested_host: Option<&str>,
) -> Result<ConfigPlan, String> {
    if let Some(host) = requested_host {
        if !is_valid_hostname(host) {
            return Err(format!(
                "invalid --host value: {host} (must be a bare hostname)"
            ));
        }
    }
    let existing = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            None
        }
        Err(error) => {
            return Err(format!("failed to read {}: {error}", path.display()));
        }
    };
    let file_exists = existing.is_some();
    let mut value = match existing {
        Some(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|_| format!("{} is not valid UTF-8", path.display()))?;
            serde_json::from_str::<Value>(&text)
                .map_err(|error| format!("invalid streamer.json {}: {error}", path.display()))?
        }
        None => Value::Object(Map::new()),
    };
    let existing_host = value
        .get("server")
        .and_then(Value::as_object)
        .and_then(|server| server.get("host"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_owned);
    let mut legacy_host = None;
    if existing_host.is_none() {
        let selected_host = match (requested_host, file_exists) {
            (Some(host), _) => Some(host.to_owned()),
            (None, false) => match legacy.value.as_deref() {
                Some(host) => {
                    legacy_host = Some(host.to_owned());
                    Some(host.to_owned())
                }
                None => None,
            },
            (None, true) => None,
        };
        let Some(host) = selected_host else {
            return Err(format!(
                "server.host is required: pass --host HOST, provide a valid STRIMSERVER_HOST in a legacy env file, or set server.host in {}",
                path.display()
            ));
        };
        let root = value.as_object_mut().ok_or_else(|| {
            format!(
                "invalid streamer.json {}: config root must be a JSON object",
                path.display()
            )
        })?;
        let server_value = root
            .entry("server".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let server = server_value.as_object_mut().ok_or_else(|| {
            format!(
                "invalid streamer.json {}: server must be a JSON object",
                path.display()
            )
        })?;
        server.insert("host".to_owned(), Value::String(host));
    }
    let mut added_keys = fill_missing_keys(&mut value)
        .map_err(|error| format!("invalid streamer.json {}: {error}", path.display()))?;
    added_keys.sort();
    let rendered_text = serde_json::to_string_pretty(&value)
        .map_err(|error| format!("failed to encode {}: {error}", path.display()))?;
    StreamerConfig::from_json_str(&rendered_text)
        .map_err(|error| format!("invalid streamer.json {}: {error}", path.display()))?;
    let updated = file_exists && !added_keys.is_empty();
    let created = !file_exists;
    let rendered = if created || updated {
        Some(format!("{rendered_text}\n").into_bytes())
    } else {
        None
    };
    Ok(ConfigPlan {
        rendered,
        created,
        updated,
        added_keys,
        legacy_host,
    })
}

fn apply_config(path: &Path, plan: &ConfigPlan) -> Result<(), String> {
    match plan.rendered.as_ref() {
        Some(bytes) => atomic_write(path, bytes, 0o600),
        None => set_file_mode(path, 0o600),
    }
}

fn install_bundle(source: &Path, target: &Path) -> Result<(), String> {
    let parent = target.parent().ok_or_else(|| {
        format!(
            "install target has no parent directory: {}",
            target.display()
        )
    })?;
    ensure_parent_directory(parent)?;
    let id = next_id();
    let name = target
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("bundle");
    let staging = parent.join(format!(".{name}.tmp-{}-{id}", std::process::id()));
    let backup = parent.join(format!(".{name}.old-{}-{id}", std::process::id()));
    let _ = remove_path_if_exists(&staging)?;
    if let Err(error) = copy_bundle_tree(source, &staging) {
        let _ = remove_path_if_exists(&staging);
        return Err(error);
    }
    let had_target = entry_exists(target)?;
    if had_target {
        if let Err(error) = fs::rename(target, &backup) {
            let _ = remove_path_if_exists(&staging);
            return Err(format!(
                "failed to replace {}: {error}",
                target.display()
            ));
        }
    }
    if let Err(error) = fs::rename(&staging, target) {
        if had_target {
            let _ = fs::rename(&backup, target);
        }
        let _ = remove_path_if_exists(&staging);
        return Err(format!(
            "failed to install {}: {error}",
            target.display()
        ));
    }
    if had_target {
        remove_path_if_exists(&backup)?;
    }
    Ok(())
}

fn copy_bundle_tree(source: &Path, dest: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| format!("failed to inspect {}: {error}", source.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "refusing to install symlink in bundle: {}",
            source.display()
        ));
    }
    if metadata.is_dir() {
        fs::create_dir(dest)
            .map_err(|error| format!("failed to create {}: {error}", dest.display()))?;
        set_dir_mode(dest, 0o700)?;
        let mut entries = fs::read_dir(source)
            .map_err(|error| format!("failed to read {}: {error}", source.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("failed to read {}: {error}", source.display()))?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            copy_bundle_tree(&entry.path(), &dest.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if metadata.is_file() {
        fs::copy(source, dest)
            .map_err(|error| format!("failed to copy {}: {error}", source.display()))?;
        set_file_mode(dest, 0o600)?;
        return Ok(());
    }
    Err(format!(
        "unsupported file type in bundle: {}",
        source.display()
    ))
}

fn migrate_profiles(app_support: &Path) -> ProfileMigration {
    let base = app_support.join(STREAMDECK_DIR);
    let mut roots = Vec::new();
    for name in STREAMDECK_PROFILE_DIRS {
        let root = base.join(name);
        if root.is_dir() {
            roots.push(root);
        }
    }
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    for root in roots {
        collect_json_files(&root, &mut files, &mut warnings);
    }
    files.sort();
    let mut migrated = Vec::new();
    for file in files {
        match migrate_profile_file(&file) {
            Ok(true) => migrated.push(file),
            Ok(false) => {}
            Err(warning) => warnings.push(warning),
        }
    }
    ProfileMigration { migrated, warnings }
}

fn collect_json_files(dir: &Path, files: &mut Vec<PathBuf>, warnings: &mut Vec<String>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            warnings.push(format!(
                "warning: could not list Stream Deck profile directory {}: {error}",
                dir.display()
            ));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                warnings.push(format!(
                    "warning: could not read Stream Deck profile entry in {}: {error}",
                    dir.display()
                ));
                continue;
            }
        };
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                warnings.push(format!(
                    "warning: could not inspect Stream Deck profile entry {}: {error}",
                    path.display()
                ));
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_json_files(&path, files, warnings);
        } else if metadata.is_file()
            && path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("json"))
        {
            files.push(path);
        }
    }
}

fn migrate_profile_file(path: &Path) -> Result<bool, String> {
    let original = fs::read(path).map_err(|error| {
        format!(
            "warning: skipped Stream Deck profile file {}: {error}",
            path.display()
        )
    })?;
    let text = std::str::from_utf8(&original).map_err(|_| {
        format!(
            "warning: skipped unparsable Stream Deck profile file {}: not valid UTF-8",
            path.display()
        )
    })?;
    let mut value: Value = serde_json::from_str(text).map_err(|error| {
        format!(
            "warning: skipped unparsable Stream Deck profile file {}: {error}",
            path.display()
        )
    })?;
    if !migrate_value(&mut value) {
        return Ok(false);
    }
    let rendered = serde_json::to_vec_pretty(&value).map_err(|error| {
        format!(
            "warning: skipped Stream Deck profile file {}: {error}",
            path.display()
        )
    })?;
    let backup = backup_path(path);
    atomic_write(&backup, &original, 0o600).map_err(|error| {
        format!(
            "warning: skipped Stream Deck profile file {}: failed to write backup {}: {error}",
            path.display(),
            backup.display()
        )
    })?;
    atomic_write(path, &rendered, 0o600).map_err(|error| {
        format!(
            "warning: skipped Stream Deck profile file {}: {error}",
            path.display()
        )
    })?;
    Ok(true)
}

fn migrate_value(value: &mut Value) -> bool {
    match value {
        Value::String(text) => {
            if text.contains(OLD_STREAMDECK_PLUGIN_ID) {
                *text = text.replace(OLD_STREAMDECK_PLUGIN_ID, NEW_STREAMDECK_PLUGIN_ID);
                true
            } else {
                false
            }
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= migrate_value(item);
            }
            changed
        }
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            let mut changed = false;
            for key in keys {
                let Some(mut item) = map.remove(&key) else {
                    continue;
                };
                let value_changed = migrate_value(&mut item);
                let key_changed = key.contains(OLD_STREAMDECK_PLUGIN_ID);
                let new_key = if key_changed {
                    key.replace(OLD_STREAMDECK_PLUGIN_ID, NEW_STREAMDECK_PLUGIN_ID)
                } else {
                    key
                };
                map.insert(new_key, item);
                changed |= value_changed || key_changed;
            }
            changed
        }
        _ => false,
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut value = OsString::from(path.as_os_str());
    value.push(".bak");
    PathBuf::from(value)
}

fn remove_empty_legacy_dir(home: &Path) {
    let dir = home.join(".config").join("local-encoder");
    if !dir.is_dir() {
        return;
    }
    let Ok(mut entries) = fs::read_dir(&dir) else {
        return;
    };
    if entries.next().is_none() {
        let _ = fs::remove_dir(&dir);
    }
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(path)
        .map_err(|error| format!("failed to create directory {}: {error}", path.display()))?;
    set_dir_mode(path, 0o700)
}

fn ensure_parent_directory(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(path)
        .map_err(|error| format!("failed to create directory {}: {error}", path.display()))
}

fn set_dir_mode(path: &Path, mode: u32) -> Result<(), String> {
    if fs::symlink_metadata(path)
        .map(|metadata| metadata.permissions().mode() & 0o777 == mode)
        .unwrap_or(false)
    {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("failed to set permissions on {}: {error}", path.display()))
}

fn set_file_mode(path: &Path, mode: u32) -> Result<(), String> {
    if fs::symlink_metadata(path)
        .map(|metadata| metadata.permissions().mode() & 0o777 == mode)
        .unwrap_or(false)
    {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| format!("failed to set permissions on {}: {error}", path.display()))
}

fn existing_bytes_equal(path: &Path, bytes: &[u8]) -> Result<bool, String> {
    match fs::read(path) {
        Ok(existing) => Ok(existing == bytes),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(format!("failed to read {}: {error}", path.display())),
    }
}

fn entry_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(format!("failed to inspect {}: {error}", path.display())),
    }
}

fn remove_path_if_exists(path: &Path) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(format!("failed to inspect {}: {error}", path.display())),
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path)
            .map_err(|error| format!("failed to remove {}: {error}", path.display()))?;
    } else {
        fs::remove_file(path)
            .map_err(|error| format!("failed to remove {}: {error}", path.display()))?;
    }
    Ok(true)
}

fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| {
        format!(
            "write target has no parent directory: {}",
            path.display()
        )
    })?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    let temp = parent.join(format!(".{name}.tmp-{}-{}", std::process::id(), next_id()));
    let result = write_temp(&temp, bytes, mode).and_then(|_| {
        fs::rename(&temp, path)
            .map_err(|error| format!("failed to replace {}: {error}", path.display()))
    });
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_temp(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
    {
        Ok(file) => file,
        Err(error) => return Err(format!("failed to create {}: {error}", path.display())),
    };
    if let Err(error) = file.write_all(bytes) {
        let _ = fs::remove_file(path);
        return Err(format!("failed to write {}: {error}", path.display()));
    }
    if let Err(error) = file.sync_all() {
        let _ = fs::remove_file(path);
        return Err(format!("failed to sync {}: {error}", path.display()));
    }
    drop(file);
    if let Err(error) = set_file_mode(path, mode) {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

fn next_id() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}
