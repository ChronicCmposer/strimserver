pub mod config;
pub mod curl;
pub mod llm;
pub mod pki;
pub mod render;
pub mod session;
pub mod signal;
pub mod stats;
pub mod strimserver;
pub mod theme;
pub mod tools;

mod build_info {
    include!(env!("BUILD_INFO_RS"));
}

pub use build_info::{COMMIT, VERSION};

pub const USAGE: &str = "usage: strimserver-cli [--help | --version]";

pub fn session_entry() -> u8 {
    session::run_cli()
}

pub fn run(args: &[String], out: &mut dyn std::io::Write, err: &mut dyn std::io::Write) -> u8 {
    match args {
        [] => session_entry(),
        [flag] if flag == "--help" => {
            let _ = writeln!(out, "{USAGE}");
            let _ = writeln!(out);
            let _ = writeln!(out, "Strimserver command-line client.");
            let _ = writeln!(
                out,
                "Default controller URL: {}",
                config::DEFAULT_STRIMSERVER_BASE_URL
            );
            let _ = writeln!(
                out,
                "Client PKI: $XDG_CONFIG_HOME/strimserver/pki or ~/.config/strimserver/pki"
            );
            let _ = writeln!(out, "PKI directory override: {}", pki::PKI_DIR_ENV);
            let _ = writeln!(
                out,
                "Required files: {}, {}, {}",
                pki::CLIENT_CERT_FILE,
                pki::CLIENT_KEY_FILE,
                pki::CA_CERT_FILE
            );
            0
        }
        [flag] if flag == "--version" => {
            let _ = writeln!(out, "strimserver-cli {VERSION} ({COMMIT})");
            0
        }
        [flag] => {
            let _ = writeln!(err, "strimserver-cli: unknown argument: {flag}");
            let _ = writeln!(err, "{USAGE}");
            2
        }
        _ => {
            let _ = writeln!(err, "strimserver-cli: unexpected extra arguments");
            let _ = writeln!(err, "{USAGE}");
            2
        }
    }
}
