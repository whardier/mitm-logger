//! Property 17: Graceful_Shutdown leaves nothing behind.
//!
//! Feature: mitm-logger-spool, Property 17. Each case starts a `SpoolWriter` over a `MemFs`,
//! appends a random mix of Records and clock moves with no wait between most of them (so
//! Records are still pending in the command queue and Batches are open when `shutdown` is
//! called), and optionally injects Port failures. After `shutdown` returns:
//!
//! - every Record that was sent has been appended: with no injected failure each one is in a
//!   Batch_File in the Ready_Area, and with injected failures the missing ones belong to a
//!   Batch that failed, which the log reports;
//! - every Batch_File in the Ready_Area is complete (it reads back through both YAML readers),
//!   and has exactly one Journal_Line, and every Journal_Line names a file that is present;
//! - the Tmp_Area holds no Staging_File.
//!
//! **Validates: Requirements 4.5, 7.7, 9.16**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use mitm_record::ids::{IdGenerator, RunId};
use mitm_record::payload::Payload;
use mitm_record::record::SessionBatching;
use mitm_spool::layout::{ReadyPath, is_staging_name, parse_ready_path};
use mitm_spool::{SpoolHandle, SpoolWriter};
use mitm_testkit::{MemFs, Op};
use proptest::prelude::*;

mod support;

use support::crash::{check_journal_lines, check_ready_area, files_under, spool};
use support::journal_reader::read_journal;
use support::log_capture::run_captured;
use support::workload::{self, HOSTS, INLINE_LIMIT};

const CASES: u32 = 96;

/// One action before the shutdown.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Exchange {
        host: usize,
        body: Vec<u8>,
    },
    SessionClose {
        host: usize,
    },
    Advance(u64),
    Rotate,
    /// Wait until the writer has processed every command sent so far.
    Settle,
}

fn action_strategy() -> impl Strategy<Value = Action> {
    prop_oneof![
        6 => (0usize..3, prop::collection::vec(any::<u8>(), 0..200))
            .prop_map(|(host, body)| Action::Exchange { host, body }),
        3 => (0usize..3).prop_map(|host| Action::SessionClose { host }),
        2 => (0u64..90).prop_map(Action::Advance),
        1 => Just(Action::Rotate),
        2 => Just(Action::Settle),
    ]
}

/// The Port operations that a failure is injected into. `RemoveFile` is left out: a Staging_File
/// that cannot be deleted is allowed to remain, which this property does not cover.
fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::CreateNew),
        Just(Op::Write),
        Just(Op::SyncAll),
        Just(Op::SyncDir),
        Just(Op::CreateDir),
        Just(Op::RenameNoReplace),
    ]
}

#[derive(Debug, Clone)]
struct Case {
    actions: Vec<Action>,
    compression: bool,
    per_session: bool,
    batching: bool,
    record_limit: u32,
    age_limit_secs: u32,
    byte_limit: u64,
    failures: Vec<(Op, usize)>,
}

fn case_strategy() -> impl Strategy<Value = Case> {
    (
        prop::collection::vec(action_strategy(), 0..40),
        any::<bool>(),
        any::<bool>(),
        prop::bool::weighted(0.85),
        1u32..60,
        1u32..120,
        prop_oneof![Just(512u64), Just(4_096), Just(67_108_864)],
        prop_oneof![
            3 => Just(Vec::new()),
            2 => prop::collection::vec((op_strategy(), 1usize..40), 1..3),
        ],
    )
        .prop_map(
            |(
                actions,
                compression,
                per_session,
                batching,
                record_limit,
                age_limit_secs,
                byte_limit,
                failures,
            )| Case {
                actions,
                compression,
                per_session,
                batching,
                record_limit,
                age_limit_secs,
                byte_limit,
                failures,
            },
        )
}

/// What a run left behind.
struct Run {
    fs: MemFs,
    start_error: Option<String>,
    sent: usize,
}

async fn spill(handle: &SpoolHandle<MemFs>, body: &[u8]) -> Option<Payload> {
    let mut file = handle.create_spill().await.ok()?;
    let (head, tail) = body.split_at(body.len() / 2);
    if file.write_all(head).await.is_err() || file.write_all(tail).await.is_err() {
        file.discard().await;
        return None;
    }
    file.finish().await.ok()
}

async fn drive(case: Case) -> Run {
    let fs = MemFs::new();
    for (op, nth) in &case.failures {
        fs.fail_on(*op, *nth);
    }
    let clock = workload::new_clock();
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(1)));
    let mut config = workload::config(case.compression);
    config.batching = case.batching;
    config.batch_record_limit = case.record_limit;
    config.batch_age_limit_secs = case.age_limit_secs;
    config.batch_byte_limit = case.byte_limit;
    config.session_batching = if case.per_session {
        SessionBatching::PerSession
    } else {
        SessionBatching::PerHost
    };
    let mut run = Run {
        fs: fs.clone(),
        start_error: None,
        sent: 0,
    };
    let started = SpoolWriter::start(
        Arc::new(fs.clone()),
        Arc::new(clock.clone()),
        Some(config),
        Arc::clone(&ids),
        workload::FIRST_PID,
    )
    .await;
    let handle = match started {
        Ok(Some(handle)) => handle,
        Ok(None) => return run,
        Err(error) => {
            run.start_error = Some(error.to_string());
            return run;
        }
    };
    for action in &case.actions {
        match action {
            Action::Exchange { host, body } => {
                let big = u64::try_from(body.len()).unwrap_or(u64::MAX) > INLINE_LIMIT;
                let payload = if big {
                    match spill(&handle, body).await {
                        Some(payload) => payload,
                        None => continue,
                    }
                } else {
                    Payload::inline(body)
                };
                let host = mitm_ports::NormalizedHost::from_normalized(
                    HOSTS[*host % HOSTS.len()].as_bytes().to_vec(),
                );
                handle.append(workload::exchange(&ids, &clock, host, payload));
                run.sent += 1;
            }
            Action::SessionClose { host } => {
                let host = mitm_ports::NormalizedHost::from_normalized(
                    HOSTS[*host % HOSTS.len()].as_bytes().to_vec(),
                );
                handle.append(workload::session_close(&ids, &clock, host));
                run.sent += 1;
            }
            Action::Advance(secs) => clock.advance(Duration::from_secs(*secs)),
            Action::Rotate => handle.rotate_journal(),
            Action::Settle => {
                handle.flush_for_test().await;
                for _ in 0..16 {
                    tokio::task::yield_now().await;
                }
            }
        }
    }
    handle.shutdown().await;
    run
}

fn check(case: Case) -> Result<(), TestCaseError> {
    let injected = !case.failures.is_empty();
    let (run, log) = run_captured(drive(case));
    if run.start_error.is_some() {
        // An injected failure hit startup, which is not a shutdown. Nothing was appended.
        prop_assert!(
            injected,
            "startup failed without an injection: {:?}",
            run.start_error
        );
        return Ok(());
    }
    let fs = &run.fs;
    let spool = spool();
    let report = check_ready_area(fs, spool).map_err(TestCaseError::fail)?;

    // Every Record is appended.
    if !injected {
        prop_assert_eq!(report.records.len(), run.sent, "{}", log);
        prop_assert!(!log.contains("batch failed"), "{}", log);
    } else {
        prop_assert!(report.records.len() <= run.sent);
        if report.records.len() < run.sent {
            // A Record that is not in the Ready_Area was in a Batch that failed.
            prop_assert!(
                log.contains("batch failed") || log.contains("record dropped"),
                "{} of {} Records landed and no failure was logged\n{}",
                report.records.len(),
                run.sent,
                log
            );
        }
    }

    // Every landed Batch_File has exactly one Journal_Line, and every line names a file.
    let landed: BTreeSet<String> = report.batch_files.iter().cloned().collect();
    let lines = read_journal(fs, spool).lines();
    let journaled: BTreeSet<String> = lines.iter().cloned().collect();
    prop_assert_eq!(
        lines.len(),
        journaled.len(),
        "a duplicate Journal_Line\n{}",
        log
    );
    prop_assert_eq!(&landed, &journaled, "{}", log);
    check_journal_lines(fs, spool).map_err(TestCaseError::fail)?;
    for line in &lines {
        prop_assert!(matches!(parse_ready_path(line), Some(ReadyPath::Batch)));
    }

    // No Staging_File of the run remains.
    let staging: Vec<String> = files_under(fs, spool, "tmp")
        .into_iter()
        .filter(|path| path.rsplit('/').next().is_some_and(is_staging_name))
        .collect();
    prop_assert!(
        staging.is_empty(),
        "Staging_Files remain: {:?}\n{}",
        staging,
        log
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// **Property 17: Graceful_Shutdown leaves nothing behind**
    ///
    /// **Validates: Requirements 4.5, 7.7, 9.16**
    #[test]
    fn graceful_shutdown_leaves_nothing_behind(case in case_strategy()) {
        check(case)?;
    }
}

/// Control: with open Batches and pending Records and no failure, shutdown lands them all.
#[test]
fn shutdown_lands_open_batches_and_pending_records() {
    let case = Case {
        actions: vec![
            Action::Exchange {
                host: 0,
                body: vec![7; 150],
            },
            Action::SessionClose { host: 1 },
            Action::Exchange {
                host: 0,
                body: b"x".to_vec(),
            },
        ],
        compression: true,
        per_session: false,
        batching: true,
        record_limit: 50,
        age_limit_secs: 100,
        byte_limit: 67_108_864,
        failures: Vec::new(),
    };
    let (run, log) = run_captured(drive(case));
    let report = check_ready_area(&run.fs, spool()).expect("a valid Ready_Area");
    assert_eq!(report.records.len(), 3, "{log}");
    assert_eq!(report.batch_files.len(), 2, "{log}");
    assert_eq!(read_journal(&run.fs, spool()).lines().len(), 2, "{log}");
}
