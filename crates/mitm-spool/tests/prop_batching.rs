//! Property tests of batching: which Batch a Record joins, when a Batch is finalized, how time
//! is measured, and the order and timing of per-connection Batch_Files.
//!
//! **Property 12: Batches follow their Batch_Key**
//!
//! **Validates: Requirements 1.4, 4.1, 1.13, 1.15**
//!
//! **Property 13: The first trigger finalizes, and only then**
//!
//! **Validates: Requirements 4.2, 4.3, 4.4, 4.6, 4.8, 4.13**
//!
//! **Property 14: Ages ignore the wall clock**
//!
//! **Validates: Requirements 4.3, 9.7**
//!
//! **Property 15: Per-connection Batch_Files list Records in order**
//!
//! **Validates: Requirements 4.7, 4.10**
//!
//! **Property 16: Placement within the age bound**
//!
//! **Validates: Requirements 4.9**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use mitm_ports::{Clock, NormalizedHost};
use mitm_record::ids::{GeneratedId, IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::Payload;
use mitm_record::record::{BatchKey, Record, SessionBatching, batch_key, record_identifier};
use mitm_record::session::{Direction, SessionClose, SessionEndReason, SessionSettings, Setting};
use mitm_record::sse::{SseClose, SseEndReason, SseEvent};
use mitm_record::ws::{WsClose, WsEndReason, WsMessage, WsOpcode};
use mitm_spool::element::{PayloadContext, to_node};
use mitm_spool::layout::{ReadyPath, host_dir_name, parse_ready_path};
use mitm_spool::yaml::write_document;
use mitm_spool::{SpoolConfig, SpoolHandle, SpoolWriter};
use mitm_testkit::{Call, FakeClock, MemFs, Op};
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;

use support::crash::{files_under, spool};
use support::decode::{NoSpills, decode_record};
use support::journal_reader::read_journal;
use support::workload::{self, HOSTS, START_SECS};
use support::yaml12_strict;

const CASES: u32 = 64;

// ---------------------------------------------------------------------------------------
// Streams: the Records of one Session, WebSocket connection, SSE_Stream, or host
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamKind {
    /// HTTP_Records of one host. They have no close Record.
    Http,
    /// Session_Records of one Session: settings Records, then optionally a close.
    SessionLike,
    /// WS_Records of one connection: messages, then optionally a close.
    Ws,
    /// SSE_Records of one stream: events, then optionally a close.
    Sse,
}

#[derive(Debug, Clone, Copy)]
struct StreamPlan {
    kind: StreamKind,
    host: usize,
    len: usize,
    closes: bool,
}

struct Stream {
    plan: StreamPlan,
    host: NormalizedHost,
    session: GeneratedId,
    connection: GeneratedId,
    emitted: usize,
}

impl Stream {
    fn new(plan: StreamPlan, ids: &IdGenerator) -> Self {
        let host = HOSTS[plan.host % HOSTS.len()];
        Stream {
            plan,
            host: NormalizedHost::from_normalized(host.as_bytes().to_vec()),
            session: ids.next(),
            connection: ids.next(),
            emitted: 0,
        }
    }

    /// The next Record of the stream, or `None` once the stream has no more.
    fn next(&mut self, ids: &IdGenerator, clock: &FakeClock) -> Option<Record> {
        if self.emitted >= self.plan.len {
            return None;
        }
        let sequence = u64::try_from(self.emitted).unwrap();
        let closing = self.plan.closes && self.emitted + 1 == self.plan.len;
        self.emitted += 1;
        let capture_time = stamp(clock);
        let (session_id, host, connection_id) = (self.session, self.host.clone(), self.connection);
        Some(match self.plan.kind {
            StreamKind::Http => workload::exchange(ids, clock, host, Payload::inline(b"x")),
            StreamKind::SessionLike if closing => Record::SessionClose(SessionClose {
                capture_time,
                session_id,
                host,
                sequence,
                exchange_count: 0,
                end_reason: SessionEndReason::ClientClosed,
                error: None,
            }),
            StreamKind::SessionLike => Record::SessionSettings(SessionSettings {
                capture_time,
                session_id,
                host,
                sequence,
                direction: Direction::ClientToServer,
                settings: vec![Setting { id: 1, value: 2 }],
            }),
            StreamKind::Ws if closing => Record::WsClose(WsClose {
                capture_time,
                session_id,
                host,
                connection_id,
                sequence,
                message_count: 0,
                close_frames: None,
                end_reason: WsEndReason::ClientClosed,
                error: None,
            }),
            StreamKind::Ws => Record::WsMessage(WsMessage {
                capture_time,
                session_id,
                host,
                connection_id,
                sequence,
                direction: Direction::ServerToClient,
                opcode: WsOpcode::Text,
                payload: Payload::inline(b"m"),
                inflated: false,
                inflate_failed: false,
                error: None,
                decoded: None,
            }),
            StreamKind::Sse if closing => Record::SseClose(SseClose {
                capture_time,
                session_id,
                host,
                connection_id,
                sequence,
                event_count: 0,
                trailing: Payload::inline(b""),
                response_trailers: None,
                late_request_body: Payload::inline(b""),
                late_request_body_incomplete: false,
                end_reason: SseEndReason::NormalEnd,
                error: None,
                undecoded: None,
            }),
            StreamKind::Sse => Record::SseEvent(SseEvent {
                capture_time,
                session_id,
                host,
                connection_id,
                sequence,
                payload: Payload::inline(b"data: e\n\n"),
            }),
        })
    }
}

fn stamp(clock: &FakeClock) -> SpoolTimestamp {
    SpoolTimestamp::from_system_time(clock.now()).unwrap()
}

// ---------------------------------------------------------------------------------------
// The driver
// ---------------------------------------------------------------------------------------

/// One step of a scenario.
#[derive(Debug, Clone)]
enum Act {
    /// Append the next Record of stream `n % streams`, if it has one.
    Emit(usize),
    /// Move the monotonic clock, and the wall clock with it, forward by this many milliseconds.
    Tick(u64),
    /// Set only the wall clock to `START_SECS` plus this many seconds, forward or backward.
    Wall(i64),
}

#[derive(Debug, Clone, Default)]
struct Opts {
    /// The simulated latency of each Port call in milliseconds, used in a cycle. Empty means
    /// no latency.
    latencies: Vec<u64>,
    /// When above zero, a `Tick` moves the clock in steps of this many milliseconds with the
    /// writer settled after each step, so a sleeper wakes within one step of its deadline.
    step_ms: u64,
    /// Read the Tmp_Area after each step and report a key with two open Batches.
    check_open: bool,
    /// Count the Batch_Files in the Ready_Area after each step.
    snapshots: bool,
}

/// A Record that a scenario appended.
#[derive(Debug, Clone)]
struct SentRecord {
    record: Record,
    key: BatchKey,
    id: String,
    /// The monotonic time of the append call, in milliseconds.
    appended_ms: u64,
    /// The serialized size of its Element before compression.
    size: u64,
}

/// What happened in a scenario, in order.
#[derive(Debug, Clone, Copy)]
enum Event {
    Sent(usize),
    Tick(u64),
}

struct Run {
    fs: MemFs,
    calls: Vec<Call>,
    log: String,
    sent: Vec<SentRecord>,
    events: Vec<Event>,
    /// The monotonic time in milliseconds at each rename of a Batch_File, by file name.
    renames: HashMap<String, u64>,
    /// Problems found while the scenario ran.
    violations: Vec<String>,
    /// The number of Batch_Files in the Ready_Area after each act.
    snapshots: Vec<usize>,
}

fn millis(clock: &FakeClock) -> u64 {
    u64::try_from(clock.monotonic().as_millis()).unwrap()
}

fn element_size(record: &Record) -> u64 {
    let host_dir = host_dir_name(record.host()).unwrap();
    let node = to_node(
        record,
        &PayloadContext {
            host_dir: &host_dir,
        },
    )
    .unwrap();
    let mut out = Vec::new();
    write_document(&node, &mut out);
    u64::try_from(out.len()).unwrap()
}

/// Waits until the writer has processed every command and its woken tasks have run.
async fn settle(handle: &SpoolHandle<MemFs>) {
    handle.flush_for_test().await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    handle.flush_for_test().await;
}

fn run_scenario(config: &SpoolConfig, plans: &[StreamPlan], acts: &[Act], opts: &Opts) -> Run {
    let (run, log) =
        support::log_capture::run_captured(drive(config.clone(), plans, acts, opts.clone()));
    Run { log, ..run }
}

async fn drive(config: SpoolConfig, plans: &[StreamPlan], acts: &[Act], opts: Opts) -> Run {
    let fs = MemFs::new();
    let clock = workload::new_clock();
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(1)));
    let renames: Arc<Mutex<HashMap<String, u64>>> = Arc::default();
    {
        let (clock, renames) = (clock.clone(), Arc::clone(&renames));
        let counter = AtomicUsize::new(0);
        let latencies = opts.latencies.clone();
        fs.on_call(move |call: &Call| {
            if !latencies.is_empty() {
                let n = counter.fetch_add(1, Ordering::Relaxed);
                clock.advance(Duration::from_millis(latencies[n % latencies.len()]));
            }
            if call.op == Op::RenameNoReplace
                && let Some(to) = &call.to
                && to.starts_with(spool().join("ready"))
                && let Some(name) = to.file_name().and_then(|name| name.to_str())
            {
                renames
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(name.to_owned(), millis(&clock));
            }
        });
    }
    let mut run = Run {
        fs: fs.clone(),
        calls: Vec::new(),
        log: String::new(),
        sent: Vec::new(),
        events: Vec::new(),
        renames: HashMap::new(),
        violations: Vec::new(),
        snapshots: Vec::new(),
    };
    let handle = SpoolWriter::start(
        Arc::new(fs.clone()),
        Arc::new(clock.clone()),
        Some(config.clone()),
        Arc::clone(&ids),
        workload::FIRST_PID,
    )
    .await
    .expect("the writer starts")
    .expect("a Spool path is configured");

    let mut streams: Vec<Stream> = plans.iter().map(|plan| Stream::new(*plan, &ids)).collect();
    for act in acts {
        match act {
            Act::Emit(n) => {
                let index = n % streams.len();
                if let Some(record) = streams[index].next(&ids, &clock) {
                    let key = batch_key(&record, config.session_batching);
                    run.events.push(Event::Sent(run.sent.len()));
                    run.sent.push(SentRecord {
                        id: record_identifier(&record),
                        size: element_size(&record),
                        appended_ms: millis(&clock),
                        record: record.clone(),
                        key,
                    });
                    handle.append(record);
                    settle(&handle).await;
                }
            }
            Act::Tick(ms) => {
                run.events.push(Event::Tick(*ms));
                let step = if opts.step_ms > 0 { opts.step_ms } else { *ms };
                let mut left = *ms;
                while left > 0 {
                    let by = left.min(step.max(1));
                    clock.advance(Duration::from_millis(by));
                    settle(&handle).await;
                    left -= by;
                }
            }
            Act::Wall(offset) => {
                let secs = START_SECS.checked_add_signed(*offset).unwrap();
                clock.set_wall(UNIX_EPOCH + Duration::from_secs(secs));
            }
        }
        if opts.check_open
            && let Err(problem) = check_open_batches(&fs, config.session_batching)
        {
            run.violations.push(problem);
        }
        if opts.snapshots {
            run.snapshots.push(landed(&fs).len());
        }
    }
    handle.shutdown().await;
    run.calls = fs.calls();
    run.renames = std::mem::take(&mut *renames.lock().unwrap_or_else(PoisonError::into_inner));
    run
}

// ---------------------------------------------------------------------------------------
// Reading the Spool back
// ---------------------------------------------------------------------------------------

/// A Batch_File in the Ready_Area.
#[derive(Debug, Clone)]
struct Landed {
    /// The path relative to the Spool path.
    rel: String,
    name: String,
    records: Vec<Record>,
}

fn read_records(bytes: &[u8]) -> Result<Vec<Record>, String> {
    let trees = yaml12_strict::parse_stream(bytes).map_err(|error| format!("{error:?}"))?;
    trees
        .iter()
        .map(|tree| decode_record(tree, &NoSpills).map_err(|error| error.to_string()))
        .collect()
}

/// Every uncompressed Batch_File of the Ready_Area, in byte-wise path order.
fn landed(fs: &MemFs) -> Vec<Landed> {
    let mut out = Vec::new();
    for rel in files_under(fs, spool(), "ready") {
        if parse_ready_path(&rel) != Some(ReadyPath::Batch) {
            continue;
        }
        let bytes = fs.contents(&spool().join(&rel)).unwrap();
        let records = read_records(&bytes).unwrap_or_else(|error| panic!("{rel}: {error}"));
        let name = rel.rsplit('/').next().unwrap().to_owned();
        out.push(Landed { rel, name, records });
    }
    out
}

/// Checks the open Batch files of the Tmp_Area: each holds one Batch_Key, and no two share one.
fn check_open_batches(fs: &MemFs, mode: SessionBatching) -> Result<(), String> {
    let mut seen: HashSet<BatchKey> = HashSet::new();
    for rel in files_under(fs, spool(), "tmp") {
        if !rel.starts_with("tmp/batch_") {
            continue;
        }
        let bytes = fs.contents(&spool().join(&rel)).unwrap();
        let records = read_records(&bytes)?;
        let keys: HashSet<BatchKey> = records.iter().map(|r| batch_key(r, mode)).collect();
        if keys.len() > 1 {
            return Err(format!("{rel} holds Records of {} keys", keys.len()));
        }
        if let Some(key) = keys.into_iter().next()
            && !seen.insert(key.clone())
        {
            return Err(format!("{key:?} has two open Batches"));
        }
    }
    Ok(())
}

/// The Batch_Files of each key in the order their Batches were opened, which is the byte-wise
/// order of their names (the same run id, and a non-decreasing open time per key).
fn files_by_key(files: &[Landed], mode: SessionBatching) -> HashMap<BatchKey, Vec<&Landed>> {
    let mut by_key: HashMap<BatchKey, Vec<&Landed>> = HashMap::new();
    for file in files {
        let key = batch_key(&file.records[0], mode);
        by_key.entry(key).or_default().push(file);
    }
    for list in by_key.values_mut() {
        list.sort_by(|a, b| a.name.cmp(&b.name));
    }
    by_key
}

fn sent_by_key(run: &Run) -> HashMap<BatchKey, Vec<String>> {
    let mut by_key: HashMap<BatchKey, Vec<String>> = HashMap::new();
    for sent in &run.sent {
        by_key
            .entry(sent.key.clone())
            .or_default()
            .push(sent.id.clone());
    }
    by_key
}

fn record_ids(file: &Landed) -> Vec<String> {
    file.records.iter().map(record_identifier).collect()
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_generated(text: &str) -> bool {
    text.split_once('-')
        .is_some_and(|(run, counter)| is_hex(run, 32) && is_hex(counter, 16))
}

fn is_stamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 26
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 => *b == b'T',
            15 => *b == b'.',
            25 => *b == b'Z',
            _ => b.is_ascii_digit(),
        })
}

/// Checks the Batch_Identifier of a file: `T_G` for HTTP and per-host Session Batches, and
/// `T_G_S` with the key's identifier and the first Element's sequence number otherwise.
fn check_batch_name(file: &Landed, key: &BatchKey) -> Result<(), String> {
    let stem = file
        .name
        .strip_suffix(".yaml")
        .ok_or_else(|| format!("{}: not a .yaml name", file.name))?;
    let parts: Vec<&str> = stem.split('_').collect();
    if !is_stamp(parts[0]) {
        return Err(format!("{}: bad timestamp", file.name));
    }
    match key {
        BatchKey::Http(_) | BatchKey::SessionHost(_) => {
            if parts.len() != 2 || !is_generated(parts[1]) {
                return Err(format!("{}: not T_G", file.name));
            }
        }
        BatchKey::Ws(id) | BatchKey::Sse(id) | BatchKey::Session(id) => {
            let first = file.records[0].sequence().unwrap();
            if parts.len() != 3 || parts[1] != id.to_string() || parts[2] != format!("{first:020}")
            {
                return Err(format!("{}: not T_G_S for {id} and {first}", file.name));
            }
        }
    }
    Ok(())
}

fn healthy(run: &Run) -> Result<(), TestCaseError> {
    prop_assert!(!run.log.contains("ERROR"), "{}", run.log);
    prop_assert!(run.violations.is_empty(), "{:?}", run.violations);
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Strategies
// ---------------------------------------------------------------------------------------

fn kind() -> impl Strategy<Value = StreamKind> {
    prop_oneof![
        Just(StreamKind::Http),
        Just(StreamKind::SessionLike),
        Just(StreamKind::Ws),
        Just(StreamKind::Sse),
    ]
}

fn stream_plan() -> impl Strategy<Value = StreamPlan> {
    (kind(), 0..HOSTS.len(), 1..=6_usize, any::<bool>()).prop_map(|(kind, host, len, closes)| {
        StreamPlan {
            kind,
            host,
            len,
            closes,
        }
    })
}

/// A per-connection stream: never HTTP.
fn connection_plan() -> impl Strategy<Value = StreamPlan> {
    (
        prop_oneof![
            Just(StreamKind::SessionLike),
            Just(StreamKind::Ws),
            Just(StreamKind::Sse)
        ],
        0..HOSTS.len(),
        2..=12_usize,
        any::<bool>(),
    )
        .prop_map(|(kind, host, len, closes)| StreamPlan {
            kind,
            host,
            len,
            closes,
        })
}

fn mode() -> impl Strategy<Value = SessionBatching> {
    prop_oneof![
        Just(SessionBatching::PerHost),
        Just(SessionBatching::PerSession)
    ]
}

fn act(max_tick_ms: u64, wall_range: i64) -> impl Strategy<Value = Act> {
    prop_oneof![
        6 => (0..64_usize).prop_map(Act::Emit),
        2 => (0..=max_tick_ms).prop_map(Act::Tick),
        1 => (-wall_range..=wall_range).prop_map(Act::Wall),
    ]
}

fn settings(
    mode: SessionBatching,
    batching: bool,
    record_limit: u32,
    byte_limit: u64,
    age_secs: u32,
) -> SpoolConfig {
    let mut config = workload::config(false);
    config.session_batching = mode;
    config.batching = batching;
    config.batch_record_limit = record_limit;
    config.batch_byte_limit = byte_limit;
    config.batch_age_limit_secs = age_secs;
    config
}

const BIG_BYTES: u64 = 67_108_864;

// ---------------------------------------------------------------------------------------
// Property 12
// ---------------------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Property 12: Batches follow their Batch_Key.
    #[test]
    fn batches_follow_their_batch_key(
        mode in mode(),
        plans in prop::collection::vec(stream_plan(), 1..=6),
        record_limit in 1..=8_u32,
        age_secs in 1..=3_u32,
        acts in prop::collection::vec(act(2_500, 7_200), 1..=80),
    ) {
        let config = settings(mode, true, record_limit, BIG_BYTES, age_secs);
        let opts = Opts { check_open: true, ..Opts::default() };
        let run = run_scenario(&config, &plans, &acts, &opts);
        healthy(&run)?;

        let files = landed(&run.fs);
        let by_key = files_by_key(&files, mode);
        for (key, list) in &by_key {
            for file in list {
                // Each file holds the Records of one key, and is named for it.
                for record in &file.records {
                    prop_assert_eq!(&batch_key(record, mode), key);
                }
                prop_assert!(check_batch_name(file, key).is_ok(), "{:?}", check_batch_name(file, key));
            }
        }
        // Across the key's files, its Records are in append order, none lost or repeated.
        let sent = sent_by_key(&run);
        prop_assert_eq!(by_key.len(), sent.len());
        for (key, list) in &by_key {
            let written: Vec<String> = list.iter().flat_map(|file| record_ids(file)).collect();
            prop_assert_eq!(&written, &sent[key]);
        }
    }
}

/// Requirements 1.13 and 1.15 by example: Sessions of one host share Batches named `T_G`
/// under per-host batching, and each Session has Batches named `T_G_S` under per-session.
#[test]
fn sessions_share_batches_per_host_and_not_per_session() {
    let plan = StreamPlan {
        kind: StreamKind::SessionLike,
        host: 0,
        len: 2,
        closes: true,
    };
    let acts: Vec<Act> = [0, 1, 0, 1].map(Act::Emit).to_vec();
    for mode in [SessionBatching::PerHost, SessionBatching::PerSession] {
        let config = settings(mode, true, 1_000, BIG_BYTES, 60);
        let run = run_scenario(&config, &[plan, plan], &acts, &Opts::default());
        healthy(&run).unwrap();
        let files = landed(&run.fs);
        let sessions: HashSet<GeneratedId> = files
            .iter()
            .flat_map(|file| file.records.iter().map(Record::session_id))
            .collect();
        assert_eq!(sessions.len(), 2);
        match mode {
            SessionBatching::PerHost => {
                // The shutdown lands one Batch that holds both Sessions' four Records.
                assert_eq!(files.len(), 1, "{files:?}");
                assert_eq!(files[0].records.len(), 4);
            }
            SessionBatching::PerSession => {
                // Each Session's close Record ends its Batch.
                assert_eq!(files.len(), 2, "{files:?}");
                assert!(files.iter().all(|file| file.records.len() == 2));
            }
        }
        for file in &files {
            check_batch_name(file, &batch_key(&file.records[0], mode)).unwrap();
        }
    }
}

// ---------------------------------------------------------------------------------------
// Property 13
// ---------------------------------------------------------------------------------------

struct OpenModel {
    count: u64,
    bytes: u64,
    opened_ms: u64,
    ids: Vec<String>,
}

/// The Batches that the triggers of Requirement 4 produce, per key, computed from the
/// scenario's events alone: the Element count, the serialized size, the age on the monotonic
/// clock, a closing Record, and batching being disabled, whichever comes first.
fn expected_batches(run: &Run, config: &SpoolConfig) -> HashMap<BatchKey, Vec<Vec<String>>> {
    let age_ms = u64::from(config.batch_age_limit_secs) * 1_000;
    let mut now = 0_u64;
    let mut open: HashMap<BatchKey, OpenModel> = HashMap::new();
    let mut done: HashMap<BatchKey, Vec<Vec<String>>> = HashMap::new();
    for event in &run.events {
        match event {
            Event::Tick(ms) => {
                now += ms;
                let aged: Vec<BatchKey> = open
                    .iter()
                    .filter(|(_, batch)| now - batch.opened_ms >= age_ms)
                    .map(|(key, _)| key.clone())
                    .collect();
                for key in aged {
                    let batch = open.remove(&key).unwrap();
                    done.entry(key).or_default().push(batch.ids);
                }
            }
            Event::Sent(index) => {
                let sent = &run.sent[*index];
                let batch = open.entry(sent.key.clone()).or_insert_with(|| OpenModel {
                    count: 0,
                    bytes: 0,
                    opened_ms: now,
                    ids: Vec::new(),
                });
                batch.count += 1;
                batch.bytes += sent.size;
                batch.ids.push(sent.id.clone());
                let finalize = !config.batching
                    || batch.count >= u64::from(config.batch_record_limit)
                    || batch.bytes >= config.batch_byte_limit
                    || sent.record.ends_batch_key(config.session_batching);
                if finalize {
                    let batch = open.remove(&sent.key).unwrap();
                    done.entry(sent.key.clone()).or_default().push(batch.ids);
                }
            }
        }
    }
    // The shutdown finalizes what is still open.
    for (key, batch) in open {
        done.entry(key).or_default().push(batch.ids);
    }
    done
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Property 13: the first trigger finalizes, and only then.
    #[test]
    fn the_first_trigger_finalizes_and_only_then(
        mode in mode(),
        batching in prop::bool::weighted(0.85),
        record_limit in 1..=6_u32,
        byte_limit in prop_oneof![1..=1_u64, 1..=900_u64, 1..=3_000_u64],
        age_secs in 1..=4_u32,
        plans in prop::collection::vec(stream_plan(), 1..=5),
        acts in prop::collection::vec(act(3_000, 60), 1..=70),
    ) {
        let config = settings(mode, batching, record_limit, byte_limit, age_secs);
        let run = run_scenario(&config, &plans, &acts, &Opts::default());
        healthy(&run)?;

        let expected = expected_batches(&run, &config);
        let files = landed(&run.fs);
        let by_key = files_by_key(&files, mode);
        prop_assert_eq!(by_key.len(), expected.len());
        for (key, batches) in &expected {
            let actual: Vec<Vec<String>> = by_key[key].iter().map(|file| record_ids(file)).collect();
            prop_assert_eq!(&actual, batches, "key {:?}", key);
        }
    }
}

/// Requirement 4 criterion 13 by example: an Element larger than the Batch_Byte_Limit is
/// written whole, in a Batch of its own.
#[test]
fn an_element_over_the_byte_limit_is_written_whole() {
    let plan = StreamPlan {
        kind: StreamKind::Ws,
        host: 0,
        len: 3,
        closes: false,
    };
    let acts: Vec<Act> = [0, 0, 0].map(Act::Emit).to_vec();
    let config = settings(SessionBatching::PerHost, true, 1_000, 1, 60);
    let run = run_scenario(&config, &[plan], &acts, &Opts::default());
    healthy(&run).unwrap();
    let files = landed(&run.fs);
    assert_eq!(files.len(), 3);
    for (file, sent) in files.iter().zip(&run.sent) {
        assert_eq!(record_ids(file), vec![sent.id.clone()]);
        let bytes = run.fs.contents(&spool().join(&file.rel)).unwrap();
        assert_eq!(u64::try_from(bytes.len()).unwrap(), sent.size);
        assert!(sent.size > config.batch_byte_limit);
    }
}

// ---------------------------------------------------------------------------------------
// Property 14
// ---------------------------------------------------------------------------------------

/// The age at which built-in journal rotation closes a Journal_File, in milliseconds.
const HOUR_MS: u64 = 3_600_000;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Property 14: a Batch finalizes when the monotonic time since its first Element reaches
    /// the Batch_Age_Limit, whatever the wall clock does.
    #[test]
    fn batch_age_ignores_the_wall_clock(
        age_secs in 1..=4_u32,
        records in 1..=3_usize,
        steps in prop::collection::vec(
            prop_oneof![
                (0..=1_500_u64).prop_map(Act::Tick),
                (-86_400..=86_400_i64).prop_map(Act::Wall),
            ],
            1..=30,
        ),
    ) {
        let config = settings(SessionBatching::PerHost, true, 1_000, BIG_BYTES, age_secs);
        let plan = StreamPlan { kind: StreamKind::Http, host: 0, len: records, closes: false };
        let mut acts: Vec<Act> = (0..records).map(Act::Emit).collect();
        acts.extend(steps.iter().cloned());
        let opts = Opts { snapshots: true, ..Opts::default() };
        let run = run_scenario(&config, &[plan], &acts, &opts);
        healthy(&run)?;

        // The Batch is open until the monotonic time passed reaches the limit, and a wall
        // jump moves that time by nothing.
        let mut elapsed_ms = 0_u64;
        for (i, act) in acts.iter().enumerate() {
            if let Act::Tick(ms) = act {
                elapsed_ms += ms;
            }
            let expected = usize::from(elapsed_ms >= u64::from(age_secs) * 1_000);
            prop_assert_eq!(run.snapshots[i], expected, "after act {} ({:?})", i, act);
        }
    }

    /// Property 14: built-in journal rotation by age fires after one hour of monotonic time,
    /// whatever the wall clock does.
    #[test]
    fn journal_rotation_ignores_the_wall_clock(
        steps in prop::collection::vec(
            prop_oneof![
                4 => Just(Act::Emit(0)),
                3 => prop_oneof![
                    Just(0_u64), Just(1_000), Just(1_799_000), Just(1_800_000),
                    Just(3_599_000), Just(3_600_000), Just(3_601_000), Just(7_200_000),
                ].prop_map(Act::Tick),
                2 => (-86_400..=86_400_i64).prop_map(Act::Wall),
            ],
            1..=40,
        ),
    ) {
        let config = settings(SessionBatching::PerHost, true, 1, BIG_BYTES, 60);
        let plan = StreamPlan { kind: StreamKind::Http, host: 0, len: 64, closes: false };
        let run = run_scenario(&config, &[plan], &steps, &Opts::default());
        healthy(&run)?;

        // Every Record lands at once and adds one Journal_Line. The first Journal_File was
        // created at monotonic time zero, and a file rotates before a line when it holds one
        // and is at least an hour old.
        let (mut mono_ms, mut created_ms, mut lines, mut files, mut landings) = (0, 0, 0, 1, 0);
        for step in &steps {
            match step {
                Act::Tick(ms) => mono_ms += ms,
                Act::Emit(_) => {
                    if lines >= 1 && mono_ms - created_ms >= HOUR_MS {
                        files += 1;
                        created_ms = mono_ms;
                        lines = 0;
                    }
                    lines += 1;
                    landings += 1;
                }
                Act::Wall(_) => {}
            }
        }
        let view = read_journal(&run.fs, spool());
        prop_assert_eq!(view.files.len(), files);
        prop_assert_eq!(view.lines().len(), landings);
    }
}

// ---------------------------------------------------------------------------------------
// Property 15
// ---------------------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Property 15: the Batch_Files of one connection list its Records in order.
    #[test]
    fn per_connection_files_list_records_in_order(
        plans in prop::collection::vec(connection_plan(), 1..=4),
        record_limit in 1..=3_u32,
        age_secs in 1..=3_u32,
        acts in prop::collection::vec(act(150_000, 3_600), 1..=90),
    ) {
        let mode = SessionBatching::PerSession;
        let config = settings(mode, true, record_limit, BIG_BYTES, age_secs);
        let run = run_scenario(&config, &plans, &acts, &Opts::default());
        healthy(&run)?;

        let files = landed(&run.fs);
        let by_key = files_by_key(&files, mode);
        let sent = sent_by_key(&run);
        let sequence_of: HashMap<&str, u64> = run
            .sent
            .iter()
            .map(|s| (s.id.as_str(), s.record.sequence().unwrap()))
            .collect();
        for (key, list) in &by_key {
            // Walk the Time_Buckets byte-wise, the names byte-wise, the Elements in order.
            let mut walk: Vec<&Landed> = list.clone();
            walk.sort_by(|a, b| a.rel.as_bytes().cmp(b.rel.as_bytes()));
            let sequences: Vec<u64> = walk
                .iter()
                .flat_map(|file| file.records.iter().map(|r| r.sequence().unwrap()))
                .collect();
            prop_assert!(
                sequences.windows(2).all(|pair| pair[0] < pair[1]),
                "{:?}: {:?}", key, sequences
            );
            // None is lost: the walk is exactly what was sent, in order.
            let expected: Vec<u64> = sent[key].iter().map(|id| sequence_of[id.as_str()]).collect();
            prop_assert_eq!(&sequences, &expected);
        }

        // Each key's renames are one after another, in the order its Batches were opened, and
        // so land in non-decreasing Time_Buckets.
        let key_of_name: HashMap<&str, (&BatchKey, u64, &str)> = by_key
            .iter()
            .flat_map(|(key, list)| {
                list.iter().map(move |file| {
                    let bucket = file.rel.rsplit_once('/').unwrap().0;
                    (file.name.as_str(), (key, file.records[0].sequence().unwrap(), bucket))
                })
            })
            .collect();
        let mut last: HashMap<&BatchKey, (u64, &str)> = HashMap::new();
        for call in &run.calls {
            let Some(to) = call.to.as_ref().filter(|_| call.op == Op::RenameNoReplace) else {
                continue;
            };
            let Some(name) = to.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some((key, first, bucket)) = key_of_name.get(name) else {
                continue;
            };
            if let Some((previous_first, previous_bucket)) = last.get(key) {
                prop_assert!(previous_first < first, "{}: opened out of order", name);
                prop_assert!(previous_bucket <= bucket, "{}: bucket went back", name);
            }
            last.insert(*key, (*first, *bucket));
        }
        prop_assert_eq!(last.len(), by_key.len());
    }
}

// ---------------------------------------------------------------------------------------
// Property 16
// ---------------------------------------------------------------------------------------

/// The tolerance of Requirement 4 criterion 9, in milliseconds.
const PLACEMENT_SLACK_MS: u64 = 1_000;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Property 16: with Port calls that take little time, each Element is in the Ready_Area
    /// within 1 second of the later of its age limit passing and its key's previous Batch
    /// finishing its rename.
    #[test]
    fn elements_are_placed_within_the_age_bound(
        mode in mode(),
        plans in prop::collection::vec(stream_plan(), 1..=3),
        record_limit in 1..=4_u32,
        age_secs in 1..=3_u32,
        // Up to about 35 Port calls per Batch_File, at most 3 ms each: well under 500 ms,
        // even with three keys landing in one step.
        latencies in prop::collection::vec(0..=3_u64, 1..=8),
        acts in prop::collection::vec(
            prop_oneof![
                6 => (0..64_usize).prop_map(Act::Emit),
                3 => (0..=6_000_u64).prop_map(Act::Tick),
            ],
            1..=60,
        ),
    ) {
        let config = settings(mode, true, record_limit, BIG_BYTES, age_secs);
        let opts = Opts { latencies, step_ms: 100, ..Opts::default() };
        let run = run_scenario(&config, &plans, &acts, &opts);
        healthy(&run)?;

        let appended: HashMap<&str, u64> =
            run.sent.iter().map(|s| (s.id.as_str(), s.appended_ms)).collect();
        let age_ms = u64::from(age_secs) * 1_000;
        let files = landed(&run.fs);
        for (key, list) in &files_by_key(&files, mode) {
            let mut previous_done = 0_u64;
            for file in list {
                let done = *run.renames.get(&file.name).expect("a rename was logged");
                for record in &file.records {
                    let id = record_identifier(record);
                    let aged = appended[id.as_str()] + age_ms;
                    prop_assert!(
                        done <= aged.max(previous_done) + PLACEMENT_SLACK_MS,
                        "{:?}: {} landed at {} ms, aged at {} ms, previous done at {} ms",
                        key, id, done, aged, previous_done
                    );
                }
                previous_done = done;
            }
        }
    }
}
