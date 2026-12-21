//! Property 10: invalid settings are rejected with the setting and value named.

use std::path::PathBuf;

use proptest::prelude::*;

use crate::config::{
    CaSection, ConfigFile, LogFormat, LogLevel, LogSection, Overrides, SettingError, Settings,
    SpoolOverrides, SpoolSection,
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
        spool: SpoolSection::default(),
    }
}

fn file_with_format(format: &str) -> ConfigFile {
    ConfigFile {
        ca: CaSection::default(),
        log: LogSection {
            level: None,
            format: Some(format.to_string()),
        },
        spool: SpoolSection::default(),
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
            spool: SpoolSection::default(),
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

fn spool_file(section: SpoolSection) -> ConfigFile {
    ConfigFile {
        spool: section,
        ..ConfigFile::default()
    }
}

fn spool_flags(flags: SpoolOverrides) -> Overrides {
    Overrides {
        spool: flags,
        ..Overrides::default()
    }
}

proptest! {
    /// An out-of-range integer from a flag is rejected, naming the setting and value, with or
    /// without a Spool path.
    /// **Validates: Requirements 4.12, 4.15 of the spool spec; 5.3 of the foundation spec**
    #[test]
    fn out_of_range_spool_flag_is_rejected(
        which in 0usize..4,
        has_path in any::<bool>(),
        bump in 1i64..1_000_000,
    ) {
        let (setting, value) = match which {
            0 => ("spool.batch_record_limit", 1_000_000 + bump),
            1 => ("spool.batch_age_limit", 3_600 + bump),
            2 => ("spool.batch_byte_limit", 1 - bump),
            _ => ("spool.inline_payload_limit", -bump),
        };
        let mut flags = SpoolOverrides {
            path: has_path.then(|| PathBuf::from("/spool")),
            ..SpoolOverrides::default()
        };
        match which {
            0 => flags.batch_record_limit = Some(value),
            1 => flags.batch_age_limit = Some(value),
            2 => flags.batch_byte_limit = Some(value),
            _ => flags.inline_payload_limit = Some(value),
        }
        let error = Settings::from_sources(spool_flags(flags), None, default_ca())
            .expect_err("out of range");
        assert_names(&error, setting, &value.to_string());
    }

    /// An unknown session batching value from the Config_File is rejected, even when a flag
    /// overrides the setting.
    /// **Validates: Requirements 4.15 of the spool spec; 5.3 of the foundation spec**
    #[test]
    fn unknown_session_batching_is_rejected_from_file_and_flag(value in "[a-z-]{0,12}") {
        prop_assume!(value != "per-host" && value != "per-session");
        let file = spool_file(SpoolSection {
            session_batching: Some(value.clone()),
            ..SpoolSection::default()
        });
        let overridden = spool_flags(SpoolOverrides {
            session_batching: Some(String::from("per-host")),
            ..SpoolOverrides::default()
        });
        let error = Settings::from_sources(overridden, Some(file), default_ca())
            .expect_err("invalid file value");
        assert_names(&error, "spool.session_batching", &value);

        let flag = spool_flags(SpoolOverrides {
            session_batching: Some(value.clone()),
            ..SpoolOverrides::default()
        });
        let error = Settings::from_sources(flag, None, default_ca()).expect_err("invalid flag");
        assert_names(&error, "spool.session_batching", &value);
    }

    /// A relative Spool path from a flag or the Config_File is rejected.
    /// **Validates: Requirements 4.12 of the spool spec; 5.3 of the foundation spec**
    #[test]
    fn relative_spool_path_is_rejected(value in "[A-Za-z0-9._][A-Za-z0-9._/-]{0,24}") {
        let flag = spool_flags(SpoolOverrides {
            path: Some(PathBuf::from(&value)),
            ..SpoolOverrides::default()
        });
        let error = Settings::from_sources(flag, None, default_ca()).expect_err("relative");
        assert_names(&error, "spool.path", &value);

        let file = spool_file(SpoolSection {
            path: Some(value.clone()),
            ..SpoolSection::default()
        });
        let error = Settings::from_sources(Overrides::default(), Some(file), default_ca())
            .expect_err("relative");
        assert_names(&error, "spool.path", &value);
    }
}

#[test]
fn unknown_spool_keys_are_rejected() {
    let text = "[spool]\npth = \"/s\"\n";
    assert!(crate::config::parse_config_file(std::path::Path::new("c.toml"), text).is_err());
    let text = "[spool]\nbatching = \"yes\"\n";
    assert!(crate::config::parse_config_file(std::path::Path::new("c.toml"), text).is_err());
}

#[test]
fn an_invalid_value_without_a_spool_path_is_still_rejected() {
    let flags = SpoolOverrides {
        batch_age_limit: Some(0),
        ..SpoolOverrides::default()
    };
    let error = Settings::from_sources(spool_flags(flags), None, default_ca()).expect_err("zero");
    assert_names(&error, "spool.batch_age_limit", "0");
}
