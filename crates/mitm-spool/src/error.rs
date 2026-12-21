//! error: the failures of the Spool_Writer.
//!
//! `StartupError` is returned by `SpoolWriter::start`, and the binary logs it and exits with
//! status 1 before any listener starts. `BatchFailure` is never returned to a caller: the
//! Batch_Key task logs it through the one failure path ("Failing a Batch" in design.md) and
//! proxying continues. Neither type carries payload bytes or header values.

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::layout::LayoutError;

/// Why the Spool_Writer could not start.
#[derive(Debug)]
pub enum StartupError {
    /// Another process holds the advisory lock of the Spool.
    AlreadyRunning {
        /// The Spool path.
        spool: PathBuf,
    },
    /// The Tmp_Area and the Ready_Area are on different filesystems (Requirement 2
    /// criterion 12).
    CrossDevice {
        /// The Tmp_Area path.
        tmp: PathBuf,
        /// The Ready_Area path.
        ready: PathBuf,
    },
    /// The check file of the Tmp_Area could not be created, written, synced, or removed
    /// (Requirement 2 criterion 13).
    CheckFile {
        /// The check file path.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
    /// The first Journal_File could not be created.
    Journal {
        /// The Journal_File path, or the Journal_Directory when no name was formed.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
    /// Any other startup step failed, such as a missing Spool parent, an entry that is not a
    /// directory, or a failed lock.
    Io {
        /// The path the step worked on.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartupError::AlreadyRunning { spool } => write!(
                f,
                "another MITM_Logger process holds the lock of the spool {}",
                spool.display()
            ),
            StartupError::CrossDevice { tmp, ready } => write!(
                f,
                "{} and {} are on different filesystems; the spool needs one filesystem \
                 for atomic moves",
                tmp.display(),
                ready.display()
            ),
            StartupError::CheckFile { path, source } => {
                write!(f, "spool check file {} failed: {source}", path.display())
            }
            StartupError::Journal { path, source } => {
                write!(f, "cannot create journal file {}: {source}", path.display())
            }
            StartupError::Io { path, source } => {
                write!(f, "spool startup failed at {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for StartupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StartupError::AlreadyRunning { .. } | StartupError::CrossDevice { .. } => None,
            StartupError::CheckFile { source, .. }
            | StartupError::Journal { source, .. }
            | StartupError::Io { source, .. } => Some(source),
        }
    }
}

/// The cause of one failed Batch.
#[derive(Debug)]
pub enum BatchCause {
    /// A Port call, compression step, or `sync_all` failed.
    Io {
        /// The step that failed, such as `"rename_no_replace"`.
        operation: &'static str,
        /// The cause.
        source: io::Error,
    },
    /// A name could not be formed, such as a Host_Directory name over 255 bytes.
    Layout(LayoutError),
    /// The destination name already exists in the Ready_Area.
    DestinationExists {
        /// The destination path relative to the Spool path.
        path: PathBuf,
    },
    /// The rename attempts were used up.
    RenameAttemptsExhausted {
        /// The number of attempts made.
        attempts: u32,
    },
}

impl fmt::Display for BatchCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BatchCause::Io { operation, source } => write!(f, "{operation} failed: {source}"),
            BatchCause::Layout(error) => write!(f, "{error}"),
            BatchCause::DestinationExists { path } => {
                write!(f, "destination {} already exists", path.display())
            }
            BatchCause::RenameAttemptsExhausted { attempts } => {
                write!(f, "rename failed after {attempts} attempts")
            }
        }
    }
}

/// One failed Batch, as logged with the `batch_id`, `elements`, and `cause` fields.
#[derive(Debug)]
pub struct BatchFailure {
    /// The Batch_Identifier.
    pub batch_id: String,
    /// The number of Elements the Batch held.
    pub elements: u64,
    /// Why the Batch failed.
    pub cause: BatchCause,
}

impl fmt::Display for BatchFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "batch {} ({} elements) failed: {}",
            self.batch_id, self.elements, self.cause
        )
    }
}

impl std::error::Error for BatchFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.cause {
            BatchCause::Io { source, .. } => Some(source),
            BatchCause::Layout(error) => Some(error),
            BatchCause::DestinationExists { .. } | BatchCause::RenameAttemptsExhausted { .. } => {
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;

    #[test]
    fn startup_errors_name_their_paths() {
        let error = StartupError::CrossDevice {
            tmp: PathBuf::from("/s/tmp"),
            ready: PathBuf::from("/s/ready"),
        };
        let text = error.to_string();
        assert!(text.contains("/s/tmp") && text.contains("/s/ready"));
        assert!(error.source().is_none());

        let error = StartupError::Journal {
            path: PathBuf::from("/s/journal"),
            source: io::Error::from(io::ErrorKind::PermissionDenied),
        };
        assert!(error.to_string().contains("/s/journal"));
        assert!(error.source().is_some());
    }

    #[test]
    fn batch_failure_names_id_count_and_cause() {
        let failure = BatchFailure {
            batch_id: "b1".to_owned(),
            elements: 3,
            cause: BatchCause::RenameAttemptsExhausted { attempts: 3 },
        };
        assert_eq!(
            failure.to_string(),
            "batch b1 (3 elements) failed: rename failed after 3 attempts"
        );
        let failure = BatchFailure {
            batch_id: "b2".to_owned(),
            elements: 1,
            cause: BatchCause::Layout(LayoutError::HostDirNameTooLong { len: 300 }),
        };
        assert!(failure.to_string().contains("300"));
        assert!(failure.source().is_some());
    }
}
