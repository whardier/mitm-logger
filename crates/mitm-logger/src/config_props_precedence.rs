//! Property 9: Settings precedence is flag, then file, then default.
//!
//! **Validates: Requirements 5.1**

use std::path::PathBuf;

use proptest::prelude::*;

use crate::config::{
    CaSection, ConfigFile, LogFormat, LogLevel, LogSection, Overrides, Settings, SpoolOverrides,
    SpoolSection, resolve,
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
            spool: SpoolOverrides::default(),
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
            spool: SpoolSection::default(),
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

/// An optional value from the file or from a flag, for each spool setting.
#[derive(Debug, Clone)]
struct Pick {
    flag: SpoolOverrides,
    file: SpoolSection,
}

fn pick() -> impl Strategy<Value = Pick> {
    let flag_a = (
        proptest::option::of(abs_path()),
        proptest::option::of(any::<bool>()),
        proptest::option::of(1i64..=1_000_000),
        proptest::option::of(1i64..=3_600),
        proptest::option::of(1i64..=i64::MAX),
    );
    let flag_b = (
        proptest::option::of(0i64..=i64::MAX),
        proptest::option::of(any::<bool>()),
        proptest::option::of(prop::sample::select(vec!["per-host", "per-session"])),
        proptest::option::of(any::<bool>()),
    );
    let file_a = (
        proptest::option::of(abs_path()),
        proptest::option::of(any::<bool>()),
        proptest::option::of(1i64..=1_000_000),
        proptest::option::of(1i64..=3_600),
        proptest::option::of(1i64..=i64::MAX),
    );
    let file_b = (
        proptest::option::of(0i64..=i64::MAX),
        proptest::option::of(any::<bool>()),
        proptest::option::of(prop::sample::select(vec!["per-host", "per-session"])),
        proptest::option::of(any::<bool>()),
    );
    (flag_a, flag_b, file_a, file_b).prop_map(|(fa, fb, ga, gb)| Pick {
        flag: SpoolOverrides {
            path: fa.0,
            batching: fa.1,
            batch_record_limit: fa.2,
            batch_age_limit: fa.3,
            batch_byte_limit: fa.4,
            inline_payload_limit: fb.0,
            compression: fb.1,
            session_batching: fb.2.map(String::from),
            journal_rotation: fb.3,
        },
        file: SpoolSection {
            path: ga.0.map(|p| p.to_string_lossy().into_owned()),
            batching: ga.1,
            batch_record_limit: ga.2,
            batch_age_limit: ga.3,
            batch_byte_limit: ga.4,
            inline_payload_limit: gb.0,
            compression: gb.1,
            session_batching: gb.2.map(String::from),
            journal_rotation: gb.3,
        },
    })
}

proptest! {
    /// Each spool setting follows flag, then file, then default, and an absent path means no
    /// spool.
    /// **Validates: Requirements 4.11, 6.4, 9.8 of the spool spec; 5.1 of the foundation spec**
    #[test]
    fn spool_settings_follow_flag_then_file_then_default(pick in pick()) {
        let overrides = Overrides {
            spool: pick.flag.clone(),
            ..Overrides::default()
        };
        let file = ConfigFile {
            spool: pick.file.clone(),
            ..ConfigFile::default()
        };
        let settings = Settings::from_sources(overrides, Some(file), PathBuf::from("/ca"))
            .expect("all generated values are valid");

        let (f, g) = (pick.flag, pick.file);
        let path = f.path.or(g.path.map(PathBuf::from));
        prop_assert_eq!(settings.spool.as_ref().map(|c| c.path.clone()), path.clone());
        if path.is_some() {
            let config = settings.spool.expect("path set");
            prop_assert_eq!(config.batching, f.batching.or(g.batching).unwrap_or(true));
            prop_assert_eq!(
                i64::from(config.batch_record_limit),
                f.batch_record_limit.or(g.batch_record_limit).unwrap_or(1_000)
            );
            prop_assert_eq!(
                i64::from(config.batch_age_limit_secs),
                f.batch_age_limit.or(g.batch_age_limit).unwrap_or(60)
            );
            prop_assert_eq!(
                i64::try_from(config.batch_byte_limit).ok(),
                Some(f.batch_byte_limit.or(g.batch_byte_limit).unwrap_or(67_108_864))
            );
            prop_assert_eq!(
                i64::try_from(config.inline_payload_limit).ok(),
                Some(f.inline_payload_limit.or(g.inline_payload_limit).unwrap_or(1_048_576))
            );
            prop_assert_eq!(config.compression, f.compression.or(g.compression).unwrap_or(false));
            prop_assert_eq!(
                config.journal_rotation,
                f.journal_rotation.or(g.journal_rotation).unwrap_or(true)
            );
            let batching = f.session_batching.or(g.session_batching);
            prop_assert_eq!(
                config.session_batching == mitm_spool::SessionBatching::PerSession,
                batching.as_deref() == Some("per-session")
            );
        }
    }
}
