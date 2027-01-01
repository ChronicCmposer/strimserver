use std::io::Write;
use std::path::PathBuf;

use crate::pki::{
    self, DEFAULT_CA_VALIDITY_DAYS, DEFAULT_HOSTNAME, DEFAULT_SERVER_VALIDITY_DAYS,
    InitOptions, IssueClientOptions, MAX_VALIDITY_DAYS,
};
use crate::Env;

pub const USAGE: &str = "usage: strimserver-deploy <command> [options]";
const PKI_USAGE: &str = "usage: strimserver-deploy pki <init|issue-client> [options]";
const INIT_USAGE: &str = "usage: strimserver-deploy pki init [--pki-dir PATH] [--hostname HOST] [--ca-validity-days DAYS] [--server-validity-days DAYS]";
const ISSUE_CLIENT_USAGE: &str =
    "usage: strimserver-deploy pki issue-client NAME --out DIR [--pki-dir PATH]";

const HELP: &str = "\
strimserver-deploy operator deployment tool

Commands:
  pki init [--pki-dir PATH] [--hostname HOST]
           [--ca-validity-days DAYS] [--server-validity-days DAYS]
  pki issue-client NAME --out DIR [--pki-dir PATH]

Default operator PKI directory:
  $XDG_CONFIG_HOME/strimserver/operator-pki
  ~/.config/strimserver/operator-pki";

const PKI_HELP: &str = "\
strimserver-deploy pki commands

Commands:
  init          Create the operator CA and server certificate
  issue-client  Issue a client certificate using the operator CA

Run 'strimserver-deploy pki <command> --help' for command options.";

const INIT_HELP: &str = "\
strimserver-deploy pki init [--pki-dir PATH] [--hostname HOST]
                            [--ca-validity-days DAYS]
                            [--server-validity-days DAYS]

Defaults:
  hostname             strim.cmposer.cc
  ca validity days     3650
  server validity days 825";

const ISSUE_CLIENT_HELP: &str = "\
strimserver-deploy pki issue-client NAME --out DIR [--pki-dir PATH]

Writes client.crt, client.key, and ca.crt into DIR.";

enum CliError {
    Usage {
        usage: &'static str,
        message: String,
    },
    Runtime(String),
}

impl CliError {
    fn usage(usage: &'static str, message: impl Into<String>) -> Self {
        Self::Usage {
            usage,
            message: message.into(),
        }
    }

    fn runtime(message: impl Into<String>) -> Self {
        Self::Runtime(message.into())
    }
}

pub fn run(args: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    match dispatch(args, env, out) {
        Ok(code) => code,
        Err(CliError::Usage { usage, message }) => {
            let _ = writeln!(err, "strimserver-deploy: {message}");
            let _ = writeln!(err, "{usage}");
            2
        }
        Err(CliError::Runtime(message)) => {
            let _ = writeln!(err, "strimserver-deploy: {message}");
            1
        }
    }
}

fn dispatch(args: &[String], env: &Env, out: &mut dyn Write) -> Result<u8, CliError> {
    let Some(command) = args.first() else {
        return Err(CliError::usage(USAGE, "missing command"));
    };
    match command.as_str() {
        "--help" | "-h" => {
            let _ = writeln!(out, "{HELP}");
            Ok(0)
        }
        "pki" => run_pki(&args[1..], env, out),
        other if other.starts_with('-') => {
            Err(CliError::usage(USAGE, format!("unknown option: {other}")))
        }
        other => Err(CliError::usage(
            USAGE,
            format!("unknown command: {other}"),
        )),
    }
}

fn run_pki(args: &[String], env: &Env, out: &mut dyn Write) -> Result<u8, CliError> {
    let Some(command) = args.first() else {
        return Err(CliError::usage(PKI_USAGE, "missing pki command"));
    };
    match command.as_str() {
        "--help" | "-h" => {
            let _ = writeln!(out, "{PKI_HELP}");
            Ok(0)
        }
        "init" => run_init(&args[1..], env, out),
        "issue-client" => run_issue_client(&args[1..], env, out),
        other if other.starts_with('-') => {
            Err(CliError::usage(PKI_USAGE, format!("unknown option: {other}")))
        }
        other => Err(CliError::usage(
            PKI_USAGE,
            format!("unknown pki command: {other}"),
        )),
    }
}

fn run_init(args: &[String], env: &Env, out: &mut dyn Write) -> Result<u8, CliError> {
    if has_help(args) {
        let _ = writeln!(out, "{INIT_HELP}");
        return Ok(0);
    }
    let options = parse_init(args)?;
    let summary = pki::init(options, env).map_err(CliError::runtime)?;
    let _ = writeln!(
        out,
        "initialized operator PKI in {} for host {} (CA {} days, server {} days)",
        summary.pki_dir.display(),
        summary.hostname,
        summary.ca_validity_days,
        summary.server_validity_days
    );
    Ok(0)
}

fn run_issue_client(
    args: &[String],
    env: &Env,
    out: &mut dyn Write,
) -> Result<u8, CliError> {
    if has_help(args) {
        let _ = writeln!(out, "{ISSUE_CLIENT_HELP}");
        return Ok(0);
    }
    let options = parse_issue_client(args)?;
    let summary = pki::issue_client(options, env).map_err(CliError::runtime)?;
    let _ = writeln!(
        out,
        "issued client certificate {} in {} ({} days)",
        summary.name,
        summary.out_dir.display(),
        summary.validity_days
    );
    Ok(0)
}

fn parse_init(args: &[String]) -> Result<InitOptions, CliError> {
    let mut pki_dir = None;
    let mut hostname = DEFAULT_HOSTNAME.to_owned();
    let mut ca_validity_days = DEFAULT_CA_VALIDITY_DAYS;
    let mut server_validity_days = DEFAULT_SERVER_VALIDITY_DAYS;
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        let flag = arg.split_once('=').map(|(name, _)| name).unwrap_or(arg);
        match flag {
            "--pki-dir" => {
                let value = option_value(INIT_USAGE, args, &mut index, "--pki-dir")?;
                pki_dir = Some(PathBuf::from(value));
            }
            "--hostname" => {
                hostname = option_value(INIT_USAGE, args, &mut index, "--hostname")?;
            }
            "--ca-validity-days" => {
                let value = option_value(INIT_USAGE, args, &mut index, "--ca-validity-days")?;
                ca_validity_days = parse_validity_days(INIT_USAGE, "--ca-validity-days", &value)?;
            }
            "--server-validity-days" => {
                let value =
                    option_value(INIT_USAGE, args, &mut index, "--server-validity-days")?;
                server_validity_days =
                    parse_validity_days(INIT_USAGE, "--server-validity-days", &value)?;
            }
            _ if arg.starts_with('-') => {
                return Err(CliError::usage(
                    INIT_USAGE,
                    format!("unknown option: {arg}"),
                ));
            }
            _ => {
                return Err(CliError::usage(
                    INIT_USAGE,
                    format!("unexpected argument: {arg}"),
                ));
            }
        }
        index += 1;
    }

    if server_validity_days > ca_validity_days {
        return Err(CliError::usage(
            INIT_USAGE,
            format!(
                "server validity days ({server_validity_days}) must not exceed CA validity days ({ca_validity_days})"
            ),
        ));
    }

    Ok(InitOptions {
        pki_dir,
        hostname,
        ca_validity_days,
        server_validity_days,
    })
}

fn parse_issue_client(args: &[String]) -> Result<IssueClientOptions, CliError> {
    let mut name = None;
    let mut out_dir = None;
    let mut pki_dir = None;
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        let flag = arg.split_once('=').map(|(name, _)| name).unwrap_or(arg);
        match flag {
            "--out" => {
                let value = option_value(ISSUE_CLIENT_USAGE, args, &mut index, "--out")?;
                out_dir = Some(PathBuf::from(value));
            }
            "--pki-dir" => {
                let value = option_value(ISSUE_CLIENT_USAGE, args, &mut index, "--pki-dir")?;
                pki_dir = Some(PathBuf::from(value));
            }
            _ if arg.starts_with('-') => {
                return Err(CliError::usage(
                    ISSUE_CLIENT_USAGE,
                    format!("unknown option: {arg}"),
                ));
            }
            _ => {
                if name.is_some() {
                    return Err(CliError::usage(
                        ISSUE_CLIENT_USAGE,
                        format!("unexpected argument: {arg}"),
                    ));
                }
                if arg.is_empty() {
                    return Err(CliError::usage(
                        ISSUE_CLIENT_USAGE,
                        "client name must not be empty",
                    ));
                }
                name = Some(arg.clone());
            }
        }
        index += 1;
    }

    let Some(name) = name else {
        return Err(CliError::usage(
            ISSUE_CLIENT_USAGE,
            "missing client name",
        ));
    };
    let Some(out_dir) = out_dir else {
        return Err(CliError::usage(
            ISSUE_CLIENT_USAGE,
            "missing required option --out DIR",
        ));
    };

    Ok(IssueClientOptions {
        name,
        out_dir,
        pki_dir,
    })
}

fn has_help(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--help" || arg == "-h")
}

fn option_value(
    usage: &'static str,
    args: &[String],
    index: &mut usize,
    name: &str,
) -> Result<String, CliError> {
    let arg = &args[*index];
    if let Some((_, value)) = arg.split_once('=') {
        if value.is_empty() {
            return Err(CliError::usage(
                usage,
                format!("option {name} requires a non-empty value"),
            ));
        }
        return Ok(value.to_owned());
    }
    *index += 1;
    let Some(value) = args.get(*index) else {
        return Err(CliError::usage(
            usage,
            format!("option {name} requires a value"),
        ));
    };
    if value.is_empty() || value.starts_with("--") {
        return Err(CliError::usage(
            usage,
            format!("option {name} requires a non-empty value"),
        ));
    }
    Ok(value.clone())
}

fn parse_validity_days(
    usage: &'static str,
    flag: &str,
    value: &str,
) -> Result<u32, CliError> {
    let days: u32 = value.parse().map_err(|_| {
        CliError::usage(
            usage,
            format!(
                "invalid {flag} value: {value} (must be an integer between 1 and {MAX_VALIDITY_DAYS})"
            ),
        )
    })?;
    if days == 0 || days > MAX_VALIDITY_DAYS {
        return Err(CliError::usage(
            usage,
            format!(
                "invalid {flag} value: {value} (must be between 1 and {MAX_VALIDITY_DAYS})"
            ),
        ));
    }
    Ok(days)
}
