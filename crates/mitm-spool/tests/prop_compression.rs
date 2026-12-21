//! Property test of Batch_File compression.
//!
//! **Property 22: Compressed Batch_Files are one bounded zstd frame**
//!
//! **Validates: Requirements 6.1, 6.2, 6.3, 6.5**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use mitm_spool::SpoolConfig;
use mitm_spool::layout::{ReadyPath, parse_ready_path};
use mitm_testkit::MemFs;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;

use support::crash::{files_under, spool};
use support::workload::{self, HOSTS, INLINE_LIMIT, Step, Workload, run};

const CASES: u32 = 64;

/// The magic number of a zstd frame, little-endian (RFC 8878 section 3.1.1).
const MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// The largest window that Requirement 6 criterion 1 allows: 8 MiB.
const MAX_WINDOW: u64 = 8 * 1024 * 1024;

/// A body that is inline, spilled, repetitive, or random.
fn body() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        2 => prop::collection::vec(any::<u8>(), 0..=INLINE_LIMIT as usize),
        1 => prop::collection::vec(any::<u8>(), (INLINE_LIMIT as usize + 1)..=200),
        1 => (any::<u8>(), 0usize..=4_000).prop_map(|(byte, len)| vec![byte; len]),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => (0usize..HOSTS.len(), body())
            .prop_map(|(host, body)| Step::Exchange { host, body }),
        1 => (0usize..HOSTS.len()).prop_map(|host| Step::SessionClose { host }),
        1 => (0u64..130).prop_map(|secs| Step::Advance(Duration::from_secs(secs))),
    ]
}

/// A workload that ends with a Graceful_Shutdown, so every open Batch lands, with the given
/// compression setting.
fn workloads() -> impl Strategy<Value = (u32, Vec<Step>)> {
    (1u32..=5, prop::collection::vec(step(), 1..=8)).prop_map(|(limit, mut steps)| {
        // A Record first, so that at least one Batch_File lands.
        steps.insert(
            0,
            Step::Exchange {
                host: 0,
                body: b"seed".to_vec(),
            },
        );
        steps.push(Step::Shutdown);
        (limit, steps)
    })
}

fn workload_of(compression: bool, limit: u32, steps: &[Step]) -> Workload {
    Workload {
        config: SpoolConfig {
            batch_record_limit: limit,
            ..workload::config(compression)
        },
        steps: steps.to_vec(),
    }
}

/// The Batch_Files of the Ready_Area, keyed by file name, with their bytes.
fn batch_files(fs: &MemFs) -> BTreeMap<String, Vec<u8>> {
    files_under(fs, spool(), "ready")
        .into_iter()
        .filter(|path| matches!(parse_ready_path(path), Some(ReadyPath::Batch)))
        .map(|path| {
            let bytes = fs.contents(&spool().join(&path)).unwrap();
            (path, bytes)
        })
        .collect()
}

fn fail(message: String) -> TestCaseError {
    TestCaseError::fail(message)
}

/// Checks that `bytes` is exactly one non-skippable zstd frame with the content size omitted,
/// a window of at most 8 MiB, and no dictionary, by walking the frame header and blocks.
fn check_one_frame(name: &str, bytes: &[u8]) -> Result<(), TestCaseError> {
    if bytes.get(..4) != Some(&MAGIC[..]) {
        return Err(fail(format!("{name}: no frame magic number first")));
    }
    let descriptor = *bytes
        .get(4)
        .ok_or_else(|| fail(format!("{name}: truncated")))?;
    let content_size_flag = descriptor >> 6;
    let single_segment = descriptor & 0b0010_0000 != 0;
    let checksum = descriptor & 0b0000_0100 != 0;
    let dictionary_flag = descriptor & 0b0000_0011;
    prop_assert_eq!(dictionary_flag, 0, "{}: dictionary id present", name);
    prop_assert_eq!(content_size_flag, 0, "{}: content size present", name);
    prop_assert!(
        !single_segment,
        "{name}: single segment frame has no window descriptor"
    );
    let window = *bytes
        .get(5)
        .ok_or_else(|| fail(format!("{name}: truncated")))?;
    let log = 10 + u64::from(window >> 3);
    let base = 1u64 << log;
    let size = base + (base / 8) * u64::from(window & 7);
    prop_assert!(size <= MAX_WINDOW, "{}: window {} above 8 MiB", name, size);

    // Walk the blocks from the byte after the window descriptor.
    let mut at = 6usize;
    loop {
        let header = bytes
            .get(at..at + 3)
            .ok_or_else(|| fail(format!("{name}: truncated block header")))?;
        let value = u32::from(header[0]) | u32::from(header[1]) << 8 | u32::from(header[2]) << 16;
        let last = value & 1 != 0;
        let kind = (value >> 1) & 3;
        let block_size = (value >> 3) as usize;
        let content = match kind {
            0 | 2 => block_size,
            1 => 1,
            _ => return Err(fail(format!("{name}: reserved block type"))),
        };
        at += 3 + content;
        if last {
            break;
        }
    }
    if checksum {
        at += 4;
    }
    prop_assert_eq!(
        at,
        bytes.len(),
        "{}: the frame does not end at the last byte",
        name
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn compressed_batch_files_are_one_bounded_zstd_frame((limit, steps) in workloads()) {
        let plain = run(&workload_of(false, limit, &steps), None);
        let packed = run(&workload_of(true, limit, &steps), None);
        prop_assert!(plain.start_error.is_none() && packed.start_error.is_none());

        let plain_files = batch_files(&plain.fs);
        let packed_files = batch_files(&packed.fs);
        prop_assert!(!plain_files.is_empty());
        prop_assert_eq!(plain_files.len(), packed_files.len());

        // Requirement 6 criterion 3: uncompressed Batch_Files are named ".yaml".
        for name in plain_files.keys() {
            prop_assert!(name.ends_with(".yaml"), "{} is not .yaml", name);
        }

        let mut by_stem = BTreeMap::new();
        for (name, bytes) in &plain_files {
            by_stem.insert(name.strip_suffix(".yaml").unwrap().to_owned(), bytes);
        }
        for (name, bytes) in &packed_files {
            // Requirement 6 criterion 2: the ".yaml.zst" extension.
            let stem = name
                .strip_suffix(".yaml.zst")
                .ok_or_else(|| fail(format!("{name} is not .yaml.zst")))?;
            // Requirement 6 criterion 1: one bounded frame.
            check_one_frame(name, bytes)?;
            // Requirement 6 criterion 5: the round trip.
            let decoded = zstd::stream::decode_all(bytes.as_slice())
                .map_err(|error| fail(format!("{name}: {error}")))?;
            let expected = by_stem
                .get(stem)
                .ok_or_else(|| fail(format!("{name}: no uncompressed twin")))?;
            prop_assert_eq!(&decoded, *expected, "{}: decompressed bytes differ", name);
        }
    }
}
