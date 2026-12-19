//! Structured logging to standard error, the `Secret` wrapper, and a capture writer for tests.
//!
//! Entries carry a UTC RFC 3339 timestamp, a level, and named fields (Requirement 5 criterion 5).

use std::fmt;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::Subscriber;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;

use crate::config::{LogFormat, LogLevel};

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "used by header redaction in the http-capture spec"
    )
)]
/// Text shown in place of every secret value.
pub const REDACTED: &str = "[REDACTED]";

impl From<LogLevel> for LevelFilter {
    fn from(level: LogLevel) -> Self {
        match level {
            LogLevel::Error => LevelFilter::ERROR,
            LogLevel::Warn => LevelFilter::WARN,
            LogLevel::Info => LevelFilter::INFO,
            LogLevel::Debug => LevelFilter::DEBUG,
            LogLevel::Trace => LevelFilter::TRACE,
        }
    }
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "used by header redaction in the http-capture spec"
    )
)]
/// A value whose `Debug` and `Display` output never reveals its content.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret<T>(T);

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "used by header redaction in the http-capture spec"
    )
)]
impl<T> Secret<T> {
    pub fn new(value: T) -> Self {
        Secret(value)
    }

    /// Returns the wrapped value. Call sites must not pass it to a log macro.
    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T> fmt::Display for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Writes the current UTC time as RFC 3339 with microseconds, for example
/// `2024-01-15T10:30:00.123456Z`.
#[derive(Debug, Clone, Copy, Default)]
struct UtcRfc3339;

impl FormatTime for UtcRfc3339 {
    fn format_time(&self, w: &mut Writer<'_>) -> fmt::Result {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        w.write_str(&format_rfc3339_utc(
            since_epoch.as_secs(),
            since_epoch.subsec_micros(),
        ))
    }
}

/// Formats seconds since the Unix epoch as RFC 3339 UTC (civil-from-days algorithm).
fn format_rfc3339_utc(secs: u64, micros: u32) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{micros:06}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60,
    )
}

/// Builds a subscriber that writes entries of `format` at or below `level` to `writer`.
pub fn build_subscriber<W>(
    level: LogLevel,
    format: LogFormat,
    writer: W,
) -> Box<dyn Subscriber + Send + Sync>
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    let builder = tracing_subscriber::fmt()
        .with_writer(writer)
        .with_timer(UtcRfc3339)
        .with_ansi(false)
        .with_max_level(LevelFilter::from(level));
    match format {
        LogFormat::Text => Box::new(builder.finish()),
        LogFormat::Json => Box::new(builder.json().finish()),
    }
}

/// Installs the global subscriber, writing to standard error.
pub fn init(
    level: LogLevel,
    format: LogFormat,
) -> Result<(), tracing::subscriber::SetGlobalDefaultError> {
    tracing::subscriber::set_global_default(build_subscriber(level, format, io::stderr))
}

#[cfg(test)]
mod capture_writer {
    use std::io;
    use std::sync::{Arc, Mutex, PoisonError};

    use tracing_subscriber::fmt::MakeWriter;

    /// An in-memory log sink for tests. Clones share one buffer.
    #[derive(Debug, Clone, Default)]
    pub struct CaptureWriter {
        buffer: Arc<Mutex<Vec<u8>>>,
    }

    impl CaptureWriter {
        pub fn new() -> Self {
            Self::default()
        }

        /// Returns everything written so far, lossily decoded as UTF-8.
        pub fn contents(&self) -> String {
            let guard = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
            String::from_utf8_lossy(&guard).into_owned()
        }
    }

    impl io::Write for CaptureWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut guard = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
            guard.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for CaptureWriter {
        type Writer = CaptureWriter;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }
}

#[cfg(test)]
pub use capture_writer::CaptureWriter;

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(level: LogLevel, format: LogFormat, emit: impl FnOnce()) -> String {
        let sink = CaptureWriter::new();
        let subscriber = build_subscriber(level, format, sink.clone());
        tracing::subscriber::with_default(subscriber, emit);
        sink.contents()
    }

    #[test]
    fn secret_debug_and_display_are_redacted() {
        let secret = Secret::new("hunter2".to_string());
        assert_eq!(format!("{secret}"), REDACTED);
        assert_eq!(format!("{secret:?}"), REDACTED);
        assert_eq!(secret.expose(), "hunter2");
    }

    #[test]
    fn text_entry_has_timestamp_level_and_fields() {
        let out = capture(LogLevel::Info, LogFormat::Text, || {
            tracing::info!(ca_path = "/x", "ca loaded");
        });
        assert!(out.contains("INFO"), "{out}");
        assert!(out.contains("ca_path=\"/x\""), "{out}");
        assert!(out.contains("ca loaded"), "{out}");
        let stamp = out.split_whitespace().next().unwrap_or_default();
        assert_eq!(stamp.len(), 27, "{stamp}");
        assert!(stamp.ends_with('Z'), "{stamp}");
    }

    #[test]
    fn json_entry_has_named_fields_and_secret_is_redacted() {
        let secret = Secret::new("hunter2");
        let out = capture(LogLevel::Info, LogFormat::Json, || {
            tracing::info!(token = ?secret, "login");
        });
        assert!(out.contains("\"level\":\"INFO\""), "{out}");
        assert!(out.contains("\"timestamp\":\""), "{out}");
        assert!(out.contains(REDACTED), "{out}");
        assert!(!out.contains("hunter2"), "{out}");
    }

    #[test]
    fn level_filter_suppresses_lower_levels() {
        let out = capture(LogLevel::Warn, LogFormat::Text, || {
            tracing::info!("quiet");
            tracing::warn!("loud");
        });
        assert!(!out.contains("quiet"), "{out}");
        assert!(out.contains("loud"), "{out}");
    }

    #[test]
    fn rfc3339_known_instants() {
        assert_eq!(format_rfc3339_utc(0, 0), "1970-01-01T00:00:00.000000Z");
        assert_eq!(
            format_rfc3339_utc(1_709_210_096, 5),
            "2024-02-29T12:34:56.000005Z"
        );
    }
}
