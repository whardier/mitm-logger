//! Property 10: invalid settings are rejected with the setting and value named.

use std::path::PathBuf;

use proptest::prelude::*;

use crate::config::{
    CaSection, ConfigFile, LogFormat, LogLevel, LogSection, Overrides, SettingError, Settings,
};

fn default_ca() -> PathBuf {
    PathBuf::from("/home/u/.config/mitm-logger/ca")
}

fn file_with_level(level: &str) -> ConfigFile {
    ConfigFile {
        ca: CaSection::default(),
        log: LogSection {
            level: Some(level.to_string()),
            format: None,
        },
    }
}

fn file_with_format(format: &str) -> ConfigFile {
    ConfigFile {
        ca: CaSection::default(),
        log: LogSection {
            level: None,
            format: Some(format.to_string()),
        },
    }
}

fn assert_names(error: &SettingError, setting: &str, value: &str) {
    assert_eq!(error.setting, setting);
    assert_eq!(error.value, value);
    let text = error.to_string();
    assert!(text.contains(setting), "{text:?} lacks setting {setting:?}");
    assert!(text.contains(value), "{text:?} lacks value {value:?}");
}

proptest! {
    /// **Validates: Requirements 5.3**
    #[test]
    fn invalid_log_level_is_rejected_naming_setting_and_value(value in ".{0,24}") {
        prop_assume!(LogLevel::parse(&value).is_none());
        let error = Settings::from_sources(
            Overrides::default(),
            Some(file_with_level(&value)),
            default_ca(),
        )
        .expect_err("invalid level must be rejected");
        assert_names(&error, "log.level", &value);
    }

    /// **Validates: Requirements 5.3**
    #[test]
    fn invalid_log_format_is_rejected_naming_setting_and_value(value in ".{0,24}") {
        prop_assume!(LogFormat::parse(&value).is_none());
        let error = Settings::from_sources(
            Overrides::default(),
            Some(file_with_format(&value)),
            default_ca(),
        )
        .expect_err("invalid format must be rejected");
        assert_names(&error, "log.format", &value);
    }

    /// An invalid file value is rejected even when a flag overrides the setting.
    /// **Validates: Requirements 5.3**
    #[test]
    fn invalid_file_value_is_rejected_despite_flag_override(value in "[a-z]{1,12}") {
        prop_assume!(LogLevel::parse(&value).is_none());
        let overrides = Overrides {
            log_level: Some(LogLevel::Info),
            ..Overrides::default()
        };
        let error = Settings::from_sources(overrides, Some(file_with_level(&value)), default_ca())
            .expect_err("invalid file level must be rejected");
        assert_names(&error, "log.level", &value);
    }

    /// **Validates: Requirements 5.3**
    #[test]
    fn relative_ca_path_is_rejected_naming_setting_and_value(value in "[A-Za-z0-9._][A-Za-z0-9._/ -]{0,24}") {
        let overrides = Overrides {
            ca_path: Some(PathBuf::from(&value)),
            ..Overrides::default()
        };
        let error = Settings::from_sources(overrides, None, default_ca())
            .expect_err("relative path must be rejected");
        assert_names(&error, "ca.path", &value);
    }

    /// The same check applies to a relative path that comes from the Config_File.
    /// **Validates: Requirements 5.3**
    #[test]
    fn relative_ca_path_from_file_is_rejected(value in "[A-Za-z0-9._][A-Za-z0-9._/ -]{0,24}") {
        let file = ConfigFile {
            ca: CaSection { path: Some(value.clone()) },
            log: LogSection::default(),
        };
        let error = Settings::from_sources(Overrides::default(), Some(file), default_ca())
            .expect_err("relative path must be rejected");
        assert_names(&error, "ca.path", &value);
    }
}

#[test]
fn empty_ca_path_is_rejected_naming_setting() {
    let overrides = Overrides {
        ca_path: Some(PathBuf::new()),
        ..Overrides::default()
    };
    let error = Settings::from_sources(overrides, None, default_ca()).expect_err("empty path");
    assert_names(&error, "ca.path", "");
}
