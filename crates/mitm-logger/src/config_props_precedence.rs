//! Property 9: Settings precedence is flag, then file, then default.
//!
//! **Validates: Requirements 5.1**

use std::path::PathBuf;

use proptest::prelude::*;

use crate::config::{
    CaSection, ConfigFile, LogFormat, LogLevel, LogSection, Overrides, Settings, resolve,
};

fn abs_path() -> impl Strategy<Value = PathBuf> {
    "[a-z0-9]{1,8}(/[a-z0-9]{1,8}){0,3}".prop_map(|rest| PathBuf::from(format!("/{rest}")))
}

fn level() -> impl Strategy<Value = LogLevel> {
    prop::sample::select(LogLevel::ALL.to_vec())
}

fn format() -> impl Strategy<Value = LogFormat> {
    prop::sample::select(LogFormat::ALL.to_vec())
}

proptest! {
    /// The generic merge picks flag, then file, then default.
    #[test]
    fn resolve_prefers_flag_then_file_then_default(
        flag in proptest::option::of(any::<u8>()),
        file in proptest::option::of(any::<u8>()),
        default in any::<u8>(),
    ) {
        let expected = match (flag, file) {
            (Some(value), _) => value,
            (None, Some(value)) => value,
            (None, None) => default,
        };
        prop_assert_eq!(resolve(flag, file, default), expected);
    }

    /// Every combination of present or absent flag and file values, for all three settings,
    /// yields the flag value, else the file value, else the default.
    #[test]
    fn settings_follow_flag_then_file_then_default(
        flag_ca in proptest::option::of(abs_path()),
        flag_level in proptest::option::of(level()),
        flag_format in proptest::option::of(format()),
        file_ca in proptest::option::of(abs_path()),
        file_level in proptest::option::of(level()),
        file_format in proptest::option::of(format()),
        has_file in any::<bool>(),
        default_ca in abs_path(),
    ) {
        let overrides = Overrides {
            ca_path: flag_ca.clone(),
            log_level: flag_level,
            log_format: flag_format,
        };
        // An absent Config_File behaves like a file with no keys.
        let file = has_file.then(|| ConfigFile {
            ca: CaSection {
                path: file_ca.as_ref().map(|p| p.to_string_lossy().into_owned()),
            },
            log: LogSection {
                level: file_level.map(|l| l.as_str().to_string()),
                format: file_format.map(|f| f.as_str().to_string()),
            },
        });
        let (file_ca, file_level, file_format) = if has_file {
            (file_ca, file_level, file_format)
        } else {
            (None, None, None)
        };

        let settings = Settings::from_sources(overrides, file, default_ca.clone())
            .expect("all generated values are valid");

        prop_assert_eq!(settings.ca_path, flag_ca.or(file_ca).unwrap_or(default_ca));
        prop_assert_eq!(
            settings.log_level,
            flag_level.or(file_level).unwrap_or(LogLevel::Info)
        );
        prop_assert_eq!(
            settings.log_format,
            flag_format.or(file_format).unwrap_or(LogFormat::Text)
        );
    }
}
