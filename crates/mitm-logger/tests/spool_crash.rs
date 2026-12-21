//! Real-kill crash tests of the Spool_Writer.
//!
//! The test binary re-executes itself as a child (`crash_child_entry`, selected by the
//! environment variables below). The child runs the Spool_Writer on `RealFileSystem` through
//! `CrashFs`, a wrapper `FileSystem` that forwards every call and, at the selected kill point,
//! prints a `KILLPOINT <name>` marker and then waits forever. The parent reads the marker and
//! kills the child with `Child::kill` (SIGKILL), so the binary crate needs neither `libc` nor
//! `unsafe`. The parent then inspects what the kill left behind, starts a new Spool_Writer on
//! the same directory, and checks the invariants again.
//!
//! **Validates: Requirements 10.1, 10.2, 10.3, 10.4, 11.3, 11.7, 11.10, 9.13**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use mitm_clock::SystemClock;
use mitm_fs::RealFileSystem;
use mitm_ports::{DirEntry, FileMeta, FileSystem, NormalizedHost, WritableFile};
use mitm_record::http::{BodyState, HttpExchange, HttpProtocol};
use mitm_record::ids::{IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::Payload;
use mitm_record::record::{Record, SessionBatching};
use mitm_record::text::{Field, Text};
use mitm_spool::layout::{ReadyPath, parse_ready_path};
use mitm_spool::{SpoolConfig, SpoolHandle, SpoolWriter};

/// Selects the kill point in the child. Unset in the parent.
const POINT_VAR: &str = "MITM_SPOOL_CRASH_POINT";
/// The Spool path the child works on.
const SPOOL_VAR: &str = "MITM_SPOOL_CRASH_SPOOL";
/// Where the child saves the bytes of the Batch_File it is about to rename.
const EXPECTED_VAR: &str = "MITM_SPOOL_CRASH_EXPECTED";
const MARKER: &str = "KILLPOINT ";
const CHILD_TEST: &str = "crash_child_entry";
/// Gives up a child that never reaches its kill point, so no test run can hang.
const CHILD_WATCHDOG: Duration = Duration::from_secs(60);
const INLINE_LIMIT: u64 = 64;
const BODY_LEN: usize = 200;
const BODY_BYTE: u8 = 0x5a;
const EARLIER_RUN: u128 = 1;
const CHILD_RUN: u128 = 2;
const RESTART_RUN: u128 = 3;

/// The calls at which the child stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Point {
    BeforePayloadRename,
    AfterPayloadRename,
    BeforeBatchRename,
    AfterBatchRename,
    BetweenRenameAndJournalLine,
    JournalOpen,
}

impl Point {
    const ALL: [Point; 6] = [
        Point::BeforePayloadRename,
        Point::AfterPayloadRename,
        Point::BeforeBatchRename,
        Point::AfterBatchRename,
        Point::BetweenRenameAndJournalLine,
        Point::JournalOpen,
    ];

    fn name(self) -> &'static str {
        match self {
            Point::BeforePayloadRename => "before_payload_rename",
            Point::AfterPayloadRename => "after_payload_rename",
            Point::BeforeBatchRename => "before_batch_rename",
            Point::AfterBatchRename => "after_batch_rename",
            Point::BetweenRenameAndJournalLine => "between_rename_and_journal_line",
            Point::JournalOpen => "journal_open",
        }
    }

    fn from_name(name: &str) -> Option<Point> {
        Point::ALL.into_iter().find(|point| point.name() == name)
    }
}

// ---------------------------------------------------------------------------------------
// The child: a wrapper FileSystem that stops at the selected call.
// ---------------------------------------------------------------------------------------

/// Prints the marker and waits forever. The parent kills the process.
async fn stop_here(point: Point) {
    {
        let mut out = io::stdout().lock();
        writeln!(out, "{MARKER}{}", point.name()).expect("write the marker");
        out.flush().expect("flush the marker");
    }
    std::future::pending::<()>().await;
}

#[derive(Clone)]
struct CrashFs {
    inner: RealFileSystem,
    spool: PathBuf,
    point: Point,
    expected: PathBuf,
    /// Set once the kill point has been reached, so only the first matching call stops.
    stopped: Arc<AtomicBool>,
}

impl CrashFs {
    fn relative(&self, path: &Path) -> Option<String> {
        let relative = path.strip_prefix(&self.spool).ok()?;
        let parts: Option<Vec<&str>> = relative.iter().map(|part| part.to_str()).collect();
        Some(parts?.join("/"))
    }

    fn first_hit(&self) -> bool {
        !self.stopped.swap(true, Ordering::SeqCst)
    }

    fn is_journal_file(&self, path: &Path) -> bool {
        path.parent() == Some(self.spool.join("journal").as_path())
            && path.extension().is_some_and(|ext| ext == "log")
    }
}

/// A file of the wrapper. `journal` marks a Journal_File, whose writes are Journal_Lines.
struct CrashFile {
    inner: <RealFileSystem as FileSystem>::File,
    journal: Option<CrashFs>,
}

impl WritableFile for CrashFile {
    async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Some(fs) = &self.journal
            && fs.point == Point::BetweenRenameAndJournalLine
            && fs.first_hit()
        {
            stop_here(fs.point).await;
        }
        self.inner.write_all(bytes).await
    }

    async fn sync_all(&mut self) -> io::Result<()> {
        self.inner.sync_all().await
    }
}

impl FileSystem for CrashFs {
    type File = CrashFile;
    type Lock = <RealFileSystem as FileSystem>::Lock;

    async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.inner.create_dir_all(path, mode).await
    }

    async fn create_new(&self, path: &Path, mode: u32) -> io::Result<Self::File> {
        let inner = self.inner.create_new(path, mode).await?;
        let journal = self.is_journal_file(path).then(|| self.clone());
        if self.point == Point::JournalOpen && journal.is_some() && self.first_hit() {
            stop_here(self.point).await;
        }
        Ok(CrashFile { inner, journal })
    }

    async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.inner.read(path).await
    }

    async fn metadata(&self, path: &Path) -> io::Result<Option<FileMeta>> {
        self.inner.metadata(path).await
    }

    async fn link_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.link_no_replace(from, to).await
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_file(path).await
    }

    async fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.sync_dir(path).await
    }

    async fn create_dir(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.inner.create_dir(path, mode).await
    }

    async fn rename_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let kind = self
            .relative(to)
            .and_then(|relative| parse_ready_path(&relative));
        let (before, after) = match (&kind, self.point) {
            (Some(ReadyPath::Payload), Point::BeforePayloadRename) => (true, false),
            (Some(ReadyPath::Payload), Point::AfterPayloadRename) => (false, true),
            (Some(ReadyPath::Batch), Point::BeforeBatchRename) => (true, false),
            (Some(ReadyPath::Batch), Point::AfterBatchRename) => (false, true),
            _ => (false, false),
        };
        if matches!(kind, Some(ReadyPath::Batch)) {
            // The parent compares the Batch_File in the Ready_Area with these bytes.
            let bytes = std::fs::read(from)?;
            std::fs::write(&self.expected, bytes)?;
        }
        if before && self.first_hit() {
            stop_here(self.point).await;
        }
        self.inner.rename_no_replace(from, to).await?;
        if after && self.first_hit() {
            stop_here(self.point).await;
        }
        Ok(())
    }

    async fn read_dir(&self, path: &Path) -> io::Result<Option<Vec<DirEntry>>> {
        self.inner.read_dir(path).await
    }

    async fn try_lock_exclusive(&self, path: &Path, mode: u32) -> io::Result<Option<Self::Lock>> {
        self.inner.try_lock_exclusive(path, mode).await
    }
}

// ---------------------------------------------------------------------------------------
// Shared helpers.
// ---------------------------------------------------------------------------------------

fn config(spool: &Path) -> SpoolConfig {
    SpoolConfig {
        path: spool.to_path_buf(),
        batching: true,
        // One Record per Batch, so an append lands at once.
        batch_record_limit: 1,
        batch_age_limit_secs: 60,
        batch_byte_limit: 67_108_864,
        inline_payload_limit: INLINE_LIMIT,
        compression: false,
        session_batching: SessionBatching::PerHost,
        journal_rotation: true,
    }
}

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future)
}

fn exchange(ids: &IdGenerator, payload: Payload) -> Record {
    Record::HttpExchange(HttpExchange {
        capture_time: SpoolTimestamp::from_system_time(SystemTime::now()).expect("timestamp"),
        session_id: ids.next(),
        host: NormalizedHost::from_normalized(b"a.example".to_vec()),
        exchange: 0,
        exchange_id: ids.next(),
        protocol: HttpProtocol::Http11,
        method: Text::from_bytes(b"POST"),
        url: Text::from_bytes(b"http://a.example/upload"),
        request_headers: vec![Field::from_bytes(b"Host", b"a.example")],
        request_body: BodyState {
            payload,
            incomplete: false,
            decoded: None,
        },
        request_trailers: None,
        interim_responses: None,
        response: None,
        elapsed_ms: 1,
        error: None,
        stream_id: None,
        pushed_by_stream_id: None,
    })
}

/// Appends one exchange whose request body exceeds the Inline_Payload_Limit, so it lands as a
/// Payload_File and a Batch_File that references it.
async fn append_spilled<F>(handle: &SpoolHandle<F>, ids: &IdGenerator)
where
    F: FileSystem + 'static,
    F::File: 'static,
{
    let mut file = handle.create_spill().await.expect("create_spill");
    let body = [BODY_BYTE; BODY_LEN];
    let (head, tail) = body.split_at(BODY_LEN / 2);
    file.write_all(head).await.expect("first write");
    file.write_all(tail).await.expect("second write");
    let payload = file.finish().await.expect("finish");
    handle.append(exchange(ids, payload));
}

/// Walks `dir`, returning every regular file as its path relative to `base` ("/" separated)
/// with its bytes.
fn files_under(base: &Path, dir: &str) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if entry.file_type().expect("file type").is_dir() {
                walk(base, &path, found);
            } else {
                let relative = path.strip_prefix(base).expect("under base");
                let name: Vec<&str> = relative.iter().map(|p| p.to_str().unwrap()).collect();
                found.insert(name.join("/"), std::fs::read(&path).expect("read"));
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(base, &base.join(dir), &mut found);
    found
}

/// A real run on the Spool path with the plain `RealFileSystem`: one exchange, then a
/// Graceful_Shutdown.
fn complete_run(spool: &Path, run: u128) {
    block_on(async {
        let ids = Arc::new(IdGenerator::new(RunId::from_u128(run)));
        let handle = SpoolWriter::start(
            Arc::new(RealFileSystem::new()),
            Arc::new(SystemClock::new()),
            Some(config(spool)),
            Arc::clone(&ids),
            std::process::id(),
        )
        .await
        .expect("start")
        .expect("a writer");
        append_spilled(&handle, &ids).await;
        handle.shutdown().await;
    });
}

/// A new run that only starts and shuts down, as the restart after a kill.
fn restart(spool: &Path) {
    block_on(async {
        let ids = Arc::new(IdGenerator::new(RunId::from_u128(RESTART_RUN)));
        let handle = SpoolWriter::start(
            Arc::new(RealFileSystem::new()),
            Arc::new(SystemClock::new()),
            Some(config(spool)),
            ids,
            std::process::id(),
        )
        .await
        .expect("restart succeeds on the killed run's Spool")
        .expect("a writer");
        handle.shutdown().await;
    });
}

/// Starts the child at `point`, waits for its marker, kills it with SIGKILL, and reaps it.
fn run_and_kill_child(spool: &Path, expected: &Path, point: Point) {
    let mut child: Child = Command::new(std::env::current_exe().expect("current_exe"))
        .args(["--exact", CHILD_TEST, "--nocapture", "--test-threads=1"])
        .env(POINT_VAR, point.name())
        .env(SPOOL_VAR, spool)
        .env(EXPECTED_VAR, expected)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn the child");
    let stdout = child.stdout.take().expect("child stdout");
    let mut reached = None;
    for line in BufReader::new(stdout).lines() {
        let line = line.expect("read the child's output");
        // The test harness prints "test <name> ... " on the same line, without a newline.
        if let Some((_, name)) = line.split_once(MARKER) {
            reached = Some(name.trim().to_owned());
            break;
        }
    }
    assert_eq!(
        reached.as_deref(),
        Some(point.name()),
        "the child did not reach its kill point"
    );
    child.kill().expect("SIGKILL the child");
    let status = child.wait().expect("reap the child");
    assert_eq!(status.signal(), Some(9), "the child died of SIGKILL");
}

/// The child's entry point. It does nothing unless the parent selected a kill point.
#[test]
fn crash_child_entry() {
    let Ok(name) = std::env::var(POINT_VAR) else {
        return;
    };
    let point = Point::from_name(&name).expect("a known kill point");
    let spool = PathBuf::from(std::env::var(SPOOL_VAR).expect("spool path"));
    let expected = PathBuf::from(std::env::var(EXPECTED_VAR).expect("expected path"));
    std::thread::spawn(|| {
        std::thread::sleep(CHILD_WATCHDOG);
        std::process::exit(3);
    });
    block_on(async move {
        let fs = CrashFs {
            inner: RealFileSystem::new(),
            spool: spool.clone(),
            point,
            expected,
            stopped: Arc::new(AtomicBool::new(false)),
        };
        let ids = Arc::new(IdGenerator::new(RunId::from_u128(CHILD_RUN)));
        let handle = SpoolWriter::start(
            Arc::new(fs),
            Arc::new(SystemClock::new()),
            Some(config(&spool)),
            Arc::clone(&ids),
            std::process::id(),
        )
        .await
        .expect("child start")
        .expect("a writer");
        append_spilled(&handle, &ids).await;
        // The writer's tasks reach the kill point; the parent kills this process there.
        std::future::pending::<()>().await;
    });
}

// ---------------------------------------------------------------------------------------
// The parent.
// ---------------------------------------------------------------------------------------

struct Scenario {
    /// Keeps the directory alive until the scenario ends.
    _dir: tempfile::TempDir,
    spool: PathBuf,
    expected: PathBuf,
    /// The Ready_Area and Journal_Directory after the earlier, complete run.
    earlier_ready: BTreeMap<String, Vec<u8>>,
    earlier_journal: BTreeMap<String, Vec<u8>>,
}

/// An earlier complete run, then a child killed at `point`.
fn kill_at(point: Point) -> Scenario {
    let dir = tempfile::tempdir().expect("tempdir");
    let spool = dir.path().join("spool");
    let expected = dir.path().join("expected-batch.bin");
    complete_run(&spool, EARLIER_RUN);
    let earlier_ready = files_under(&spool, "ready");
    let earlier_journal = files_under(&spool, "journal");
    assert_eq!(earlier_journal.len(), 1, "one Journal_File per run");
    assert!(
        earlier_ready
            .keys()
            .any(|p| parse_ready_path(p) == Some(ReadyPath::Batch)),
        "the earlier run landed a Batch_File"
    );
    run_and_kill_child(&spool, &expected, point);
    Scenario {
        _dir: dir,
        spool,
        expected,
        earlier_ready,
        earlier_journal,
    }
}

/// The files that the killed child added to the Ready_Area.
fn new_ready(scenario: &Scenario) -> BTreeMap<String, Vec<u8>> {
    files_under(&scenario.spool, "ready")
        .into_iter()
        .filter(|(path, _)| !scenario.earlier_ready.contains_key(path))
        .collect()
}

/// Requirement 10 criteria 1 to 3 on the image the kill left, before any restart.
fn check_image_after_kill(scenario: &Scenario, point: Point) {
    let ready = files_under(&scenario.spool, "ready");
    // Criterion 3: what had landed earlier is byte for byte unchanged.
    for (path, bytes) in &scenario.earlier_ready {
        assert_eq!(ready.get(path), Some(bytes), "{path} changed");
    }
    // Criterion 1: every file is a complete Payload_File or Batch_File.
    let added = new_ready(scenario);
    let mut payloads = 0;
    let mut batches = 0;
    for (path, bytes) in &added {
        match parse_ready_path(path) {
            Some(ReadyPath::Payload) => {
                payloads += 1;
                assert_eq!(bytes, &vec![BODY_BYTE; BODY_LEN], "{path} is not complete");
            }
            Some(ReadyPath::Batch) => {
                batches += 1;
                let expected = std::fs::read(&scenario.expected).expect("saved batch bytes");
                assert_eq!(bytes, &expected, "{path} differs from the staged bytes");
                let text = std::str::from_utf8(bytes).expect("UTF-8");
                assert!(text.starts_with("---") && text.ends_with('\n'), "{path}");
            }
            None => panic!("{path}: not a name the writer produces"),
        }
    }
    let (want_payloads, want_batches) = match point {
        Point::BeforePayloadRename | Point::JournalOpen => (0, 0),
        Point::AfterPayloadRename | Point::BeforeBatchRename => (1, 0),
        Point::AfterBatchRename | Point::BetweenRenameAndJournalLine => (1, 1),
    };
    assert_eq!(
        (payloads, batches),
        (want_payloads, want_batches),
        "{point:?}: {:?}",
        added.keys().collect::<Vec<_>>()
    );
    // Criterion 2: a Batch that did not finish its rename exists only in the Tmp_Area.
    if matches!(
        point,
        Point::BeforePayloadRename | Point::AfterPayloadRename | Point::BeforeBatchRename
    ) {
        let tmp = files_under(&scenario.spool, "tmp");
        assert!(!tmp.is_empty(), "the unfinished Batch is staged in tmp");
    }
    // Criterion 4: with one Record per Batch, a Record with sequence n > 0 would need the
    // Record n - 1 before it. The synthetic Record has no sequence, so every Batch_File present
    // is a prefix of its connection: nothing to find missing.
    // The journal of the killed run has no Journal_Line for the interrupted Batch.
    let journal = files_under(&scenario.spool, "journal");
    for (name, bytes) in &scenario.earlier_journal {
        assert_eq!(journal.get(name), Some(bytes), "{name} changed");
    }
    for (name, bytes) in &journal {
        if scenario.earlier_journal.contains_key(name) {
            continue;
        }
        let text = String::from_utf8_lossy(bytes);
        for path in added.keys() {
            assert!(!text.contains(path.as_str()), "{name} lists {path}");
        }
    }
}

/// What a restart must leave: the killed Batch's files gone, the earlier files and Journal_Files
/// byte for byte unchanged, a newer Journal_File, and an empty Tmp_Area.
fn check_after_restart(scenario: &Scenario) {
    let killed_journal = files_under(&scenario.spool, "journal");
    restart(&scenario.spool);

    let ready = files_under(&scenario.spool, "ready");
    assert_eq!(
        ready, scenario.earlier_ready,
        "the Ready_Area after restart"
    );
    assert!(
        files_under(&scenario.spool, "tmp").is_empty(),
        "no Staging_File remains"
    );

    let journal = files_under(&scenario.spool, "journal");
    for (name, bytes) in &killed_journal {
        assert_eq!(journal.get(name), Some(bytes), "{name} changed by restart");
    }
    let newest_before = killed_journal.keys().next_back().expect("a journal file");
    let created: Vec<&String> = journal
        .keys()
        .filter(|name| !killed_journal.contains_key(*name))
        .collect();
    assert_eq!(created.len(), 1, "restart creates one Journal_File");
    let name = created[0];
    assert!(name > newest_before, "{name} sorts after {newest_before}");
    let file_name = name.strip_prefix("journal/").expect("under journal/");
    assert_eq!(
        file_name.len(),
        26 + 1 + std::process::id().to_string().len() + 4
    );
    assert!(name.ends_with(&format!("_{}.log", std::process::id())));
    // The earlier run's Journal_File sorts before the new one too.
    for earlier in scenario.earlier_journal.keys() {
        assert!(name > earlier);
    }
}

fn kill_and_check(point: Point) {
    let scenario = kill_at(point);
    check_image_after_kill(&scenario, point);
    check_after_restart(&scenario);
}

#[test]
fn kill_before_payload_rename() {
    kill_and_check(Point::BeforePayloadRename);
}

#[test]
fn kill_after_payload_rename() {
    kill_and_check(Point::AfterPayloadRename);
}

#[test]
fn kill_before_batch_rename() {
    kill_and_check(Point::BeforeBatchRename);
}

#[test]
fn kill_after_batch_rename() {
    kill_and_check(Point::AfterBatchRename);
}

#[test]
fn kill_between_rename_and_journal_line() {
    let scenario = kill_at(Point::BetweenRenameAndJournalLine);
    check_image_after_kill(&scenario, Point::BetweenRenameAndJournalLine);
    // The Batch_File and its Payload_File are in the Ready_Area with no Journal_Line.
    assert_eq!(new_ready(&scenario).len(), 2);
    check_after_restart(&scenario);
    // Requirement 11 criterion 7: both are gone, and the earlier Journal_File is unchanged.
    assert!(new_ready(&scenario).is_empty());
}

#[test]
fn next_run_journal_sorts_after_killed_run() {
    let scenario = kill_at(Point::JournalOpen);
    check_image_after_kill(&scenario, Point::JournalOpen);
    let killed = files_under(&scenario.spool, "journal");
    assert_eq!(killed.len(), 2, "the killed run created its Journal_File");
    check_after_restart(&scenario);
}
