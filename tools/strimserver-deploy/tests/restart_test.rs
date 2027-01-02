use std::io::Write;
use std::sync::Mutex;

use strimserver_deploy::restart::{
    CommandOutput, CommandSpec, ProcessQuery, ProcessState, RestartControl, RestartSettings,
    build_restart_plan, manual_commands, offer_restart, process_matches_streamdeck_plugin,
};

#[derive(Debug, Default)]
struct FakeState {
    running: ProcessState,
    interactive: bool,
    confirm: bool,
    executed: Vec<String>,
    sleeps: Vec<u64>,
    checks: Vec<ProcessQuery>,
    fail_program: Option<String>,
    keep_running: bool,
}

struct FakeControl {
    state: Mutex<FakeState>,
}

impl FakeControl {
    fn new(running: ProcessState) -> Self {
        Self {
            state: Mutex::new(FakeState {
                running,
                confirm: true,
                ..FakeState::default()
            }),
        }
    }

    fn interactive(mut self, interactive: bool) -> Self {
        self.state.get_mut().unwrap().interactive = interactive;
        self
    }

    fn confirm(mut self, confirm: bool) -> Self {
        self.state.get_mut().unwrap().confirm = confirm;
        self
    }

    fn fail_program(mut self, program: &str) -> Self {
        self.state.get_mut().unwrap().fail_program = Some(program.to_owned());
        self
    }

    fn keep_running(mut self, keep: bool) -> Self {
        self.state.get_mut().unwrap().keep_running = keep;
        self
    }
}

impl RestartControl for FakeControl {
    fn check(&self, query: ProcessQuery) -> Result<bool, String> {
        let mut state = self.state.lock().unwrap();
        state.checks.push(query);
        Ok(match query {
            ProcessQuery::Obs => state.running.obs,
            ProcessQuery::StreamDeck => state.running.streamdeck,
            ProcessQuery::StreamDeckPlugins => state.running.streamdeck_plugins,
        })
    }

    fn execute(&self, command: &CommandSpec) -> Result<CommandOutput, String> {
        let mut state = self.state.lock().unwrap();
        state.executed.push(command.display());
        if state.fail_program.as_deref() == Some(command.program.as_str()) {
            return Ok(CommandOutput {
                success: false,
                stdout: String::new(),
                stderr: "simulated failure".to_owned(),
            });
        }
        if (command.program.ends_with("pkill") || command.program.ends_with("osascript"))
            && !state.keep_running
        {
            state.running = ProcessState::default();
        }
        Ok(CommandOutput {
            success: true,
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    fn interactive(&self) -> bool {
        self.state.lock().unwrap().interactive
    }

    fn confirm(&self, prompt: &str, out: &mut dyn Write) -> Result<bool, String> {
        let _ = write!(out, "{prompt} [Y/n] ");
        Ok(self.state.lock().unwrap().confirm)
    }

    fn sleep(&self, milliseconds: u64) {
        self.state.lock().unwrap().sleeps.push(milliseconds);
    }
}

fn run_offer(control: FakeControl) -> (Result<strimserver_deploy::restart::RestartSummary, String>, String, String) {
    let settings = RestartSettings::new(std::sync::Arc::new(control));
    let mut out = Vec::new();
    let mut err = Vec::new();
    let result = offer_restart(&settings, &mut out, &mut err);
    (
        result,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn plan_kills_streamdeck_and_orphan_plugins_before_relaunch() {
    let state = ProcessState {
        obs: false,
        streamdeck: true,
        streamdeck_plugins: true,
    };
    let plan = build_restart_plan(&state);
    let stop: Vec<String> = plan.stop_commands.iter().map(CommandSpec::display).collect();
    assert_eq!(
        stop,
        vec![
            "/usr/bin/pkill -x 'Stream Deck'",
            "/usr/bin/pkill -f 'Elgato Stream Deck'",
            "/usr/bin/pkill -f com.elgato.StreamDeck/Plugins/",
        ]
    );
    assert_eq!(plan.waits, vec![ProcessQuery::StreamDeck, ProcessQuery::StreamDeckPlugins]);
    let launch: Vec<String> = plan.launch_commands.iter().map(CommandSpec::display).collect();
    assert_eq!(launch, vec!["/usr/bin/open -a 'Elgato Stream Deck'"]);
}

#[test]
fn plan_stops_orphan_plugins_without_launching_streamdeck() {
    let state = ProcessState {
        obs: false,
        streamdeck: false,
        streamdeck_plugins: true,
    };
    let plan = build_restart_plan(&state);
    assert_eq!(plan.stop_commands.len(), 1);
    assert_eq!(
        plan.stop_commands[0].display(),
        "/usr/bin/pkill -f com.elgato.StreamDeck/Plugins/"
    );
    assert!(plan.launch_commands.is_empty());
    assert_eq!(manual_commands(&state).len(), 1);
}

#[test]
fn plan_quits_and_relaunches_obs_and_streamdeck_in_order() {
    let state = ProcessState {
        obs: true,
        streamdeck: true,
        streamdeck_plugins: false,
    };
    let plan = build_restart_plan(&state);
    let commands: Vec<String> = plan
        .all_commands()
        .into_iter()
        .map(CommandSpec::display)
        .collect();
    assert_eq!(
        commands,
        vec![
            "/usr/bin/osascript -e 'tell application \"OBS\" to quit'",
            "/usr/bin/pkill -x 'Stream Deck'",
            "/usr/bin/pkill -f 'Elgato Stream Deck'",
            "/usr/bin/pkill -f com.elgato.StreamDeck/Plugins/",
            "/usr/bin/open -a OBS",
            "/usr/bin/open -a 'Elgato Stream Deck'",
        ]
    );
    assert_eq!(plan.waits, vec![ProcessQuery::Obs, ProcessQuery::StreamDeck, ProcessQuery::StreamDeckPlugins]);
}

#[test]
fn plugin_matcher_handles_node_app_bundle_paths_and_orphans() {
    assert!(process_matches_streamdeck_plugin(
        "/opt/homebrew/bin/node /Users/op/Library/Application Support/com.elgato.StreamDeck/Plugins/cc.cmposer.strimserver.sdPlugin/bin/plugin.js"
    ));
    assert!(process_matches_streamdeck_plugin(
        "com.elgato.StreamDeck/Plugins/com.elgato.youtube.sdPlugin/bin/plugin.js"
    ));
    assert!(!process_matches_streamdeck_plugin("Elgato Stream Deck"));
    assert!(!process_matches_streamdeck_plugin("/usr/bin/node other.js"));
    assert_eq!(
        ProcessQuery::StreamDeckPlugins.pgrep_args(),
        vec!["-f", "com.elgato.StreamDeck/Plugins/"]
    );
}

#[test]
fn interactive_restart_executes_stop_wait_and_launch() {
    let control = FakeControl::new(ProcessState {
        obs: true,
        streamdeck: true,
        streamdeck_plugins: true,
    })
    .interactive(true)
    .confirm(true);
    let (result, out, err) = run_offer(control);
    let summary = result.expect("restart summary");
    assert!(summary.prompted);
    assert!(summary.restarted);
    assert!(out.starts_with("Restart OBS and Stream Deck now? [Y/n] "), "out={out}");
    assert!(err.is_empty());
    assert_eq!(
        summary.executed_commands,
        vec![
            "/usr/bin/osascript -e 'tell application \"OBS\" to quit'",
            "/usr/bin/pkill -x 'Stream Deck'",
            "/usr/bin/pkill -f 'Elgato Stream Deck'",
            "/usr/bin/pkill -f com.elgato.StreamDeck/Plugins/",
            "/usr/bin/open -a OBS",
            "/usr/bin/open -a 'Elgato Stream Deck'",
        ]
    );
}

#[test]
fn declining_restart_prints_manual_commands_without_executing() {
    let control = FakeControl::new(ProcessState {
        obs: false,
        streamdeck: true,
        streamdeck_plugins: true,
    })
    .interactive(true)
    .confirm(false);
    let (result, out, err) = run_offer(control);
    let summary = result.expect("restart summary");
    assert!(summary.prompted);
    assert!(!summary.restarted);
    assert!(summary.executed_commands.is_empty());
    assert!(out.starts_with("Restart Stream Deck now? [Y/n] "));
    assert!(err.contains("restart skipped"));
    assert!(err.contains("/usr/bin/pkill -x 'Stream Deck'"));
    assert!(err.contains("/usr/bin/open -a 'Elgato Stream Deck'"));
}

#[test]
fn non_interactive_restart_prints_exact_manual_commands() {
    let control = FakeControl::new(ProcessState {
        obs: true,
        streamdeck: false,
        streamdeck_plugins: false,
    })
    .interactive(false);
    let (result, out, err) = run_offer(control);
    let summary = result.expect("restart summary");
    assert!(!summary.prompted);
    assert!(!summary.restarted);
    assert!(out.is_empty());
    assert!(err.contains("non-interactive session"));
    assert!(err.contains("/usr/bin/osascript -e 'tell application \"OBS\" to quit'"));
    assert!(err.contains("/usr/bin/open -a OBS"));
}

#[test]
fn idle_processes_do_not_prompt() {
    let control = FakeControl::new(ProcessState::default()).interactive(true);
    let (result, out, err) = run_offer(control);
    let summary = result.expect("restart summary");
    assert!(!summary.prompted);
    assert!(!summary.restarted);
    assert!(summary.executed_commands.is_empty());
    assert!(out.is_empty());
    assert!(err.is_empty());
}

#[test]
fn wait_is_bounded_and_relaunches_after_timeout_with_warning() {
    let control = FakeControl::new(ProcessState {
        obs: false,
        streamdeck: true,
        streamdeck_plugins: true,
    })
    .interactive(true)
    .confirm(true)
    .keep_running(true);
    let (result, _, err) = run_offer(control);
    let summary = result.expect("restart summary");
    assert!(summary.restarted);
    assert!(err.contains("did not exit within the restart timeout"));
    assert_eq!(summary.warnings.len(), 2);
}

#[test]
fn launch_failure_is_reported() {
    let control = FakeControl::new(ProcessState {
        obs: true,
        streamdeck: false,
        streamdeck_plugins: false,
    })
    .interactive(true)
    .confirm(true)
    .fail_program("/usr/bin/open");
    let (result, _, _) = run_offer(control);
    let error = result.expect_err("launch failure");
    assert!(error.contains("failed to relaunch"));
    assert!(error.contains("simulated failure"));
}
