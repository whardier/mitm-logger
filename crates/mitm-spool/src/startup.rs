//! startup: the Spool bootstrap that runs before any connection is accepted.
//!
//! The steps are those of "Startup sequence" in design.md, up to and including the first
//! Journal_File: the Spool directory, the advisory lock, the `tmp`, `ready`, and `journal`
//! directories, the same-filesystem check, the check file, the flush of the Spool directory
//! (and of its parent when startup created the Spool), the Landing_Manifest collection
//! (Requirement 9 criterion 13), the Staging_File sweep (Requirement 2 criterion 14), and the
//! journal task with its first file. Nothing here lists a Ready_Area directory or reads a
//! Journal_File (Requirement 10 criterion 9).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mitm_ports::{Clock, FileKind, FileSystem, WritableFile};
use mitm_record::ids::IdGenerator;
use tokio::task::JoinHandle;

use crate::config::SpoolConfig;
use crate::error::StartupError;
use crate::journal::{self, JournalConfig, JournalHandle, JournalParams};
use crate::layout::{
    JOURNAL_DIR, LOCK_FILE, READY_DIR, TMP_DIR, check_name, is_staging_name, parse_ready_path,
};

/// The mode of every directory the Spool_Writer creates: owner read, write, and execute.
const DIR_MODE: u32 = 0o700;

/// The mode of the lock file and of the check file: owner read and write only.
const FILE_MODE: u32 = 0o600;

/// The bytes of the check file; their content has no meaning.
const CHECK_BYTES: &[u8] = b"mitm-logger spool check\n";

/// The name prefix of a Landing_Manifest in the Tmp_Area.
const MANIFEST_PREFIX: &str = "manifest_";

/// What a successful startup leaves running.
pub struct Started<F: FileSystem> {
    /// The advisory lock of the Spool. Dropping it releases the lock, so the owner keeps it
    /// until the process exits.
    pub lock: F::Lock,
    /// The handle of the journal task, which holds the first Journal_File.
    pub journal: JournalHandle,
    /// The journal task itself.
    pub journal_task: JoinHandle<()>,
}

/// Runs the startup steps for `config`.
///
/// Returns `Ok(None)` without any Port call when `config` is `None` (Requirement 2
/// criterion 17).
///
/// # Errors
///
/// Returns the `StartupError` of the first step that fails. The caller logs it and exits
/// with a non-zero status before accepting a connection.
pub async fn start<F, C>(
    fs: Arc<F>,
    clock: Arc<C>,
    ids: Arc<IdGenerator>,
    config: Option<&SpoolConfig>,
    pid: u32,
) -> Result<Option<Started<F>>, StartupError>
where
    F: FileSystem + 'static,
    C: Clock + 'static,
{
    let Some(config) = config else {
        return Ok(None);
    };
    let spool = config.path.as_path();
    let tmp = spool.join(TMP_DIR);
    let ready = spool.join(READY_DIR);
    let journal_dir = spool.join(JOURNAL_DIR);

    // Step 1: the Spool itself. Only this last component is created, never a parent.
    let spool_created = ensure_dir(fs.as_ref(), spool).await?;

    // Step 2: the lock, before anything else is created or changed in the Spool.
    let lock_path = spool.join(LOCK_FILE);
    let lock = match fs.try_lock_exclusive(&lock_path, FILE_MODE).await {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            return Err(StartupError::AlreadyRunning {
                spool: spool.to_path_buf(),
            });
        }
        Err(source) => {
            return Err(StartupError::Io {
                path: lock_path,
                source,
            });
        }
    };

    // Step 3: the three working directories.
    ensure_dir(fs.as_ref(), &tmp).await?;
    ensure_dir(fs.as_ref(), &ready).await?;
    ensure_dir(fs.as_ref(), &journal_dir).await?;

    // Step 4: one filesystem for the atomic moves.
    check_same_device(fs.as_ref(), &tmp, &ready).await?;

    // Step 5: the check file.
    check_file(fs.as_ref(), &tmp.join(check_name(ids.run()))).await?;

    // Step 5b: make the entries startup created durable. A Time_Bucket flush chain stops at
    // the highest directory its Batch created (Requirement 10 criterion 6), so without this a
    // power loss could revert `ready` itself, and every file landed beneath it.
    sync_startup_entries(fs.as_ref(), spool, spool_created).await?;

    // Step 6: delete what the Landing_Manifests of earlier runs name.
    collect_manifests(fs.as_ref(), spool, &tmp).await;

    // Step 7: delete every Staging_File of an earlier run, a Landing_Manifest whose
    // collection failed included. The writer never retries, and a Batch that is lost this
    // way is a gap that the Consumer detects.
    sweep_tmp(fs.as_ref(), &tmp).await;

    // Steps 8 and 9 (journal part): the first Journal_File and the journal task.
    let params = JournalParams {
        spool: spool.to_path_buf(),
        pid,
        config: JournalConfig::new(config.journal_rotation),
    };
    let (journal, journal_task) = journal::start(fs, clock, ids, params).await?;
    Ok(Some(Started {
        lock,
        journal,
        journal_task,
    }))
}

fn io_error(path: &Path, source: io::Error) -> StartupError {
    StartupError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Flushes the Spool directory, which holds the entries `tmp`, `ready`, `journal`, and `lock`,
/// and, when startup created the Spool directory itself, its parent, which holds the Spool's
/// entry. A failure names the directory that could not be flushed.
async fn sync_startup_entries<F: FileSystem>(
    fs: &F,
    spool: &Path,
    spool_created: bool,
) -> Result<(), StartupError> {
    fs.sync_dir(spool)
        .await
        .map_err(|error| io_error(spool, error))?;
    if spool_created {
        // A relative Spool path has an empty parent, which is the current directory.
        let parent = match spool.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            Some(_) => Path::new("."),
            None => spool,
        };
        fs.sync_dir(parent)
            .await
            .map_err(|error| io_error(parent, error))?;
    }
    Ok(())
}

/// Creates `path` with mode 0700 when it is missing, and confirms that it is a directory.
/// Returns whether this call created it. A missing parent is reported by name and is never
/// created.
async fn ensure_dir<F: FileSystem>(fs: &F, path: &Path) -> Result<bool, StartupError> {
    let created = match fs.create_dir(path, DIR_MODE).await {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().unwrap_or(path);
            return Err(io_error(parent, error));
        }
        Err(error) => return Err(io_error(path, error)),
    };
    match fs.metadata(path).await {
        Ok(Some(meta)) if meta.kind == FileKind::Directory => Ok(created),
        Ok(Some(_)) => Err(io_error(
            path,
            io::Error::new(io::ErrorKind::NotADirectory, "not a directory"),
        )),
        Ok(None) => Err(io_error(
            path,
            io::Error::new(io::ErrorKind::NotFound, "missing after creation"),
        )),
        Err(error) => Err(io_error(path, error)),
    }
}

async fn device_of<F: FileSystem>(fs: &F, path: &Path) -> Result<u64, StartupError> {
    match fs.metadata(path).await {
        Ok(Some(meta)) => Ok(meta.dev),
        Ok(None) => Err(io_error(
            path,
            io::Error::new(io::ErrorKind::NotFound, "missing"),
        )),
        Err(error) => Err(io_error(path, error)),
    }
}

/// Requirement 2 criterion 12.
async fn check_same_device<F: FileSystem>(
    fs: &F,
    tmp: &Path,
    ready: &Path,
) -> Result<(), StartupError> {
    if device_of(fs, tmp).await? == device_of(fs, ready).await? {
        Ok(())
    } else {
        Err(StartupError::CrossDevice {
            tmp: tmp.to_path_buf(),
            ready: ready.to_path_buf(),
        })
    }
}

/// Requirement 2 criterion 13: create, write, sync, and delete the check file.
async fn check_file<F: FileSystem>(fs: &F, path: &Path) -> Result<(), StartupError> {
    let fail = |source| StartupError::CheckFile {
        path: path.to_path_buf(),
        source,
    };
    let mut file = fs.create_new(path, FILE_MODE).await.map_err(fail)?;
    file.write_all(CHECK_BYTES).await.map_err(fail)?;
    file.sync_all().await.map_err(fail)?;
    drop(file);
    fs.remove_file(path).await.map_err(fail)
}

/// The names of the regular files in `dir` that satisfy `wanted`. A listing that fails or a
/// missing directory yields no names, and a failure is logged.
async fn list_names<F: FileSystem>(
    fs: &F,
    dir: &Path,
    wanted: impl Fn(&str) -> bool,
) -> Vec<String> {
    match fs.read_dir(dir).await {
        Ok(Some(entries)) => entries
            .into_iter()
            .filter(|entry| entry.kind == FileKind::File)
            .filter_map(|entry| entry.name.into_string().ok())
            .filter(|name| wanted(name))
            .collect(),
        Ok(None) => Vec::new(),
        Err(error) => {
            tracing::warn!(
                path = %dir.display(),
                cause = %error,
                "cannot list the Tmp_Area during startup"
            );
            Vec::new()
        }
    }
}

/// The complete, LF-terminated lines of a Landing_Manifest. Bytes after the last LF are not a
/// line, and a line that is not UTF-8 is skipped.
fn complete_lines(bytes: &[u8]) -> impl Iterator<Item = &str> {
    let end = bytes.iter().rposition(|byte| *byte == b'\n');
    let complete = end.and_then(|end| bytes.get(..end)).unwrap_or(&[]);
    let lines = if end.is_some() {
        Some(complete.split(|byte| *byte == b'\n'))
    } else {
        None
    };
    lines
        .into_iter()
        .flatten()
        .filter_map(|line| std::str::from_utf8(line).ok())
}

/// Requirement 9 criterion 13. Deletes each Ready_Area file that a complete, well-formed
/// manifest line names, ignoring a file that is absent. Lists no Ready_Area directory and
/// reads no Journal_File.
///
/// A read error or a delete error is logged and skipped. The sweep deletes the manifest all
/// the same, so a file that could not be deleted stays in the Ready_Area and is never retried.
async fn collect_manifests<F: FileSystem>(fs: &F, spool: &Path, tmp: &Path) {
    let names = list_names(fs, tmp, |name| {
        name.starts_with(MANIFEST_PREFIX) && is_staging_name(name)
    })
    .await;
    for name in names {
        let manifest = tmp.join(&name);
        let bytes = match fs.read(&manifest).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                tracing::warn!(
                    path = %manifest.display(),
                    cause = %error,
                    "cannot read a Landing_Manifest during startup"
                );
                continue;
            }
        };
        for line in complete_lines(&bytes) {
            if parse_ready_path(line).is_none() {
                continue;
            }
            let target: PathBuf = spool.join(line);
            match fs.remove_file(&target).await {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(
                        path = %target.display(),
                        cause = %error,
                        "cannot delete a file named by a Landing_Manifest during startup"
                    );
                }
            }
        }
    }
}

/// Requirement 2 criterion 14. Deletes every Staging_File in the Tmp_Area, and leaves every
/// other name alone. A failed delete is logged and skipped (Requirement 7 criterion 5).
async fn sweep_tmp<F: FileSystem>(fs: &F, tmp: &Path) {
    let names = list_names(fs, tmp, is_staging_name).await;
    for name in names {
        let path = tmp.join(&name);
        match fs.remove_file(&path).await {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                path = %path.display(),
                cause = %error,
                "cannot delete a Staging_File of an earlier run"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic)]

    use std::time::{Duration, UNIX_EPOCH};

    use mitm_record::ids::RunId;
    use mitm_testkit::{FakeClock, MemFs, Op};

    use crate::config::{RawSpoolSettings, SpoolConfig};
    use crate::layout::{StagingKind, staging_name};

    use super::*;

    const SPOOL: &str = "/spool";
    const PID: u32 = 4242;
    const BATCH: &str = "ready/example.com/http/20240102/03/04/b1.yaml";
    const PAYLOAD: &str = "ready/example.com/payload/r1_body.bin";

    fn failure(result: Result<Option<Started<MemFs>>, StartupError>) -> StartupError {
        result.err().expect("startup should fail")
    }

    fn spool() -> PathBuf {
        PathBuf::from(SPOOL)
    }

    fn config() -> SpoolConfig {
        SpoolConfig::validate(&RawSpoolSettings::with_defaults(spool())).unwrap()
    }

    fn ids() -> Arc<IdGenerator> {
        Arc::new(IdGenerator::new(RunId::from_u128(9)))
    }

    fn clock() -> Arc<FakeClock> {
        Arc::new(FakeClock::new(
            UNIX_EPOCH + Duration::from_secs(1_000_000_000),
        ))
    }

    async fn run(fs: &MemFs) -> Result<Option<Started<MemFs>>, StartupError> {
        start(Arc::new(fs.clone()), clock(), ids(), Some(&config()), PID).await
    }

    async fn put(fs: &MemFs, path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs.create_dir_all(parent, 0o700).await.unwrap();
        }
        let mut file = fs.create_new(path, 0o600).await.unwrap();
        file.write_all(bytes).await.unwrap();
    }

    fn old_staging(kind: StagingKind) -> String {
        staging_name(kind, IdGenerator::new(RunId::from_u128(1)).next())
    }

    fn names(fs: &MemFs, dir: &str) -> Vec<String> {
        let mut found: Vec<String> = fs
            .entries(Path::new(dir))
            .iter()
            .filter(|path| path.parent() == Some(Path::new(dir)))
            .filter_map(|path| Some(path.file_name()?.to_str()?.to_owned()))
            .collect();
        found.sort();
        found
    }

    #[tokio::test]
    async fn no_config_makes_no_port_call() {
        let fs = MemFs::new();
        let started = start(Arc::new(fs.clone()), clock(), ids(), None, PID)
            .await
            .unwrap();
        assert!(started.is_none());
        assert!(fs.calls().is_empty());
    }

    #[tokio::test]
    async fn fresh_start_creates_only_the_allowed_entries_with_mode_0700() {
        let fs = MemFs::new();
        let started = run(&fs).await.unwrap().unwrap();
        assert_eq!(names(&fs, SPOOL), ["journal", "lock", "ready", "tmp"]);
        for dir in ["/spool", "/spool/tmp", "/spool/ready", "/spool/journal"] {
            assert_eq!(fs.mode(Path::new(dir)), Some(0o700), "{dir}");
        }
        assert!(names(&fs, "/spool/tmp").is_empty());
        let journal = names(&fs, "/spool/journal");
        assert_eq!(journal.len(), 1);
        assert!(journal[0].ends_with("_4242.log"));
        assert_eq!(
            fs.mode(&spool().join("journal").join(&journal[0])),
            Some(0o600)
        );
        started.journal.shutdown().await;
    }

    #[tokio::test]
    async fn the_lock_is_taken_before_any_file_is_created() {
        let fs = MemFs::new();
        let started = run(&fs).await.unwrap().unwrap();
        let ops = fs.ops();
        let lock_at = ops
            .iter()
            .position(|op| *op == Op::TryLockExclusive)
            .unwrap();
        let first_file = ops.iter().position(|op| *op == Op::CreateNew).unwrap();
        assert!(lock_at < first_file);
        // Only the Spool directory itself may precede the lock.
        assert_eq!(&ops[..lock_at], [Op::CreateDir, Op::Metadata]);
        started.journal.shutdown().await;
    }

    fn sync_dir_paths(fs: &MemFs) -> Vec<PathBuf> {
        fs.calls()
            .into_iter()
            .filter(|call| call.op == Op::SyncDir)
            .map(|call| call.path)
            .collect()
    }

    #[tokio::test]
    async fn startup_flushes_the_spool_and_its_parent_after_creating_everything() {
        let fs = MemFs::new();
        let started = run(&fs).await.unwrap().unwrap();
        let ops = fs.ops();
        let lock_at = ops
            .iter()
            .position(|op| *op == Op::TryLockExclusive)
            .unwrap();
        let first_sync = ops.iter().position(|op| *op == Op::SyncDir).unwrap();
        let last_create_dir = ops.iter().rposition(|op| *op == Op::CreateDir).unwrap();
        let check_removed = ops.iter().position(|op| *op == Op::RemoveFile).unwrap();
        assert!(lock_at < last_create_dir);
        assert!(last_create_dir < first_sync);
        assert!(check_removed < first_sync);
        // The Spool directory first, then its parent, because startup created the Spool.
        assert_eq!(sync_dir_paths(&fs), [spool(), PathBuf::from("/")]);
        started.journal.shutdown().await;
    }

    #[tokio::test]
    async fn an_existing_spool_directory_is_flushed_without_its_parent() {
        let fs = MemFs::new();
        fs.create_dir_all(Path::new("/spool"), 0o700).await.unwrap();
        let started = run(&fs).await.unwrap().unwrap();
        assert_eq!(sync_dir_paths(&fs), [spool()]);
        started.journal.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_flush_is_a_startup_error_naming_the_directory() {
        for (nth, expected) in [(1, "/spool"), (2, "/")] {
            let fs = MemFs::new();
            fs.fail_on(Op::SyncDir, nth);
            let StartupError::Io { path, .. } = failure(run(&fs).await) else {
                panic!("{nth}: expected Io");
            };
            assert_eq!(path, PathBuf::from(expected), "{nth}");
        }
    }

    #[tokio::test]
    async fn a_missing_parent_is_named_and_not_created() {
        let fs = MemFs::new();
        let mut raw = RawSpoolSettings::with_defaults(PathBuf::from("/missing/spool"));
        raw.batching = true;
        let config = SpoolConfig::validate(&raw).unwrap();
        let result = start(Arc::new(fs.clone()), clock(), ids(), Some(&config), PID).await;
        let StartupError::Io { path, .. } = failure(result) else {
            panic!("expected Io");
        };
        assert_eq!(path, PathBuf::from("/missing"));
        assert!(!fs.exists(Path::new("/missing")));
    }

    #[tokio::test]
    async fn an_entry_that_is_not_a_directory_fails() {
        let fs = MemFs::new();
        put(&fs, Path::new("/spool/tmp"), b"x").await;
        let StartupError::Io { path, source } = failure(run(&fs).await) else {
            panic!("expected Io");
        };
        assert_eq!(path, PathBuf::from("/spool/tmp"));
        assert_eq!(source.kind(), io::ErrorKind::NotADirectory);
    }

    #[tokio::test]
    async fn a_second_process_touches_nothing_after_the_lock_attempt() {
        let fs = MemFs::new();
        fs.create_dir_all(Path::new("/spool"), 0o700).await.unwrap();
        fs.lock_held_elsewhere(&spool().join("lock"));
        let before = fs.calls().len();
        let StartupError::AlreadyRunning { spool } = failure(run(&fs).await) else {
            panic!("expected AlreadyRunning");
        };
        assert_eq!(spool, PathBuf::from(SPOOL));
        let after: Vec<Op> = fs.ops().into_iter().skip(before).collect();
        assert_eq!(after.last(), Some(&Op::TryLockExclusive));
        assert!(!fs.exists(Path::new("/spool/tmp")));
    }

    #[tokio::test]
    async fn different_devices_fail_before_the_check_file() {
        let fs = MemFs::new();
        fs.set_device(Path::new("/spool/ready"), 2);
        let StartupError::CrossDevice { tmp, ready } = failure(run(&fs).await) else {
            panic!("expected CrossDevice");
        };
        assert_eq!(tmp, PathBuf::from("/spool/tmp"));
        assert_eq!(ready, PathBuf::from("/spool/ready"));
        assert!(!fs.ops().contains(&Op::CreateNew));
    }

    #[tokio::test]
    async fn check_file_failures_are_startup_errors() {
        for failing in [Op::CreateNew, Op::Write, Op::SyncAll, Op::RemoveFile] {
            let fs = MemFs::new();
            fs.fail_on(failing, 1);
            let StartupError::CheckFile { path, .. } = failure(run(&fs).await) else {
                panic!("{failing:?}: expected CheckFile");
            };
            assert!(path.starts_with("/spool/tmp"), "{failing:?}");
        }
    }

    #[tokio::test]
    async fn existing_directories_are_left_unmodified() {
        let fs = MemFs::new();
        for dir in ["/spool", "/spool/tmp", "/spool/ready", "/spool/journal"] {
            fs.create_dir_all(Path::new(dir), 0o755).await.unwrap();
        }
        let started = run(&fs).await.unwrap().unwrap();
        for dir in ["/spool", "/spool/tmp", "/spool/ready", "/spool/journal"] {
            assert_eq!(fs.mode(Path::new(dir)), Some(0o755), "{dir}");
        }
        started.journal.shutdown().await;
    }

    #[tokio::test]
    async fn collection_deletes_only_what_complete_well_formed_lines_name() {
        let fs = MemFs::new();
        let other = "ready/example.com/http/20240102/03/05/other.yaml";
        let unterminated = "ready/example.com/http/20240102/03/06/tail.yaml";
        let kept_escape = "ready/example.com/../escape.yaml";
        for path in [BATCH, PAYLOAD, other, unterminated] {
            put(&fs, &spool().join(path), b"data").await;
        }
        put(&fs, &spool().join("tmp/keep.txt"), b"k").await;
        let manifest = old_staging(StagingKind::Manifest);
        let text = format!(
            "{BATCH}\n{PAYLOAD}\nready/example.com/http/20240102/03/07/absent.yaml\n\
             {kept_escape}\n/abs/path\n\n{unterminated}"
        );
        put(&fs, &spool().join("tmp").join(&manifest), text.as_bytes()).await;
        put(&fs, &spool().join("journal/00_1.log"), b"line\n").await;
        let calls_before = fs.calls().len();

        let started = run(&fs).await.unwrap().unwrap();

        assert!(!fs.exists(&spool().join(BATCH)));
        assert!(!fs.exists(&spool().join(PAYLOAD)));
        assert!(fs.exists(&spool().join(other)));
        assert!(fs.exists(&spool().join(unterminated)));
        assert_eq!(names(&fs, "/spool/tmp"), ["keep.txt"]);

        let calls: Vec<_> = fs.calls().into_iter().skip(calls_before).collect();
        let listed: Vec<_> = calls
            .iter()
            .filter(|call| call.op == Op::ReadDir)
            .map(|call| call.path.clone())
            .collect();
        assert!(
            listed
                .iter()
                .all(|path| path == &spool().join("tmp") || path == &spool().join("journal")),
            "{listed:?}"
        );
        let read: Vec<_> = calls
            .iter()
            .filter(|call| call.op == Op::Read)
            .map(|call| call.path.clone())
            .collect();
        assert_eq!(read, [spool().join("tmp").join(&manifest)]);
        assert_eq!(
            fs.contents(&spool().join("journal/00_1.log")),
            Some(b"line\n".to_vec())
        );
        started.journal.shutdown().await;
    }

    #[tokio::test]
    async fn the_sweep_deletes_only_names_of_the_staging_grammar() {
        let fs = MemFs::new();
        let stale = [
            old_staging(StagingKind::Batch),
            old_staging(StagingKind::Spill),
            old_staging(StagingKind::Manifest),
        ];
        for name in &stale {
            put(&fs, &spool().join("tmp").join(name), b"x").await;
        }
        let foreign = ["notes.tmp", "batch_xyz.tmp", "batch_0_1.tmp"];
        for name in foreign {
            put(&fs, &spool().join("tmp").join(name), b"x").await;
        }
        let started = run(&fs).await.unwrap().unwrap();
        assert_eq!(
            names(&fs, "/spool/tmp"),
            ["batch_0_1.tmp", "batch_xyz.tmp", "notes.tmp"]
        );
        assert!(names(&fs, "/spool/ready").is_empty());
        started.journal.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_sweep_delete_is_skipped_and_startup_continues() {
        let fs = MemFs::new();
        let stale = old_staging(StagingKind::Batch);
        put(&fs, &spool().join("tmp").join(&stale), b"x").await;
        // The first remove is the check file, the second is the stale file.
        fs.fail_on(Op::RemoveFile, 2);
        let started = run(&fs).await.unwrap().unwrap();
        assert_eq!(names(&fs, "/spool/tmp"), [stale]);
        started.journal.shutdown().await;
    }

    /// A shared buffer that a test subscriber writes to.
    #[derive(Clone, Default)]
    struct LogBuffer(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogBuffer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
        type Writer = LogBuffer;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[tokio::test]
    async fn a_manifest_whose_collection_failed_is_logged_and_deleted() {
        let fs = MemFs::new();
        let manifest = old_staging(StagingKind::Manifest);
        put(&fs, &spool().join(BATCH), b"data").await;
        put(
            &fs,
            &spool().join("tmp").join(&manifest),
            format!("{BATCH}\n").as_bytes(),
        )
        .await;
        // The first remove is the check file, the second deletes the named file.
        fs.fail_on(Op::RemoveFile, 2);
        let logs = LogBuffer::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        let started = run(&fs).await.unwrap().unwrap();
        drop(guard);

        // The file that could not be deleted stays, and the manifest is gone: nothing retries.
        assert!(fs.exists(&spool().join(BATCH)));
        assert!(names(&fs, "/spool/tmp").is_empty());
        let text = String::from_utf8_lossy(
            &logs
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_owned();
        assert!(
            text.contains("cannot delete a file named by a Landing_Manifest")
                && text.contains(BATCH),
            "{text}"
        );
        started.journal.shutdown().await;
        // Dropping the lock lets the next start take it, as after a process exit.
        drop(started);

        let started = run(&fs).await.unwrap().unwrap();
        assert!(fs.exists(&spool().join(BATCH)));
        started.journal.shutdown().await;
    }

    #[test]
    fn complete_lines_ignores_an_unterminated_tail() {
        let lines: Vec<&str> = complete_lines(b"a\nb\nc").collect();
        assert_eq!(lines, ["a", "b"]);
        assert_eq!(complete_lines(b"abc").count(), 0);
        assert_eq!(complete_lines(b"").count(), 0);
    }
}
