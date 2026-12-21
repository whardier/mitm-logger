//! Smoke test of the Spool_Writer on a multi-thread runtime.
//!
//! The property tests drive the writer on a `current_thread` runtime. This test runs one mixed
//! workload from several concurrent tasks on worker threads and checks the tree invariants of
//! the example tests: every Record lands once, every Batch_File has one Journal_Line, no
//! Staging_File remains after a Graceful_Shutdown, and no task panics or logs a warning.
//!
//! **Validates: Requirements 4.1, 4.7**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::collections::BTreeSet;
use std::sync::Arc;

use mitm_ports::NormalizedHost;
use mitm_record::ids::{IdGenerator, RunId};
use mitm_record::payload::Payload;
use mitm_record::record::{Record, record_identifier};
use mitm_spool::{SpoolHandle, SpoolWriter};
use mitm_testkit::{FakeClock, MemFs};
use support::crash::{check_journal_lines, check_ready_area, files_under, spool};
use support::journal_reader::read_journal;
use support::log_capture::LogBuffer;
use support::workload::{
    FIRST_PID, HOSTS, INLINE_LIMIT, config, exchange, new_clock, session_close,
};
use tracing::Level;

const TASKS: usize = 8;
const RECORDS_PER_TASK: usize = 12;
const WORKER_THREADS: usize = 4;
/// Batches of three Records, so a Batch is shared by several appending tasks and a partial
/// Batch is left open for the shutdown to land.
const BATCH_RECORD_LIMIT: u32 = 3;

/// Writes `body` to a new Spill_File in two writes and returns its payload.
async fn spill(handle: &SpoolHandle<MemFs>, body: &[u8]) -> Payload {
    let mut file = handle.create_spill().await.expect("create_spill");
    let (head, tail) = body.split_at(body.len() / 2);
    file.write_all(head).await.expect("first write");
    file.write_all(tail).await.expect("second write");
    file.finish().await.expect("finish")
}

/// One appending task: a mix of session closes, inline exchanges, and spilled exchanges over
/// every host. Returns the Records it appended.
async fn append_task(
    task: usize,
    handle: SpoolHandle<MemFs>,
    ids: Arc<IdGenerator>,
    clock: FakeClock,
) -> Vec<Record> {
    let mut sent = Vec::new();
    for n in 0..RECORDS_PER_TASK {
        let host = NormalizedHost::from_normalized(HOSTS[(task + n) % HOSTS.len()].as_bytes());
        let record = match n % 3 {
            0 => session_close(&ids, &clock, host),
            1 => exchange(&ids, &clock, host, Payload::inline(b"small")),
            _ => {
                let size = usize::try_from(INLINE_LIMIT).unwrap() + 16 + task;
                let body = vec![u8::try_from(task).unwrap(); size];
                let payload = spill(&handle, &body).await;
                exchange(&ids, &clock, host, payload)
            }
        };
        sent.push(record.clone());
        handle.append(record);
        // Let the other tasks interleave their appends with this one.
        tokio::task::yield_now().await;
    }
    sent
}

#[test]
fn concurrent_appends_on_a_multi_thread_runtime_all_land() {
    // The writer's tasks run on worker threads, so the subscriber must be global.
    let buffer = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .with_max_level(Level::TRACE)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .build()
        .expect("a multi_thread runtime");

    let fs = MemFs::new();
    let clock = new_clock();
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(1)));
    let mut settings = config(false);
    settings.batch_record_limit = BATCH_RECORD_LIMIT;

    let sent: Vec<Record> = runtime.block_on({
        let fs = fs.clone();
        let clock = clock.clone();
        let ids = Arc::clone(&ids);
        async move {
            let handle = SpoolWriter::start(
                Arc::new(fs),
                Arc::new(clock.clone()),
                Some(settings),
                Arc::clone(&ids),
                FIRST_PID,
            )
            .await
            .expect("startup")
            .expect("the spool is enabled");

            let tasks: Vec<_> = (0..TASKS)
                .map(|task| {
                    tokio::spawn(append_task(
                        task,
                        handle.clone(),
                        Arc::clone(&ids),
                        clock.clone(),
                    ))
                })
                .collect();
            let mut sent = Vec::new();
            for task in tasks {
                // A panic in an appending task or in the writer surfaces here or below.
                sent.extend(task.await.expect("an appending task panicked"));
            }
            handle.shutdown().await;
            sent
        }
    });
    drop(runtime);

    let log = buffer.text();
    assert!(!log.contains("ERROR"), "{log}");
    assert!(!log.contains("WARN"), "{log}");
    assert!(!log.contains("panicked"), "{log}");
    assert_eq!(sent.len(), TASKS * RECORDS_PER_TASK);

    // Every Record landed exactly once, and every Batch_File and Payload_File is complete.
    let report = check_ready_area(&fs, spool()).expect("a complete Ready_Area");
    let landed: Vec<String> = report.records.iter().map(record_identifier).collect();
    let landed_set: BTreeSet<&String> = landed.iter().collect();
    assert_eq!(landed_set.len(), landed.len(), "a Record landed twice");
    let sent_ids: BTreeSet<String> = sent.iter().map(record_identifier).collect();
    assert_eq!(
        sent_ids.len(),
        sent.len(),
        "the Record identifiers are unique"
    );
    assert_eq!(
        landed_set
            .iter()
            .map(|id| id.as_str())
            .collect::<BTreeSet<_>>(),
        sent_ids.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        "the landed Records are exactly the appended Records"
    );
    // Records with `n % 3 == 2` carry a spilled payload; `RECORDS_PER_TASK` is a multiple of 3.
    assert_eq!(
        report.payload_files.len(),
        TASKS * (RECORDS_PER_TASK / 3),
        "every spilled payload is one Payload_File"
    );

    // One Journal_Line per Batch_File, each naming a file that is present.
    check_journal_lines(&fs, spool()).expect("journal lines name present files");
    let mut lines = read_journal(&fs, spool()).lines();
    lines.sort();
    let mut batch_files = report.batch_files.clone();
    batch_files.sort();
    assert_eq!(
        lines, batch_files,
        "exactly one Journal_Line per Batch_File"
    );

    // The Tmp_Area holds nothing after a Graceful_Shutdown.
    assert_eq!(files_under(&fs, spool(), "tmp"), Vec::<String>::new());
}
