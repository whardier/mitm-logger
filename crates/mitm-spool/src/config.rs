//! The spool settings after validation (Requirement 4 criteria 11, 12, and 15, Requirement 6
//! criterion 4, and Requirement 9 criterion 8 of the spool spec).

use std::fmt;
use std::path::PathBuf;

pub use mitm_record::record::SessionBatching;

/// The default Batch_Record_Limit.
pub const DEFAULT_BATCH_RECORD_LIMIT: u32 = 1_000;
/// The largest Batch_Record_Limit.
pub const MAX_BATCH_RECORD_LIMIT: u32 = 1_000_000;
/// The default Batch_Age_Limit, in seconds.
pub const DEFAULT_BATCH_AGE_LIMIT_SECS: u32 = 60;
/// The largest Batch_Age_Limit, in seconds.
pub const MAX_BATCH_AGE_LIMIT_SECS: u32 = 3_600;
/// The default Batch_Byte_Limit: 64 MiB.
pub const DEFAULT_BATCH_BYTE_LIMIT: u64 = 67_108_864;
/// The default Inline_Payload_Limit: 1 MiB.
pub const DEFAULT_INLINE_PAYLOAD_LIMIT: u64 = 1_048_576;

/// Validated spool settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpoolConfig {
    pub path: PathBuf,
    pub batching: bool,
    pub batch_record_limit: u32,
    pub batch_age_limit_secs: u32,
    pub batch_byte_limit: u64,
    pub inline_payload_limit: u64,
    pub compression: bool,
    pub session_batching: SessionBatching,
    pub journal_rotation: bool,
}

/// Spool settings as the binary parsed them, before any range check. Integers are signed so
/// that a negative value reaches `validate` and is reported with its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSpoolSettings {
    pub path: PathBuf,
    pub batching: bool,
    pub batch_record_limit: i64,
    pub batch_age_limit_secs: i64,
    pub batch_byte_limit: i64,
    pub inline_payload_limit: i64,
    pub compression: bool,
    pub session_batching: String,
    pub journal_rotation: bool,
}

impl RawSpoolSettings {
    /// The defaults of every setting except the path, which has none.
    pub fn with_defaults(path: PathBuf) -> Self {
        RawSpoolSettings {
            path,
            batching: true,
            batch_record_limit: i64::from(DEFAULT_BATCH_RECORD_LIMIT),
            batch_age_limit_secs: i64::from(DEFAULT_BATCH_AGE_LIMIT_SECS),
            batch_byte_limit: i64::try_from(DEFAULT_BATCH_BYTE_LIMIT).unwrap_or(i64::MAX),
            inline_payload_limit: i64::try_from(DEFAULT_INLINE_PAYLOAD_LIMIT).unwrap_or(i64::MAX),
            compression: false,
            session_batching: String::from("per-host"),
            journal_rotation: true,
        }
    }
}

/// An invalid spool setting, naming the setting, the value, and the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpoolSettingError {
    pub setting: &'static str,
    pub value: String,
    pub reason: String,
}

impl SpoolSettingError {
    fn new(setting: &'static str, value: impl Into<String>, reason: &str) -> Self {
        SpoolSettingError {
            setting,
            value: value.into(),
            reason: reason.to_string(),
        }
    }
}

impl fmt::Display for SpoolSettingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid setting {} = \"{}\": {}",
            self.setting, self.value, self.reason
        )
    }
}

impl std::error::Error for SpoolSettingError {}

impl SpoolConfig {
    /// Checks every range, whether or not batching is enabled.
    pub fn validate(raw: &RawSpoolSettings) -> Result<SpoolConfig, SpoolSettingError> {
        if raw.path.as_os_str().is_empty() || !raw.path.is_absolute() {
            return Err(SpoolSettingError::new(
                "spool.path",
                raw.path.display().to_string(),
                "must be an absolute, non-empty path",
            ));
        }
        let batch_record_limit = ranged(
            "spool.batch_record_limit",
            raw.batch_record_limit,
            1,
            i64::from(MAX_BATCH_RECORD_LIMIT),
        )?;
        let batch_age_limit_secs = ranged(
            "spool.batch_age_limit",
            raw.batch_age_limit_secs,
            1,
            i64::from(MAX_BATCH_AGE_LIMIT_SECS),
        )?;
        let batch_byte_limit = ranged("spool.batch_byte_limit", raw.batch_byte_limit, 1, i64::MAX)?;
        let inline_payload_limit = ranged(
            "spool.inline_payload_limit",
            raw.inline_payload_limit,
            0,
            i64::MAX,
        )?;
        let session_batching = match raw.session_batching.as_str() {
            "per-host" => SessionBatching::PerHost,
            "per-session" => SessionBatching::PerSession,
            other => {
                return Err(SpoolSettingError::new(
                    "spool.session_batching",
                    other,
                    "must be per-host or per-session",
                ));
            }
        };
        Ok(SpoolConfig {
            path: raw.path.clone(),
            batching: raw.batching,
            batch_record_limit: u32::try_from(batch_record_limit).unwrap_or(u32::MAX),
            batch_age_limit_secs: u32::try_from(batch_age_limit_secs).unwrap_or(u32::MAX),
            batch_byte_limit: u64::try_from(batch_byte_limit).unwrap_or(u64::MAX),
            inline_payload_limit: u64::try_from(inline_payload_limit).unwrap_or(u64::MAX),
            compression: raw.compression,
            session_batching,
            journal_rotation: raw.journal_rotation,
        })
    }
}

/// Returns `value` when it lies in `min..=max`, and an error naming the setting otherwise.
fn ranged(setting: &'static str, value: i64, min: i64, max: i64) -> Result<i64, SpoolSettingError> {
    if value < min || value > max {
        let reason = if max == i64::MAX {
            format!("must be a whole number of at least {min}")
        } else {
            format!("must be a whole number from {min} to {max}")
        };
        return Err(SpoolSettingError::new(setting, value.to_string(), &reason));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_design() {
        let config =
            SpoolConfig::validate(&RawSpoolSettings::with_defaults(PathBuf::from("/spool")))
                .unwrap();
        assert!(config.batching);
        assert!(!config.compression);
        assert!(config.journal_rotation);
        assert_eq!(config.batch_record_limit, 1_000);
        assert_eq!(config.batch_age_limit_secs, 60);
        assert_eq!(config.batch_byte_limit, 64 * 1024 * 1024);
        assert_eq!(config.inline_payload_limit, 1024 * 1024);
        assert_eq!(config.session_batching, SessionBatching::PerHost);
    }

    #[test]
    fn a_relative_or_empty_path_is_rejected() {
        for path in ["", "spool"] {
            let raw = RawSpoolSettings::with_defaults(PathBuf::from(path));
            let error = SpoolConfig::validate(&raw).unwrap_err();
            assert_eq!(error.setting, "spool.path");
        }
    }

    #[test]
    fn the_error_names_the_setting_and_value() {
        let mut raw = RawSpoolSettings::with_defaults(PathBuf::from("/spool"));
        raw.batch_age_limit_secs = 3_601;
        let error = SpoolConfig::validate(&raw).unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid setting spool.batch_age_limit = \"3601\": must be a whole number from 1 to 3600"
        );
    }

    mod property_18 {
        //! **Property 18: Invalid settings are rejected**
        //!
        //! **Validates: Requirements 4.12, 4.15**

        use super::*;
        use proptest::prelude::*;

        const CASES: u32 = 256;

        fn base(batching: bool) -> RawSpoolSettings {
            let mut raw = RawSpoolSettings::with_defaults(PathBuf::from("/spool"));
            raw.batching = batching;
            raw
        }

        /// Integers below `min` or above `max`, with the boundaries over-represented.
        fn outside(min: i64, max: i64) -> impl Strategy<Value = i64> {
            let low = prop_oneof![Just(min - 1), i64::MIN..min];
            if max == i64::MAX {
                low.boxed()
            } else {
                prop_oneof![low, Just(max + 1), (max + 1)..=i64::MAX].boxed()
            }
        }

        /// Checks that `error` names `setting` and the rejected `value`.
        fn names(
            error: &SpoolSettingError,
            setting: &str,
            value: &str,
        ) -> Result<(), TestCaseError> {
            prop_assert_eq!(error.setting, setting);
            prop_assert_eq!(&error.value, value);
            let text = error.to_string();
            prop_assert!(text.contains(setting));
            let quoted = format!("\"{value}\"");
            prop_assert!(text.contains(&quoted));
            Ok(())
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(CASES))]

            #[test]
            fn out_of_range_record_limit_is_rejected(
                batching in any::<bool>(),
                value in outside(1, i64::from(MAX_BATCH_RECORD_LIMIT)),
            ) {
                let mut raw = base(batching);
                raw.batch_record_limit = value;
                let error = SpoolConfig::validate(&raw).unwrap_err();
                names(&error, "spool.batch_record_limit", &value.to_string())?;
            }

            #[test]
            fn out_of_range_age_limit_is_rejected(
                batching in any::<bool>(),
                value in outside(1, i64::from(MAX_BATCH_AGE_LIMIT_SECS)),
            ) {
                let mut raw = base(batching);
                raw.batch_age_limit_secs = value;
                let error = SpoolConfig::validate(&raw).unwrap_err();
                names(&error, "spool.batch_age_limit", &value.to_string())?;
            }

            #[test]
            fn out_of_range_byte_limit_is_rejected(
                batching in any::<bool>(),
                value in outside(1, i64::MAX),
            ) {
                let mut raw = base(batching);
                raw.batch_byte_limit = value;
                let error = SpoolConfig::validate(&raw).unwrap_err();
                names(&error, "spool.batch_byte_limit", &value.to_string())?;
            }

            #[test]
            fn negative_inline_payload_limit_is_rejected(
                batching in any::<bool>(),
                value in outside(0, i64::MAX),
            ) {
                let mut raw = base(batching);
                raw.inline_payload_limit = value;
                let error = SpoolConfig::validate(&raw).unwrap_err();
                names(&error, "spool.inline_payload_limit", &value.to_string())?;
            }

            #[test]
            fn unknown_session_batching_is_rejected(
                batching in any::<bool>(),
                value in ".{0,24}",
            ) {
                prop_assume!(value != "per-host" && value != "per-session");
                let mut raw = base(batching);
                raw.session_batching = value.clone();
                let error = SpoolConfig::validate(&raw).unwrap_err();
                names(&error, "spool.session_batching", &value)?;
            }

            #[test]
            fn relative_path_is_rejected(
                batching in any::<bool>(),
                value in prop_oneof![
                    Just(String::new()),
                    "[A-Za-z0-9._-]{1,12}(/[A-Za-z0-9._-]{1,12}){0,3}",
                ],
            ) {
                let mut raw = base(batching);
                raw.path = PathBuf::from(&value);
                let error = SpoolConfig::validate(&raw).unwrap_err();
                names(&error, "spool.path", &value)?;
            }

            #[test]
            fn valid_settings_are_preserved(
                batching in any::<bool>(),
                compression in any::<bool>(),
                journal_rotation in any::<bool>(),
                per_session in any::<bool>(),
                record_limit in 1..=i64::from(MAX_BATCH_RECORD_LIMIT),
                age_limit in 1..=i64::from(MAX_BATCH_AGE_LIMIT_SECS),
                byte_limit in prop_oneof![Just(1_i64), Just(i64::MAX), 1..=i64::MAX],
                inline_limit in prop_oneof![Just(0_i64), Just(i64::MAX), 0..=i64::MAX],
                tail in "(/[A-Za-z0-9._-]{1,12}){0,3}",
            ) {
                let raw = RawSpoolSettings {
                    path: PathBuf::from(format!("/spool{tail}")),
                    batching,
                    batch_record_limit: record_limit,
                    batch_age_limit_secs: age_limit,
                    batch_byte_limit: byte_limit,
                    inline_payload_limit: inline_limit,
                    compression,
                    session_batching: String::from(if per_session {
                        "per-session"
                    } else {
                        "per-host"
                    }),
                    journal_rotation,
                };
                let config = SpoolConfig::validate(&raw).unwrap();
                prop_assert_eq!(&config.path, &raw.path);
                prop_assert_eq!(config.batching, batching);
                prop_assert_eq!(i64::from(config.batch_record_limit), record_limit);
                prop_assert_eq!(i64::from(config.batch_age_limit_secs), age_limit);
                prop_assert_eq!(i64::try_from(config.batch_byte_limit).ok(), Some(byte_limit));
                prop_assert_eq!(
                    i64::try_from(config.inline_payload_limit).ok(),
                    Some(inline_limit)
                );
                prop_assert_eq!(config.compression, compression);
                prop_assert_eq!(config.journal_rotation, journal_rotation);
                prop_assert_eq!(
                    config.session_batching,
                    if per_session {
                        SessionBatching::PerSession
                    } else {
                        SessionBatching::PerHost
                    }
                );
            }
        }
    }
}
