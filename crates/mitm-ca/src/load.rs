//! `load_ca`: read and verify the persisted root CA. It only reads; it calls no mutating
//! Port method, so the CA files are unmodified on every path.

use std::path::Path;
use std::time::UNIX_EPOCH;

use mitm_ports::{Clock, FileKind, FileMeta, FileSystem};
use rcgen::{KeyPair, PublicKeyData};
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::error::CaError;
use crate::fingerprint::CaFingerprint;
use crate::key::{CaKey, LoadedCa};
use crate::paths::CaPaths;

/// Permission bits that must be clear on the key file: every group and other bit.
const GROUP_OTHER_MODE_BITS: u32 = 0o077;

async fn stat<F: FileSystem>(fs: &F, path: &Path) -> Result<Option<FileMeta>, CaError> {
    fs.metadata(path)
        .await
        .map_err(|source| CaError::Unreadable {
            path: path.to_path_buf(),
            source,
        })
}

async fn read_file<F: FileSystem>(fs: &F, path: &Path) -> Result<Vec<u8>, CaError> {
    fs.read(path).await.map_err(|source| CaError::Unreadable {
        path: path.to_path_buf(),
        source,
    })
}

fn unparsable(path: &Path, reason: impl Into<String>) -> CaError {
    CaError::Unparsable {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// Seconds relative to the Unix epoch, negative before it.
fn unix_seconds(time: std::time::SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_secs()).map_or(i64::MIN, |s| -s),
    }
}

/// Loads the CA at `paths`. Checks run in this order and the first failure is reported:
/// existence, key kind and mode, read and parse, key and certificate match, validity at
/// the clock reading.
pub async fn load_ca<F: FileSystem, C: Clock>(
    fs: &F,
    clock: &C,
    paths: &CaPaths,
) -> Result<LoadedCa, CaError> {
    // 1. Existence.
    let key_meta = stat(fs, &paths.key_file).await?;
    let cert_meta = stat(fs, &paths.cert_file).await?;
    let (key_meta, cert_meta) = match (key_meta, cert_meta) {
        (Some(key_meta), Some(cert_meta)) => (key_meta, cert_meta),
        (None, None) => {
            return Err(CaError::Missing {
                path: paths.dir.clone(),
            });
        }
        (Some(_), None) => {
            return Err(CaError::Incomplete {
                present: paths.key_file.clone(),
                absent: paths.cert_file.clone(),
            });
        }
        (None, Some(_)) => {
            return Err(CaError::Incomplete {
                present: paths.cert_file.clone(),
                absent: paths.key_file.clone(),
            });
        }
    };

    // 2. Key file kind and mode.
    if key_meta.kind != FileKind::File {
        return Err(unparsable(&paths.key_file, "not a regular file"));
    }
    if key_meta.mode & GROUP_OTHER_MODE_BITS != 0 {
        return Err(CaError::InsecureKeyMode {
            path: paths.key_file.clone(),
            mode: key_meta.mode,
        });
    }
    if cert_meta.kind != FileKind::File {
        return Err(unparsable(&paths.cert_file, "not a regular file"));
    }

    // 3. Read and parse both files.
    let key_bytes = read_file(fs, &paths.key_file).await?;
    let cert_bytes = read_file(fs, &paths.cert_file).await?;

    let key_text = std::str::from_utf8(&key_bytes)
        .map_err(|_| unparsable(&paths.key_file, "not valid UTF-8 PEM text"))?;
    let key_pair = KeyPair::from_pem(key_text).map_err(|error| {
        unparsable(
            &paths.key_file,
            format!("not a usable private key: {error}"),
        )
    })?;

    let (_, pem) = x509_parser::pem::parse_x509_pem(&cert_bytes)
        .map_err(|error| unparsable(&paths.cert_file, format!("not valid PEM: {error}")))?;
    if pem.label != "CERTIFICATE" {
        return Err(unparsable(
            &paths.cert_file,
            format!("PEM label is {:?}, expected \"CERTIFICATE\"", pem.label),
        ));
    }
    let cert_der = pem.contents;
    let (rest, cert) = X509Certificate::from_der(&cert_der).map_err(|error| {
        unparsable(
            &paths.cert_file,
            format!("not a valid X.509 certificate: {error}"),
        )
    })?;
    if !rest.is_empty() {
        return Err(unparsable(
            &paths.cert_file,
            "trailing bytes after the certificate",
        ));
    }

    // 4. The key belongs to the certificate.
    if cert.public_key().subject_public_key.data.as_ref() != key_pair.der_bytes() {
        return Err(CaError::KeyMismatch {
            key_file: paths.key_file.clone(),
            cert_file: paths.cert_file.clone(),
        });
    }

    // 5. Validity at the clock reading.
    let validity = cert.validity();
    let now = unix_seconds(clock.now());
    if now < validity.not_before.timestamp() || now > validity.not_after.timestamp() {
        return Err(CaError::NotValidNow {
            cert_file: paths.cert_file.clone(),
            not_before: validity.not_before.to_string(),
            not_after: validity.not_after.to_string(),
        });
    }

    let fingerprint = CaFingerprint::from_der(&cert_der);
    Ok(LoadedCa {
        cert_der,
        key: CaKey::new(key_pair),
        fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::{Duration, SystemTime};

    use mitm_ports::WritableFile;
    use mitm_testkit::{FakeClock, MemFs, Op};

    use super::*;
    use crate::generate::generate_ca;

    const T0: u64 = 1_700_000_000;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn paths() -> CaPaths {
        CaPaths::new("/ca")
    }

    async fn put(fs: &MemFs, path: &Path, mode: u32, bytes: &[u8]) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs.create_dir_all(parent, 0o700).await?;
        }
        let mut file = fs.create_new(path, mode).await?;
        file.write_all(bytes).await?;
        file.sync_all().await
    }

    /// Writes a generated CA directly into `fs`; returns its fingerprint.
    async fn seed(fs: &MemFs, key_mode: u32) -> CaFingerprint {
        let generated = generate_ca(at(T0)).expect("generate");
        let paths = paths();
        fs.create_dir_all(&paths.dir, 0o700).await.expect("dir");
        put(fs, &paths.key_file, key_mode, generated.key_pem.as_bytes())
            .await
            .expect("key");
        put(fs, &paths.cert_file, 0o644, generated.cert_pem.as_bytes())
            .await
            .expect("cert");
        generated.fingerprint
    }

    const MUTATING: [Op; 6] = [
        Op::CreateDirAll,
        Op::CreateNew,
        Op::LinkNoReplace,
        Op::RemoveFile,
        Op::SyncDir,
        Op::Write,
    ];

    fn assert_no_mutation_since(fs: &MemFs, calls_before: usize) {
        for op in fs.ops().into_iter().skip(calls_before) {
            assert!(!MUTATING.contains(&op), "load_ca called {op:?}");
        }
    }

    #[tokio::test]
    async fn loads_a_valid_ca_unchanged() {
        let fs = MemFs::new();
        let expected = seed(&fs, 0o600).await;
        let key_before = fs.contents(&paths().key_file);
        let cert_before = fs.contents(&paths().cert_file);
        let calls = fs.ops().len();
        let clock = FakeClock::new(at(T0 + 3600));

        let loaded = load_ca(&fs, &clock, &paths()).await.expect("load");
        assert_eq!(loaded.fingerprint, expected);
        assert_eq!(CaFingerprint::from_der(&loaded.cert_der), expected);
        assert_eq!(fs.contents(&paths().key_file), key_before);
        assert_eq!(fs.contents(&paths().cert_file), cert_before);
        assert_eq!(fs.mode(&paths().key_file), Some(0o600));
        assert_no_mutation_since(&fs, calls);
    }

    #[tokio::test]
    async fn missing_names_directory_and_init_command() {
        let fs = MemFs::new();
        let clock = FakeClock::new(at(T0));
        let error = load_ca(&fs, &clock, &paths()).await.expect_err("missing");
        assert!(matches!(error, CaError::Missing { .. }));
        let message = error.to_string();
        assert!(message.contains("/ca"));
        assert!(message.contains("mitm-logger ca init"));
        assert!(!fs.exists(Path::new("/ca")));
        assert_no_mutation_since(&fs, 0);
    }

    #[tokio::test]
    async fn one_file_only_is_incomplete() {
        let clock = FakeClock::new(at(T0));

        let fs = MemFs::new();
        put(&fs, &paths().key_file, 0o600, b"x").await.expect("put");
        let error = load_ca(&fs, &clock, &paths())
            .await
            .expect_err("incomplete");
        assert!(
            matches!(&error, CaError::Incomplete { present, .. } if *present == paths().key_file)
        );

        let fs = MemFs::new();
        put(&fs, &paths().cert_file, 0o644, b"x")
            .await
            .expect("put");
        let error = load_ca(&fs, &clock, &paths())
            .await
            .expect_err("incomplete");
        assert!(
            matches!(&error, CaError::Incomplete { present, .. } if *present == paths().cert_file)
        );
    }

    #[tokio::test]
    async fn group_or_other_key_bits_are_rejected_before_reading() {
        for mode in [0o640, 0o604, 0o660, 0o666, 0o700 | 0o010, 0o601] {
            let fs = MemFs::new();
            seed(&fs, mode).await;
            let calls = fs.ops().len();
            let clock = FakeClock::new(at(T0));
            let error = load_ca(&fs, &clock, &paths()).await.expect_err("insecure");
            assert!(
                matches!(&error, CaError::InsecureKeyMode { mode: m, .. } if m & 0o777 == mode),
                "mode {mode:o}: {error}"
            );
            assert_eq!(fs.mode(&paths().key_file), Some(mode));
            assert!(!fs.ops().into_iter().skip(calls).any(|op| op == Op::Read));
        }
    }

    #[tokio::test]
    async fn garbage_files_are_unparsable_and_name_the_file() {
        let clock = FakeClock::new(at(T0));

        let other = generate_ca(at(T0)).expect("generate");
        // Replace the certificate with garbage by seeding a fresh tree.
        let fs_bad_cert = MemFs::new();
        put(
            &fs_bad_cert,
            &paths().key_file,
            0o600,
            other.key_pem.as_bytes(),
        )
        .await
        .expect("key");
        put(&fs_bad_cert, &paths().cert_file, 0o644, b"not pem")
            .await
            .expect("cert");
        let error = load_ca(&fs_bad_cert, &clock, &paths())
            .await
            .expect_err("bad cert");
        assert!(matches!(&error, CaError::Unparsable { path, .. } if *path == paths().cert_file));

        let fs_bad_key = MemFs::new();
        put(&fs_bad_key, &paths().key_file, 0o600, b"not pem")
            .await
            .expect("key");
        put(
            &fs_bad_key,
            &paths().cert_file,
            0o644,
            other.cert_pem.as_bytes(),
        )
        .await
        .expect("cert");
        let error = load_ca(&fs_bad_key, &clock, &paths())
            .await
            .expect_err("bad key");
        assert!(matches!(&error, CaError::Unparsable { path, .. } if *path == paths().key_file));
        assert!(error.to_string().contains("/ca/ca-key.pem"));
    }

    #[tokio::test]
    async fn key_that_does_not_match_certificate_is_rejected() {
        let first = generate_ca(at(T0)).expect("generate");
        let second = generate_ca(at(T0)).expect("generate");
        let fs = MemFs::new();
        put(&fs, &paths().key_file, 0o600, first.key_pem.as_bytes())
            .await
            .expect("key");
        put(&fs, &paths().cert_file, 0o644, second.cert_pem.as_bytes())
            .await
            .expect("cert");
        let calls = fs.ops().len();
        let clock = FakeClock::new(at(T0));
        let error = load_ca(&fs, &clock, &paths()).await.expect_err("mismatch");
        assert!(matches!(error, CaError::KeyMismatch { .. }));
        assert_no_mutation_since(&fs, calls);
    }

    #[tokio::test]
    async fn validity_window_is_inclusive_and_enforced() {
        let fs = MemFs::new();
        seed(&fs, 0o600).await;
        let not_after = T0 + 10 * 365 * 86_400 + 3 * 86_400; // after ten years incl. leap days

        let before = FakeClock::new(at(T0 - 1));
        let error = load_ca(&fs, &before, &paths()).await.expect_err("early");
        assert!(matches!(error, CaError::NotValidNow { .. }));

        let first_second = FakeClock::new(at(T0));
        load_ca(&fs, &first_second, &paths())
            .await
            .expect("valid at not_before");

        let expired = FakeClock::new(at(not_after + 30 * 86_400));
        let error = load_ca(&fs, &expired, &paths()).await.expect_err("expired");
        assert!(
            matches!(&error, CaError::NotValidNow { cert_file, .. } if *cert_file == paths().cert_file)
        );
        assert!(error.to_string().contains("not valid now"));
    }

    #[tokio::test]
    async fn directory_in_place_of_key_is_rejected() {
        let fs = MemFs::new();
        fs.create_dir_all(&paths().key_file, 0o700)
            .await
            .expect("dir");
        put(&fs, &paths().cert_file, 0o644, b"x")
            .await
            .expect("cert");
        let clock = FakeClock::new(at(T0));
        let error = load_ca(&fs, &clock, &paths()).await.expect_err("kind");
        assert!(matches!(&error, CaError::Unparsable { path, .. } if *path == paths().key_file));
    }
}
