use std::fmt;
use std::io;
use std::path::PathBuf;

/// Every failure of the CA_Provider. Each message names the CA path and the cause.
#[derive(Debug)]
pub enum CaError {
    /// Neither file exists. `path` is the CA directory.
    Missing { path: PathBuf },
    /// Exactly one of the two files exists.
    Incomplete { present: PathBuf, absent: PathBuf },
    /// `init` refuses because this file exists.
    AlreadyExists { path: PathBuf },
    /// A file could not be read.
    Unreadable { path: PathBuf, source: io::Error },
    /// A file could not be parsed.
    Unparsable { path: PathBuf, reason: String },
    /// The key does not match the certificate.
    KeyMismatch {
        key_file: PathBuf,
        cert_file: PathBuf,
    },
    /// The certificate is not valid at the clock reading.
    NotValidNow {
        cert_file: PathBuf,
        not_before: String,
        not_after: String,
    },
    /// The key file grants permissions to group or other users.
    InsecureKeyMode { path: PathBuf, mode: u32 },
    /// Key or certificate generation failed. `dir` is the CA directory.
    Generate { dir: PathBuf, reason: String },
    /// Writing the CA files failed. `dir` is the CA directory.
    Persist { dir: PathBuf, source: io::Error },
}

impl fmt::Display for CaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaError::Missing { path } => write!(
                f,
                "no CA found at {}: neither the key file nor the certificate file exists; \
                 run `mitm-logger ca init` to create one",
                path.display()
            ),
            CaError::Incomplete { present, absent } => write!(
                f,
                "incomplete CA: {} exists but {} does not",
                present.display(),
                absent.display()
            ),
            CaError::AlreadyExists { path } => {
                write!(
                    f,
                    "CA file {} already exists; refusing to replace it",
                    path.display()
                )
            }
            CaError::Unreadable { path, source } => {
                write!(f, "cannot read CA file {}: {source}", path.display())
            }
            CaError::Unparsable { path, reason } => {
                write!(f, "cannot parse CA file {}: {reason}", path.display())
            }
            CaError::KeyMismatch {
                key_file,
                cert_file,
            } => write!(
                f,
                "CA key {} does not match certificate {}",
                key_file.display(),
                cert_file.display()
            ),
            CaError::NotValidNow {
                cert_file,
                not_before,
                not_after,
            } => write!(
                f,
                "CA certificate {} is not valid now (valid from {not_before} to {not_after})",
                cert_file.display()
            ),
            CaError::InsecureKeyMode { path, mode } => write!(
                f,
                "CA key file {} has permissions {:04o}; group and other users must have none",
                path.display(),
                mode & 0o7777
            ),
            CaError::Generate { dir, reason } => {
                write!(f, "cannot generate a CA for {}: {reason}", dir.display())
            }
            CaError::Persist { dir, source } => {
                write!(f, "cannot write the CA to {}: {source}", dir.display())
            }
        }
    }
}

impl std::error::Error for CaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CaError::Unreadable { source, .. } | CaError::Persist { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_names_path_and_init_command() {
        let message = CaError::Missing {
            path: PathBuf::from("/ca"),
        }
        .to_string();
        assert!(message.contains("/ca"));
        assert!(message.contains("mitm-logger ca init"));
    }

    #[test]
    fn insecure_mode_names_file_and_octal_permissions() {
        let message = CaError::InsecureKeyMode {
            path: PathBuf::from("/ca/ca-key.pem"),
            mode: 0o100644,
        }
        .to_string();
        assert!(message.contains("/ca/ca-key.pem"));
        assert!(message.contains("0644"));
    }

    #[test]
    fn io_causes_appear_in_message_and_source() {
        let error = CaError::Unreadable {
            path: PathBuf::from("/ca/ca-cert.pem"),
            source: io::Error::new(io::ErrorKind::PermissionDenied, "denied"),
        };
        assert!(error.to_string().contains("/ca/ca-cert.pem"));
        assert!(error.to_string().contains("denied"));
        assert!(std::error::Error::source(&error).is_some());
    }
}
