use std::path::{Path, PathBuf};

/// File name of the CA private key inside the CA directory.
pub const CA_KEY_FILE_NAME: &str = "ca-key.pem";
/// File name of the CA certificate inside the CA directory.
pub const CA_CERT_FILE_NAME: &str = "ca-cert.pem";

/// The configured CA directory and the two files inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaPaths {
    /// The configured CA path.
    pub dir: PathBuf,
    /// `<dir>/ca-key.pem`.
    pub key_file: PathBuf,
    /// `<dir>/ca-cert.pem`.
    pub cert_file: PathBuf,
}

impl CaPaths {
    /// Derives the key and certificate file paths from the CA directory.
    pub fn new(dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref().to_path_buf();
        CaPaths {
            key_file: dir.join(CA_KEY_FILE_NAME),
            cert_file: dir.join(CA_CERT_FILE_NAME),
            dir,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_places_both_files_in_the_directory() {
        let paths = CaPaths::new("/etc/ca");
        assert_eq!(paths.dir, Path::new("/etc/ca"));
        assert_eq!(paths.key_file, Path::new("/etc/ca/ca-key.pem"));
        assert_eq!(paths.cert_file, Path::new("/etc/ca/ca-cert.pem"));
    }
}
