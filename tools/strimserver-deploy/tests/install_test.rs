use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use strimserver_deploy::cli;
use strimserver_deploy::install::{
    LEGACY_HOME_ENV_FILE, LEGACY_LAUNCH_AGENT, LEGACY_WRAPPER, OBS_PLUGIN_BUNDLE,
    OLD_STREAMDECK_PLUGIN_BUNDLE, OLD_STREAMDECK_PLUGIN_ID, STREAMDECK_PLUGIN_BUNDLE,
    STREAMER_CONFIG_FILE, InstallOptions, InstallSettings,
};
use strimserver_deploy::pki::{InitOptions, IssueClientOptions};
use strimserver_deploy::publish::PublishSettings;
use strimserver_deploy::restart::RestartSettings;
use strimserver_deploy::{Env, install, pki};
use strimserver_obs_config::config::{StreamerConfig, default_config_value};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "strimserver-deploy-install-{label}-{}-{id}",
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

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    app_support: PathBuf,
    client_pki: PathBuf,
    env: Env,
    settings: InstallSettings,
}

impl Fixture {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "strimserver-deploy-install-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create fixture root");
        let home = root.join("home");
        let app_support = root.join("app-support");
        fs::create_dir_all(&home).expect("create home");
        let source_root = make_source_root(&root);
        let client_pki = issue_client_pki(&root, "streamer-mac");
        let env = Env {
            home: Some(home.as_os_str().to_os_string()),
            ..Env::default()
        };
        let settings = InstallSettings {
            macos: true,
            arch: Some("aarch64".to_owned()),
            app_support_dir: Some(app_support.clone()),
            system_bin_dir: Some(root.join("usr-local-bin")),
            source_root: Some(source_root),
            restart: RestartSettings::disabled(),
        };
        Self {
            root,
            home,
            app_support,
            client_pki,
            env,
            settings,
        }
    }

    fn config_path(&self) -> PathBuf {
        self.home
            .join(".config")
            .join("strimserver")
            .join(STREAMER_CONFIG_FILE)
    }

    fn pki_dir(&self) -> PathBuf {
        self.home.join(".config").join("strimserver").join("pki")
    }

    fn obs_plugin_path(&self) -> PathBuf {
        self.app_support
            .join("obs-studio")
            .join("plugins")
            .join(OBS_PLUGIN_BUNDLE)
    }

    fn streamdeck_plugins_dir(&self) -> PathBuf {
        self.app_support
            .join("com.elgato.StreamDeck")
            .join("Plugins")
    }

    fn streamdeck_plugin_path(&self) -> PathBuf {
        self.streamdeck_plugins_dir().join(STREAMDECK_PLUGIN_BUNDLE)
    }

    fn old_streamdeck_plugin_path(&self) -> PathBuf {
        self.streamdeck_plugins_dir()
            .join(OLD_STREAMDECK_PLUGIN_BUNDLE)
    }

    fn streamdeck_profiles_dir(&self, version: &str) -> PathBuf {
        self.app_support
            .join("com.elgato.StreamDeck")
            .join(version)
    }

    fn launch_agent_path(&self) -> PathBuf {
        self.home
            .join("Library")
            .join("LaunchAgents")
            .join(LEGACY_LAUNCH_AGENT)
    }

    fn legacy_wrapper_path(&self) -> PathBuf {
        self.root.join("usr-local-bin").join(LEGACY_WRAPPER)
    }

    fn legacy_env_path(&self) -> PathBuf {
        self.home
            .join(".config")
            .join("local-encoder")
            .join("local-encoder.env")
    }

    fn legacy_home_env_path(&self) -> PathBuf {
        self.home.join(LEGACY_HOME_ENV_FILE)
    }

    fn install_args(&self) -> Vec<String> {
        vec![
            "install".to_owned(),
            "--pki-dir".to_owned(),
            self.client_pki.display().to_string(),
        ]
    }

    fn install_args_with_host(&self, host: &str) -> Vec<String> {
        let mut args = self.install_args();
        args.push("--host".to_owned());
        args.push(host.to_owned());
        args
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn run_cli(args: &[String], env: &Env, settings: &InstallSettings) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = cli::run_with_all_settings(
        args,
        env,
        &mut out,
        &mut err,
        &PublishSettings::default(),
        settings,
    );
    (
        code,
        String::from_utf8(out).expect("CLI stdout is UTF-8"),
        String::from_utf8(err).expect("CLI stderr is UTF-8"),
    )
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("read path metadata")
        .permissions()
        .mode()
        & 0o777
}

fn issue_client_pki(root: &Path, name: &str) -> PathBuf {
    let operator = root.join(format!("operator-{name}"));
    let client = root.join(format!("client-{name}"));
    pki::init(
        InitOptions {
            pki_dir: Some(operator.clone()),
            hostname: "strim.cmposer.cc".to_owned(),
            ca_validity_days: 365,
            server_validity_days: 30,
        },
        &Env::default(),
    )
    .expect("initialize operator PKI");
    pki::issue_client(
        IssueClientOptions {
            name: name.to_owned(),
            out_dir: client.clone(),
            pki_dir: Some(operator),
        },
        &Env::default(),
    )
    .expect("issue client PKI");
    client
}

fn make_source_root(root: &Path) -> PathBuf {
    let source = root.join("deploy-source");
    let obs = source.join(OBS_PLUGIN_BUNDLE);
    fs::create_dir_all(obs.join("Contents").join("MacOS")).expect("create OBS bundle");
    fs::write(obs.join("Contents").join("Info.plist"), obs_info_plist()).expect("write OBS Info.plist");
    fs::write(
        obs.join("Contents").join("MacOS").join("strimserver-output"),
        macho_fixture(0x0100_000c, 8, true),
    )
    .expect("write OBS binary");
    let streamdeck = source.join(STREAMDECK_PLUGIN_BUNDLE);
    fs::create_dir_all(streamdeck.join("bin")).expect("create Stream Deck bundle");
    fs::write(
        streamdeck.join("manifest.json"),
        br#"{"UUID":"cc.cmposer.strimserver"}"#,
    )
    .expect("write Stream Deck manifest");
    fs::write(streamdeck.join("bin").join("plugin.js"), b"plugin-js")
        .expect("write Stream Deck plugin");
    fs::write(source.join("strimserver-deploy"), b"deploy-binary-marker")
        .expect("write deploy binary");
    fs::write(source.join("README.txt"), b"deployment notes").expect("write extra file");
    source
}

fn obs_info_plist() -> &'static str {
    "<plist version=\"1.0\"><dict>\
<key>CFBundleExecutable</key><string>strimserver-output</string>\
<key>CFBundleIdentifier</key><string>cc.cmposer.strimserver.output</string>\
<key>CFBundlePackageType</key><string>BNDL</string></dict></plist>"
}

fn macho_fixture(cpu_type: u32, file_type: u32, signed: bool) -> Vec<u8> {
    let mut data = vec![0u8; 32 + if signed { 16 } else { 0 }];
    data[0..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
    data[4..8].copy_from_slice(&cpu_type.to_le_bytes());
    data[12..16].copy_from_slice(&file_type.to_le_bytes());
    data[16..20].copy_from_slice(&(u32::from(signed)).to_le_bytes());
    data[20..24].copy_from_slice(&(if signed { 16u32 } else { 0 }).to_le_bytes());
    if signed {
        data[32..36].copy_from_slice(&0x1du32.to_le_bytes());
        data[36..40].copy_from_slice(&16u32.to_le_bytes());
    }
    data
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read JSON")).expect("parse JSON")
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut snapshot = BTreeMap::new();
    snapshot_dir(root, root, &mut snapshot);
    snapshot
}

fn snapshot_dir(root: &Path, dir: &Path, snapshot: &mut BTreeMap<String, Vec<u8>>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("read directory")
        .map(|entry| entry.expect("read directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let metadata = fs::symlink_metadata(&path).expect("read metadata");
        if metadata.is_dir() {
            snapshot_dir(root, &path, snapshot);
        } else {
            let relative = path
                .strip_prefix(root)
                .expect("relative path")
                .to_string_lossy()
                .into_owned();
            snapshot.insert(relative, fs::read(&path).expect("read file"));
        }
    }
}

fn assert_tree_modes(root: &Path, dir_mode: u32, file_mode: u32) {
    let metadata = fs::symlink_metadata(root).expect("read root metadata");
    assert!(metadata.is_dir());
    assert_eq!(mode(root), dir_mode, "root {}", root.display());
    let mut entries: Vec<_> = fs::read_dir(root)
        .expect("read directory")
        .map(|entry| entry.expect("read entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let metadata = fs::symlink_metadata(&path).expect("read metadata");
        if metadata.is_dir() {
            assert_tree_modes(&path, dir_mode, file_mode);
        } else {
            assert_eq!(
                metadata.permissions().mode() & 0o777,
                file_mode,
                "file {}",
                path.display()
            );
        }
    }
}

fn assert_no_temp_entries(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.expect("read entry");
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains(".tmp-") && !name.contains(".old-"),
                "temporary install entry left behind: {}",
                entry.path().display()
            );
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
}

fn assert_no_named_file(root: &Path, name: &str) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.expect("read entry");
            assert_ne!(
                entry.file_name().to_string_lossy(),
                name,
                "unexpected file copied: {}",
                entry.path().display()
            );
            if entry.path().is_dir() {
                stack.push(entry.path());
            }
        }
    }
}

fn assert_no_secret_output(stdout: &str, stderr: &str, key_paths: &[&Path]) {
    for text in [stdout, stderr] {
        assert!(!text.contains("BEGIN CERTIFICATE"));
        assert!(!text.contains("BEGIN PRIVATE KEY"));
        assert!(!text.contains("PRIVATE KEY"));
    }
    for path in key_paths {
        let contents = fs::read_to_string(path).expect("read key");
        for line in contents.lines() {
            if !line.is_empty() && !line.starts_with("-----") {
                assert!(!stdout.contains(line));
                assert!(!stderr.contains(line));
            }
        }
    }
}

#[test]
fn first_install_validates_pki_writes_config_installs_bundles_and_retires_legacy() {
    let fixture = Fixture::new("first");
    fs::create_dir_all(fixture.legacy_env_path().parent().unwrap()).expect("create legacy dir");
    fs::write(
        fixture.legacy_env_path(),
        b"STRIMSERVER_HOST=legacy.example.test\nSRT_PASSPHRASE=legacy-secret\n",
    )
    .expect("write legacy env");
    fs::write(
        fixture.legacy_home_env_path(),
        b"STRIMSERVER_HOST=secondary.example.test\n",
    )
    .expect("write legacy home env");
    fs::create_dir_all(fixture.launch_agent_path().parent().unwrap())
        .expect("create launch agents");
    fs::write(fixture.launch_agent_path(), b"legacy-plist").expect("write launch agent");
    fs::create_dir_all(fixture.legacy_wrapper_path().parent().unwrap())
        .expect("create system bin dir");
    fs::write(fixture.legacy_wrapper_path(), b"legacy-wrapper").expect("write wrapper");
    let old_bundle = fixture.old_streamdeck_plugin_path();
    fs::create_dir_all(&old_bundle).expect("create old bundle");
    fs::write(old_bundle.join("manifest.json"), b"old-manifest").expect("write old manifest");

    let obs_basic = fixture.app_support.join("obs-studio").join("basic");
    fs::create_dir_all(obs_basic.join("profiles").join("Profile1"))
        .expect("create OBS profile dir");
    fs::create_dir_all(obs_basic.join("scenes")).expect("create OBS scenes dir");
    fs::write(
        obs_basic.join("profiles").join("Profile1").join("basic.ini"),
        b"[General]\nName=Profile1\n",
    )
    .expect("write OBS profile");
    fs::write(
        obs_basic.join("scenes").join("Untitled.json"),
        br#"{"name":"Untitled","sources":[{"plugin":"obs-studio"}]}"#,
    )
    .expect("write OBS scene");
    let obs_before = snapshot_tree(&obs_basic);

    let profile_v3 = fixture
        .streamdeck_profiles_dir("ProfilesV3")
        .join("P1.sdProfile")
        .join("manifest.json");
    let original_v3 = serde_json::to_vec_pretty(&json!({
        "Device": {"UUID": "device"},
        "Actions": {
            "instance": {
                "UUID": "com.chroniccmposer.strimserver.egress",
                "Settings": {"plugin": "com.chroniccmposer.strimserver"}
            }
        },
        "com.chroniccmposer.strimserver.egress": {"Resources": ["com.chroniccmposer.strimserver"]}
    }))
    .expect("encode profile v3");
    fs::create_dir_all(profile_v3.parent().unwrap()).expect("create profile v3 dir");
    fs::write(&profile_v3, &original_v3).expect("write profile v3");

    let profile_v2 = fixture
        .streamdeck_profiles_dir("ProfilesV2")
        .join("P2.sdProfile")
        .join("manifest.json");
    let original_v2 = br#"{"ActionUUID":"com.chroniccmposer.strimserver.egress"}"#.to_vec();
    fs::create_dir_all(profile_v2.parent().unwrap()).expect("create profile v2 dir");
    fs::write(&profile_v2, &original_v2).expect("write profile v2");

    let broken = fixture
        .streamdeck_profiles_dir("ProfilesV3")
        .join("Bad.sdProfile")
        .join("broken.json");
    fs::create_dir_all(broken.parent().unwrap()).expect("create broken profile dir");
    fs::write(&broken, b"{not valid json").expect("write broken profile");

    let unchanged = fixture
        .streamdeck_profiles_dir("ProfilesV3")
        .join("New.sdProfile")
        .join("manifest.json");
    fs::create_dir_all(unchanged.parent().unwrap()).expect("create new profile dir");
    let unchanged_bytes = br#"{"UUID":"cc.cmposer.strimserver"}"#.to_vec();
    fs::write(&unchanged, &unchanged_bytes).expect("write unchanged profile");

    let (code, stdout, stderr) = run_cli(&fixture.install_args(), &fixture.env, &fixture.settings);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");

    assert!(stdout.contains("migrated STRIMSERVER_HOST legacy.example.test into server.host"));
    assert!(stdout.contains("installed OBS plugin"));
    assert!(stdout.contains("installed Stream Deck plugin"));
    assert!(stdout.contains("removed legacy artifact"));
    assert!(stdout.contains("migrated Stream Deck profile"));
    assert!(stdout.contains("note: OBS profile and scene configuration was left untouched"));
    assert!(stdout.contains("note: OBS built-in streaming is unused"));
    assert!(stderr.contains("warning"));
    assert!(stderr.contains(&broken.display().to_string()));
    assert!(stderr.contains("unparsable"));

    let config_path = fixture.config_path();
    assert_eq!(mode(&fixture.home.join(".config").join("strimserver")), 0o700);
    assert_eq!(mode(&config_path), 0o600);
    let config_value = read_json(&config_path);
    let mut expected = default_config_value().expect("default config value");
    expected["server"]["host"] = json!("legacy.example.test");
    assert_eq!(config_value, expected);
    StreamerConfig::from_json_str(&fs::read_to_string(&config_path).unwrap())
        .expect("installed config validates");

    let pki_dir = fixture.pki_dir();
    assert_eq!(mode(&pki_dir), 0o700);
    for name in ["client.crt", "client.key", "ca.crt"] {
        assert_eq!(mode(&pki_dir.join(name)), 0o600);
        assert_eq!(
            fs::read(pki_dir.join(name)).expect("read installed PKI"),
            fs::read(fixture.client_pki.join(name)).expect("read source PKI")
        );
    }

    let obs_plugin = fixture.obs_plugin_path();
    assert_tree_modes(&obs_plugin, 0o700, 0o600);
    assert_eq!(
        fs::read(obs_plugin.join("Contents").join("MacOS").join("strimserver-output"))
            .expect("read installed OBS binary"),
        macho_fixture(0x0100_000c, 8, true)
    );

    let streamdeck_plugin = fixture.streamdeck_plugin_path();
    assert_tree_modes(&streamdeck_plugin, 0o700, 0o600);
    assert_eq!(
        fs::read(streamdeck_plugin.join("bin").join("plugin.js"))
            .expect("read installed Stream Deck plugin"),
        b"plugin-js"
    );
    assert!(!fixture.old_streamdeck_plugin_path().exists());
    assert!(!fixture.legacy_env_path().exists());
    assert!(!fixture.legacy_home_env_path().exists());
    assert!(!fixture.launch_agent_path().exists());
    assert!(!fixture.legacy_wrapper_path().exists());
    assert!(!fixture.home.join(".config").join("local-encoder").exists());

    assert_eq!(snapshot_tree(&obs_basic), obs_before);
    assert_no_named_file(&fixture.app_support, "strimserver-deploy");
    assert_no_named_file(&fixture.home, "strimserver-deploy");
    assert_no_temp_entries(&fixture.root);
    assert_no_secret_output(&stdout, &stderr, &[&fixture.client_pki.join("client.key")]);

    for (profile, original) in [(&profile_v3, original_v3.as_slice()), (&profile_v2, original_v2.as_slice())] {
        let migrated = fs::read(profile).expect("read migrated profile");
        let migrated_text = String::from_utf8(migrated.clone()).expect("migrated UTF-8");
        assert!(!migrated_text.contains(OLD_STREAMDECK_PLUGIN_ID));
        assert!(migrated_text.contains("cc.cmposer.strimserver"));
        let parsed: Value = serde_json::from_slice(&migrated).expect("parse migrated profile");
        assert!(parsed.is_object());
        let backup = PathBuf::from(format!("{}.bak", profile.display()));
        assert_eq!(fs::read(&backup).expect("read profile backup"), original);
        assert_eq!(mode(&backup), 0o600);
        assert_eq!(mode(profile), 0o600);
    }
    let migrated_v3 = read_json(&profile_v3);
    assert_eq!(
        migrated_v3["Actions"]["instance"]["Settings"]["plugin"],
        json!("cc.cmposer.strimserver")
    );
    assert_eq!(
        migrated_v3["cc.cmposer.strimserver.egress"]["Resources"][0],
        json!("cc.cmposer.strimserver")
    );
    assert_eq!(fs::read(&broken).expect("read broken profile"), b"{not valid json");
    assert!(!PathBuf::from(format!("{}.bak", broken.display())).exists());
    assert_eq!(fs::read(&unchanged).expect("read unchanged profile"), unchanged_bytes);
    assert!(!PathBuf::from(format!("{}.bak", unchanged.display())).exists());
}

#[test]
fn rerun_is_idempotent_and_reuses_installed_pki() {
    let fixture = Fixture::new("rerun");
    let profile = fixture
        .streamdeck_profiles_dir("ProfilesV3")
        .join("P1.sdProfile")
        .join("manifest.json");
    let original = br#"{"UUID":"com.chroniccmposer.strimserver.egress"}"#.to_vec();
    fs::create_dir_all(profile.parent().unwrap()).expect("create profile dir");
    fs::write(&profile, &original).expect("write profile");

    let (code, stdout, stderr) =
        run_cli(&fixture.install_args_with_host("controller.example.test"), &fixture.env, &fixture.settings);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert_eq!(
        read_json(&fixture.config_path())["server"]["host"],
        json!("controller.example.test")
    );
    let config_before = fs::read(fixture.config_path()).expect("read config");
    let profile_before = fs::read(&profile).expect("read migrated profile");
    let backup_path = PathBuf::from(format!("{}.bak", profile.display()));
    let backup_before = fs::read(&backup_path).expect("read backup");
    let pki_before: Vec<Vec<u8>> = ["client.crt", "client.key", "ca.crt"]
        .iter()
        .map(|name| fs::read(fixture.pki_dir().join(name)).expect("read pki"))
        .collect();

    fs::remove_dir_all(&fixture.client_pki).expect("remove source client PKI");

    let (code, stdout, stderr) = run_cli(&args(&["install"]), &fixture.env, &fixture.settings);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("using client PKI"));
    assert!(stdout.contains("preserved"));
    assert!(stdout.contains("streamer.json added keys: none"));
    assert!(!stdout.contains("migrated Stream Deck profile"));
    assert!(!stderr.contains("warning: skipped"));
    assert_eq!(fs::read(fixture.config_path()).expect("read config"), config_before);
    assert_eq!(fs::read(&profile).expect("read profile"), profile_before);
    assert_eq!(fs::read(&backup_path).expect("read backup"), backup_before);
    for (name, before) in ["client.crt", "client.key", "ca.crt"].iter().zip(pki_before) {
        assert_eq!(fs::read(fixture.pki_dir().join(name)).expect("read pki"), before);
        assert_eq!(mode(&fixture.pki_dir().join(name)), 0o600);
    }
    assert_eq!(mode(&fixture.pki_dir()), 0o700);
    assert_eq!(mode(&fixture.config_path()), 0o600);
    assert_no_temp_entries(&fixture.root);
    assert!(!PathBuf::from(format!("{}.bak.bak", profile.display())).exists());
}

#[test]
fn complete_config_is_preserved_byte_for_byte_and_mode_is_tightened() {
    let fixture = Fixture::new("complete-config");
    let config_path = fixture.config_path();
    fs::create_dir_all(config_path.parent().unwrap()).expect("create config dir");
    let mut config = default_config_value().expect("default config");
    config["server"]["host"] = json!("custom.example.test");
    let bytes = format!("{}\n", serde_json::to_string_pretty(&config).unwrap()).into_bytes();
    fs::write(&config_path, &bytes).expect("write config");
    fs::set_permissions(&config_path, fs::Permissions::from_mode(0o644))
        .expect("widen config mode");
    fs::set_permissions(
        config_path.parent().unwrap(),
        fs::Permissions::from_mode(0o755),
    )
    .expect("widen config dir mode");

    let (code, stdout, stderr) =
        run_cli(&fixture.install_args_with_host("ignored.example.test"), &fixture.env, &fixture.settings);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("preserved"));
    assert!(stdout.contains("streamer.json added keys: none"));
    assert_eq!(fs::read(&config_path).expect("read config"), bytes);
    assert_eq!(read_json(&config_path)["server"]["host"], json!("custom.example.test"));
    assert_eq!(mode(&config_path), 0o600);
    assert_eq!(mode(config_path.parent().unwrap()), 0o700);
}

#[test]
fn config_preserves_existing_values_adds_only_missing_keys_and_skips_legacy_host() {
    let fixture = Fixture::new("merge-config");
    let config_path = fixture.config_path();
    fs::create_dir_all(config_path.parent().unwrap()).expect("create config dir");
    let existing = json!({
        "server": {"host": "custom.example.test", "controller_port": 4443},
        "video": {"bitrate_kbps": 22000},
        "extra": {"keep": true}
    });
    let existing_bytes = serde_json::to_vec_pretty(&existing).expect("encode existing");
    fs::write(&config_path, &existing_bytes).expect("write existing config");
    fs::set_permissions(&config_path, fs::Permissions::from_mode(0o644))
        .expect("widen config mode");
    fs::create_dir_all(fixture.legacy_env_path().parent().unwrap()).expect("create legacy dir");
    fs::write(fixture.legacy_env_path(), b"STRIMSERVER_HOST=legacy.example.test\n")
        .expect("write legacy env");

    let (code, stdout, stderr) = run_cli(&fixture.install_args(), &fixture.env, &fixture.settings);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("updated"));
    assert!(stdout.contains("streamer.json added keys:"));
    assert!(stdout.contains("server.request_timeout_ms"));
    assert!(stdout.contains("video.gop_size"));
    assert!(!stdout.contains("streamer.json added keys: server.host"));
    assert!(!stdout.contains("migrated STRIMSERVER_HOST"));
    assert!(!fixture.legacy_env_path().exists());
    assert_eq!(mode(&config_path), 0o600);
    assert_eq!(mode(config_path.parent().unwrap()), 0o700);
    assert_ne!(fs::read(&config_path).expect("read config"), existing_bytes);

    let merged = read_json(&config_path);
    assert_eq!(merged["server"]["host"], json!("custom.example.test"));
    assert_eq!(merged["server"]["controller_port"], json!(4443));
    assert_eq!(merged["server"]["request_timeout_ms"], json!(5000));
    assert_eq!(merged["video"]["bitrate_kbps"], json!(22000));
    assert_eq!(merged["video"]["gop_size"], json!(120));
    assert_eq!(merged["video"]["width"], json!(3840));
    assert_eq!(merged["extra"]["keep"], json!(true));
    assert_eq!(merged["egress_interface"], json!("auto"));
    StreamerConfig::from_json_str(&fs::read_to_string(&config_path).unwrap())
        .expect("merged config validates");
}

#[test]
fn pki_validation_failure_and_invalid_inputs_do_not_write() {
    let fixture = Fixture::new("invalid-pki");
    fs::create_dir_all(fixture.legacy_env_path().parent().unwrap()).expect("create legacy dir");
    fs::write(fixture.legacy_env_path(), b"STRIMSERVER_HOST=legacy.example.test\n")
        .expect("write legacy env");
    fs::create_dir_all(fixture.launch_agent_path().parent().unwrap())
        .expect("create launch agents");
    fs::write(fixture.launch_agent_path(), b"legacy-plist").expect("write launch agent");
    fs::create_dir_all(fixture.legacy_wrapper_path().parent().unwrap())
        .expect("create system bin dir");
    fs::write(fixture.legacy_wrapper_path(), b"legacy-wrapper").expect("write wrapper");
    let old_bundle = fixture.old_streamdeck_plugin_path();
    fs::create_dir_all(&old_bundle).expect("create old bundle");
    fs::write(old_bundle.join("manifest.json"), b"old-manifest").expect("write old manifest");

    let corrupt_key = fixture.root.join("corrupt-key");
    fs::create_dir_all(&corrupt_key).expect("create corrupt key dir");
    for name in ["client.crt", "client.key", "ca.crt"] {
        fs::copy(fixture.client_pki.join(name), corrupt_key.join(name)).expect("copy pki");
    }
    fs::write(corrupt_key.join("client.key"), b"not a key").expect("corrupt key");

    let mismatch_key = fixture.root.join("mismatch-key");
    fs::create_dir_all(&mismatch_key).expect("create mismatch dir");
    let other_client = issue_client_pki(&fixture.root, "other-streamer");
    for name in ["client.crt", "client.key", "ca.crt"] {
        fs::copy(fixture.client_pki.join(name), mismatch_key.join(name)).expect("copy pki");
    }
    fs::copy(other_client.join("client.key"), mismatch_key.join("client.key"))
        .expect("replace key");

    let wrong_ca = fixture.root.join("wrong-ca");
    fs::create_dir_all(&wrong_ca).expect("create wrong ca dir");
    for name in ["client.crt", "client.key", "ca.crt"] {
        fs::copy(fixture.client_pki.join(name), wrong_ca.join(name)).expect("copy pki");
    }
    fs::copy(other_client.join("ca.crt"), wrong_ca.join("ca.crt")).expect("replace ca");

    let server_cert_as_client = fixture.root.join("server-cert-as-client");
    fs::create_dir_all(&server_cert_as_client).expect("create server cert dir");
    let operator = fixture.root.join("operator-streamer-mac");
    fs::copy(operator.join("server.crt"), server_cert_as_client.join("client.crt"))
        .expect("copy server cert");
    fs::copy(operator.join("server.key"), server_cert_as_client.join("client.key"))
        .expect("copy server key");
    fs::copy(fixture.client_pki.join("ca.crt"), server_cert_as_client.join("ca.crt"))
        .expect("copy CA");

    let missing_dir = fixture.root.join("missing-pki");
    let cases: [(&Path, &str); 5] = [
        (&missing_dir, "failed to read client certificate"),
        (&corrupt_key, "failed to parse client key"),
        (&mismatch_key, "does not match client key"),
        (&wrong_ca, "does not verify against CA certificate"),
        (&server_cert_as_client, "missing clientAuth extended key usage"),
    ];

    for (dir, expected) in cases {
        let install_args = args(&[
            "install",
            "--pki-dir",
            &dir.display().to_string(),
        ]);
        let (code, stdout, stderr) = run_cli(&install_args, &fixture.env, &fixture.settings);
        assert_eq!(code, 1, "case={expected} stdout={stdout} stderr={stderr}");
        assert!(stdout.is_empty(), "case={expected}");
        assert!(stderr.contains(expected), "case={expected} stderr={stderr}");
        assert!(!stderr.contains("BEGIN"));
        assert!(!stderr.contains("PRIVATE KEY"));
        assert!(!fixture.home.join(".config").join("strimserver").exists());
        assert!(!fixture.app_support.join("obs-studio").exists());
        assert!(!fixture.streamdeck_plugin_path().exists());
        assert!(!fixture.app_support.join("com.elgato.StreamDeck").join("ProfilesV3").exists());
        assert!(fixture.legacy_env_path().exists());
        assert!(fixture.launch_agent_path().exists());
        assert!(fixture.legacy_wrapper_path().exists());
        assert!(old_bundle.join("manifest.json").exists());
    }

    let (code, stdout, stderr) = run_cli(&args(&["install"]), &fixture.env, &fixture.settings);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("failed to read client certificate"));
    assert!(!fixture.home.join(".config").join("strimserver").exists());
    assert!(!fixture.app_support.join("obs-studio").exists());
    assert!(!fixture.streamdeck_plugin_path().exists());
    assert!(fixture.legacy_env_path().exists());

    let missing_bundle_root = fixture.root.join("missing-source");
    fs::create_dir_all(&missing_bundle_root).expect("create missing source");
    let mut missing_bundle_settings = fixture.settings.clone();
    missing_bundle_settings.source_root = Some(missing_bundle_root);
    let (code, stdout, stderr) =
        run_cli(&fixture.install_args(), &fixture.env, &missing_bundle_settings);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("missing OBS plugin bundle"));
    assert!(!fixture.home.join(".config").join("strimserver").exists());
    assert!(!fixture.app_support.join("obs-studio").exists());
    assert!(!fixture.streamdeck_plugin_path().exists());
    assert!(fixture.legacy_env_path().exists());

    let invalid_config_fixture = Fixture::new("invalid-config");
    let config_path = invalid_config_fixture.config_path();
    fs::create_dir_all(config_path.parent().unwrap()).expect("create config dir");
    fs::write(&config_path, b"{not valid json").expect("write invalid config");
    let (code, stdout, stderr) = run_cli(
        &invalid_config_fixture.install_args(),
        &invalid_config_fixture.env,
        &invalid_config_fixture.settings,
    );
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("invalid streamer.json"));
    assert_eq!(fs::read(&config_path).expect("read config"), b"{not valid json");
    assert!(!invalid_config_fixture.pki_dir().exists());
    assert!(!invalid_config_fixture.app_support.exists());
}

#[test]
fn install_rejects_incompatible_obs_plugin_before_writing() {
    let cases: [(&str, Option<Vec<u8>>, Option<&str>, &str); 4] = [
        (
            "wrong-arch",
            Some(macho_fixture(0x0100_0007, 8, true)),
            None,
            "is not arm64",
        ),
        (
            "unsigned",
            Some(macho_fixture(0x0100_000c, 8, false)),
            None,
            "missing an ad-hoc code signature",
        ),
        (
            "wrong-filetype",
            Some(macho_fixture(0x0100_000c, 2, true)),
            None,
            "expected 8",
        ),
        (
            "bad-plist",
            None,
            Some("<plist><dict></dict></plist>"),
            "incompatible Info.plist",
        ),
    ];
    for (label, binary, plist, expected) in cases {
        let fixture = Fixture::new(&format!("obs-{label}"));
        let source_obs = fixture
            .settings
            .source_root
            .as_ref()
            .expect("source root")
            .join(OBS_PLUGIN_BUNDLE);
        if let Some(bytes) = binary {
            fs::write(
                source_obs.join("Contents").join("MacOS").join("strimserver-output"),
                bytes,
            )
            .expect("replace OBS binary");
        }
        if let Some(text) = plist {
            fs::write(source_obs.join("Contents").join("Info.plist"), text)
                .expect("replace OBS plist");
        }
        let (code, stdout, stderr) =
            run_cli(&fixture.install_args_with_host("controller.example.test"), &fixture.env, &fixture.settings);
        assert_eq!(code, 1, "label={label} stdout={stdout} stderr={stderr}");
        assert!(stdout.is_empty(), "label={label}");
        assert!(stderr.contains(expected), "label={label} stderr={stderr}");
        assert!(!fixture.home.join(".config").join("strimserver").exists());
        assert!(!fixture.app_support.join("obs-studio").exists());
        assert!(!fixture.streamdeck_plugin_path().exists());
    }
}

#[test]
fn quarantine_command_strips_extended_attributes_recursively() {
    let path = Path::new("/tmp/extracted/strimserver-output.plugin");
    assert_eq!(
        install::quarantine_args(path),
        vec![
            "-dr".to_owned(),
            "com.apple.quarantine".to_owned(),
            path.display().to_string(),
        ]
    );
}

#[test]
fn install_requires_explicit_host_when_config_and_legacy_are_absent() {
    let fixture = Fixture::new("missing-host");
    let (code, stdout, stderr) = run_cli(&fixture.install_args(), &fixture.env, &fixture.settings);
    assert_eq!(code, 1, "stdout={stdout} stderr={stderr}");
    assert!(stdout.is_empty());
    assert!(stderr.contains("server.host is required"));
    assert!(stderr.contains("--host HOST"));
    assert!(!fixture.config_path().exists());
    assert!(!fixture.pki_dir().exists());
    assert!(!fixture.app_support.exists());

    let (code, stdout, stderr) = run_cli(
        &fixture.install_args_with_host("http://not-a-host.example/path"),
        &fixture.env,
        &fixture.settings,
    );
    assert_eq!(code, 1, "stdout={stdout} stderr={stderr}");
    assert!(stdout.is_empty());
    assert!(stderr.contains("invalid --host value"));
    assert!(!fixture.config_path().exists());
    assert!(!fixture.pki_dir().exists());

    let (code, stdout, stderr) = run_cli(
        &fixture.install_args_with_host("controller.example.test"),
        &fixture.env,
        &fixture.settings,
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert_eq!(
        read_json(&fixture.config_path())["server"]["host"],
        json!("controller.example.test")
    );
}

#[test]
fn install_from_extracted_tar_layout_installs_without_source_root_override() {
    let fixture = Fixture::new("extracted");
    let extracted = fixture.root.join("strimserver-deploy-macos-arm64");
    fs::create_dir_all(&extracted).expect("create extracted root");
    for name in [OBS_PLUGIN_BUNDLE, STREAMDECK_PLUGIN_BUNDLE] {
        let source = fixture
            .settings
            .source_root
            .as_ref()
            .unwrap()
            .join(name);
        copy_tree(&source, &extracted.join(name));
    }
    fs::write(extracted.join("strimserver-deploy"), b"deploy-binary").expect("write deploy");
    let mut settings = fixture.settings.clone();
    settings.source_root = Some(extracted);
    let (code, stdout, stderr) =
        run_cli(&fixture.install_args_with_host("controller.example.test"), &fixture.env, &settings);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(fixture.obs_plugin_path().exists());
    assert!(fixture.streamdeck_plugin_path().exists());
    let config = read_json(&fixture.config_path());
    assert_eq!(config["server"]["host"], json!("controller.example.test"));
}

fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("create target dir");
    for entry in fs::read_dir(source).expect("read source dir") {
        let entry = entry.expect("read source entry");
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &destination);
        } else {
            fs::copy(&path, &destination).expect("copy file");
        }
    }
}

#[test]
fn invalid_legacy_host_warns_and_requires_explicit_host() {
    let fixture = Fixture::new("invalid-legacy-host");
    fs::create_dir_all(fixture.legacy_env_path().parent().unwrap()).expect("create legacy dir");
    fs::write(
        fixture.legacy_env_path(),
        b"STRIMSERVER_HOST=http://not-a-host.example/path\n",
    )
    .expect("write legacy env");

    let (code, stdout, stderr) = run_cli(&fixture.install_args(), &fixture.env, &fixture.settings);
    assert_eq!(code, 1, "stdout={stdout} stderr={stderr}");
    assert!(stdout.is_empty());
    assert!(stderr.contains("server.host is required"));
    assert!(!fixture.config_path().exists());
    assert!(fixture.legacy_env_path().exists());

    let (code, stdout, stderr) = run_cli(
        &fixture.install_args_with_host("controller.example.test"),
        &fixture.env,
        &fixture.settings,
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stderr.contains("warning: ignoring invalid STRIMSERVER_HOST"));
    assert!(stderr.contains(&fixture.legacy_env_path().display().to_string()));
    assert!(!stdout.contains("migrated STRIMSERVER_HOST"));
    let config = read_json(&fixture.config_path());
    let mut expected = default_config_value().expect("default config");
    expected["server"]["host"] = json!("controller.example.test");
    assert_eq!(config, expected);
    assert!(!fixture.legacy_env_path().exists());
}

#[test]
fn profile_migration_handles_nested_references_and_warns_per_bad_file() {
    let fixture = Fixture::new("profiles");
    let v2 = fixture
        .streamdeck_profiles_dir("ProfilesV2")
        .join("Profile.sdProfile")
        .join("manifest.json");
    let v3 = fixture
        .streamdeck_profiles_dir("ProfilesV3")
        .join("Profile.sdProfile")
        .join("manifest.json");
    let original_v2 = serde_json::to_vec(&json!({
        "Actions": [{"UUID": "com.chroniccmposer.strimserver.egress"}],
        "Plugin": "com.chroniccmposer.strimserver"
    }))
    .expect("encode v2");
    let original_v3 = serde_json::to_vec(&json!({
        "com.chroniccmposer.strimserver": {
            "Action": "com.chroniccmposer.strimserver.egress",
            "Nested": [["com.chroniccmposer.strimserver"]]
        }
    }))
    .expect("encode v3");
    fs::create_dir_all(v2.parent().unwrap()).expect("create v2 dir");
    fs::create_dir_all(v3.parent().unwrap()).expect("create v3 dir");
    fs::write(&v2, &original_v2).expect("write v2");
    fs::write(&v3, &original_v3).expect("write v3");
    let bad_one = fixture
        .streamdeck_profiles_dir("ProfilesV2")
        .join("Bad.sdProfile")
        .join("manifest.json");
    let bad_two = fixture
        .streamdeck_profiles_dir("ProfilesV3")
        .join("Bad.sdProfile")
        .join("page.json");
    fs::create_dir_all(bad_one.parent().unwrap()).expect("create bad one dir");
    fs::create_dir_all(bad_two.parent().unwrap()).expect("create bad two dir");
    fs::write(&bad_one, b"not json").expect("write bad one");
    fs::write(&bad_two, b"also not json").expect("write bad two");
    let non_json = fixture
        .streamdeck_profiles_dir("ProfilesV3")
        .join("Profile.sdProfile")
        .join("notes.txt");
    fs::write(&non_json, b"com.chroniccmposer.strimserver").expect("write non-json");

    let (code, stdout, stderr) =
        run_cli(&fixture.install_args_with_host("controller.example.test"), &fixture.env, &fixture.settings);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("migrated Stream Deck profile"));
    assert!(stderr.contains(&bad_one.display().to_string()));
    assert!(stderr.contains(&bad_two.display().to_string()));
    assert_eq!(fs::read(&bad_one).unwrap(), b"not json");
    assert_eq!(fs::read(&bad_two).unwrap(), b"also not json");
    assert!(!PathBuf::from(format!("{}.bak", bad_one.display())).exists());
    assert!(!PathBuf::from(format!("{}.bak", bad_two.display())).exists());
    assert_eq!(
        fs::read(&non_json).unwrap(),
        b"com.chroniccmposer.strimserver"
    );
    assert!(!PathBuf::from(format!("{}.bak", non_json.display())).exists());

    let migrated_v2 = read_json(&v2);
    assert_eq!(
        migrated_v2["Actions"][0]["UUID"],
        json!("cc.cmposer.strimserver.egress")
    );
    assert_eq!(migrated_v2["Plugin"], json!("cc.cmposer.strimserver"));
    let migrated_v3 = read_json(&v3);
    assert_eq!(
        migrated_v3["cc.cmposer.strimserver"]["Action"],
        json!("cc.cmposer.strimserver.egress")
    );
    assert_eq!(
        migrated_v3["cc.cmposer.strimserver"]["Nested"][0][0],
        json!("cc.cmposer.strimserver")
    );
    assert_eq!(
        fs::read(format!("{}.bak", v2.display())).unwrap(),
        original_v2
    );
    assert_eq!(
        fs::read(format!("{}.bak", v3.display())).unwrap(),
        original_v3
    );
}

#[test]
fn install_is_rejected_outside_macos_and_help_is_available() {
    let temp = TempDir::new("linux");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("create home");
    let env = Env {
        home: Some(home.as_os_str().to_os_string()),
        ..Env::default()
    };
    let settings = InstallSettings {
        macos: false,
        arch: Some("aarch64".to_owned()),
        app_support_dir: Some(temp.path().join("app-support")),
        system_bin_dir: Some(temp.path().join("usr-local-bin")),
        source_root: Some(temp.path().join("missing")),
        restart: RestartSettings::disabled(),
    };
    let (code, stdout, stderr) = run_cli(&args(&["install"]), &env, &settings);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("install is only supported on macOS"));
    assert!(!home.join(".config").exists());
    assert!(!temp.path().join("app-support").exists());
    assert!(!temp.path().join("usr-local-bin").exists());

    let (code, stdout, stderr) = run_cli(&args(&["install", "--help"]), &env, &settings);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("install"));
    assert!(stdout.contains("--pki-dir"));
    assert!(stdout.contains("--host HOST"));
    assert!(stdout.contains("server.host"));
    assert!(stdout.contains("macOS"));
    assert!(stderr.is_empty());

    let (code, stdout, stderr) = run_cli(&args(&["--help"]), &env, &settings);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("install [--pki-dir DIR] [--host HOST]"));
    assert!(stdout.contains("pki init"));
    assert!(stdout.contains("pki issue-client"));

    let (code, _, stderr) = run_cli(&args(&["install", "--bogus"]), &env, &settings);
    assert_eq!(code, 2);
    assert!(stderr.contains("unknown option"));
    let (code, _, stderr) = run_cli(&args(&["install", "extra"]), &env, &settings);
    assert_eq!(code, 2);
    assert!(stderr.contains("unexpected argument"));
    let (code, _, stderr) = run_cli(&args(&["install", "--pki-dir"]), &env, &settings);
    assert_eq!(code, 2);
    assert!(stderr.contains("requires a value"));
    let (code, _, stderr) = run_cli(&args(&["install", "--pki-dir="]), &env, &settings);
    assert_eq!(code, 2);
    assert!(stderr.contains("non-empty value"));
    let (code, _, stderr) = run_cli(&args(&["install", "--host"]), &env, &settings);
    assert_eq!(code, 2);
    assert!(stderr.contains("requires a value"));
    let (code, _, stderr) = run_cli(&args(&["install", "--host="]), &env, &settings);
    assert_eq!(code, 2);
    assert!(stderr.contains("non-empty value"));

    let wrong_arch = InstallSettings {
        macos: true,
        arch: Some("x86_64".to_owned()),
        ..settings.clone()
    };
    let (code, stdout, stderr) = run_cli(&args(&["install"]), &env, &wrong_arch);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.contains("install is only supported on arm64 macOS"));
    assert!(stderr.contains("x86_64"));
    assert!(!home.join(".config").exists());
    assert!(!temp.path().join("app-support").exists());
}

#[test]
fn library_install_validates_before_writing_and_reports_summary() {
    let fixture = Fixture::new("library");
    let summary = install::install(
        InstallOptions {
            pki_dir: Some(fixture.client_pki.clone()),
            host: Some("controller.example.test".to_owned()),
        },
        &fixture.env,
        &fixture.settings,
    )
    .expect("install summary");
    assert!(summary.config_created);
    assert!(summary.pki_installed);
    assert!(
        summary
            .added_config_keys
            .contains(&"server.controller_port".to_owned())
    );
    assert!(
        summary
            .added_config_keys
            .contains(&"server.request_timeout_ms".to_owned())
    );
    assert!(!summary.added_config_keys.contains(&"server.host".to_owned()));
    assert!(summary.removed_artifacts.is_empty());
    assert!(summary.warnings.is_empty());
    assert_eq!(summary.config_path, fixture.config_path());
    assert_eq!(summary.pki_dir, fixture.pki_dir());
    assert_eq!(summary.obs_plugin_path, fixture.obs_plugin_path());
    assert_eq!(summary.streamdeck_plugin_path, fixture.streamdeck_plugin_path());
    assert_eq!(summary.legacy_host_migrated, None);
    assert!(summary.migrated_profiles.is_empty());
    assert!(summary.config_updated == false);

    let (code, stdout, stderr) = run_cli(&args(&["install"]), &fixture.env, &fixture.settings);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("using client PKI"));
}
