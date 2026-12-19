//! Property 11: Secret values never reach log output.
//!
//! **Validates: Requirements 5.5**

use mitm_ca::{CaPaths, init_ca, load_ca};
use mitm_clock::SystemClock;
use mitm_fs::RealFileSystem;
use proptest::prelude::*;

use crate::config::{LogFormat, LogLevel};
use crate::logging::{CaptureWriter, REDACTED, Secret, build_subscriber};

/// Logs `$value` as a field at the level named by `$level`.
macro_rules! log_at {
    ($level:expr, $($field:tt)*) => {
        match $level {
            LogLevel::Error => tracing::error!($($field)*),
            LogLevel::Warn => tracing::warn!($($field)*),
            LogLevel::Info => tracing::info!($($field)*),
            LogLevel::Debug => tracing::debug!($($field)*),
            LogLevel::Trace => tracing::trace!($($field)*),
        }
    };
}

/// Runs `emit` under a subscriber that lets every level through and returns the output.
fn capture(format: LogFormat, emit: impl FnOnce()) -> String {
    let sink = CaptureWriter::new();
    let subscriber = build_subscriber(LogLevel::Trace, format, sink.clone());
    tracing::subscriber::with_default(subscriber, emit);
    sink.contents()
}

fn level_strategy() -> impl Strategy<Value = LogLevel> {
    prop::sample::select(LogLevel::ALL.to_vec())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// A `Secret` string logged as a field at any level, in either format, is not in the output.
    #[test]
    fn secret_string_never_reaches_log_output(
        body in "[ -~]{8,48}",
        level in level_strategy(),
    ) {
        // The prefix keeps the value distinct from words the formatter itself writes.
        let value = format!("zq9{body}");
        for format in LogFormat::ALL {
            let secret = Secret::new(value.clone());
            let out = capture(format, || {
                log_at!(level, token = ?secret, shown = %secret, "credential seen");
            });
            prop_assert!(out.contains(REDACTED), "{}", out);
            prop_assert!(!out.contains(&value), "{}", out);
            prop_assert!(!out.contains(&body), "{}", out);
        }
    }
}

/// A `CaKey` logged at any level, in either format, leaves no part of its encoding in the output.
#[test]
fn ca_key_never_reaches_log_output() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("build runtime");
    let dir = tempfile::tempdir().expect("temp dir");
    let paths = CaPaths::new(dir.path().join("ca"));
    let (ca, key_pem) = runtime.block_on(async {
        let fs = RealFileSystem::new();
        let clock = SystemClock::new();
        init_ca(&fs, &clock, &paths).await.expect("init ca");
        let ca = load_ca(&fs, &clock, &paths).await.expect("load ca");
        let key_pem = std::fs::read_to_string(&paths.key_file).expect("read key file");
        (ca, key_pem)
    });

    // Every base64 line of the PEM body, plus the body with its line breaks removed.
    let lines: Vec<&str> = key_pem
        .lines()
        .filter(|line| !line.starts_with("-----") && line.len() >= 16)
        .collect();
    assert!(!lines.is_empty(), "key file has no encoded body");
    let joined: String = lines.concat();

    for level in LogLevel::ALL {
        for format in LogFormat::ALL {
            let key = &ca.key;
            let out = capture(format, || {
                log_at!(level, key = ?key, pretty = format_args!("{key:#?}"), "ca loaded");
            });
            assert!(out.contains("ca loaded"), "{out}");
            assert!(out.contains("<redacted>"), "{out}");
            assert!(!out.contains(&joined), "{out}");
            for line in &lines {
                assert!(!out.contains(line), "{out}");
            }
        }
    }
}
