//! mitm-ca: the CA_Provider. It owns the root CA key and certificate files.
//!
//! This module set defines the types and errors. Generation, `init_ca`, `load_ca`, and
//! the exports arrive in later tasks of the foundation spec.

#![forbid(unsafe_code)]

mod error;
mod export;
mod fingerprint;
mod generate;
mod init;
mod key;
mod load;
mod paths;

pub use error::CaError;
pub use export::{export_der, export_pem};
pub use fingerprint::{CaFingerprint, ParseFingerprintError};
pub use init::init_ca;
pub use key::{CaKey, LoadedCa};
pub use load::load_ca;
pub use paths::{CA_CERT_FILE_NAME, CA_KEY_FILE_NAME, CaPaths};
