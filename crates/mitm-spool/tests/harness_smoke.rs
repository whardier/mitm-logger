//! Smoke tests of the test harness in `tests/support/`: a spilled payload end to end through
//! the dispatcher, the journal reader, the log capture, and a small kill-point sweep.
//!
//! **Validates: Requirements 11.1, 11.3, 11.4, 11.9**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use mitm_record::payload::Payload;
use mitm_record::record::Record;
use mitm_testkit::CrashKind;
use support::crash::{
    check_journal_lines, check_ready_area, files_under, for_each_kill_point, restart, spool,
};
use support::journal_reader::read_journal;
use support::log_capture::run_captured;
use support::workload::{Step, Workload, config, run};

fn body(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

#[test]
fn log_capture_collects_events_from_spawned_tasks() {
    let ((), text) = run_captured(async {
        tokio::spawn(async { tracing::warn!("from a task") })
            .await
            .unwrap();
    });
    assert!(text.contains("from a task"), "{text}");
}

#[test]
fn spilled_payload_lands_as_a_payload_file() {
    for compression in [false, true] {
        let spilled = body(300);
        let workload = Workload {
            config: config(compression),
            steps: vec![
                Step::Exchange {
                    host: 0,
                    body: spilled.clone(),
                },
                Step::Exchange {
                    host: 0,
                    body: b"small".to_vec(),
                },
                Step::Shutdown,
            ],
        };
        let outcome = run(&workload, None);
        assert_eq!(outcome.start_error, None);
        assert!(!outcome.log.contains("ERROR"), "{}", outcome.log);

        let report = check_ready_area(&outcome.fs, spool()).unwrap();
        assert_eq!(report.batch_files.len(), 2);
        assert_eq!(report.payload_files.len(), 1);
        let payload_path = spool().join(&report.payload_files[0]);
        assert_eq!(outcome.fs.contents(&payload_path), Some(spilled.clone()));
        assert_eq!(outcome.fs.mode(&payload_path), Some(0o600));

        let lengths: Vec<u64> = report
            .records
            .iter()
            .filter_map(|record| match record {
                Record::HttpExchange(exchange) => Some(exchange.request_body.payload.clone()),
                _ => None,
            })
            .map(|payload| match payload {
                Payload::Spilled { len, .. } => len,
                other => other.len(),
            })
            .collect();
        assert!(lengths.contains(&300), "{lengths:?}");
        assert!(lengths.contains(&5), "{lengths:?}");

        check_journal_lines(&outcome.fs, spool()).unwrap();
        let view = read_journal(&outcome.fs, spool());
        assert_eq!(view.lines().len(), 2);
        assert!(files_under(&outcome.fs, spool(), "tmp").is_empty());
    }
}

#[test]
fn journal_reader_applies_the_finality_rule() {
    let workload = Workload {
        config: config(false),
        steps: vec![
            Step::SessionClose { host: 0 },
            Step::RenameJournal,
            Step::SessionClose { host: 1 },
            Step::RotateJournal,
            Step::SessionClose { host: 2 },
            Step::Shutdown,
        ],
    };
    let outcome = run(&workload, None);
    let view = read_journal(&outcome.fs, spool());
    assert_eq!(view.files.len(), 2, "{view:?}");
    let renamed = &view.files[0];
    assert!(renamed.name.ends_with(".log.1"), "{}", renamed.name);
    assert!(renamed.is_final);
    assert_eq!(renamed.lines.len(), 2, "the renamed file keeps receiving");
    let newest = view.newest().unwrap();
    assert!(!newest.is_final);
    assert_eq!(newest.lines.len(), 1);
    assert!(renamed.stamp < newest.stamp);
    assert!(newest.fragment.is_empty());
}

#[test]
fn kill_sweep_leaves_a_valid_ready_area_and_restart_recovers() {
    let workload = Workload {
        config: config(true),
        steps: vec![
            Step::Exchange {
                host: 0,
                body: body(200),
            },
            Step::RotateJournal,
            Step::SessionClose { host: 1 },
            Step::Shutdown,
        ],
    };
    for kind in [CrashKind::Process, CrashKind::PowerLoss] {
        let mut points = 0;
        for_each_kill_point(&workload, kind, |n, outcome, image| {
            points += 1;
            check_ready_area(&image, spool()).unwrap_or_else(|e| panic!("{kind:?} n={n}: {e}"));
            // Every line named a present file when it was appended (Requirement 9 criterion 5).
            check_journal_lines(&image, spool()).unwrap_or_else(|e| panic!("{kind:?} n={n}: {e}"));
            let before = read_journal(&image, spool()).lines();
            let ready_before = files_under(&image, spool(), "ready");
            let again = restart(image.clone(), outcome, &workload);
            assert_eq!(again.start_error, None, "{kind:?} n={n}");
            check_ready_area(&image, spool()).unwrap_or_else(|e| panic!("{kind:?} n={n}: {e}"));
            // The collection removes a file whose Landing_Manifest outlived its Journal_Line,
            // so a line may name a missing file after a restart, but nothing new appears.
            let ready_after = files_under(&image, spool(), "ready");
            assert!(ready_after.iter().all(|path| ready_before.contains(path)));
            assert!(
                files_under(&image, spool(), "tmp").is_empty(),
                "{kind:?} n={n}: staging files remain"
            );
            let after = read_journal(&image, spool());
            assert_eq!(&after.lines()[..before.len()], before.as_slice());
        });
        assert!(points > 10, "{kind:?}: only {points} kill points");
    }
}
