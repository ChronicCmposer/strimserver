use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use strimserver_cli::config::{
    Config, ConfigError, config_path_from, load_or_bootstrap_with,
    DEFAULT_AGENT_RESPONSE_COLOR, DEFAULT_INFERENCE_BASE_URL, DEFAULT_MODEL,
    DEFAULT_TEXT_COLOR, DEFAULT_THINKING_TEXT_COLOR, DEFAULT_TOOL_CALL_COLOR,
};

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
            "strimserver-cli-{label}-{}-{nanos}",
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

fn minimal_json() -> String {
    r#"{"opencodeApiToken":"tok","strimserverBaseUrl":"https://controller.example.test:4000/"}"#.to_owned()
}

#[test]
fn defaults_and_trailing_slash_are_applied() {
    let config = Config::parse_json(&minimal_json()).expect("valid minimal config");
    assert_eq!(config.opencode_api_token, "tok");
    assert_eq!(config.strimserver_base_url, "https://controller.example.test:4000");
    assert_eq!(config.strimserver_auth_token, None);
    assert_eq!(config.inference_base_url, DEFAULT_INFERENCE_BASE_URL);
    assert_eq!(config.model, DEFAULT_MODEL);
    assert_eq!(config.system_prompt, "");
    assert_eq!(config.text_color, DEFAULT_TEXT_COLOR);
    assert_eq!(config.thinking_text_color, DEFAULT_THINKING_TEXT_COLOR);
    assert_eq!(config.tool_call_color, DEFAULT_TOOL_CALL_COLOR);
    assert_eq!(config.agent_response_color, DEFAULT_AGENT_RESPONSE_COLOR);
}

#[test]
fn partial_optional_fields_keep_defaults_and_override_others() {
    let json = r##"{
        "opencodeApiToken": "tok",
        "strimserverBaseUrl": "https://example.com/api",
        "strimserverAuthToken": "secret",
        "inferenceBaseUrl": "https://inference.example.com/v1",
        "model": "custom-model",
        "systemPrompt": "be brief",
        "textColor": "#AbCdEf"
    }"##;
    let config = Config::parse_json(json).expect("valid config");
    assert_eq!(config.strimserver_base_url, "https://example.com/api");
    assert_eq!(config.strimserver_auth_token.as_deref(), Some("secret"));
    assert_eq!(config.inference_base_url, "https://inference.example.com/v1");
    assert_eq!(config.model, "custom-model");
    assert_eq!(config.system_prompt, "be brief");
    assert_eq!(config.text_color, "#AbCdEf");
    assert_eq!(config.thinking_text_color, DEFAULT_THINKING_TEXT_COLOR);
}

#[test]
fn unknown_key_is_rejected() {
    let json = r#"{
        "opencodeApiToken": "tok",
        "strimserverBaseUrl": "https://example.com",
        "requestTimeoutMs": 1000
    }"#;
    let error = Config::parse_json(json).expect_err("unknown key rejected");
    assert!(error.message().contains("unknown field") || error.message().contains("requestTimeoutMs"));
}

#[test]
fn missing_token_and_missing_base_url_are_rejected() {
    let missing_token = r#"{"strimserverBaseUrl":"https://controller.example.test:4000"}"#;
    let error = Config::parse_json(missing_token).expect_err("missing token rejected");
    assert!(error.message().contains("opencodeApiToken"));

    let missing_url = r#"{"opencodeApiToken":"tok"}"#;
    let error = Config::parse_json(missing_url).expect_err("missing base url rejected");
    assert!(error.message().contains("strimserverBaseUrl"));
}

#[test]
fn empty_token_is_rejected() {
    let json = r#"{"opencodeApiToken":"   ","strimserverBaseUrl":"https://example.com"}"#;
    let error = Config::parse_json(json).expect_err("empty token rejected");
    assert!(error.message().contains("opencodeApiToken"));
}

#[test]
fn invalid_colors_are_rejected() {
    for color in ["#fff", "ffffff", "#gg0000", "#12345", "#1234567"] {
        let json = format!(
            r#"{{"opencodeApiToken":"tok","strimserverBaseUrl":"https://example.com","textColor":"{color}"}}"#
        );
        assert!(Config::parse_json(&json).is_err(), "color {color} should fail");
    }
    for field in ["thinkingTextColor", "toolCallColor", "agentResponseColor"] {
        let json = format!(
            r##"{{"opencodeApiToken":"tok","strimserverBaseUrl":"https://example.com","{field}":"#zzzzzz"}}"##
        );
        assert!(Config::parse_json(&json).is_err(), "field {field} should fail");
    }
}

#[test]
fn invalid_urls_are_rejected() {
    let cases = [
        "example.com",
        "ftp://example.com",
        "https://",
        "https:///path",
        "https://user@example.com",
        "https://user:pass@example.com",
        "https://example.com:0",
        "https://example.com:70000",
        "https://example.com:abc",
        "https://exa mple.com",
    ];
    for base in cases {
        let json = format!(
            r#"{{"opencodeApiToken":"tok","strimserverBaseUrl":"{base}"}}"#
        );
        assert!(Config::parse_json(&json).is_err(), "url {base} should fail");
    }
}

#[test]
fn plaintext_base_url_is_rejected() {
    for json in [
        r#"{"opencodeApiToken":"tok","strimserverBaseUrl":"http://example.com"}"#,
        r#"{"opencodeApiToken":"tok","strimserverBaseUrl":"http://example.com","strimserverAuthToken":"secret"}"#,
    ] {
        let error = Config::parse_json(json).expect_err("http base rejected");
        assert!(error.message().contains("https"), "{}", error.message());
    }
}

#[test]
fn inference_url_allows_http_and_https_without_userinfo() {
    for url in [
        "http://inference.example.com/v1",
        "https://inference.example.com/v1",
    ] {
        let json = format!(
            r#"{{"opencodeApiToken":"tok","strimserverBaseUrl":"https://example.com","inferenceBaseUrl":"{url}"}}"#
        );
        assert!(Config::parse_json(&json).is_ok(), "url {url} should be accepted");
    }
    for url in [
        "https://user@inference.example.com/v1",
        "inference.example.com/v1",
    ] {
        let json = format!(
            r#"{{"opencodeApiToken":"tok","strimserverBaseUrl":"https://example.com","inferenceBaseUrl":"{url}"}}"#
        );
        assert!(Config::parse_json(&json).is_err(), "url {url} should fail");
    }
}

#[test]
fn model_must_be_bare_model_id() {
    for model in ["", "  ", "provider/model", "with space"] {
        let json = format!(
            r#"{{"opencodeApiToken":"tok","strimserverBaseUrl":"https://example.com","model":"{model}"}}"#
        );
        assert!(Config::parse_json(&json).is_err(), "model {model} should fail");
    }
}

#[test]
fn config_path_uses_xdg_then_home_fallback() {
    let xdg_path = config_path_from(Some(Path::new("/tmp/xdg")), Some(Path::new("/home/user")))
        .expect("xdg path");
    assert_eq!(xdg_path, PathBuf::from("/tmp/xdg/strimserver/config.json"));

    let home_path = config_path_from(None, Some(Path::new("/home/user"))).expect("home path");
    assert_eq!(
        home_path,
        PathBuf::from("/home/user/.config/strimserver/config.json")
    );

    let empty_xdg = config_path_from(Some(Path::new("")), Some(Path::new("/home/user")))
        .expect("empty xdg falls back");
    assert_eq!(
        empty_xdg,
        PathBuf::from("/home/user/.config/strimserver/config.json")
    );

    assert!(config_path_from(None, None).is_err());
}

#[test]
fn bootstrap_writes_atomic_0600_file_and_returns_config() {
    let temp = TempDir::new("bootstrap");
    let config_path = temp.path().join("nested").join("strimserver").join("config.json");
    let mut prompt = Vec::new();
    let inputs = vec![
        "token-123".to_owned(),
        "https://controller.example.test:4000/".to_owned(),
    ];
    let mut cursor = 0usize;
    let config = load_or_bootstrap_with(&config_path, &mut prompt, |secret| {
        assert_eq!(secret, cursor == 0, "only token prompt is secret");
        let value = inputs[cursor].clone();
        cursor += 1;
        Ok(value)
    })
    .expect("bootstrap succeeds");

    assert_eq!(config.opencode_api_token, "token-123");
    assert_eq!(config.strimserver_base_url, "https://controller.example.test:4000");
    assert_eq!(
        String::from_utf8(prompt).expect("utf8 prompt"),
        "opencodeApiToken: strimserverBaseUrl: "
    );
    let mode = fs::metadata(&config_path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    let reloaded = Config::load_from_path(&config_path).expect("reload");
    assert_eq!(reloaded, config);
}

#[test]
fn bootstrap_blank_base_url_is_rejected_without_writing_file() {
    let temp = TempDir::new("bootstrap-blank-url");
    let config_path = temp.path().join("config.json");
    let mut prompt = Vec::new();
    let inputs = vec!["token-123".to_owned(), String::new()];
    let mut cursor = 0usize;
    let error = load_or_bootstrap_with(&config_path, &mut prompt, |_| {
        let value = inputs[cursor].clone();
        cursor += 1;
        Ok(value)
    })
    .expect_err("blank base url rejected");
    assert!(error.message().contains("strimserverBaseUrl"));
    assert_eq!(
        String::from_utf8(prompt).expect("utf8 prompt"),
        "opencodeApiToken: strimserverBaseUrl: "
    );
    assert!(!config_path.exists());
}

#[test]
fn existing_config_is_loaded_without_reprompt() {
    let temp = TempDir::new("existing");
    let config_path = temp.path().join("config.json");
    fs::write(&config_path, minimal_json()).expect("write config");
    let mut prompt = Vec::new();
    let config = load_or_bootstrap_with(&config_path, &mut prompt, |_| {
        panic!("must not prompt when config exists");
    })
    .expect("load existing");
    assert_eq!(config.opencode_api_token, "tok");
    assert!(prompt.is_empty());
}

#[test]
fn malformed_existing_config_fails_without_reprompt() {
    let temp = TempDir::new("malformed");
    let config_path = temp.path().join("config.json");
    fs::write(&config_path, b"{not json").expect("write malformed config");
    let mut prompt = Vec::new();
    let error = load_or_bootstrap_with(&config_path, &mut prompt, |_| {
        panic!("must not prompt on malformed config");
    })
    .expect_err("malformed config rejected");
    assert!(error.message().contains("invalid config"));
    assert!(prompt.is_empty());
    assert_eq!(fs::read(&config_path).expect("unchanged"), b"{not json");
}

#[test]
fn bootstrap_rejects_invalid_input_without_writing_file() {
    let temp = TempDir::new("invalid-bootstrap");
    let config_path = temp.path().join("config.json");
    let mut prompt = Vec::new();
    let mut cursor = 0usize;
    let error = load_or_bootstrap_with(&config_path, &mut prompt, |_| {
        cursor += 1;
        Ok(String::new())
    })
    .expect_err("empty token rejected");
    assert!(error.message().contains("opencodeApiToken"));
    assert_eq!(cursor, 1);
    assert!(!config_path.exists());

    let config_path_bad_url = temp.path().join("bad-url.json");
    let mut prompt = Vec::new();
    let lines = vec!["tok".to_owned(), "ftp://example.com".to_owned()];
    let mut index = 0usize;
    let result: Result<Config, ConfigError> =
        load_or_bootstrap_with(&config_path_bad_url, &mut prompt, |_| {
            let value = lines[index].clone();
            index += 1;
            Ok(value)
        });
    assert!(result.is_err());
    assert!(!config_path_bad_url.exists());
}
