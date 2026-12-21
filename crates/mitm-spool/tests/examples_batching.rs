//! Example tests of batching: writing goes on without a Consumer, and each Element reaches
//! the Tmp_Area file when it is appended.
//!
//! **Validates: Requirements 2.9, 4.14**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::path::PathBuf;

use mitm_testkit::{Call, Op};
use support::crash::{check_journal_lines, files_under, spool};
use support::journal_reader::read_journal;
use support::workload::{Step, Workload, config, run};

/// Requirement 2 criterion 9: no Consumer runs, nothing is ever removed from the Ready_Area,
/// and the writer still lands every Batch_File and journals it.
#[test]
fn writes_continue_with_thousands_of_files_and_no_consumer() {
    // The in-memory run is quadratic in the file count, so the compressed pass is shorter.
    for (compression, files) in [(false, 2_000_usize), (true, 200)] {
        let mut steps: Vec<Step> = (0..files)
            .map(|i| Step::SessionClose { host: i % 3 })
            .collect();
        steps.push(Step::Shutdown);
        let workload = Workload {
            config: config(compression),
            steps,
        };
        let outcome = run(&workload, None);
        assert_eq!(outcome.start_error, None);
        assert!(!outcome.log.contains("ERROR"), "{}", outcome.log);

        // Each Record is its own Batch_File (batch_record_limit is 1 in `config`).
        let batch_files: Vec<String> = files_under(&outcome.fs, spool(), "ready")
            .into_iter()
            .filter(|path| path.contains("/session/"))
            .collect();
        assert_eq!(batch_files.len(), files, "compression={compression}");

        // The writer never removed anything from the Ready_Area.
        assert!(
            outcome
                .calls
                .iter()
                .all(|call| call.op != Op::RemoveFile || !is_ready(call)),
            "a Ready_Area file was removed"
        );

        check_journal_lines(&outcome.fs, spool()).unwrap();
        let view = read_journal(&outcome.fs, spool());
        assert_eq!(view.lines().len(), files);
        assert!(files_under(&outcome.fs, spool(), "tmp").is_empty());
    }
}

fn is_ready(call: &Call) -> bool {
    call.path.starts_with(spool().join("ready"))
}

/// Requirement 4 criterion 14: with a Batch that stays open, each Element is written to the
/// Batch's Tmp_Area file by `write_all` before the next Record is handled, so the open Batch
/// occupies the Tmp_Area and not memory.
#[test]
fn element_is_written_before_next_record() {
    const RECORDS: usize = 5;
    for compression in [false, true] {
        let mut settings = config(compression);
        settings.batch_record_limit = 1_000;
        let steps: Vec<Step> = (0..RECORDS)
            .map(|_| Step::SessionClose { host: 0 })
            .collect();

        let mut previous_calls: Vec<Call> = Vec::new();
        let mut previous_len = 0;
        for k in 1..=RECORDS {
            // The run ends after step k with no shutdown, so the Batch is still open.
            let workload = Workload {
                config: settings.clone(),
                steps: steps[..k].to_vec(),
            };
            let outcome = run(&workload, None);
            assert_eq!(outcome.start_error, None);
            assert!(!outcome.log.contains("ERROR"), "{}", outcome.log);

            let tmp_files = files_under(&outcome.fs, spool(), "tmp");
            let batch_tmp: Vec<&String> = tmp_files
                .iter()
                .filter(|path| path.starts_with("tmp/batch_"))
                .collect();
            assert_eq!(batch_tmp.len(), 1, "{tmp_files:?}");
            let batch_path: PathBuf = spool().join(batch_tmp[0]);

            // The call log of the shorter run is a prefix of this one, and the extra
            // Record added at least one `write_all` to the same Tmp_Area file.
            assert!(outcome.calls.starts_with(&previous_calls));
            let added = &outcome.calls[previous_calls.len()..];
            assert!(
                added
                    .iter()
                    .any(|call| call.op == Op::Write && call.path == batch_path),
                "k={k}: no write_all to {batch_path:?} in {added:?}"
            );

            // The bytes are in the file now, not held by the writer.
            let bytes = outcome.fs.contents(&batch_path).unwrap();
            assert!(bytes.len() > previous_len, "k={k}: the file did not grow");
            if !compression {
                let text = String::from_utf8_lossy(&bytes);
                assert_eq!(text.matches("session_close").count(), k, "{text}");
            }

            // Nothing of the open Batch is in the Ready_Area yet.
            assert!(files_under(&outcome.fs, spool(), "ready").is_empty());

            previous_len = bytes.len();
            previous_calls = outcome.calls;
        }
    }
}
