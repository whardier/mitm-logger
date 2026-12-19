//! Property 5: Group and other permission bits on the key are rejected.
//!
//! **Validates: Requirements 3.5**

use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};

use mitm_ca::{CaError, CaPaths, init_ca, load_ca};
use mitm_ports::{FileSystem, WritableFile};
use mitm_testkit::{FakeClock, MemFs};
use proptest::prelude::*;

/// Key and certificate PEM of one valid CA, generated once through `init_ca`.
fn valid_ca_pems() -> &'static (Vec<u8>, Vec<u8>) {
    static PEMS: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    PEMS.get_or_init(|| {
        // A separate thread keeps this runtime out of any runtime the caller
        // is already running in (the `#[tokio::test]` control test).
        std::thread::spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime");
            runtime.block_on(async {
                let fs = MemFs::new();
                let paths = CaPaths::new("/ca");
                let clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(1_700_000_000));
                init_ca(&fs, &clock, &paths).await.expect("init");
                (
                    fs.contents(&paths.key_file).expect("key"),
                    fs.contents(&paths.cert_file).expect("cert"),
                )
            })
        })
        .join()
        .expect("pem generation thread")
    })
}

async fn put(fs: &MemFs, path: &Path, mode: u32, bytes: &[u8]) {
    let mut file = fs.create_new(path, mode).await.expect("create_new");
    file.write_all(bytes).await.expect("write");
    file.sync_all().await.expect("sync");
}

/// Permission modes with at least one bit set in 0o077; setuid, setgid, and sticky bits vary.
fn insecure_mode() -> impl Strategy<Value = u32> {
    (0u32..=0o7777).prop_filter("a group or other bit is set", |mode| mode & 0o077 != 0)
}

proptest! {
    #[test]
    fn group_or_other_bits_are_rejected_without_change(mode in insecure_mode()) {
        let (key_pem, cert_pem) = valid_ca_pems();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let fs = MemFs::new();
            let paths = CaPaths::new("/ca");
            fs.create_dir_all(&paths.dir, 0o700).await.expect("dir");
            put(&fs, &paths.key_file, mode, key_pem).await;
            put(&fs, &paths.cert_file, 0o644, cert_pem).await;
            let clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(1_700_000_100));

            let error = load_ca(&fs, &clock, &paths).await.err();
            match error {
                Some(CaError::InsecureKeyMode { path, mode: reported }) => {
                    prop_assert_eq!(&path, &paths.key_file);
                    prop_assert_eq!(reported & 0o7777, mode);
                    let message = CaError::InsecureKeyMode { path, mode: reported }.to_string();
                    prop_assert!(message.contains("ca-key.pem"));
                    let octal = format!("{mode:04o}");
                    prop_assert!(message.contains(&octal));
                }
                other => prop_assert!(false, "expected InsecureKeyMode, got {:?}", other),
            }

            prop_assert_eq!(fs.contents(&paths.key_file), Some(key_pem.clone()));
            prop_assert_eq!(fs.mode(&paths.key_file), Some(mode));
            prop_assert_eq!(fs.contents(&paths.cert_file), Some(cert_pem.clone()));
            Ok(())
        })?;
    }
}

/// Control: owner-only modes do not trip the check, so the property is not vacuous.
#[tokio::test]
async fn owner_only_mode_loads() {
    let (key_pem, cert_pem) = valid_ca_pems();
    let fs = MemFs::new();
    let paths = CaPaths::new("/ca");
    fs.create_dir_all(&paths.dir, 0o700).await.expect("dir");
    put(&fs, &paths.key_file, 0o600, key_pem).await;
    put(&fs, &paths.cert_file, 0o644, cert_pem).await;
    let clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(1_700_000_100));
    load_ca(&fs, &clock, &paths).await.expect("load");
}
