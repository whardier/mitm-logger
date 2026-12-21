//! Configuration: the Config_File, flag overrides, and validated settings.
//!
//! Precedence per setting is flag, then Config_File, then built-in default
//! (Requirement 5 criterion 1). Environment values are passed in by the caller so that
//! this module reads no process state.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use mitm_spool::{RawSpoolSettings, SpoolConfig, SpoolSettingError};
use serde::Deserialize;

/// Directory name under the user configuration directory.
const APP_DIR_NAME: &str = "mitm-logger";
/// File name of the Config_File inside the application directory.
const CONFIG_FILE_NAME: &str = "config.toml";
/// Directory name of the CA inside the application directory.
const CA_DIR_NAME: &str = "ca";

/// Setting names, as they appear in the Config_File and in error messages.
const SETTING_CA_PATH: &str = "ca.path";
const SETTING_LOG_LEVEL: &str = "log.level";
const SETTING_LOG_FORMAT: &str = "log.format";

/// The path that stands in for an absent `spool.path` while the other spool settings are
/// checked, so that an invalid value is rejected whether or not a Spool is configured.
const SPOOL_CHECK_PATH: &str = "/";

/// Severity threshold of log output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    /// Every level, in the order used in messages.
    pub const ALL: [LogLevel; 5] = [
        LogLevel::Error,
        LogLevel::Warn,
        LogLevel::Info,
        LogLevel::Debug,
        LogLevel::Trace,
    ];

    /// The lowercase name used in the Config_File and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
    }

    /// Parses the exact lowercase name.
    pub fn parse(value: &str) -> Option<LogLevel> {
        LogLevel::ALL
            .into_iter()
            .find(|level| level.as_str() == value)
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output format of log entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Text,
    Json,
}

impl LogFormat {
    /// Every format, in the order used in messages.
    pub const ALL: [LogFormat; 2] = [LogFormat::Text, LogFormat::Json];

    /// The lowercase name used in the Config_File and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            LogFormat::Text => "text",
            LogFormat::Json => "json",
        }
    }

    /// Parses the exact lowercase name.
    pub fn parse(value: &str) -> Option<LogFormat> {
        LogFormat::ALL
            .into_iter()
            .find(|format| format.as_str() == value)
    }
}

impl fmt::Display for LogFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `[ca]` table of the Config_File.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaSection {
    pub path: Option<String>,
}

/// The `[log]` table of the Config_File. Values stay strings here so that an invalid value is
/// reported as a `SettingError` that names the setting and the value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogSection {
    pub level: Option<String>,
    pub format: Option<String>,
}

/// The `[spool]` table of the Config_File. Integers and the session batching name stay as
/// parsed here so that `SpoolConfig::validate` reports an invalid value with its setting name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolSection {
    pub path: Option<String>,
    pub batching: Option<bool>,
    pub batch_record_limit: Option<i64>,
    pub batch_age_limit: Option<i64>,
    pub batch_byte_limit: Option<i64>,
    pub inline_payload_limit: Option<i64>,
    pub compression: Option<bool>,
    pub session_batching: Option<String>,
    pub journal_rotation: Option<bool>,
}

/// The parsed Config_File. Unknown keys are rejected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    #[serde(default)]
    pub ca: CaSection,
    #[serde(default)]
    pub log: LogSection,
    #[serde(default)]
    pub spool: SpoolSection,
}

/// Spool settings given as command-line flags. `None` means the flag was absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpoolOverrides {
    pub path: Option<PathBuf>,
    pub batching: Option<bool>,
    pub batch_record_limit: Option<i64>,
    pub batch_age_limit: Option<i64>,
    pub batch_byte_limit: Option<i64>,
    pub inline_payload_limit: Option<i64>,
    pub compression: Option<bool>,
    pub session_batching: Option<String>,
    pub journal_rotation: Option<bool>,
}

/// Settings given as command-line flags. `None` means the flag was absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub ca_path: Option<PathBuf>,
    pub log_level: Option<LogLevel>,
    pub log_format: Option<LogFormat>,
    pub spool: SpoolOverrides,
}

/// The effective settings after the merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub ca_path: PathBuf,
    pub log_level: LogLevel,
    pub log_format: LogFormat,
    /// The validated spool settings; `None` when no Spool path is set, which means no Spool.
    pub spool: Option<SpoolConfig>,
}

/// An invalid setting, naming the setting, the value, and the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingError {
    pub setting: String,
    pub value: String,
    pub reason: String,
}

impl SettingError {
    fn new(setting: &str, value: &str, reason: impl Into<String>) -> Self {
        SettingError {
            setting: setting.to_string(),
            value: value.to_string(),
            reason: reason.into(),
        }
    }
}

impl From<SpoolSettingError> for SettingError {
    fn from(error: SpoolSettingError) -> Self {
        SettingError {
            setting: error.setting.to_string(),
            value: error.value,
            reason: error.reason,
        }
    }
}

impl fmt::Display for SettingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid setting {} = \"{}\": {}",
            self.setting, self.value, self.reason
        )
    }
}

impl std::error::Error for SettingError {}

/// A failure to obtain settings. Every variant maps to exit status 2.
#[derive(Debug)]
pub enum ConfigError {
    /// A setting value is invalid.
    Setting(SettingError),
    /// The Config_File could not be read.
    Read { path: PathBuf, source: io::Error },
    /// The Config_File is not valid TOML or holds an unknown key or a wrongly typed value.
    Parse { path: PathBuf, message: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Setting(error) => error.fmt(f),
            ConfigError::Read { path, source } => {
                write!(f, "cannot read config file {}: {}", path.display(), source)
            }
            ConfigError::Parse { path, message } => {
                write!(f, "invalid config file {}: {}", path.display(), message)
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigError::Setting(error) => Some(error),
            ConfigError::Read { source, .. } => Some(source),
            ConfigError::Parse { .. } => None,
        }
    }
}

impl From<SettingError> for ConfigError {
    fn from(error: SettingError) -> Self {
        ConfigError::Setting(error)
    }
}

/// Returns the flag value when present, otherwise the Config_File value when present,
/// otherwise the default.
pub fn resolve<T: Clone>(flag: Option<T>, file: Option<T>, default: T) -> T {
    flag.or(file).unwrap_or(default)
}

/// The user configuration directory for MITM_Logger: `$XDG_CONFIG_HOME/mitm-logger`, or
/// `$HOME/.config/mitm-logger` when `XDG_CONFIG_HOME` is unset or empty. Returns `None` when
/// neither variable yields a usable value.
pub fn user_config_dir(
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let base = match xdg_config_home.filter(|value| !value.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => {
            let home = home.filter(|value| !value.is_empty())?;
            PathBuf::from(home).join(".config")
        }
    };
    Some(base.join(APP_DIR_NAME))
}

/// The default Config_File path inside a user configuration directory.
pub fn default_config_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CONFIG_FILE_NAME)
}

/// The default CA path inside a user configuration directory.
pub fn default_ca_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CA_DIR_NAME)
}

/// Parses Config_File text. `path` is used only in error messages.
pub fn parse_config_file(path: &Path, text: &str) -> Result<ConfigFile, ConfigError> {
    toml::from_str(text).map_err(|error| ConfigError::Parse {
        path: path.to_path_buf(),
        message: error.to_string(),
    })
}

/// Reads the Config_File.
///
/// With `explicit` false, `path` is the default path and a missing file means no file
/// (`Ok(None)`). With `explicit` true, `path` came from `--config` and a missing file is an
/// error.
pub fn read_config_file(path: &Path, explicit: bool) -> Result<Option<ConfigFile>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_config_file(path, &text).map(Some),
        Err(source) if source.kind() == io::ErrorKind::NotFound && !explicit => Ok(None),
        Err(source) => Err(ConfigError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn names_of<T: Copy>(all: &[T], name: impl Fn(T) -> &'static str) -> String {
    all.iter()
        .map(|item| name(*item))
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_level(value: &str) -> Result<LogLevel, SettingError> {
    LogLevel::parse(value).ok_or_else(|| {
        SettingError::new(
            SETTING_LOG_LEVEL,
            value,
            format!(
                "expected one of {}",
                names_of(&LogLevel::ALL, LogLevel::as_str)
            ),
        )
    })
}

fn parse_format(value: &str) -> Result<LogFormat, SettingError> {
    LogFormat::parse(value).ok_or_else(|| {
        SettingError::new(
            SETTING_LOG_FORMAT,
            value,
            format!(
                "expected one of {}",
                names_of(&LogFormat::ALL, LogFormat::as_str)
            ),
        )
    })
}

/// Resolves the spool settings and validates them through `SpoolConfig::validate`.
///
/// The Config_File values are checked on their own as well, so that an invalid file value is
/// never hidden by a flag. Without a Spool path from either source the result is `None`, and
/// the other values are still checked against a placeholder path.
fn resolve_spool(
    flags: SpoolOverrides,
    file: SpoolSection,
) -> Result<Option<SpoolConfig>, SettingError> {
    let file_path = file.path.clone().map(PathBuf::from);
    let from_file = raw_spool(SpoolOverrides::default(), file.clone(), file_path.clone());
    SpoolConfig::validate(&from_file)?;

    let path = flags.path.clone().or(file_path);
    let raw = raw_spool(flags, file, path.clone());
    let config = SpoolConfig::validate(&raw)?;
    Ok(path.map(|_| config))
}

/// Builds the unvalidated spool settings: flag, then file, then default, for each value.
fn raw_spool(flags: SpoolOverrides, file: SpoolSection, path: Option<PathBuf>) -> RawSpoolSettings {
    let defaults =
        RawSpoolSettings::with_defaults(path.unwrap_or_else(|| PathBuf::from(SPOOL_CHECK_PATH)));
    RawSpoolSettings {
        batching: resolve(flags.batching, file.batching, defaults.batching),
        batch_record_limit: resolve(
            flags.batch_record_limit,
            file.batch_record_limit,
            defaults.batch_record_limit,
        ),
        batch_age_limit_secs: resolve(
            flags.batch_age_limit,
            file.batch_age_limit,
            defaults.batch_age_limit_secs,
        ),
        batch_byte_limit: resolve(
            flags.batch_byte_limit,
            file.batch_byte_limit,
            defaults.batch_byte_limit,
        ),
        inline_payload_limit: resolve(
            flags.inline_payload_limit,
            file.inline_payload_limit,
            defaults.inline_payload_limit,
        ),
        compression: resolve(flags.compression, file.compression, defaults.compression),
        session_batching: resolve(
            flags.session_batching,
            file.session_batching,
            defaults.session_batching,
        ),
        journal_rotation: resolve(
            flags.journal_rotation,
            file.journal_rotation,
            defaults.journal_rotation,
        ),
        path: defaults.path,
    }
}

impl Settings {
    /// Merges flags, the Config_File, and defaults, then validates the result.
    ///
    /// `default_ca_path` is the built-in default for the CA path. Each file value is checked
    /// even when a flag overrides it, so an invalid Config_File value is never ignored.
    pub fn from_sources(
        overrides: Overrides,
        file: Option<ConfigFile>,
        default_ca_path: PathBuf,
    ) -> Result<Settings, SettingError> {
        let file = file.unwrap_or_default();
        let file_level = file.log.level.as_deref().map(parse_level).transpose()?;
        let file_format = file.log.format.as_deref().map(parse_format).transpose()?;
        let file_ca_path = file.ca.path.map(PathBuf::from);
        let spool = resolve_spool(overrides.spool, file.spool)?;

        let settings = Settings {
            ca_path: resolve(overrides.ca_path, file_ca_path, default_ca_path),
            log_level: resolve(overrides.log_level, file_level, LogLevel::Info),
            log_format: resolve(overrides.log_format, file_format, LogFormat::Text),
            spool,
        };
        settings.validate()?;
        Ok(settings)
    }

    /// Checks every value. The CA path must be non-empty and absolute.
    pub fn validate(&self) -> Result<(), SettingError> {
        let shown = self.ca_path.to_string_lossy();
        if self.ca_path.as_os_str().is_empty() {
            return Err(SettingError::new(
                SETTING_CA_PATH,
                &shown,
                "must not be empty",
            ));
        }
        if !self.ca_path.is_absolute() {
            return Err(SettingError::new(
                SETTING_CA_PATH,
                &shown,
                "must be an absolute path",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_ca() -> PathBuf {
        PathBuf::from("/home/u/.config/mitm-logger/ca")
    }

    #[test]
    fn defaults_apply_with_no_file_and_no_flags() {
        let settings = Settings::from_sources(Overrides::default(), None, default_ca());
        assert_eq!(
            settings,
            Ok(Settings {
                ca_path: default_ca(),
                log_level: LogLevel::Info,
                log_format: LogFormat::Text,
                spool: None,
            })
        );
    }

    #[test]
    fn flag_overrides_file_which_overrides_default() {
        let file = parse_config_file(
            Path::new("c.toml"),
            "[ca]\npath = \"/file/ca\"\n[log]\nlevel = \"debug\"\nformat = \"json\"\n",
        )
        .expect("valid file");
        let overrides = Overrides {
            log_level: Some(LogLevel::Error),
            ..Overrides::default()
        };
        let settings = Settings::from_sources(overrides, Some(file), default_ca()).expect("valid");
        assert_eq!(settings.ca_path, PathBuf::from("/file/ca"));
        assert_eq!(settings.log_level, LogLevel::Error);
        assert_eq!(settings.log_format, LogFormat::Json);
    }

    #[test]
    fn invalid_values_name_setting_and_value() {
        let file =
            parse_config_file(Path::new("c.toml"), "[log]\nlevel = \"loud\"\n").expect("parses");
        let error = Settings::from_sources(Overrides::default(), Some(file), default_ca())
            .expect_err("invalid level");
        assert_eq!(error.setting, "log.level");
        assert_eq!(error.value, "loud");
        assert!(
            error
                .to_string()
                .starts_with("invalid setting log.level = \"loud\": ")
        );

        let relative = Overrides {
            ca_path: Some(PathBuf::from("rel/ca")),
            ..Overrides::default()
        };
        let error = Settings::from_sources(relative, None, default_ca()).expect_err("relative");
        assert_eq!(
            (error.setting.as_str(), error.value.as_str()),
            ("ca.path", "rel/ca")
        );

        let empty = Overrides {
            ca_path: Some(PathBuf::new()),
            ..Overrides::default()
        };
        assert!(Settings::from_sources(empty, None, default_ca()).is_err());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let error =
            parse_config_file(Path::new("c.toml"), "[ca]\npth = \"/x\"\n").expect_err("unknown");
        assert!(error.to_string().contains("pth"));
        assert!(parse_config_file(Path::new("c.toml"), "bogus = 1\n").is_err());
    }

    #[test]
    fn config_dir_prefers_xdg_then_home() {
        let xdg = Some(OsString::from("/x"));
        let home = Some(OsString::from("/h"));
        assert_eq!(
            user_config_dir(xdg, home.clone()),
            Some(PathBuf::from("/x/mitm-logger"))
        );
        assert_eq!(
            user_config_dir(Some(OsString::new()), home.clone()),
            Some(PathBuf::from("/h/.config/mitm-logger"))
        );
        assert_eq!(
            user_config_dir(None, home),
            Some(PathBuf::from("/h/.config/mitm-logger"))
        );
        assert_eq!(user_config_dir(None, None), None);
        let dir = PathBuf::from("/h/.config/mitm-logger");
        assert_eq!(
            default_config_path(&dir),
            PathBuf::from("/h/.config/mitm-logger/config.toml")
        );
        assert_eq!(
            default_ca_path(&dir),
            PathBuf::from("/h/.config/mitm-logger/ca")
        );
    }

    #[test]
    fn missing_file_is_none_by_default_and_error_when_explicit() {
        let missing = Path::new("/nonexistent-dir-for-mitm-logger/config.toml");
        assert!(matches!(read_config_file(missing, false), Ok(None)));
        assert!(matches!(
            read_config_file(missing, true),
            Err(ConfigError::Read { .. })
        ));
    }
}
