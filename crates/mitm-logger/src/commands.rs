//! The commands: `ca init`, `ca export`, `ca fingerprint`, and `run`.
//!
//! Each command is generic over the filesystem and clock Ports and writes its normal output
//! to a caller-supplied writer, so tests run it against a temporary directory and a buffer.
//! Nothing is written to the output on an error (Requirement 4 criterion 5).

use std::fmt;
use std::io::{self, Write};
use std::path::Path;

use mitm_ca::{CaError, CaPaths, LoadedCa, export_der, export_pem, init_ca, load_ca};
use mitm_ports::{Clock, FileSystem, WritableFile};
use mitm_spool::error::StartupError;

use crate::cli::ExportFormat;
use crate::config::{ConfigError, LogFormat, LogLevel, SettingError, Settings};
use crate::shutdown::{Shutdown, SignalSource};

/// Exit status of a successful command.
pub const EXIT_SUCCESS: i32 = 0;

/// Exit status of a CA error or any other runtime error.
pub const EXIT_FAILURE: i32 = 1;

/// Exit status of an invalid setting or a usage error.
pub const EXIT_USAGE: i32 = 2;

/// Permission bits of an exported certificate file.
const EXPORT_FILE_MODE: u32 = 0o644;

/// Why a command failed. [`CommandError::exit_status`] maps it to the process exit status.
#[derive(Debug)]
pub enum CommandError {
    /// A setting is invalid.
    Setting(SettingError),
    /// The Config_File could not be read or parsed.
    Config(ConfigError),
    /// The CA could not be created or loaded.
    Ca(CaError),
    /// Writing output failed.
    Output { target: String, source: io::Error },
    /// The logging subscriber could not be installed.
    Logging(String),
    /// The Spool could not be started.
    Spool(StartupError),
}

impl CommandError {
    /// The exit status for this error: 2 for an invalid setting, 1 otherwise.
    pub fn exit_status(&self) -> i32 {
        match self {
            CommandError::Setting(_) | CommandError::Config(_) => EXIT_USAGE,
            CommandError::Ca(_)
            | CommandError::Output { .. }
            | CommandError::Logging(_)
            | CommandError::Spool(_) => EXIT_FAILURE,
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommandError::Setting(error) => write!(f, "{error}"),
            CommandError::Config(error) => write!(f, "{error}"),
            CommandError::Ca(error) => write!(f, "{error}"),
            CommandError::Output { target, source } => {
                write!(f, "cannot write to {target}: {source}")
            }
            CommandError::Logging(message) => write!(f, "cannot initialize logging: {message}"),
            CommandError::Spool(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CommandError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CommandError::Setting(error) => Some(error),
            CommandError::Config(error) => Some(error),
            CommandError::Ca(error) => Some(error),
            CommandError::Output { source, .. } => Some(source),
            CommandError::Logging(_) => None,
            CommandError::Spool(error) => Some(error),
        }
    }
}

impl From<SettingError> for CommandError {
    fn from(error: SettingError) -> Self {
        CommandError::Setting(error)
    }
}

impl From<ConfigError> for CommandError {
    fn from(error: ConfigError) -> Self {
        CommandError::Config(error)
    }
}

impl From<StartupError> for CommandError {
    fn from(error: StartupError) -> Self {
        CommandError::Spool(error)
    }
}

impl From<CaError> for CommandError {
    fn from(error: CaError) -> Self {
        CommandError::Ca(error)
    }
}

fn output_error(target: &str, source: io::Error) -> CommandError {
    CommandError::Output {
        target: target.to_string(),
        source,
    }
}

fn write_stdout(out: &mut impl Write, bytes: &[u8]) -> Result<(), CommandError> {
    out.write_all(bytes)
        .and_then(|()| out.flush())
        .map_err(|source| output_error("standard output", source))
}

/// `ca init`: creates the CA and prints its fingerprint and a newline.
pub async fn ca_init<F: FileSystem, C: Clock>(
    fs: &F,
    clock: &C,
    paths: &CaPaths,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let fingerprint = init_ca(fs, clock, paths).await?;
    write_stdout(out, format!("{fingerprint}\n").as_bytes())
}

/// `ca fingerprint`: prints the fingerprint of the existing CA and a newline.
pub async fn ca_fingerprint<F: FileSystem, C: Clock>(
    fs: &F,
    clock: &C,
    paths: &CaPaths,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let ca = load_ca(fs, clock, paths).await?;
    write_stdout(out, format!("{}\n", ca.fingerprint).as_bytes())
}

/// `ca export`: writes the certificate to `output_file`, or to `out` when it is `None`.
///
/// The output file is created only after `load_ca` succeeds, and an existing file is replaced.
pub async fn ca_export<F: FileSystem, C: Clock>(
    fs: &F,
    clock: &C,
    paths: &CaPaths,
    format: ExportFormat,
    output_file: Option<&Path>,
    out: &mut impl Write,
) -> Result<(), CommandError> {
    let ca = load_ca(fs, clock, paths).await?;
    let bytes = encode(&ca, format);
    match output_file {
        None => write_stdout(out, &bytes),
        Some(path) => write_file(fs, path, &bytes).await,
    }
}

fn encode(ca: &LoadedCa, format: ExportFormat) -> Vec<u8> {
    match format {
        ExportFormat::Pem => export_pem(ca).into_bytes(),
        ExportFormat::Der => export_der(ca).to_vec(),
    }
}

/// Replaces `path` with a new file that holds `bytes`.
async fn write_file<F: FileSystem>(fs: &F, path: &Path, bytes: &[u8]) -> Result<(), CommandError> {
    let target = path.display().to_string();
    match fs.remove_file(path).await {
        Ok(()) => {}
        Err(source) if source.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(output_error(&target, source)),
    }
    let mut file = fs
        .create_new(path, EXPORT_FILE_MODE)
        .await
        .map_err(|source| output_error(&target, source))?;
    file.write_all(bytes)
        .await
        .map_err(|source| output_error(&target, source))?;
    file.sync_all()
        .await
        .map_err(|source| output_error(&target, source))
}

/// `run`: validates the settings, installs logging, loads the CA, logs `ca loaded`, and waits
/// for a shutdown signal. Returns the exit status of the shutdown.
///
/// `install_logging` is called once, after validation and before the CA load.
pub async fn run<F, C, S>(
    fs: &F,
    clock: &C,
    settings: &Settings,
    install_logging: impl FnOnce(LogLevel, LogFormat) -> Result<(), String>,
    signals: &mut S,
) -> Result<i32, CommandError>
where
    F: FileSystem,
    C: Clock,
    S: SignalSource,
{
    settings.validate()?;
    install_logging(settings.log_level, settings.log_format).map_err(CommandError::Logging)?;
    let paths = CaPaths::new(&settings.ca_path);
    let ca = load_ca(fs, clock, &paths).await?;
    tracing::info!(
        ca_fingerprint = %ca.fingerprint,
        ca_path = %paths.dir.display(),
        "ca loaded"
    );
    Ok(Shutdown::new().run(signals).await)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mitm_clock::SystemClock;
    use mitm_fs::RealFileSystem;
    use tokio::sync::mpsc;
    use tracing::instrument::WithSubscriber;

    use super::*;
    use crate::logging::{CaptureWriter, build_subscriber};
    use crate::shutdown::Signal;

    struct Channel(mpsc::UnboundedReceiver<Signal>);

    impl SignalSource for Channel {
        async fn next(&mut self) -> Signal {
            match self.0.recv().await {
                Some(signal) => signal,
                None => std::future::pending().await,
            }
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        root: PathBuf,
        paths: CaPaths,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let paths = CaPaths::new(root.join("ca"));
        Env {
            _dir: dir,
            root,
            paths,
        }
    }

    async fn init(env: &Env) -> String {
        let mut out = Vec::new();
        ca_init(
            &RealFileSystem::new(),
            &SystemClock::new(),
            &env.paths,
            &mut out,
        )
        .await
        .expect("init");
        String::from_utf8(out).expect("utf8")
    }

    #[tokio::test]
    async fn init_prints_fingerprint_and_fingerprint_matches() {
        let env = env();
        let printed = init(&env).await;
        assert_eq!(printed.len(), 65);
        assert!(printed.ends_with('\n'));

        let mut out = Vec::new();
        ca_fingerprint(
            &RealFileSystem::new(),
            &SystemClock::new(),
            &env.paths,
            &mut out,
        )
        .await
        .expect("fingerprint");
        assert_eq!(String::from_utf8(out).expect("utf8"), printed);
    }

    #[tokio::test]
    async fn errors_write_nothing_and_create_no_output_file() {
        let env = env();
        let fs = RealFileSystem::new();
        let clock = SystemClock::new();
        let mut out = Vec::new();
        let error = ca_fingerprint(&fs, &clock, &env.paths, &mut out)
            .await
            .expect_err("no CA");
        assert_eq!(error.exit_status(), EXIT_FAILURE);
        assert!(error.to_string().contains("mitm-logger ca init"));

        let target = env.root.join("out.pem");
        let error = ca_export(
            &fs,
            &clock,
            &env.paths,
            ExportFormat::Pem,
            Some(&target),
            &mut out,
        )
        .await
        .expect_err("no CA");
        assert_eq!(error.exit_status(), EXIT_FAILURE);
        assert!(out.is_empty());
        assert!(!target.exists());
        assert!(!env.paths.dir.exists());
    }

    #[tokio::test]
    async fn export_to_stdout_and_file_overwrites_and_has_no_key() {
        let env = env();
        init(&env).await;
        let fs = RealFileSystem::new();
        let clock = SystemClock::new();

        let mut out = Vec::new();
        ca_export(&fs, &clock, &env.paths, ExportFormat::Pem, None, &mut out)
            .await
            .expect("export pem");
        let pem = String::from_utf8(out).expect("utf8");
        assert!(pem.contains("BEGIN CERTIFICATE"));
        assert!(!pem.contains("PRIVATE KEY"));

        let target = env.root.join("out.pem");
        std::fs::write(&target, b"old contents").expect("seed");
        let mut unused = Vec::new();
        ca_export(
            &fs,
            &clock,
            &env.paths,
            ExportFormat::Pem,
            Some(&target),
            &mut unused,
        )
        .await
        .expect("export file");
        assert!(unused.is_empty());
        assert_eq!(std::fs::read_to_string(&target).expect("read"), pem);

        let mut der = Vec::new();
        ca_export(&fs, &clock, &env.paths, ExportFormat::Der, None, &mut der)
            .await
            .expect("export der");
        assert_eq!(der.first(), Some(&0x30));
    }

    #[tokio::test]
    async fn init_twice_fails_with_exit_one() {
        let env = env();
        init(&env).await;
        let mut out = Vec::new();
        let error = ca_init(
            &RealFileSystem::new(),
            &SystemClock::new(),
            &env.paths,
            &mut out,
        )
        .await
        .expect_err("exists");
        assert_eq!(error.exit_status(), EXIT_FAILURE);
        assert!(out.is_empty());
    }

    fn settings(ca_path: PathBuf) -> Settings {
        Settings {
            ca_path,
            log_level: LogLevel::Info,
            log_format: LogFormat::Text,
            spool: None,
        }
    }

    #[tokio::test]
    async fn run_logs_ca_loaded_then_exits_zero_on_signal() {
        let env = env();
        let fingerprint = init(&env).await.trim().to_string();
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(Signal::Terminate).expect("send");
        let sink = CaptureWriter::new();
        let subscriber = build_subscriber(LogLevel::Info, LogFormat::Text, sink.clone());

        let status = run(
            &RealFileSystem::new(),
            &SystemClock::new(),
            &settings(env.paths.dir.clone()),
            |_, _| Ok(()),
            &mut Channel(rx),
        )
        .with_subscriber(subscriber)
        .await
        .expect("run");

        assert_eq!(status, EXIT_SUCCESS);
        let log = sink.contents();
        assert!(log.contains("ca loaded"), "{log}");
        assert!(log.contains(&fingerprint), "{log}");
        assert!(log.contains("ca_path="), "{log}");
    }

    #[tokio::test]
    async fn run_with_invalid_settings_exits_two_before_logging_or_ca_load() {
        let env = env();
        let (_tx, rx) = mpsc::unbounded_channel();
        let mut logging_called = false;
        let error = run(
            &RealFileSystem::new(),
            &SystemClock::new(),
            &settings(PathBuf::from("relative/ca")),
            |_, _| {
                logging_called = true;
                Ok(())
            },
            &mut Channel(rx),
        )
        .await
        .expect_err("invalid");
        assert_eq!(error.exit_status(), EXIT_USAGE);
        assert!(error.to_string().contains("relative/ca"));
        assert!(!logging_called);
        assert!(!env.paths.dir.exists());
    }

    #[tokio::test]
    async fn run_without_ca_exits_one_naming_init() {
        let env = env();
        let (_tx, rx) = mpsc::unbounded_channel();
        let error = run(
            &RealFileSystem::new(),
            &SystemClock::new(),
            &settings(env.paths.dir.clone()),
            |_, _| Ok(()),
            &mut Channel(rx),
        )
        .await
        .expect_err("no CA");
        assert_eq!(error.exit_status(), EXIT_FAILURE);
        assert!(error.to_string().contains("mitm-logger ca init"));
    }
}
