//! The `mitm-logger` binary and the composition root.
//!
//! This is the only place that constructs Adapters: the real filesystem, the system clock, and
//! the operating system signal source.

mod cli;
mod commands;
mod config;
#[cfg(test)]
mod config_props_invalid;
#[cfg(test)]
mod config_props_precedence;
mod logging;
#[cfg(test)]
mod logging_props;
mod shutdown;
#[cfg(test)]
mod shutdown_tests;
#[cfg(feature = "test-support")]
mod test_hook;

use std::io::{self, Read};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use mitm_ca::CaPaths;
use mitm_clock::SystemClock;
use mitm_fs::RealFileSystem;
use mitm_record::ids::RunId;

use crate::cli::{CaCommand, Cli, Command};
use crate::commands::{CommandError, EXIT_FAILURE, EXIT_SUCCESS};
use crate::config::{
    ConfigError, Settings, default_ca_path, default_config_path, read_config_file, user_config_dir,
};
use crate::shutdown::{OsHangups, OsSignals};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let status = match execute(&cli).await {
        Ok(status) => status,
        Err(error) => {
            eprintln!("mitm-logger: {error}");
            error.exit_status()
        }
    };
    exit_code(status)
}

fn exit_code(status: i32) -> ExitCode {
    u8::try_from(status).map_or(ExitCode::from(EXIT_FAILURE as u8), ExitCode::from)
}

/// Resolves the settings from the flags, the Config_File, and the defaults.
fn load_settings(cli: &Cli) -> Result<Settings, ConfigError> {
    let config_dir: Option<PathBuf> = user_config_dir(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    );
    let file = match (&cli.global.config, &config_dir) {
        (Some(path), _) => read_config_file(path, true)?,
        (None, Some(dir)) => read_config_file(&default_config_path(dir), false)?,
        (None, None) => None,
    };
    // Without a user config dir the default is empty, so validation names `ca.path` unless a
    // flag or the Config_File supplies one.
    let default_ca = config_dir
        .as_deref()
        .map(default_ca_path)
        .unwrap_or_default();
    Ok(Settings::from_sources(cli.overrides(), file, default_ca)?)
}

async fn execute(cli: &Cli) -> Result<i32, CommandError> {
    let settings = load_settings(cli)?;
    let fs = Arc::new(RealFileSystem::new());
    let clock = Arc::new(SystemClock::new());
    let paths = CaPaths::new(&settings.ca_path);
    let mut stdout = io::stdout().lock();

    match cli.command_or_default() {
        Command::Ca(CaCommand::Init) => {
            commands::ca_init(&*fs, &*clock, &paths, &mut stdout).await?;
        }
        Command::Ca(CaCommand::Fingerprint) => {
            commands::ca_fingerprint(&*fs, &*clock, &paths, &mut stdout).await?;
        }
        Command::Ca(CaCommand::Export(args)) => {
            commands::ca_export(
                &*fs,
                &*clock,
                &paths,
                args.format,
                args.output_file.as_deref(),
                &mut stdout,
            )
            .await?;
        }
        Command::Run => {
            let mut signals = OsSignals::new().map_err(|source| CommandError::Output {
                target: "signal handlers".to_string(),
                source,
            })?;
            let mut hangups = OsHangups::new().map_err(|source| CommandError::Output {
                target: "signal handlers".to_string(),
                source,
            })?;
            return commands::run(
                fs,
                clock,
                &settings,
                |level, format| logging::init(level, format).map_err(|error| error.to_string()),
                read_run_id,
                std::process::id(),
                &mut signals,
                &mut hangups,
            )
            .await;
        }
    }
    Ok(EXIT_SUCCESS)
}

/// Reads 16 random bytes from `/dev/urandom` for the `RunId` of one run, so that names and
/// identifiers stay unique across restarts.
fn read_run_id() -> io::Result<RunId> {
    let mut bytes = [0_u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(RunId::from_bytes(bytes))
}
