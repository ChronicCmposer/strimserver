const DRIVER_FLOOR: &str = "620.70.06";
const CONTAINERD_FLOOR: &str = "1.7.16";
const COMPUTE_CAPABILITY: &str = "7.5";
const CDI_SCHEMA: &str = "0.7.0";
const NVENC_LIBRARY: &str = "libnvidia-encode.so.1";
const CUVID_LIBRARY: &str = "libnvcuvid.so.1";

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandOutput {
    success: bool,
    stdout: String,
}

impl CommandOutput {
    #[cfg(test)]
    fn new(success: bool, stdout: &str) -> Self {
        Self {
            success,
            stdout: stdout.to_string(),
        }
    }
}

trait Host {
    fn read_text(&self, path: &str) -> Option<String>;
    fn file_exists(&self, path: &str) -> bool;
    fn run(&self, program: &str, args: &[&str]) -> Option<CommandOutput>;
}

#[cfg(not(test))]
struct SystemHost;

#[cfg(not(test))]
impl Host for SystemHost {
    fn read_text(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn file_exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }

    fn run(&self, program: &str, args: &[&str]) -> Option<CommandOutput> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .ok()?;
        Some(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        })
    }
}

#[derive(Clone, Debug)]
struct Config {
    firmware_root: String,
    cdi_json: String,
    proc_version_file: String,
    device_node: String,
    lib_dirs: Vec<String>,
}

#[cfg(not(test))]
impl Config {
    fn from_env() -> Self {
        Self {
            firmware_root: env_or("NVIDIA_FIRMWARE_ROOT", "/lib/firmware"),
            cdi_json: env_or("CDI_JSON", "/var/run/cdi/nvidia.json"),
            proc_version_file: env_or("NVIDIA_PROC_VERSION_FILE", "/proc/driver/nvidia/version"),
            device_node: env_or("NVIDIA_DEVICE_NODE", "/dev/nvidia0"),
            lib_dirs: vec![
                "/usr/lib64".to_string(),
                "/usr/lib/x86_64-linux-gnu".to_string(),
                "/usr/lib/aarch64-linux-gnu".to_string(),
                "/usr/lib".to_string(),
            ],
        }
    }
}

#[cfg(not(test))]
fn env_or(name: &str, default: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => value,
        _ => default.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CheckResult {
    description: String,
    passed: bool,
}

impl CheckResult {
    fn new(passed: bool, description: String) -> Self {
        Self { description, passed }
    }
}

fn is_version(value: &str) -> bool {
    let mut segments = 0usize;
    for segment in value.split('.') {
        if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        segments += 1;
    }
    segments > 0
}

fn version_components(value: &str) -> Option<Vec<u64>> {
    if value.is_empty() {
        return None;
    }
    value
        .split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                part.parse::<u64>().ok()
            }
        })
        .collect()
}

fn version_at_least(installed: &str, minimum: &str) -> bool {
    let Some(have) = version_components(installed) else {
        return false;
    };
    let Some(want) = version_components(minimum) else {
        return false;
    };
    let count = have.len().max(want.len());
    for index in 0..count {
        let left = have.get(index).copied().unwrap_or(0);
        let right = want.get(index).copied().unwrap_or(0);
        if left > right {
            return true;
        }
        if left < right {
            return false;
        }
    }
    true
}

fn versions_equal(left: &str, right: &str) -> bool {
    let (Some(have), Some(want)) = (version_components(left), version_components(right)) else {
        return false;
    };
    let count = have.len().max(want.len());
    (0..count).all(|index| {
        have.get(index).copied().unwrap_or(0) == want.get(index).copied().unwrap_or(0)
    })
}

fn first_version_token(text: &str) -> Option<String> {
    for line in text.lines() {
        let cleaned = line.replace('\r', " ").replace(',', " ");
        for token in cleaned.split_whitespace() {
            if is_version(token) {
                return Some(token.to_string());
            }
        }
    }
    None
}

fn parse_proc_version(text: &str) -> Option<String> {
    for line in text.lines() {
        if line.contains("NVRM version:") {
            for token in line.split_whitespace() {
                if is_version(token) {
                    return Some(token.to_string());
                }
            }
        }
    }
    None
}

fn parse_containerd_version(text: &str) -> Option<String> {
    let mut tokens = text.split_whitespace();
    tokens.next()?;
    tokens.next()?;
    let raw = tokens.next()?;
    let version = raw.strip_prefix('v').unwrap_or(raw);
    if is_version(version) {
        Some(version.to_string())
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries
                .iter()
                .rev()
                .find(|(entry_key, _)| entry_key == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
}

impl JsonParser {
    fn new(input: &str) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let value = self.peek()?;
        self.pos += 1;
        Some(value)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Option<Json> {
        self.skip_ws();
        match self.peek()? {
            '{' => self.parse_object(),
            '[' => self.parse_array(),
            '"' => self.parse_string().map(Json::String),
            't' => {
                self.parse_literal("true")?;
                Some(Json::Bool(true))
            }
            'f' => {
                self.parse_literal("false")?;
                Some(Json::Bool(false))
            }
            'n' => {
                self.parse_literal("null")?;
                Some(Json::Null)
            }
            '-' | '0'..='9' => self.parse_number(),
            _ => None,
        }
    }

    fn parse_literal(&mut self, literal: &str) -> Option<()> {
        for expected in literal.chars() {
            if self.bump()? != expected {
                return None;
            }
        }
        Some(())
    }

    fn parse_number(&mut self) -> Option<Json> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        let mut digits = 0usize;
        while matches!(self.peek(), Some('0'..='9')) {
            self.pos += 1;
            digits += 1;
        }
        if digits == 0 {
            return None;
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            let mut fraction = 0usize;
            while matches!(self.peek(), Some('0'..='9')) {
                self.pos += 1;
                fraction += 1;
            }
            if fraction == 0 {
                return None;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            let mut exponent = 0usize;
            while matches!(self.peek(), Some('0'..='9')) {
                self.pos += 1;
                exponent += 1;
            }
            if exponent == 0 {
                return None;
            }
        }
        Some(Json::Number(self.chars[start..self.pos].iter().collect()))
    }

    fn parse_hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let digit = self.bump()?.to_digit(16)?;
            value = value * 16 + digit;
        }
        Some(value)
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.bump()? != '"' {
            return None;
        }
        let mut output = String::new();
        loop {
            let character = self.bump()?;
            match character {
                '"' => return Some(output),
                '\\' => {
                    let escaped = self.bump()?;
                    match escaped {
                        '"' => output.push('"'),
                        '\\' => output.push('\\'),
                        '/' => output.push('/'),
                        'b' => output.push('\u{0008}'),
                        'f' => output.push('\u{000C}'),
                        'n' => output.push('\n'),
                        'r' => output.push('\r'),
                        't' => output.push('\t'),
                        'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.bump()? != '\\' || self.bump()? != 'u' {
                                    return None;
                                }
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return None;
                                }
                                let combined = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                output.push(char::from_u32(combined)?);
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return None;
                            } else {
                                output.push(char::from_u32(code)?);
                            }
                        }
                        _ => return None,
                    }
                }
                character if (character as u32) < 0x20 => return None,
                character => output.push(character),
            }
        }
    }

    fn parse_object(&mut self) -> Option<Json> {
        if self.bump()? != '{' {
            return None;
        }
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Some(Json::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump()? != ':' {
                return None;
            }
            let value = self.parse_value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.bump()? {
                ',' => continue,
                '}' => return Some(Json::Object(entries)),
                _ => return None,
            }
        }
    }

    fn parse_array(&mut self) -> Option<Json> {
        if self.bump()? != '[' {
            return None;
        }
        let mut values = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Some(Json::Array(values));
        }
        loop {
            values.push(self.parse_value()?);
            self.skip_ws();
            match self.bump()? {
                ',' => continue,
                ']' => return Some(Json::Array(values)),
                _ => return None,
            }
        }
    }
}

fn parse_json(input: &str) -> Option<Json> {
    let mut parser = JsonParser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos == parser.chars.len() {
        Some(value)
    } else {
        None
    }
}

struct CdiInfo {
    schema: String,
    driver: Option<String>,
}

fn cdi_driver_candidate(value: &str) -> bool {
    value.matches('.').count() == 2
        && matches!(value.chars().next(), Some(character) if character.is_ascii_digit())
}

fn parse_cdi(text: &str) -> Option<CdiInfo> {
    let document = parse_json(text)?;
    let schema = match document.get("cdiVersion") {
        Some(Json::String(value)) => value.clone(),
        _ => return None,
    };
    let mut driver = None;
    if let Some(Json::Array(devices)) = document.get("devices") {
        for device in devices {
            if let Some(Json::Object(attributes)) = device.get("attributes") {
                for (_, value) in attributes {
                    let candidate = match value {
                        Json::String(value) => value.clone(),
                        Json::Number(value) => value.clone(),
                        _ => continue,
                    };
                    if cdi_driver_candidate(&candidate) {
                        driver = Some(candidate);
                        break;
                    }
                }
            }
            if driver.is_some() {
                break;
            }
        }
    }
    Some(CdiInfo { schema, driver })
}

fn smi_version<H: Host>(host: &H, query: &str) -> Option<String> {
    let output = host.run("nvidia-smi", &[query, "--format=csv,noheader"])?;
    if !output.success {
        return None;
    }
    first_version_token(&output.stdout)
}

fn containerd_version<H: Host>(host: &H) -> Option<String> {
    let output = host.run("containerd", &["--version"])?;
    if !output.success {
        return None;
    }
    parse_containerd_version(&output.stdout)
}

fn find_library<H: Host>(host: &H, directories: &[String], library: &str) -> Option<String> {
    for directory in directories {
        let candidate = std::path::Path::new(directory)
            .join(library)
            .to_string_lossy()
            .into_owned();
        if host.file_exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn display_optional(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("none")
}

fn dcgm_checks<H: Host>(host: &H, results: &mut Vec<CheckResult>) {
    let dcgm = host.run("systemctl", &["is-active", "--quiet", "nvidia-dcgm.service"]);
    let exporter = host.run(
        "systemctl",
        &["is-active", "--quiet", "nvidia-dcgm-exporter.service"],
    );
    match (dcgm, exporter) {
        (Some(dcgm), Some(exporter)) => {
            results.push(CheckResult::new(
                !dcgm.success,
                "nvidia-dcgm.service is inactive".to_string(),
            ));
            results.push(CheckResult::new(
                !exporter.success,
                "nvidia-dcgm-exporter.service is inactive".to_string(),
            ));
        }
        _ => results.push(CheckResult::new(
            false,
            "systemctl is available to check DCGM state".to_string(),
        )),
    }
}

fn run_checks<H: Host>(host: &H, config: &Config) -> Vec<CheckResult> {
    let mut results = Vec::new();

    let driver = smi_version(host, "--query-gpu=driver_version");
    results.push(CheckResult::new(
        driver.is_some(),
        format!("driver detected ({})", display_optional(&driver)),
    ));
    results.push(CheckResult::new(
        driver
            .as_deref()
            .is_some_and(|value| version_at_least(value, DRIVER_FLOOR)),
        format!("driver >= floor {DRIVER_FLOOR}"),
    ));

    let proc_driver = host
        .read_text(&config.proc_version_file)
        .and_then(|text| parse_proc_version(&text));
    results.push(CheckResult::new(
        proc_driver
            .as_deref()
            .is_some_and(|value| version_at_least(value, DRIVER_FLOOR)),
        format!(
            "proc reports driver >= floor {DRIVER_FLOOR} (found {})",
            display_optional(&proc_driver)
        ),
    ));
    results.push(CheckResult::new(
        matches!((&driver, &proc_driver), (Some(smi), Some(proc_)) if versions_equal(smi, proc_)),
        format!(
            "loaded /proc driver matches nvidia-smi (proc {}, smi {})",
            display_optional(&proc_driver),
            display_optional(&driver)
        ),
    ));

    results.push(CheckResult::new(
        host.file_exists(&config.device_node),
        format!("GPU device node exists at {}", config.device_node),
    ));

    dcgm_checks(host, &mut results);

    let capability = smi_version(host, "--query-gpu=compute_cap");
    results.push(CheckResult::new(
        capability.as_deref() == Some(COMPUTE_CAPABILITY),
        format!(
            "compute capability is {COMPUTE_CAPABILITY} (found {})",
            display_optional(&capability)
        ),
    ));

    let gsp = format!(
        "{}/nvidia/{DRIVER_FLOOR}/gsp_tu10x.bin",
        config.firmware_root.trim_end_matches('/')
    );
    results.push(CheckResult::new(
        host.file_exists(&gsp),
        format!("GSP firmware present at {gsp}"),
    ));

    let nvenc = find_library(host, &config.lib_dirs, NVENC_LIBRARY);
    results.push(CheckResult::new(
        nvenc.is_some(),
        format!(
            "NVENC userspace library {NVENC_LIBRARY} present (found {})",
            display_optional(&nvenc)
        ),
    ));

    let cuvid = find_library(host, &config.lib_dirs, CUVID_LIBRARY);
    results.push(CheckResult::new(
        cuvid.is_some(),
        format!(
            "CUVID userspace library {CUVID_LIBRARY} present (found {})",
            display_optional(&cuvid)
        ),
    ));

    if host.file_exists(&config.cdi_json) {
        let cdi = host.read_text(&config.cdi_json).and_then(|text| parse_cdi(&text));
        let schema = cdi.as_ref().map(|info| info.schema.clone());
        results.push(CheckResult::new(
            schema.as_deref() == Some(CDI_SCHEMA),
            format!(
                "CDI spec schema is {CDI_SCHEMA} (found {})",
                display_optional(&schema)
            ),
        ));
        let cdi_driver = cdi.and_then(|info| info.driver);
        results.push(CheckResult::new(
            cdi_driver
                .as_deref()
                .is_some_and(|value| version_at_least(value, DRIVER_FLOOR)),
            format!(
                "CDI spec names driver {DRIVER_FLOOR} (found {})",
                display_optional(&cdi_driver)
            ),
        ));
    } else {
        results.push(CheckResult::new(
            false,
            format!("CDI spec exists at {}", config.cdi_json),
        ));
    }

    let containerd = containerd_version(host);
    results.push(CheckResult::new(
        containerd
            .as_deref()
            .is_some_and(|value| version_at_least(value, CONTAINERD_FLOOR)),
        format!(
            "containerd >= {CONTAINERD_FLOOR} (found {})",
            display_optional(&containerd)
        ),
    ));

    results
}

fn exit_code(results: &[CheckResult]) -> i32 {
    if results.iter().all(|result| result.passed) {
        0
    } else {
        1
    }
}

fn render_line(result: &CheckResult) -> String {
    format!(
        "{}: {}",
        if result.passed { "ok" } else { "FAIL" },
        result.description
    )
}

#[cfg(not(test))]
fn main() {
    let config = Config::from_env();
    let results = run_checks(&SystemHost, &config);
    let mut failures = 0usize;
    for result in &results {
        let line = render_line(result);
        if result.passed {
            println!("{line}");
        } else {
            eprintln!("{line}");
            failures += 1;
        }
    }
    if failures == 0 {
        println!("\nGPU acceptance passed");
        return;
    }
    eprintln!("\n{failures} acceptance check(s) failed");
    std::process::exit(exit_code(&results));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct FakeHost {
        files: HashMap<String, String>,
        commands: HashMap<String, CommandOutput>,
    }

    impl FakeHost {
        fn set_command(&mut self, program: &str, args: &[&str], output: CommandOutput) {
            self.commands.insert(command_key(program, args), output);
        }

        fn set_file(&mut self, path: &str, content: &str) {
            self.files.insert(path.to_string(), content.to_string());
        }

        fn remove_file(&mut self, path: &str) {
            self.files.remove(path);
        }

        fn remove_command(&mut self, program: &str, args: &[&str]) {
            self.commands.remove(&command_key(program, args));
        }
    }

    impl Host for FakeHost {
        fn read_text(&self, path: &str) -> Option<String> {
            self.files.get(path).cloned()
        }

        fn file_exists(&self, path: &str) -> bool {
            self.files.contains_key(path)
        }

        fn run(&self, program: &str, args: &[&str]) -> Option<CommandOutput> {
            self.commands.get(&command_key(program, args)).cloned()
        }
    }

    fn command_key(program: &str, args: &[&str]) -> String {
        format!("{} {}", program, args.join(" "))
    }

    const PROC_PATH: &str = "/proc/driver/nvidia/version";
    const DEVICE_PATH: &str = "/dev/nvidia0";
    const FIRMWARE_PATH: &str = "/lib/firmware/nvidia/620.70.06/gsp_tu10x.bin";
    const CDI_PATH: &str = "/var/run/cdi/nvidia.json";
    const NVENC_PATH: &str = "/usr/lib64/libnvidia-encode.so.1";
    const CUVID_PATH: &str = "/usr/lib64/libnvcuvid.so.1";

    fn test_config() -> Config {
        Config {
            firmware_root: "/lib/firmware".to_string(),
            cdi_json: CDI_PATH.to_string(),
            proc_version_file: PROC_PATH.to_string(),
            device_node: DEVICE_PATH.to_string(),
            lib_dirs: vec!["/usr/lib64".to_string()],
        }
    }

    fn passing_cdi() -> &'static str {
        "{\"cdiVersion\":\"0.7.0\",\"devices\":[{\"attributes\":{\"driverVersion\":\"620.70.06\"}}]}"
    }

    fn passing_host() -> FakeHost {
        let mut host = FakeHost::default();
        host.set_command(
            "nvidia-smi",
            &["--query-gpu=driver_version", "--format=csv,noheader"],
            CommandOutput::new(true, "620.70.06\n"),
        );
        host.set_command(
            "nvidia-smi",
            &["--query-gpu=compute_cap", "--format=csv,noheader"],
            CommandOutput::new(true, "7.5\n"),
        );
        host.set_command(
            "containerd",
            &["--version"],
            CommandOutput::new(
                true,
                "containerd github.com/containerd/containerd v1.7.16 0123456789\n",
            ),
        );
        host.set_command(
            "systemctl",
            &["is-active", "--quiet", "nvidia-dcgm.service"],
            CommandOutput::new(false, ""),
        );
        host.set_command(
            "systemctl",
            &["is-active", "--quiet", "nvidia-dcgm-exporter.service"],
            CommandOutput::new(false, ""),
        );
        host.set_file(
            PROC_PATH,
            "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  620.70.06  Release Build\n",
        );
        host.set_file(DEVICE_PATH, "");
        host.set_file(FIRMWARE_PATH, "");
        host.set_file(NVENC_PATH, "");
        host.set_file(CUVID_PATH, "");
        host.set_file(CDI_PATH, passing_cdi());
        host
    }

    fn failed_descriptions(results: &[CheckResult]) -> Vec<String> {
        results
            .iter()
            .filter(|result| !result.passed)
            .map(|result| result.description.clone())
            .collect()
    }

    #[test]
    fn version_at_least_compares_numeric_components() {
        assert!(version_at_least("620.70.06", "620.70.06"));
        assert!(version_at_least("620.70.6", "620.70.06"));
        assert!(!version_at_least("620.8.0", "620.70.06"));
        assert!(version_at_least("620.70.07", "620.70.06"));
        assert!(version_at_least("621.0.0", "620.70.06"));
        assert!(!version_at_least("620.70.05", "620.70.06"));
        assert!(!version_at_least("595.112.07", "620.70.06"));
        assert!(!version_at_least("620.70", "620.70.06"));
        assert!(!version_at_least("not-a-version", "620.70.06"));
        assert!(!version_at_least("620..06", "620.70.06"));
        assert!(!version_at_least("", "620.70.06"));
    }

    #[test]
    fn versions_equal_ignores_trailing_zero_spelling() {
        assert!(versions_equal("620.70.06", "620.70.06"));
        assert!(versions_equal("620.70.6", "620.70.06"));
        assert!(versions_equal("620.70", "620.70.00"));
        assert!(!versions_equal("620.70.07", "620.70.06"));
        assert!(!versions_equal("bad", "620.70.06"));
    }

    #[test]
    fn first_version_token_skips_headers_and_delimiters() {
        assert_eq!(
            first_version_token("driver_version\n620.70.06\n").as_deref(),
            Some("620.70.06")
        );
        assert_eq!(
            first_version_token("620.70.06, 7.5\r\n").as_deref(),
            Some("620.70.06")
        );
        assert_eq!(first_version_token("[N/A]\n").as_deref(), None);
        assert_eq!(first_version_token("7.5").as_deref(), Some("7.5"));
    }

    #[test]
    fn proc_version_reads_nvrm_line() {
        let text = "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  620.70.06  Release Build  (build 123)\n";
        assert_eq!(parse_proc_version(text).as_deref(), Some("620.70.06"));
        assert_eq!(parse_proc_version("unrelated 620.70.06\n").as_deref(), None);
    }

    #[test]
    fn containerd_version_parses_third_token() {
        assert_eq!(
            parse_containerd_version(
                "containerd github.com/containerd/containerd v1.7.16 0123456789\n"
            )
            .as_deref(),
            Some("1.7.16")
        );
        assert_eq!(
            parse_containerd_version("containerd containerd.io 1.7.16\n").as_deref(),
            Some("1.7.16")
        );
        assert_eq!(parse_containerd_version("containerd v1.7.16\n").as_deref(), None);
        assert_eq!(parse_containerd_version("containerd x bad\n").as_deref(), None);
    }

    #[test]
    fn parse_cdi_extracts_schema_and_driver() {
        let info = parse_cdi(passing_cdi()).expect("cdi");
        assert_eq!(info.schema, "0.7.0");
        assert_eq!(info.driver.as_deref(), Some("620.70.06"));
        let annotated = parse_cdi(
            "{\"cdiVersion\":\"0.7.0\",\"devices\":[{\"annotations\":{\"driver\":\"620.70.06\"}}]}",
        )
        .expect("cdi");
        assert_eq!(annotated.driver, None);
        assert!(parse_cdi("{not json").is_none());
        assert!(parse_cdi("{\"devices\":[]}").is_none());
    }

    #[test]
    fn all_checks_pass_on_healthy_host() {
        let results = run_checks(&passing_host(), &test_config());
        assert_eq!(results.len(), 14);
        assert!(results.iter().all(|result| result.passed));
        assert_eq!(exit_code(&results), 0);
    }

    #[test]
    fn driver_below_floor_fails() {
        let mut host = passing_host();
        host.set_command(
            "nvidia-smi",
            &["--query-gpu=driver_version", "--format=csv,noheader"],
            CommandOutput::new(true, "595.112.07\n"),
        );
        host.set_file(
            PROC_PATH,
            "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  595.112.07  Release Build\n",
        );
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec![
                "driver >= floor 620.70.06".to_string(),
                "proc reports driver >= floor 620.70.06 (found 595.112.07)".to_string(),
            ]
        );
        assert_eq!(exit_code(&results), 1);
    }

    #[test]
    fn proc_driver_disagreement_fails() {
        let mut host = passing_host();
        host.set_file(
            PROC_PATH,
            "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  620.70.07  Release Build\n",
        );
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec!["loaded /proc driver matches nvidia-smi (proc 620.70.07, smi 620.70.06)".to_string()]
        );
    }

    #[test]
    fn missing_nvidia_smi_fails_driver_checks() {
        let mut host = passing_host();
        host.remove_command("nvidia-smi", &["--query-gpu=driver_version", "--format=csv,noheader"]);
        host.remove_command("nvidia-smi", &["--query-gpu=compute_cap", "--format=csv,noheader"]);
        let results = run_checks(&host, &test_config());
        let failed = failed_descriptions(&results);
        assert!(failed.contains(&"driver detected (none)".to_string()));
        assert!(failed.contains(&"driver >= floor 620.70.06".to_string()));
        assert!(failed.contains(&"loaded /proc driver matches nvidia-smi (proc 620.70.06, smi none)".to_string()));
        assert!(failed.contains(&"compute capability is 7.5 (found none)".to_string()));
    }

    #[test]
    fn missing_device_and_gsp_firmware_fail() {
        let mut host = passing_host();
        host.remove_file(DEVICE_PATH);
        host.remove_file(FIRMWARE_PATH);
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec![
                "GPU device node exists at /dev/nvidia0".to_string(),
                "GSP firmware present at /lib/firmware/nvidia/620.70.06/gsp_tu10x.bin".to_string(),
            ]
        );
    }

    #[test]
    fn active_dcgm_units_fail() {
        let mut host = passing_host();
        host.set_command(
            "systemctl",
            &["is-active", "--quiet", "nvidia-dcgm.service"],
            CommandOutput::new(true, "active\n"),
        );
        host.set_command(
            "systemctl",
            &["is-active", "--quiet", "nvidia-dcgm-exporter.service"],
            CommandOutput::new(true, "active\n"),
        );
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec![
                "nvidia-dcgm.service is inactive".to_string(),
                "nvidia-dcgm-exporter.service is inactive".to_string(),
            ]
        );
    }

    #[test]
    fn missing_systemctl_fails_dcgm_check() {
        let mut host = passing_host();
        host.remove_command("systemctl", &["is-active", "--quiet", "nvidia-dcgm.service"]);
        host.remove_command("systemctl", &["is-active", "--quiet", "nvidia-dcgm-exporter.service"]);
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec!["systemctl is available to check DCGM state".to_string()]
        );
    }

    #[test]
    fn compute_capability_must_be_7_5() {
        let mut host = passing_host();
        host.set_command(
            "nvidia-smi",
            &["--query-gpu=compute_cap", "--format=csv,noheader"],
            CommandOutput::new(true, "8.6\n"),
        );
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec!["compute capability is 7.5 (found 8.6)".to_string()]
        );
    }

    #[test]
    fn missing_nvenc_and_cuvid_libraries_fail() {
        let mut host = passing_host();
        host.remove_file(NVENC_PATH);
        host.remove_file(CUVID_PATH);
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec![
                "NVENC userspace library libnvidia-encode.so.1 present (found none)".to_string(),
                "CUVID userspace library libnvcuvid.so.1 present (found none)".to_string(),
            ]
        );
    }

    #[test]
    fn libraries_found_in_alternate_directory() {
        let mut host = passing_host();
        host.remove_file(NVENC_PATH);
        host.remove_file(CUVID_PATH);
        host.set_file("/usr/lib/aarch64-linux-gnu/libnvidia-encode.so.1", "");
        host.set_file("/usr/lib/aarch64-linux-gnu/libnvcuvid.so.1", "");
        let mut config = test_config();
        config.lib_dirs = vec![
            "/usr/lib64".to_string(),
            "/usr/lib/aarch64-linux-gnu".to_string(),
        ];
        let results = run_checks(&host, &config);
        assert!(results.iter().all(|result| result.passed));
        assert!(results.iter().any(|result| result.description
            == "NVENC userspace library libnvidia-encode.so.1 present (found /usr/lib/aarch64-linux-gnu/libnvidia-encode.so.1)"));
        assert!(results.iter().any(|result| result.description
            == "CUVID userspace library libnvcuvid.so.1 present (found /usr/lib/aarch64-linux-gnu/libnvcuvid.so.1)"));
    }

    #[test]
    fn missing_cdi_spec_fails() {
        let mut host = passing_host();
        host.remove_file(CDI_PATH);
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec!["CDI spec exists at /var/run/cdi/nvidia.json".to_string()]
        );
    }

    #[test]
    fn invalid_cdi_spec_fails_schema_and_driver() {
        let mut host = passing_host();
        host.set_file(CDI_PATH, "{not json");
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec![
                "CDI spec schema is 0.7.0 (found none)".to_string(),
                "CDI spec names driver 620.70.06 (found none)".to_string(),
            ]
        );
    }

    #[test]
    fn cdi_schema_and_driver_must_match() {
        let mut host = passing_host();
        host.set_file(
            CDI_PATH,
            "{\"cdiVersion\":\"0.6.0\",\"devices\":[{\"attributes\":{\"driverVersion\":\"595.112.07\"}}]}",
        );
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec![
                "CDI spec schema is 0.7.0 (found 0.6.0)".to_string(),
                "CDI spec names driver 620.70.06 (found 595.112.07)".to_string(),
            ]
        );
    }

    #[test]
    fn containerd_below_floor_or_missing_fails() {
        let mut host = passing_host();
        host.set_command(
            "containerd",
            &["--version"],
            CommandOutput::new(true, "containerd github.com/containerd/containerd v1.7.15 abc\n"),
        );
        let results = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&results),
            vec!["containerd >= 1.7.16 (found 1.7.15)".to_string()]
        );
        host.remove_command("containerd", &["--version"]);
        let missing = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&missing),
            vec!["containerd >= 1.7.16 (found none)".to_string()]
        );
        host.set_command(
            "containerd",
            &["--version"],
            CommandOutput::new(false, "containerd github.com/containerd/containerd v1.7.16 abc\n"),
        );
        let failing = run_checks(&host, &test_config());
        assert_eq!(
            failed_descriptions(&failing),
            vec!["containerd >= 1.7.16 (found none)".to_string()]
        );
    }

    #[test]
    fn exit_code_and_rendering_reflect_failures() {
        let passing = CheckResult::new(true, "example ok".to_string());
        let failing = CheckResult::new(false, "example fail".to_string());
        assert_eq!(exit_code(std::slice::from_ref(&passing)), 0);
        assert_eq!(exit_code(&[passing.clone(), failing.clone()]), 1);
        assert_eq!(render_line(&passing), "ok: example ok");
        assert_eq!(render_line(&failing), "FAIL: example fail");
    }
}
