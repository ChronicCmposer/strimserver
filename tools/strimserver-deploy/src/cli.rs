use std::io::Write;
use std::path::PathBuf;

use crate::install::{self, InstallOptions, InstallSettings};
use crate::pki::{
    self, DEFAULT_CA_VALIDITY_DAYS, DEFAULT_HOSTNAME, DEFAULT_SERVER_VALIDITY_DAYS,
    InitOptions, IssueClientOptions, MAX_VALIDITY_DAYS,
};
use crate::publish::{self, DEFAULT_PROFILE, PublishOptions, PublishSettings};
use crate::restart;
use crate::Env;

pub const USAGE: &str = "usage: strimserver-deploy <command> [options]";
const PKI_USAGE: &str =
    "usage: strimserver-deploy pki <init|issue-client|publish-server> [options]";
const INIT_USAGE: &str = "usage: strimserver-deploy pki init [--pki-dir PATH] [--hostname HOST] [--ca-validity-days DAYS] [--server-validity-days DAYS]";
const ISSUE_CLIENT_USAGE: &str =
    "usage: strimserver-deploy pki issue-client NAME --out DIR [--pki-dir PATH]";
const PUBLISH_SERVER_USAGE: &str = "usage: strimserver-deploy pki publish-server [--pki-dir PATH] [--profile NAME] [--region REGION] [--overwrite]";
const INSTALL_USAGE: &str =
    "usage: strimserver-deploy install [--pki-dir DIR] [--host HOST]";

const HELP: &str = "\
strimserver-deploy operator deployment tool

Commands:
  pki init [--pki-dir PATH] [--hostname HOST]
           [--ca-validity-days DAYS] [--server-validity-days DAYS]
  pki issue-client NAME --out DIR [--pki-dir PATH]
  pki publish-server [--pki-dir PATH] [--profile NAME] [--region REGION]
                     [--overwrite]
  install [--pki-dir DIR] [--host HOST]

Default operator PKI directory:
  $XDG_CONFIG_HOME/strimserver/operator-pki
  ~/.config/strimserver/operator-pki";

const PKI_HELP: &str = "\
strimserver-deploy pki commands

Commands:
  init            Create the operator CA and server certificate
  issue-client    Issue a client certificate using the operator CA
  publish-server  Publish the server certificate, server key, and CA
                  certificate as SSM SecureString parameters

Run 'strimserver-deploy pki <command> --help' for command options.";

const INSTALL_HELP: &str = "\
strimserver-deploy install [--pki-dir DIR] [--host HOST]

Installs the macOS client environment:
  - validates and installs client PKI from DIR, or reuses installed PKI
  - creates or updates streamer.json with missing default keys
  - requires server.host from an existing streamer.json, a legacy
    STRIMSERVER_HOST env file, or --host HOST
  - installs the OBS strimserver-output.plugin bundle
  - installs cc.cmposer.strimserver.sdPlugin and removes the old bundle
  - migrates Stream Deck profile references with per-file backups
  - retires legacy local-encoder LaunchAgent, wrapper, and env artifacts
  - leaves OBS profile and scene configuration untouched
  - offers to restart running OBS and Stream Deck apps after install

--host HOST writes server.host when streamer.json does not already
provide a valid host.

--pki-dir DIR contains client.crt, client.key, and ca.crt from
'strimserver-deploy pki issue-client'.";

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

const PUBLISH_SERVER_HELP: &str = "\
strimserver-deploy pki publish-server [--pki-dir PATH] [--profile NAME]
                                      [--region REGION] [--overwrite]

Publishes the operator PKI server material as SSM SecureString parameters:
  /strimserver/tls/server-cert
  /strimserver/tls/server-key
  /strimserver/tls/ca-cert

Defaults:
  profile  strimserver
  region   AWS_REGION, then AWS_DEFAULT_REGION
  credentials file
           AWS_SHARED_CREDENTIALS_FILE, then ~/.aws/credentials

Existing parameters are never replaced unless --overwrite is passed.";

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
    run_with_all_settings(
        args,
        env,
        out,
        err,
        &PublishSettings::default(),
        &InstallSettings::default(),
    )
}

pub fn run_with_settings(
    args: &[String],
    env: &Env,
    out: &mut dyn Write,
    err: &mut dyn Write,
    settings: &PublishSettings,
) -> u8 {
    run_with_all_settings(args, env, out, err, settings, &InstallSettings::default())
}

pub fn run_with_all_settings(
    args: &[String],
    env: &Env,
    out: &mut dyn Write,
    err: &mut dyn Write,
    publish_settings: &PublishSettings,
    install_settings: &InstallSettings,
) -> u8 {
    match dispatch(args, env, out, err, publish_settings, install_settings) {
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

fn dispatch(
    args: &[String],
    env: &Env,
    out: &mut dyn Write,
    err: &mut dyn Write,
    publish_settings: &PublishSettings,
    install_settings: &InstallSettings,
) -> Result<u8, CliError> {
    let Some(command) = args.first() else {
        return Err(CliError::usage(USAGE, "missing command"));
    };
    match command.as_str() {
        "--help" | "-h" => {
            let _ = writeln!(out, "{HELP}");
            Ok(0)
        }
        "pki" => run_pki(&args[1..], env, out, publish_settings),
        "install" => run_install(&args[1..], env, out, err, install_settings),
        other if other.starts_with('-') => {
            Err(CliError::usage(USAGE, format!("unknown option: {other}")))
        }
        other => Err(CliError::usage(
            USAGE,
            format!("unknown command: {other}"),
        )),
    }
}

fn run_install(
    args: &[String],
    env: &Env,
    out: &mut dyn Write,
    err: &mut dyn Write,
    settings: &InstallSettings,
) -> Result<u8, CliError> {
    if has_help(args) {
        let _ = writeln!(out, "{INSTALL_HELP}");
        return Ok(0);
    }
    let options = parse_install(args)?;
    let summary = install::install(options, env, settings).map_err(CliError::runtime)?;
    for warning in &summary.warnings {
        let _ = writeln!(err, "strimserver-deploy: {warning}");
    }
    let pki_label = if summary.pki_installed {
        "installed"
    } else {
        "using"
    };
    let _ = writeln!(out, "{pki_label} client PKI in {}", summary.pki_dir.display());
    let config_label = if summary.config_created {
        "created"
    } else if summary.config_updated {
        "updated"
    } else {
        "preserved"
    };
    let _ = writeln!(
        out,
        "{config_label} {}",
        summary.config_path.display()
    );
    let added = if summary.added_config_keys.is_empty() {
        "none".to_owned()
    } else {
        summary.added_config_keys.join(", ")
    };
    let _ = writeln!(out, "streamer.json added keys: {added}");
    if let Some(host) = summary.legacy_host_migrated.as_deref() {
        let _ = writeln!(out, "migrated STRIMSERVER_HOST {host} into server.host");
    }
    let _ = writeln!(out, "installed OBS plugin {}", summary.obs_plugin_path.display());
    let _ = writeln!(
        out,
        "installed Stream Deck plugin {}",
        summary.streamdeck_plugin_path.display()
    );
    for removed in &summary.removed_artifacts {
        let _ = writeln!(out, "removed legacy artifact {}", removed.display());
    }
    for migrated in &summary.migrated_profiles {
        let _ = writeln!(out, "migrated Stream Deck profile {}", migrated.display());
    }
    let _ = writeln!(
        out,
        "note: OBS profile and scene configuration was left untouched"
    );
    let _ = writeln!(
        out,
        "note: OBS built-in streaming is unused; strimserver-output publishes the stream"
    );
    let restart = restart::offer_restart(&settings.restart, out, err).map_err(CliError::runtime)?;
    if restart.restarted {
        let _ = writeln!(out, "restarted OBS/Stream Deck processes");
    }
    Ok(0)
}

fn parse_install(args: &[String]) -> Result<InstallOptions, CliError> {
    let mut pki_dir = None;
    let mut host = None;
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        let flag = arg.split_once('=').map(|(name, _)| name).unwrap_or(arg);
        match flag {
            "--pki-dir" => {
                let value = option_value(INSTALL_USAGE, args, &mut index, "--pki-dir")?;
                pki_dir = Some(PathBuf::from(value));
            }
            "--host" => {
                host = Some(option_value(INSTALL_USAGE, args, &mut index, "--host")?);
            }
            _ if arg.starts_with('-') => {
                return Err(CliError::usage(
                    INSTALL_USAGE,
                    format!("unknown option: {arg}"),
                ));
            }
            _ => {
                return Err(CliError::usage(
                    INSTALL_USAGE,
                    format!("unexpected argument: {arg}"),
                ));
            }
        }
        index += 1;
    }

    Ok(InstallOptions { pki_dir, host })
}

fn run_pki(
    args: &[String],
    env: &Env,
    out: &mut dyn Write,
    settings: &PublishSettings,
) -> Result<u8, CliError> {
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
        "publish-server" => run_publish_server(&args[1..], env, out, settings),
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

fn run_publish_server(
    args: &[String],
    env: &Env,
    out: &mut dyn Write,
    settings: &PublishSettings,
) -> Result<u8, CliError> {
    if has_help(args) {
        let _ = writeln!(out, "{PUBLISH_SERVER_HELP}");
        return Ok(0);
    }
    let options = parse_publish_server(args)?;
    let summary = publish::publish_server(options, env, settings).map_err(CliError::runtime)?;
    let _ = writeln!(
        out,
        "published server TLS parameters to SSM in {} (profile {})",
        summary.region, summary.profile
    );
    for parameter in &summary.parameters {
        let _ = writeln!(out, "  {} version {}", parameter.name, parameter.version);
    }
    Ok(0)
}

fn parse_publish_server(args: &[String]) -> Result<PublishOptions, CliError> {
    let mut pki_dir = None;
    let mut profile = DEFAULT_PROFILE.to_owned();
    let mut region = None;
    let mut overwrite = false;
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        let flag = arg.split_once('=').map(|(name, _)| name).unwrap_or(arg);
        match flag {
            "--pki-dir" => {
                let value = option_value(PUBLISH_SERVER_USAGE, args, &mut index, "--pki-dir")?;
                pki_dir = Some(PathBuf::from(value));
            }
            "--profile" => {
                profile = option_value(PUBLISH_SERVER_USAGE, args, &mut index, "--profile")?;
            }
            "--region" => {
                region = Some(option_value(PUBLISH_SERVER_USAGE, args, &mut index, "--region")?);
            }
            "--overwrite" if arg == "--overwrite" => {
                overwrite = true;
            }
            _ if arg.starts_with('-') => {
                return Err(CliError::usage(
                    PUBLISH_SERVER_USAGE,
                    format!("unknown option: {arg}"),
                ));
            }
            _ => {
                return Err(CliError::usage(
                    PUBLISH_SERVER_USAGE,
                    format!("unexpected argument: {arg}"),
                ));
            }
        }
        index += 1;
    }

    Ok(PublishOptions {
        pki_dir,
        profile,
        region,
        overwrite,
    })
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
