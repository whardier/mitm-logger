//! `init_ca`: creates the root CA files through the filesystem and clock Ports.

use std::io;
use std::path::{Path, PathBuf};

use mitm_ports::{Clock, FileSystem, WritableFile};

use crate::error::CaError;
use crate::fingerprint::CaFingerprint;
use crate::generate::{GeneratedCa, generate_ca};
use crate::paths::{CA_CERT_FILE_NAME, CA_KEY_FILE_NAME, CaPaths};

/// Mode of the CA directory.
const CA_DIR_MODE: u32 = 0o700;
/// Mode of the CA key file.
const CA_KEY_MODE: u32 = 0o600;
/// Mode of the CA certificate file.
const CA_CERT_MODE: u32 = 0o644;

/// Files this call created, so that a failure removes exactly those and no others.
#[derive(Debug, Default)]
struct Created {
    temporaries: Vec<PathBuf>,
    finals: Vec<PathBuf>,
}

/// Creates a new root CA in `paths.dir` and returns its fingerprint.
///
/// Refuses, touching nothing, when either final file exists. On any later failure it
/// removes the temporary files and the final files that this call created.
pub async fn init_ca<F: FileSystem, C: Clock>(
    fs: &F,
    clock: &C,
    paths: &CaPaths,
) -> Result<CaFingerprint, CaError> {
    for file in [&paths.key_file, &paths.cert_file] {
        match fs.metadata(file).await {
            Ok(None) => {}
            Ok(Some(_)) => return Err(CaError::AlreadyExists { path: file.clone() }),
            Err(source) => {
                return Err(CaError::Persist {
                    dir: paths.dir.clone(),
                    source,
                });
            }
        }
    }

    let generated = generate_ca(clock.now()).map_err(|reason| CaError::Generate {
        dir: paths.dir.clone(),
        reason,
    })?;

    let mut created = Created::default();
    match persist(fs, paths, &generated, &mut created).await {
        Ok(()) => Ok(generated.fingerprint),
        Err(source) => {
            rollback(fs, &created).await;
            Err(CaError::Persist {
                dir: paths.dir.clone(),
                source,
            })
        }
    }
}

/// Steps 3 to 6 of the `init_ca` sequence. Records every file it creates in `created`.
async fn persist<F: FileSystem>(
    fs: &F,
    paths: &CaPaths,
    generated: &GeneratedCa,
    created: &mut Created,
) -> io::Result<()> {
    fs.create_dir_all(&paths.dir, CA_DIR_MODE).await?;

    let pid = std::process::id();
    let tmp_key = paths.dir.join(format!(".{CA_KEY_FILE_NAME}.tmp.{pid}"));
    let tmp_cert = paths.dir.join(format!(".{CA_CERT_FILE_NAME}.tmp.{pid}"));

    write_temporary(
        fs,
        &tmp_key,
        CA_KEY_MODE,
        generated.key_pem.as_bytes(),
        created,
    )
    .await?;
    write_temporary(
        fs,
        &tmp_cert,
        CA_CERT_MODE,
        generated.cert_pem.as_bytes(),
        created,
    )
    .await?;

    // Key first: a certificate without its key is never visible.
    fs.link_no_replace(&tmp_key, &paths.key_file).await?;
    created.finals.push(paths.key_file.clone());
    fs.link_no_replace(&tmp_cert, &paths.cert_file).await?;
    created.finals.push(paths.cert_file.clone());

    fs.sync_dir(&paths.dir).await?;
    fs.remove_file(&tmp_key).await?;
    fs.remove_file(&tmp_cert).await?;
    created.temporaries.clear();
    Ok(())
}

/// Creates `path` exclusively, writes `bytes`, and syncs. The path joins
/// `created.temporaries` only once `create_new` has succeeded, so a file that this call
/// did not create is never removed.
async fn write_temporary<F: FileSystem>(
    fs: &F,
    path: &Path,
    mode: u32,
    bytes: &[u8],
    created: &mut Created,
) -> io::Result<()> {
    let mut file = fs.create_new(path, mode).await?;
    created.temporaries.push(path.to_path_buf());
    file.write_all(bytes).await?;
    file.sync_all().await
}

/// Best-effort removal of everything this call created. Errors are ignored because the
/// original failure is the one to report.
async fn rollback<F: FileSystem>(fs: &F, created: &Created) {
    for path in created.finals.iter().chain(created.temporaries.iter()) {
        let _ = fs.remove_file(path).await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use mitm_testkit::{FakeClock, MemFs, Op};
    use x509_parser::prelude::{FromDer, X509Certificate};

    use super::*;

    const CA_DIR: &str = "/state/ca";

    fn clock() -> FakeClock {
        FakeClock::new(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    }

    fn assert_no_ca_files(fs: &MemFs, paths: &CaPaths) {
        assert!(!fs.exists(&paths.key_file), "key file left behind");
        assert!(!fs.exists(&paths.cert_file), "certificate file left behind");
        let pid = std::process::id();
        for name in [CA_KEY_FILE_NAME, CA_CERT_FILE_NAME] {
            let tmp = paths.dir.join(format!(".{name}.tmp.{pid}"));
            assert!(!fs.exists(&tmp), "temporary file left behind: {tmp:?}");
        }
    }

    #[tokio::test]
    async fn creates_key_and_certificate_with_expected_modes() {
        let fs = MemFs::new();
        let paths = CaPaths::new(CA_DIR);
        let fingerprint = init_ca(&fs, &clock(), &paths).await.expect("init");

        assert_eq!(fs.mode(&paths.key_file), Some(0o600));
        assert_eq!(fs.mode(&paths.cert_file), Some(0o644));
        assert_eq!(fs.mode(&paths.dir), Some(0o700));
        let pid = std::process::id();
        assert!(
            !fs.exists(&paths.dir.join(format!(".{CA_KEY_FILE_NAME}.tmp.{pid}")))
                && !fs.exists(&paths.dir.join(format!(".{CA_CERT_FILE_NAME}.tmp.{pid}")))
        );

        let key_pem = fs.contents(&paths.key_file).expect("key contents");
        assert!(key_pem.starts_with(b"-----BEGIN PRIVATE KEY-----"));
        let cert_pem = fs.contents(&paths.cert_file).expect("cert contents");
        let (_, pem) = x509_parser::pem::parse_x509_pem(&cert_pem).expect("pem");
        assert_eq!(CaFingerprint::from_der(&pem.contents), fingerprint);
        let (_, cert) = X509Certificate::from_der(&pem.contents).expect("parse");
        assert_eq!(cert.validity().not_before.timestamp(), 1_700_000_000);
    }

    #[tokio::test]
    async fn links_key_before_certificate_and_syncs_before_cleanup() {
        let fs = MemFs::new();
        let paths = CaPaths::new(CA_DIR);
        init_ca(&fs, &clock(), &paths).await.expect("init");

        let ops = fs.ops();
        let position = |op: Op, nth: usize| {
            ops.iter()
                .enumerate()
                .filter(|(_, candidate)| **candidate == op)
                .nth(nth)
                .map(|(index, _)| index)
                .expect("operation present")
        };
        let links: Vec<_> = fs
            .calls()
            .into_iter()
            .filter(|call| call.op == Op::LinkNoReplace)
            .collect();
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].to.as_deref(), Some(paths.key_file.as_path()));
        assert_eq!(links[1].to.as_deref(), Some(paths.cert_file.as_path()));
        assert!(position(Op::LinkNoReplace, 1) < position(Op::SyncDir, 0));
        assert!(position(Op::SyncDir, 0) < position(Op::RemoveFile, 0));
    }

    #[tokio::test]
    async fn refuses_when_either_final_file_exists_without_touching_anything() {
        for existing in [CA_KEY_FILE_NAME, CA_CERT_FILE_NAME] {
            let fs = MemFs::new();
            let paths = CaPaths::new(CA_DIR);
            let file = paths.dir.join(existing);
            fs.create_dir_all(&paths.dir, 0o700).await.expect("dir");
            let mut handle = fs.create_new(&file, 0o600).await.expect("create");
            handle.write_all(b"original").await.expect("write");
            let before = fs.calls().len();

            let error = init_ca(&fs, &clock(), &paths).await.expect_err("refuse");
            assert!(matches!(error, CaError::AlreadyExists { path } if path == file));
            assert_eq!(fs.contents(&file).as_deref(), Some(&b"original"[..]));
            assert!(
                fs.calls()[before..]
                    .iter()
                    .all(|call| call.op == Op::Metadata)
            );
        }
    }

    #[tokio::test]
    async fn any_single_failure_leaves_nothing_and_names_the_ca_path() {
        let operations = [
            Op::CreateDirAll,
            Op::CreateNew,
            Op::LinkNoReplace,
            Op::RemoveFile,
            Op::SyncDir,
            Op::Write,
            Op::SyncAll,
        ];
        for op in operations {
            for nth in 1..=2 {
                let fs = MemFs::new();
                let paths = CaPaths::new(CA_DIR);
                fs.fail_on(op, nth);
                let result = init_ca(&fs, &clock(), &paths).await;
                if fs.calls().iter().filter(|call| call.op == op).count() < nth {
                    // The failure did not fire (for example no second SyncDir call).
                    assert!(result.is_ok(), "{op:?} #{nth}");
                    continue;
                }
                let error = result.expect_err("injected failure must surface");
                assert!(
                    matches!(&error, CaError::Persist { dir, .. } if *dir == paths.dir),
                    "{op:?} #{nth}: {error}"
                );
                assert!(error.to_string().contains(CA_DIR));
                assert_no_ca_files(&fs, &paths);
            }
        }
    }

    #[tokio::test]
    async fn failure_never_removes_a_stale_temporary_it_did_not_create() {
        let fs = MemFs::new();
        let paths = CaPaths::new(CA_DIR);
        let stale = paths
            .dir
            .join(format!(".{CA_KEY_FILE_NAME}.tmp.{}", std::process::id()));
        fs.create_dir_all(&paths.dir, 0o700).await.expect("dir");
        let mut handle = fs.create_new(&stale, 0o600).await.expect("create");
        handle.write_all(b"stale").await.expect("write");

        let error = init_ca(&fs, &clock(), &paths).await.expect_err("collision");
        assert!(matches!(error, CaError::Persist { .. }));
        assert_eq!(fs.contents(&stale).as_deref(), Some(&b"stale"[..]));
        assert!(!fs.exists(&paths.key_file) && !fs.exists(&paths.cert_file));
    }
}
