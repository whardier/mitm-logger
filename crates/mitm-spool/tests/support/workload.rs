//! Workloads that drive a `SpoolWriter` with synthetic Records.
//!
//! A [`Workload`] is a list of [`Step`]s over a `MemFs` and a `FakeClock`. [`run`] executes it
//! on a `current_thread` runtime with a capturing log subscriber, calls `flush_for_test` after
//! every step, and returns the tree, the call log, the log text, and what was sent. No
//! socket is opened and no real clock is read.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use mitm_ports::{FileSystem, NormalizedHost};
use mitm_record::http::{BodyState, HttpExchange, HttpProtocol};
use mitm_record::ids::{IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::Payload;
use mitm_record::record::{Record, SessionBatching};
use mitm_record::session::{SessionClose, SessionEndReason};
use mitm_record::text::{Field, Text};
use mitm_spool::{SpoolConfig, SpoolHandle, SpoolWriter};
use mitm_testkit::{Call, FakeClock, MemFs};

use super::log_capture::run_captured;

/// The Spool path of every workload.
pub const SPOOL: &str = "/spool";
/// The start of a UTC minute, the wall time at which a workload begins.
pub const START_SECS: u64 = 1_774_102_500;
/// The Inline_Payload_Limit of [`config`], small so that a short body is spilled.
pub const INLINE_LIMIT: u64 = 64;
/// The process id of the first run.
pub const FIRST_PID: u32 = 42;
/// The hosts that a step names by index.
pub const HOSTS: [&str; 3] = ["a.example", "b.example", "c.example"];

/// One action of a workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Append an `http_exchange` Record for `HOSTS[host]`. A body longer than the
    /// Inline_Payload_Limit goes through `create_spill` in two writes and is appended as a
    /// `Payload::Spilled`.
    Exchange { host: usize, body: Vec<u8> },
    /// Append a `session_close` Record for `HOSTS[host]`.
    SessionClose { host: usize },
    /// Move the wall and monotonic clocks forward.
    Advance(Duration),
    /// Move only the wall clock forward.
    AdvanceWall(Duration),
    /// Move only the wall clock back.
    RewindWall(Duration),
    /// SIGHUP: `SpoolHandle::rotate_journal`.
    RotateJournal,
    /// Rename the newest Journal_File to `<name>.1`, as an external tool would.
    RenameJournal,
    /// Remove the oldest Journal_File.
    RemoveJournal,
    /// `SpoolHandle::shutdown`. Later steps are skipped.
    Shutdown,
}

/// A list of steps and the settings to run them with.
#[derive(Debug, Clone)]
pub struct Workload {
    pub config: SpoolConfig,
    pub steps: Vec<Step>,
}

/// A Record that a workload appended, with the bytes of its spilled payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub record: Record,
    pub spilled: Option<Vec<u8>>,
}

/// What a run left behind.
#[derive(Debug)]
pub struct Outcome {
    pub fs: MemFs,
    pub clock: FakeClock,
    pub calls: Vec<Call>,
    /// The captured log text.
    pub log: String,
    /// The startup error text when `SpoolWriter::start` failed.
    pub start_error: Option<String>,
    pub sent: Vec<Sent>,
}

/// Settings with batching of one Record per Batch, so every append lands at once.
pub fn config(compression: bool) -> SpoolConfig {
    SpoolConfig {
        path: PathBuf::from(SPOOL),
        batching: true,
        batch_record_limit: 1,
        batch_age_limit_secs: 60,
        batch_byte_limit: 67_108_864,
        inline_payload_limit: INLINE_LIMIT,
        compression,
        session_batching: SessionBatching::PerHost,
        journal_rotation: true,
    }
}

/// The journal directory of the workload Spool.
pub fn journal_dir() -> PathBuf {
    Path::new(SPOOL).join("journal")
}

/// A fresh clock at [`START_SECS`].
pub fn new_clock() -> FakeClock {
    FakeClock::new(UNIX_EPOCH + Duration::from_secs(START_SECS))
}

/// Runs `workload` on a new `MemFs`. `freeze_after` freezes the filesystem after that many
/// calls, counted from before startup.
pub fn run(workload: &Workload, freeze_after: Option<usize>) -> Outcome {
    let fs = MemFs::new();
    if let Some(n) = freeze_after {
        fs.freeze_after(n);
    }
    run_on(fs, new_clock(), workload, 1, FIRST_PID)
}

/// Runs `workload` on an existing `MemFs`, for example a crash image, as run number `run`.
pub fn run_on(fs: MemFs, clock: FakeClock, workload: &Workload, run: u128, pid: u32) -> Outcome {
    let (mut outcome, log) = run_captured(drive(fs, clock, workload, run, pid));
    outcome.log = log;
    outcome
}

async fn drive(fs: MemFs, clock: FakeClock, workload: &Workload, run: u128, pid: u32) -> Outcome {
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(run)));
    let mut outcome = Outcome {
        fs: fs.clone(),
        clock: clock.clone(),
        calls: Vec::new(),
        log: String::new(),
        start_error: None,
        sent: Vec::new(),
    };
    let started = SpoolWriter::start(
        Arc::new(fs.clone()),
        Arc::new(clock.clone()),
        Some(workload.config.clone()),
        Arc::clone(&ids),
        pid,
    )
    .await;
    match started {
        Ok(Some(handle)) => {
            let mut handle = Some(handle);
            for step in &workload.steps {
                let Some(current) = handle.as_ref() else {
                    break;
                };
                if matches!(step, Step::Shutdown) {
                    if let Some(current) = handle.take() {
                        current.shutdown().await;
                    }
                    break;
                }
                apply(step, current, &fs, &clock, &ids, &mut outcome.sent).await;
                settle(current).await;
            }
            // A handle still held here is dropped without a shutdown, as a kill would.
            drop(handle);
        }
        Ok(None) => {}
        Err(error) => outcome.start_error = Some(error.to_string()),
    }
    outcome.calls = fs.calls();
    outcome
}

/// Waits until the writer has processed every command and its woken tasks have run.
async fn settle(handle: &SpoolHandle<MemFs>) {
    handle.flush_for_test().await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    handle.flush_for_test().await;
}

async fn apply(
    step: &Step,
    handle: &SpoolHandle<MemFs>,
    fs: &MemFs,
    clock: &FakeClock,
    ids: &IdGenerator,
    sent: &mut Vec<Sent>,
) {
    match step {
        Step::Exchange { host, body } => {
            let (payload, spilled) = if u64::try_from(body.len()).unwrap_or(u64::MAX) > INLINE_LIMIT
            {
                match spill(handle, body).await {
                    Some(payload) => (payload, Some(body.clone())),
                    None => return,
                }
            } else {
                (Payload::inline(body), None)
            };
            let record = exchange(ids, clock, host_of(*host), payload);
            sent.push(Sent {
                record: record.clone(),
                spilled,
            });
            handle.append(record);
        }
        Step::SessionClose { host } => {
            let record = session_close(ids, clock, host_of(*host));
            sent.push(Sent {
                record: record.clone(),
                spilled: None,
            });
            handle.append(record);
        }
        Step::Advance(by) => clock.advance(*by),
        Step::AdvanceWall(by) => clock.set_wall(
            clock_now(clock)
                .checked_add(*by)
                .unwrap_or(clock_now(clock)),
        ),
        Step::RewindWall(by) => {
            clock.set_wall(clock_now(clock).checked_sub(*by).unwrap_or(UNIX_EPOCH))
        }
        Step::RotateJournal => handle.rotate_journal(),
        Step::RenameJournal => {
            if let Some(name) = journal_names(fs)
                .pop()
                .filter(|name| name.ends_with(".log"))
            {
                let from = journal_dir().join(&name);
                let to = journal_dir().join(format!("{name}.1"));
                // A failed rename is part of the workload, so the error is not reported.
                let _ = fs.rename_no_replace(&from, &to).await;
            }
        }
        Step::RemoveJournal => {
            if let Some(name) = journal_names(fs).first() {
                let _ = fs.remove_file(&journal_dir().join(name)).await;
            }
        }
        Step::Shutdown => {}
    }
}

fn clock_now(clock: &FakeClock) -> std::time::SystemTime {
    use mitm_ports::Clock;
    clock.now()
}

/// The names in the Journal_Directory, sorted.
fn journal_names(fs: &MemFs) -> Vec<String> {
    let mut names: Vec<String> = fs
        .entries(&journal_dir())
        .into_iter()
        .filter_map(|path| Some(path.file_name()?.to_str()?.to_owned()))
        .collect();
    names.sort();
    names
}

/// Writes `body` to a new Spill_File in two writes and returns its payload.
async fn spill(handle: &SpoolHandle<MemFs>, body: &[u8]) -> Option<Payload> {
    let mut file = handle.create_spill().await.ok()?;
    let (head, tail) = body.split_at(body.len() / 2);
    if file.write_all(head).await.is_err() || file.write_all(tail).await.is_err() {
        file.discard().await;
        return None;
    }
    file.finish().await.ok()
}

fn host_of(index: usize) -> NormalizedHost {
    let name = HOSTS.get(index % HOSTS.len()).copied().unwrap_or(HOSTS[0]);
    NormalizedHost::from_normalized(name.as_bytes().to_vec())
}

fn stamp(clock: &FakeClock) -> SpoolTimestamp {
    SpoolTimestamp::from_system_time(clock_now(clock)).unwrap_or_else(|_| {
        SpoolTimestamp::from_duration(Duration::from_secs(START_SECS)).expect("a valid timestamp")
    })
}

/// A `session_close` Record.
pub fn session_close(ids: &IdGenerator, clock: &FakeClock, host: NormalizedHost) -> Record {
    Record::SessionClose(SessionClose {
        capture_time: stamp(clock),
        session_id: ids.next(),
        host,
        sequence: 0,
        exchange_count: 0,
        end_reason: SessionEndReason::ClientClosed,
        error: None,
    })
}

/// An `http_exchange` Record whose request body is `payload`.
pub fn exchange(
    ids: &IdGenerator,
    clock: &FakeClock,
    host: NormalizedHost,
    payload: Payload,
) -> Record {
    Record::HttpExchange(HttpExchange {
        capture_time: stamp(clock),
        session_id: ids.next(),
        host,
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
