//! Example tests for `init_ca`, `load_ca`, and `export_der` on `MemFs`.
//!
//! Covers Requirements 3.2, 3.7, 3.8, 4.3, and 4.5.

use std::time::{Duration, UNIX_EPOCH};

use mitm_ca::{
    CA_CERT_FILE_NAME, CA_KEY_FILE_NAME, CaError, CaPaths, export_der, init_ca, load_ca,
};
use mitm_ports::{FileSystem, WritableFile};
use mitm_testkit::{FakeClock, MemFs, Op};

const CA_DIR: &str = "/state/ca";

fn clock() -> FakeClock {
    FakeClock::new(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
}

/// Requirement 3.2: modes, and the key is linked before the certificate.
#[tokio::test]
async fn init_ca_uses_expected_modes_and_links_key_before_certificate() {
    let fs = MemFs::new();
    let paths = CaPaths::new(CA_DIR);
    init_ca(&fs, &clock(), &paths).await.expect("init");

    assert_eq!(fs.mode(&paths.dir), Some(0o700));
    assert_eq!(fs.mode(&paths.key_file), Some(0o600));
    assert_eq!(fs.mode(&paths.cert_file), Some(0o644));

    let calls = fs.calls();
    let creates: Vec<_> = calls.iter().filter(|c| c.op == Op::CreateNew).collect();
    assert_eq!(creates.len(), 2, "two temporary files");
    let links: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, c)| c.op == Op::LinkNoReplace)
        .collect();
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].1.to.as_deref(), Some(paths.key_file.as_path()));
    assert_eq!(links[1].1.to.as_deref(), Some(paths.cert_file.as_path()));

    // Every temporary is synced and written before the first link.
    let first_link = links[0].0;
    let last_sync_all = calls
        .iter()
        .rposition(|c| c.op == Op::SyncAll)
        .expect("sync_all called");
    assert!(last_sync_all < first_link, "files flushed before linking");
}

/// Requirement 3.8: refusal when exactly one of the two files exists.
#[tokio::test]
async fn init_ca_refuses_when_one_file_exists_and_changes_nothing() {
    for existing in [CA_KEY_FILE_NAME, CA_CERT_FILE_NAME] {
        let fs = MemFs::new();
        let paths = CaPaths::new(CA_DIR);
        let file = paths.dir.join(existing);
        fs.create_dir_all(&paths.dir, 0o700).await.expect("dir");
        let mut handle = fs.create_new(&file, 0o600).await.expect("create");
        handle.write_all(b"original").await.expect("write");
        let before = fs.calls().len();

        let error = init_ca(&fs, &clock(), &paths).await.expect_err("refuse");
        assert!(matches!(&error, CaError::AlreadyExists { path } if *path == file));
        assert!(error.to_string().contains(existing));
        assert_eq!(fs.contents(&file).as_deref(), Some(&b"original"[..]));
        assert_eq!(fs.mode(&file), Some(0o600));
        let other = if existing == CA_KEY_FILE_NAME {
            &paths.cert_file
        } else {
            &paths.key_file
        };
        assert!(!fs.exists(other), "the other file is not created");
        assert!(fs.calls()[before..].iter().all(|c| c.op == Op::Metadata));
    }
}

/// Requirement 4.3: `export_der` equals the certificate DER in the written file.
#[tokio::test]
async fn export_der_equals_the_persisted_certificate_der() {
    let fs = MemFs::new();
    let paths = CaPaths::new(CA_DIR);
    init_ca(&fs, &clock(), &paths).await.expect("init");
    let loaded = load_ca(&fs, &clock(), &paths).await.expect("load");

    let cert_pem = fs.contents(&paths.cert_file).expect("cert contents");
    let (_, pem) = x509_parser::pem::parse_x509_pem(&cert_pem).expect("pem");
    assert_eq!(export_der(&loaded), pem.contents.as_slice());
}

/// Requirements 3.7 and 4.5: with both files absent, `load_ca` fails with the missing
/// CA error and creates nothing.
#[tokio::test]
async fn load_ca_never_creates_files_when_both_are_absent() {
    let fs = MemFs::new();
    let paths = CaPaths::new(CA_DIR);

    let error = load_ca(&fs, &clock(), &paths).await.expect_err("missing");
    assert!(matches!(&error, CaError::Missing { path } if *path == paths.dir));
    assert!(error.to_string().contains("ca init"));

    assert!(!fs.exists(&paths.dir));
    assert!(!fs.exists(&paths.key_file));
    assert!(!fs.exists(&paths.cert_file));
    assert!(
        fs.calls()
            .iter()
            .all(|c| matches!(c.op, Op::Metadata | Op::Read)),
        "only read-only operations: {:?}",
        fs.ops()
    );
}
