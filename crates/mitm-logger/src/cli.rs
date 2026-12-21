//! Command-line interface: the `clap` derive structs.
//!
//! Every flag and subcommand carries a doc comment, which `clap` turns into
//! the `--help` text (Requirement 5 criterion 6). A bare `mitm-logger` behaves
//! as `run` (see [`Cli::command_or_default`]).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::config::{LogFormat, LogLevel, Overrides, SpoolOverrides};

/// Parses a `--log-level` value into the real [`LogLevel`] type.
fn parse_log_level(value: &str) -> Result<LogLevel, String> {
    LogLevel::parse(value).ok_or_else(|| {
        let valid: Vec<&str> = LogLevel::ALL.iter().map(|level| level.as_str()).collect();
        format!("expected one of: {}", valid.join(", "))
    })
}

/// Parses a `--log-format` value into the real [`LogFormat`] type.
fn parse_log_format(value: &str) -> Result<LogFormat, String> {
    LogFormat::parse(value).ok_or_else(|| {
        let valid: Vec<&str> = LogFormat::ALL
            .iter()
            .map(|format| format.as_str())
            .collect();
        format!("expected one of: {}", valid.join(", "))
    })
}

/// A local TLS-intercepting proxy that records traffic for selected hosts.
///
/// Run without a subcommand, it behaves as `run`.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(name = "mitm-logger", version, about, long_about = None)]
pub struct Cli {
    /// Settings that apply to every subcommand.
    #[command(flatten)]
    pub global: GlobalArgs,

    /// The command to run. Defaults to `run` when omitted.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Flags accepted before or after any subcommand.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct GlobalArgs {
    /// Path of the configuration file.
    ///
    /// Defaults to `<user config dir>/mitm-logger/config.toml`. A missing file
    /// at the default path means no file; a missing file named here is an error.
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Directory that holds the root CA key and certificate.
    ///
    /// Overrides `ca.path` of the configuration file. Defaults to
    /// `<user config dir>/mitm-logger/ca`.
    #[arg(long, global = true, value_name = "DIR")]
    pub ca_path: Option<PathBuf>,

    /// Severity threshold of log output: error, warn, info, debug, or trace.
    ///
    /// Overrides `log.level` of the configuration file. Defaults to `info`.
    #[arg(long, global = true, value_name = "LEVEL", value_parser = parse_log_level)]
    pub log_level: Option<LogLevel>,

    /// Format of log entries: text or json.
    ///
    /// Overrides `log.format` of the configuration file. Defaults to `text`.
    #[arg(long, global = true, value_name = "FORMAT", value_parser = parse_log_format)]
    pub log_format: Option<LogFormat>,

    /// Directory of the Spool that receives the captured extract files.
    ///
    /// Overrides `spool.path` of the configuration file. Must be an absolute path. Without a
    /// Spool path there is no Spool and nothing is written.
    #[arg(long, global = true, value_name = "DIR")]
    pub spool_path: Option<PathBuf>,

    /// Group Records into Batch_Files: true or false.
    ///
    /// Overrides `spool.batching` of the configuration file. Defaults to `true`.
    #[arg(long, global = true, value_name = "BOOL")]
    pub batching: Option<bool>,

    /// Number of Records at which a Batch is finalized, from 1 to 1000000.
    ///
    /// Overrides `spool.batch_record_limit` of the configuration file. Defaults to `1000`.
    #[arg(
        long,
        global = true,
        value_name = "COUNT",
        allow_negative_numbers = true
    )]
    pub batch_record_limit: Option<i64>,

    /// Seconds after which an open Batch is finalized, from 1 to 3600.
    ///
    /// Overrides `spool.batch_age_limit` of the configuration file. Defaults to `60`.
    #[arg(
        long,
        global = true,
        value_name = "SECONDS",
        allow_negative_numbers = true
    )]
    pub batch_age_limit: Option<i64>,

    /// Serialized size in bytes at which a Batch is finalized, at least 1.
    ///
    /// Overrides `spool.batch_byte_limit` of the configuration file. Defaults to `67108864`.
    #[arg(
        long,
        global = true,
        value_name = "BYTES",
        allow_negative_numbers = true
    )]
    pub batch_byte_limit: Option<i64>,

    /// Size in bytes up to which a payload is written inline, at least 0.
    ///
    /// A larger payload is stored as a separate payload file. Overrides
    /// `spool.inline_payload_limit` of the configuration file. Defaults to `1048576`.
    #[arg(
        long,
        global = true,
        value_name = "BYTES",
        allow_negative_numbers = true
    )]
    pub inline_payload_limit: Option<i64>,

    /// Compress Batch_Files with zstd: true or false.
    ///
    /// Overrides `spool.compression` of the configuration file. Defaults to `false`.
    #[arg(long, global = true, value_name = "BOOL")]
    pub compression: Option<bool>,

    /// How session records are batched: per-host or per-session.
    ///
    /// Overrides `spool.session_batching` of the configuration file. Defaults to `per-host`.
    #[arg(long, global = true, value_name = "MODE")]
    pub session_batching: Option<String>,

    /// Start a new journal file on SIGHUP and on its own schedule: true or false.
    ///
    /// Overrides `spool.journal_rotation` of the configuration file. Defaults to `true`.
    #[arg(long, global = true, value_name = "BOOL")]
    pub journal_rotation: Option<bool>,
}

/// The commands of `mitm-logger`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Load the root CA and run until SIGINT or SIGTERM (the default command).
    Run,
    /// Manage the root certificate authority.
    #[command(subcommand)]
    Ca(CaCommand),
}

/// Subcommands of `mitm-logger ca`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CaCommand {
    /// Create the root CA at the CA path and print its fingerprint.
    ///
    /// Fails if a CA already exists there; an existing CA is never replaced.
    Init,
    /// Write the CA certificate, without any private key, to a file or standard output.
    Export(ExportArgs),
    /// Print the SHA-256 fingerprint of the CA certificate.
    Fingerprint,
}

/// Arguments of `mitm-logger ca export`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct ExportArgs {
    /// Encoding of the exported certificate.
    #[arg(long, value_enum, default_value_t = ExportFormat::Pem)]
    pub format: ExportFormat,

    /// File to write the certificate to; standard output when omitted.
    ///
    /// An existing file is overwritten.
    #[arg(value_name = "OUTPUT_FILE")]
    pub output_file: Option<PathBuf>,
}

/// Encoding of an exported CA certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportFormat {
    /// Base64 text with BEGIN and END CERTIFICATE lines.
    Pem,
    /// Binary DER encoding.
    Der,
}

impl Cli {
    /// The chosen command, with a bare invocation mapped to `run`.
    pub fn command_or_default(&self) -> Command {
        self.command.clone().unwrap_or(Command::Run)
    }

    /// The flag values as configuration overrides.
    pub fn overrides(&self) -> Overrides {
        Overrides {
            ca_path: self.global.ca_path.clone(),
            log_level: self.global.log_level,
            log_format: self.global.log_format,
            spool: SpoolOverrides {
                path: self.global.spool_path.clone(),
                batching: self.global.batching,
                batch_record_limit: self.global.batch_record_limit,
                batch_age_limit: self.global.batch_age_limit,
                batch_byte_limit: self.global.batch_byte_limit,
                inline_payload_limit: self.global.inline_payload_limit,
                compression: self.global.compression,
                session_batching: self.global.session_batching.clone(),
                journal_rotation: self.global.journal_rotation,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use clap::error::ErrorKind;

    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("mitm-logger").chain(args.iter().copied()))
    }

    #[test]
    fn definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn bare_invocation_is_run() {
        let cli = parse(&[]).expect("parses");
        assert_eq!(cli.command, None);
        assert_eq!(cli.command_or_default(), Command::Run);
    }

    #[test]
    fn global_flags_parse_before_and_after_subcommand() {
        let cli = parse(&[
            "--config",
            "c.toml",
            "ca",
            "fingerprint",
            "--ca-path",
            "/x",
            "--log-level",
            "debug",
            "--log-format",
            "json",
        ])
        .expect("parses");
        assert_eq!(
            cli.command_or_default(),
            Command::Ca(CaCommand::Fingerprint)
        );
        assert_eq!(cli.global.config, Some(PathBuf::from("c.toml")));
        let overrides = cli.overrides();
        assert_eq!(overrides.ca_path, Some(PathBuf::from("/x")));
        assert_eq!(overrides.log_level, Some(LogLevel::Debug));
        assert_eq!(overrides.log_format, Some(LogFormat::Json));
    }

    #[test]
    fn spool_flags_parse_with_explicit_booleans_and_negative_numbers() {
        let cli = parse(&[
            "--spool-path",
            "/s",
            "--batching",
            "false",
            "--batch-record-limit",
            "-5",
            "--batch-age-limit",
            "30",
            "--batch-byte-limit",
            "1024",
            "--inline-payload-limit",
            "0",
            "--compression",
            "true",
            "--session-batching",
            "per-session",
            "run",
            "--journal-rotation",
            "false",
        ])
        .expect("parses");
        let spool = cli.overrides().spool;
        assert_eq!(spool.path, Some(PathBuf::from("/s")));
        assert_eq!(spool.batching, Some(false));
        assert_eq!(spool.batch_record_limit, Some(-5));
        assert_eq!(spool.batch_age_limit, Some(30));
        assert_eq!(spool.batch_byte_limit, Some(1024));
        assert_eq!(spool.inline_payload_limit, Some(0));
        assert_eq!(spool.compression, Some(true));
        assert_eq!(spool.session_batching.as_deref(), Some("per-session"));
        assert_eq!(spool.journal_rotation, Some(false));
        assert_eq!(
            parse(&[]).expect("parses").overrides().spool,
            SpoolOverrides::default()
        );
        assert!(parse(&["--batching", "maybe"]).is_err());
        assert!(parse(&["--batching"]).is_err());
    }

    #[test]
    fn export_defaults_to_pem_on_stdout() {
        let cli = parse(&["ca", "export"]).expect("parses");
        assert_eq!(
            cli.command_or_default(),
            Command::Ca(CaCommand::Export(ExportArgs {
                format: ExportFormat::Pem,
                output_file: None,
            }))
        );
    }

    #[test]
    fn export_accepts_der_and_output_file() {
        let cli = parse(&["ca", "export", "--format", "der", "out.der"]).expect("parses");
        assert_eq!(
            cli.command_or_default(),
            Command::Ca(CaCommand::Export(ExportArgs {
                format: ExportFormat::Der,
                output_file: Some(PathBuf::from("out.der")),
            }))
        );
    }

    #[test]
    fn invalid_values_name_flag_and_value() {
        let error = parse(&["--log-level", "loud"]).expect_err("rejected");
        assert_eq!(error.kind(), ErrorKind::ValueValidation);
        let message = error.to_string();
        assert!(message.contains("--log-level"), "{message}");
        assert!(message.contains("loud"), "{message}");

        let error = parse(&["ca", "export", "--format", "txt"]).expect_err("rejected");
        assert!(error.to_string().contains("txt"));
    }

    #[test]
    fn help_covers_every_subcommand_and_flag() {
        let error = parse(&["--help"]).expect_err("help exits");
        assert_eq!(error.kind(), ErrorKind::DisplayHelp);
        let help = error.to_string();
        for needle in [
            "run",
            "ca",
            "--config",
            "--ca-path",
            "--log-level",
            "--log-format",
            "--spool-path",
            "--batching",
            "--batch-record-limit",
            "--batch-age-limit",
            "--batch-byte-limit",
            "--inline-payload-limit",
            "--compression",
            "--session-batching",
            "--journal-rotation",
        ] {
            assert!(help.contains(needle), "missing {needle}: {help}");
        }
        let error = parse(&["ca", "--help"]).expect_err("help exits");
        let help = error.to_string();
        for needle in ["init", "export", "fingerprint"] {
            assert!(help.contains(needle), "missing {needle}: {help}");
        }
        let error = parse(&["ca", "export", "--help"]).expect_err("help exits");
        let help = error.to_string();
        for needle in ["--format", "OUTPUT_FILE"] {
            assert!(help.contains(needle), "missing {needle}: {help}");
        }
    }
}
