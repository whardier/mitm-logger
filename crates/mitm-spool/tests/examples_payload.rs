//! Example tests of Payload_Files: a payload many times the Inline_Payload_Limit, and a
//! Consumer removing landed files while the writer keeps going.
//!
//! **Validates: Requirements 8.1, 8.4, 8.10, 11.5**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::sync::Arc;

use mitm_ports::FileSystem;
use mitm_record::ids::{IdGenerator, RunId};
use mitm_record::payload::Payload;
use mitm_record::record::Record;
use mitm_spool::{SpoolHandle, SpoolWriter};
use mitm_testkit::MemFs;
use support::crash::{check_ready_area, files_under, spool};
use support::decode::YamlTree;
use support::journal_reader::read_journal;
use support::log_capture::run_captured;
use support::workload::{
    FIRST_PID, HOSTS, INLINE_LIMIT, Step, Workload, config, exchange, new_clock, run,
};
use support::yaml12_strict::parse_stream;

fn body(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 253).unwrap()).collect()
}

/// Every mapping in `tree` whose `encoding` entry is `"file"`.
fn file_payloads<'a>(tree: &'a YamlTree, found: &mut Vec<&'a [(String, YamlTree)]>) {
    match tree {
        YamlTree::Map(entries) => {
            if entries
                .iter()
                .any(|(key, value)| key == "encoding" && *value == YamlTree::Str("file".into()))
            {
                found.push(entries);
            }
            for (_, value) in entries {
                file_payloads(value, found);
            }
        }
        YamlTree::Seq(items) => items.iter().for_each(|item| file_payloads(item, found)),
        YamlTree::Str(_) | YamlTree::Int(_) | YamlTree::Bool(_) => {}
    }
}

fn entry<'a>(entries: &'a [(String, YamlTree)], name: &str) -> &'a YamlTree {
    &entries.iter().find(|(key, _)| key == name).unwrap().1
}

#[test]
fn payload_many_times_the_limit() {
    // 5000 times the Inline_Payload_Limit, so far more than one write buffer.
    let len = usize::try_from(INLINE_LIMIT).unwrap() * 5000 + 7;
    for compression in [false, true] {
        let sent = body(len);
        let workload = Workload {
            config: config(compression),
            steps: vec![
                Step::Exchange {
                    host: 0,
                    body: sent.clone(),
                },
                Step::Shutdown,
            ],
        };
        let outcome = run(&workload, None);
        assert_eq!(outcome.start_error, None);
        assert!(!outcome.log.contains("ERROR"), "{}", outcome.log);

        // Exactly one Payload_File, in the Payload_Directory of the host, with the bytes sent.
        let report = check_ready_area(&outcome.fs, spool()).unwrap();
        assert_eq!(report.payload_files.len(), 1, "{report:?}");
        assert_eq!(report.batch_files.len(), 1, "{report:?}");
        let payload_path = &report.payload_files[0];
        assert!(
            payload_path.starts_with(&format!("ready/{}/payload/", HOSTS[0])),
            "{payload_path}"
        );
        assert!(payload_path.ends_with(".bin"), "{payload_path}");
        let stored = outcome.fs.contents(&spool().join(payload_path)).unwrap();
        assert_eq!(stored.len(), len);
        assert!(stored == sent, "Payload_File differs from the bytes sent");

        // The Element holds label `file`, the relative path, and the length, nothing inline.
        let batch_path = &report.batch_files[0];
        assert_eq!(batch_path.ends_with(".zst"), compression, "{batch_path}");
        let raw = outcome.fs.contents(&spool().join(batch_path)).unwrap();
        let plain = if compression {
            zstd::stream::decode_all(raw.as_slice()).unwrap()
        } else {
            raw
        };
        let trees = parse_stream(&plain).unwrap();
        assert_eq!(trees.len(), 1);
        let mut found = Vec::new();
        file_payloads(&trees[0], &mut found);
        assert_eq!(found.len(), 1, "{trees:?}");
        assert_eq!(
            entry(found[0], "path"),
            &YamlTree::Str(payload_path.clone())
        );
        assert_eq!(
            entry(found[0], "length"),
            &YamlTree::Int(u64::try_from(len).unwrap())
        );
        assert!(found[0].iter().all(|(key, _)| key != "data"));

        // The decoded Record agrees.
        let lengths: Vec<u64> = report
            .records
            .iter()
            .filter_map(|record| match record {
                Record::HttpExchange(e) => Some(e.request_body.payload.clone()),
                _ => None,
            })
            .map(|payload| match payload {
                Payload::Spilled { len, .. } => len,
                other => other.len(),
            })
            .collect();
        assert_eq!(lengths, vec![u64::try_from(len).unwrap()]);
        assert!(files_under(&outcome.fs, spool(), "tmp").is_empty());
    }
}

/// Writes `data` to a new Spill_File and returns its payload.
async fn spill(handle: &SpoolHandle<MemFs>, data: &[u8]) -> Payload {
    let mut file = handle.create_spill().await.unwrap();
    for chunk in data.chunks(97) {
        file.write_all(chunk).await.unwrap();
    }
    file.finish().await.unwrap()
}

/// Runs a spilled, a removal of everything in the Ready_Area, a second spilled, a small
/// Record, and a shutdown, with Batches of `limit` Records.
fn removal_run(limit: u32) -> (MemFs, String, Vec<u8>) {
    let mut cfg = config(false);
    cfg.batch_record_limit = limit;
    let first = body(300);
    let second = body(500);
    let fs = MemFs::new();
    let (second_len, log) = run_captured({
        let fs = fs.clone();
        let second = second.clone();
        async move {
            let clock = new_clock();
            let ids = Arc::new(IdGenerator::new(RunId::from_u128(1)));
            let handle = SpoolWriter::start(
                Arc::new(fs.clone()),
                Arc::new(clock.clone()),
                Some(cfg),
                Arc::clone(&ids),
                FIRST_PID,
            )
            .await
            .unwrap()
            .unwrap();
            let host = || mitm_ports::NormalizedHost::from_normalized(HOSTS[0].as_bytes().to_vec());

            let payload = spill(&handle, &first).await;
            handle.append(exchange(&ids, &clock, host(), payload));
            handle.flush_for_test().await;

            // The Consumer removes every Payload_File and Batch_File that is there.
            for relative in files_under(&fs, spool(), "ready") {
                fs.remove_file(&spool().join(relative)).await.unwrap();
            }

            let payload = spill(&handle, &second).await;
            handle.append(exchange(&ids, &clock, host(), payload));
            handle.flush_for_test().await;
            handle.append(exchange(&ids, &clock, host(), Payload::inline(b"small")));
            handle.flush_for_test().await;
            handle.shutdown().await;
            second.len()
        }
    });
    assert_eq!(second_len, second.len());
    (fs, log, second)
}

#[test]
fn external_removal_does_not_stop_writing() {
    // Limit 1: the first Batch has landed when the Consumer removes it and its Payload_File.
    // Limit 2: the first Batch is still open, so only its Payload_File is removed, and the
    // Batch that lands afterwards references a file that is gone.
    for (limit, journal_lines) in [(1, 3), (2, 2)] {
        let (fs, log, second) = removal_run(limit);
        assert!(!log.contains("ERROR"), "limit {limit}: {log}");
        assert!(!log.contains("WARN"), "limit {limit}: {log}");

        let ready = files_under(&fs, spool(), "ready");
        let payloads: Vec<&String> = ready.iter().filter(|p| p.ends_with(".bin")).collect();
        let batches: Vec<&String> = ready.iter().filter(|p| !p.ends_with(".bin")).collect();
        assert_eq!(payloads.len(), 1, "limit {limit}: {ready:?}");
        assert_eq!(batches.len(), 2, "limit {limit}: {ready:?}");
        assert_eq!(
            fs.contents(&spool().join(payloads[0])),
            Some(second),
            "limit {limit}"
        );
        assert!(files_under(&fs, spool(), "tmp").is_empty(), "limit {limit}");
        assert_eq!(
            read_journal(&fs, spool()).lines().len(),
            journal_lines,
            "limit {limit}"
        );
    }
}
