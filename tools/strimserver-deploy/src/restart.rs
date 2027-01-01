use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::process::Command;
use std::sync::Arc;

pub const STREAMDECK_APP_NAME: &str = "Elgato Stream Deck";
pub const STREAMDECK_PROCESS_NAME: &str = "Stream Deck";
pub const STREAMDECK_PLUGIN_MATCH: &str = "com.elgato.StreamDeck/Plugins/";
pub const OBS_APP_NAME: &str = "OBS";
const WAIT_ATTEMPTS: u32 = 20;
const WAIT_MILLIS: u64 = 250;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessState {
    pub obs: bool,
    pub streamdeck: bool,
    pub streamdeck_plugins: bool,
}

impl ProcessState {
    pub fn needs_restart(&self) -> bool {
        self.obs || self.streamdeck || self.streamdeck_plugins
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessQuery {
    Obs,
    StreamDeck,
    StreamDeckPlugins,
}

impl ProcessQuery {
    pub fn label(self) -> &'static str {
        match self {
            Self::Obs => "OBS",
            Self::StreamDeck => "Stream Deck",
            Self::StreamDeckPlugins => "Stream Deck plugins",
        }
    }

    pub fn pgrep_args(self) -> Vec<&'static str> {
        match self {
            Self::Obs => vec!["-x", OBS_APP_NAME],
            Self::StreamDeck => vec!["-x", STREAMDECK_PROCESS_NAME],
            Self::StreamDeckPlugins => vec!["-f", STREAMDECK_PLUGIN_MATCH],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub tolerate_failure: bool,
}

impl CommandSpec {
    fn new(program: &str, args: &[&str], tolerate_failure: bool) -> Self {
        Self {
            program: program.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            tolerate_failure,
        }
    }

    pub fn display(&self) -> String {
        let mut parts = vec![shell_quote(&self.program)];
        parts.extend(self.args.iter().map(|arg| shell_quote(arg)));
        parts.join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartPlan {
    pub stop_commands: Vec<CommandSpec>,
    pub waits: Vec<ProcessQuery>,
    pub launch_commands: Vec<CommandSpec>,
}

impl RestartPlan {
    pub fn all_commands(&self) -> Vec<&CommandSpec> {
        self.stop_commands
            .iter()
            .chain(self.launch_commands.iter())
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait RestartControl: Send + Sync {
    fn check(&self, query: ProcessQuery) -> Result<bool, String>;
    fn execute(&self, command: &CommandSpec) -> Result<CommandOutput, String>;
    fn interactive(&self) -> bool;
    fn confirm(&self, prompt: &str, out: &mut dyn Write) -> Result<bool, String>;
    fn sleep(&self, milliseconds: u64);
}

#[derive(Clone)]
pub struct RestartSettings {
    control: Arc<dyn RestartControl>,
}

impl fmt::Debug for RestartSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RestartSettings")
    }
}

impl RestartSettings {
    pub fn new(control: Arc<dyn RestartControl>) -> Self {
        Self { control }
    }

    pub fn disabled() -> Self {
        Self::new(Arc::new(IdleControl))
    }

    pub fn control(&self) -> &dyn RestartControl {
        self.control.as_ref()
    }
}

impl Default for RestartSettings {
    fn default() -> Self {
        Self::new(Arc::new(SystemControl))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestartSummary {
    pub state: ProcessState,
    pub prompted: bool,
    pub restarted: bool,
    pub manual_commands: Vec<String>,
    pub executed_commands: Vec<String>,
    pub warnings: Vec<String>,
}

struct IdleControl;

impl RestartControl for IdleControl {
    fn check(&self, _query: ProcessQuery) -> Result<bool, String> {
        Ok(false)
    }

    fn execute(&self, _command: &CommandSpec) -> Result<CommandOutput, String> {
        Err("restart control is disabled".to_owned())
    }

    fn interactive(&self) -> bool {
        false
    }

    fn confirm(&self, _prompt: &str, _out: &mut dyn Write) -> Result<bool, String> {
        Ok(false)
    }

    fn sleep(&self, _milliseconds: u64) {}
}

struct SystemControl;

impl SystemControl {
    fn pgrep(&self, query: ProcessQuery) -> Result<bool, String> {
        let args = query.pgrep_args();
        let output = Command::new("/usr/bin/pgrep")
            .args(&args)
            .output()
            .map_err(|error| format!("failed to run pgrep: {error}"))?;
        if output.status.success() {
            return Ok(true);
        }
        if output.status.code() == Some(1) {
            return Ok(false);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "pgrep failed for {}: {}",
            query.label(),
            stderr.trim()
        ))
    }
}

impl RestartControl for SystemControl {
    fn check(&self, query: ProcessQuery) -> Result<bool, String> {
        match query {
            ProcessQuery::Obs => self.pgrep(query),
            ProcessQuery::StreamDeck => {
                if self.pgrep(query)? {
                    return Ok(true);
                }
                let output = Command::new("/usr/bin/pgrep")
                    .args(["-f", STREAMDECK_APP_NAME])
                    .output()
                    .map_err(|error| format!("failed to run pgrep: {error}"))?;
                if output.status.success() {
                    return Ok(true);
                }
                if output.status.code() == Some(1) {
                    return Ok(false);
                }
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(format!("pgrep failed for Stream Deck: {}", stderr.trim()))
            }
            ProcessQuery::StreamDeckPlugins => self.pgrep(query),
        }
    }

    fn execute(&self, command: &CommandSpec) -> Result<CommandOutput, String> {
        let output = Command::new(&command.program)
            .args(&command.args)
            .output()
            .map_err(|error| format!("failed to run {}: {error}", command.program))?;
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn interactive(&self) -> bool {
        io::stdin().is_terminal()
    }

    fn confirm(&self, prompt: &str, out: &mut dyn Write) -> Result<bool, String> {
        write!(out, "{prompt} [Y/n] ")
            .map_err(|error| format!("failed to write restart prompt: {error}"))?;
        out.flush()
            .map_err(|error| format!("failed to flush restart prompt: {error}"))?;
        let mut line = String::new();
        let read = io::stdin()
            .read_line(&mut line)
            .map_err(|error| format!("failed to read restart response: {error}"))?;
        if read == 0 {
            return Ok(false);
        }
        let response = line.trim().to_ascii_lowercase();
        Ok(response.is_empty() || response == "y" || response == "yes")
    }

    fn sleep(&self, milliseconds: u64) {
        std::thread::sleep(std::time::Duration::from_millis(milliseconds));
    }
}

pub fn process_matches_streamdeck_plugin(command_line: &str) -> bool {
    command_line.contains(STREAMDECK_PLUGIN_MATCH)
}

pub fn build_restart_plan(state: &ProcessState) -> RestartPlan {
    let mut stop_commands = Vec::new();
    let mut waits = Vec::new();
    let mut launch_commands = Vec::new();
    if state.obs {
        stop_commands.push(CommandSpec::new(
            "/usr/bin/osascript",
            &["-e", "tell application \"OBS\" to quit"],
            false,
        ));
        waits.push(ProcessQuery::Obs);
        launch_commands.push(CommandSpec::new(
            "/usr/bin/open",
            &["-a", OBS_APP_NAME],
            false,
        ));
    }
    if state.streamdeck {
        stop_commands.push(CommandSpec::new(
            "/usr/bin/pkill",
            &["-x", STREAMDECK_PROCESS_NAME],
            true,
        ));
        stop_commands.push(CommandSpec::new(
            "/usr/bin/pkill",
            &["-f", STREAMDECK_APP_NAME],
            true,
        ));
        waits.push(ProcessQuery::StreamDeck);
    }
    if state.streamdeck || state.streamdeck_plugins {
        stop_commands.push(CommandSpec::new(
            "/usr/bin/pkill",
            &["-f", STREAMDECK_PLUGIN_MATCH],
            true,
        ));
        waits.push(ProcessQuery::StreamDeckPlugins);
    }
    if state.streamdeck {
        launch_commands.push(CommandSpec::new(
            "/usr/bin/open",
            &["-a", STREAMDECK_APP_NAME],
            false,
        ));
    }
    RestartPlan {
        stop_commands,
        waits,
        launch_commands,
    }
}

pub fn manual_commands(state: &ProcessState) -> Vec<String> {
    build_restart_plan(state)
        .all_commands()
        .into_iter()
        .map(CommandSpec::display)
        .collect()
}

pub fn offer_restart(
    settings: &RestartSettings,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<RestartSummary, String> {
    let control = settings.control();
    let state = ProcessState {
        obs: control.check(ProcessQuery::Obs)?,
        streamdeck: control.check(ProcessQuery::StreamDeck)?,
        streamdeck_plugins: control.check(ProcessQuery::StreamDeckPlugins)?,
    };
    if !state.needs_restart() {
        return Ok(RestartSummary {
            state,
            ..RestartSummary::default()
        });
    }
    let plan = build_restart_plan(&state);
    let commands = manual_commands(&state);
    if !control.interactive() {
        let _ = writeln!(err, "restart required for OBS or Stream Deck; non-interactive session");
        let _ = writeln!(err, "run these commands manually:");
        for command in &commands {
            let _ = writeln!(err, "  {command}");
        }
        return Ok(RestartSummary {
            state,
            manual_commands: commands,
            ..RestartSummary::default()
        });
    }
    let prompt = restart_prompt(&state);
    let confirmed = control.confirm(&prompt, out)?;
    if !confirmed {
        let _ = writeln!(err, "restart skipped; run these commands manually:");
        for command in &commands {
            let _ = writeln!(err, "  {command}");
        }
        return Ok(RestartSummary {
            state,
            prompted: true,
            manual_commands: commands,
            ..RestartSummary::default()
        });
    }
    let mut warnings = Vec::new();
    let mut executed_commands = Vec::new();
    for command in &plan.stop_commands {
        let output = control.execute(command)?;
        executed_commands.push(command.display());
        if !output.success && !command.tolerate_failure {
            return Err(format!(
                "failed to stop {}: {}",
                command.display(),
                output.stderr.trim()
            ));
        }
    }
    for query in &plan.waits {
        if !wait_until_stopped(control, *query) {
            warnings.push(format!(
                "warning: {} did not exit within the restart timeout; relaunching anyway",
                query.label()
            ));
        }
    }
    for command in &plan.launch_commands {
        let output = control.execute(command)?;
        executed_commands.push(command.display());
        if !output.success && !command.tolerate_failure {
            return Err(format!(
                "failed to relaunch {}: {}",
                command.display(),
                output.stderr.trim()
            ));
        }
    }
    for warning in &warnings {
        let _ = writeln!(err, "strimserver-deploy: {warning}");
    }
    Ok(RestartSummary {
        state,
        prompted: true,
        restarted: true,
        manual_commands: commands,
        executed_commands,
        warnings,
    })
}

fn restart_prompt(state: &ProcessState) -> String {
    let mut targets = Vec::new();
    if state.obs {
        targets.push("OBS");
    }
    if state.streamdeck {
        targets.push("Stream Deck");
    }
    if state.streamdeck_plugins && !state.streamdeck {
        targets.push("orphaned Stream Deck plugin processes");
    }
    format!("Restart {} now?", join_targets(&targets))
}

fn join_targets(targets: &[&str]) -> String {
    match targets {
        [] => "OBS and Stream Deck".to_owned(),
        [one] => (*one).to_owned(),
        [first, second] => format!("{first} and {second}"),
        _ => {
            let head = targets[..targets.len() - 1].join(", ");
            format!("{head}, and {}", targets[targets.len() - 1])
        }
    }
}

fn wait_until_stopped(control: &dyn RestartControl, query: ProcessQuery) -> bool {
    for attempt in 0..WAIT_ATTEMPTS {
        match control.check(query) {
            Ok(false) => return true,
            Ok(true) => {
                if attempt + 1 < WAIT_ATTEMPTS {
                    control.sleep(WAIT_MILLIS);
                }
            }
            Err(_) => return false,
        }
    }
    false
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'-' | b'.' | b'/' | b':' | b'+' | b'=' | b',')
        })
    {
        return value.to_owned();
    }
    let escaped = value.replace('\'', "'\\''");
    format!("'{escaped}'")
}

impl fmt::Display for CommandSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.display())
    }
}
