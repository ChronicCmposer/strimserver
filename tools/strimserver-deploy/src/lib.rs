pub mod cli;
pub mod install;
pub mod macho;
pub mod pki;
pub mod publish;
pub mod restart;

use std::ffi::OsString;
use std::io::Write;

#[derive(Debug, Clone, Default)]
pub struct Env {
    pub home: Option<OsString>,
    pub xdg_config_home: Option<OsString>,
    pub aws_region: Option<OsString>,
    pub aws_default_region: Option<OsString>,
    pub aws_shared_credentials_file: Option<OsString>,
}

impl Env {
    pub fn from_process() -> Self {
        Self {
            home: std::env::var_os("HOME"),
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME"),
            aws_region: std::env::var_os("AWS_REGION"),
            aws_default_region: std::env::var_os("AWS_DEFAULT_REGION"),
            aws_shared_credentials_file: std::env::var_os("AWS_SHARED_CREDENTIALS_FILE"),
        }
    }
}

pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    cli::run(args, &Env::from_process(), out, err)
}
