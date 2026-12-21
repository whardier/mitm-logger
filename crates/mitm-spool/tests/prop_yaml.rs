//! Property tests of the YAML emitter's output.
//!
//! **Property 19: The emitter writes only the allowed YAML**
//!
//! **Validates: Requirements 5.1, 5.3, 5.4, 5.5, 5.13**
//!
//! **Property 20: Records round-trip through their Elements**
//!
//! **Validates: Requirements 5.2, 5.6, 5.7, 5.9, 5.11, 5.12, 8.1, 8.4**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use mitm_record::http::InterimResponse;
use mitm_record::ids::IdGenerator;
use mitm_record::ids::RunId;
use mitm_record::payload::Payload;
use mitm_record::record::{Record, RecordKind, record_identifier};
use mitm_spool::{SpoolWriter, parse_ready_path};
use mitm_testkit::MemFs;
use support::crash::{check_ready_area, files_under, spool};
use support::decode::SpillFile;
use support::log_capture::run_captured;
use support::records::{Synthetic, http_exchange, yaml_special_headers};
use support::workload::{FIRST_PID, INLINE_LIMIT, config, new_clock};

use mitm_spool::element::{PayloadContext, to_node};
use mitm_spool::layout::host_dir_name;
use mitm_spool::yaml::scalar::escape;
use mitm_spool::yaml::write_document;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use support::decode::YamlTree;
use support::records::any_records;
use support::{yaml12_saphyr, yaml12_strict};

const CASES: u32 = 256;

/// The Inline_Payload_Limit of the generated Records: small, so large payloads stay cheap.
const LIMIT: usize = 64;

/// The largest integer that an Element may hold (Requirement 5 criterion 5).
const MAX_INT: u64 = 9_007_199_254_740_991;

/// The plain-key exclusion list of Requirement 5 criterion 5.
const EXCLUDED_KEYS: [&str; 9] = ["y", "n", "yes", "no", "on", "off", "true", "false", "null"];

/// True for a character that Requirement 5 criterion 4 requires to be written as an escape.
fn must_escape(c: char) -> bool {
    matches!(
        c,
        '"' | '\\'
            | '\u{0}'..='\u{1F}'
            | '\u{7F}'..='\u{9F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{FEFF}'
            | '\u{FFFE}'
            | '\u{FFFF}'
    )
}

/// Checks a double-quoted scalar at the start of `text`, and returns the byte length through the
/// closing quote. Every character of the table is an escape, and only the allowed escapes occur.
fn quoted(text: &str) -> Result<usize, String> {
    let mut chars = text.char_indices();
    if chars.next().map(|(_, c)| c) != Some('"') {
        return Err("not a double-quoted scalar".into());
    }
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Ok(at + 1),
            '\\' => {
                let Some((_, e)) = chars.next() else {
                    return Err("dangling backslash".into());
                };
                let digits = match e {
                    '"' | '\\' | '0' | 'a' | 'b' | 't' | 'n' | 'v' | 'f' | 'r' | 'e' | 'N'
                    | 'L' | 'P' => 0,
                    'x' => 2,
                    'u' => 4,
                    other => return Err(format!("escape \\{other} is not allowed")),
                };
                for _ in 0..digits {
                    match chars.next() {
                        Some((_, h)) if h.is_ascii_hexdigit() => {}
                        _ => return Err("bad hexadecimal escape".into()),
                    }
                }
            }
            c if must_escape(c) => return Err(format!("U+{:04X} written literally", u32::from(c))),
            _ => {}
        }
    }
    Err("unterminated string".into())
}

/// Checks a plain key: 1 to 64 characters of `[a-z0-9_]`, starting with a letter, not excluded.
fn plain_key(key: &str) -> Result<(), String> {
    let ok = !key.is_empty()
        && key.len() <= 64
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !EXCLUDED_KEYS.contains(&key);
    if ok {
        Ok(())
    } else {
        Err(format!("plain key {key:?} is not allowed"))
    }
}

/// Checks a scalar value: a quoted string, `true`, `false`, `[]`, or an in-range plain integer.
fn scalar(text: &str) -> Result<(), String> {
    if text.starts_with('"') {
        let end = quoted(text)?;
        return if end == text.len() {
            Ok(())
        } else {
            Err("text after the closing quote".into())
        };
    }
    if matches!(text, "true" | "false" | "[]") {
        return Ok(());
    }
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let no_zero = text == "0" || !text.starts_with('0');
    let in_range = text.parse::<u64>().is_ok_and(|n| n <= MAX_INT);
    if digits && no_zero && in_range {
        Ok(())
    } else {
        Err(format!("scalar {text:?} is not allowed"))
    }
}

/// Checks one line below a `---` line: indentation by spaces, optional `- ` item markers, then a
/// scalar item, a bare `-`, or a key with its value.
fn check_line(line: &str) -> Result<(), String> {
    let mut rest = line.trim_start_matches(' ');
    let indent = line.len() - rest.len();
    if !indent.is_multiple_of(2) {
        return Err("odd indentation".into());
    }
    if rest == "-" {
        return Ok(());
    }
    if let Some(after) = rest.strip_prefix("- ") {
        rest = after;
    }
    if rest.starts_with('"') {
        let end = quoted(rest)?;
        let Some(after_key) = rest.get(end..) else {
            return Err("bad key".into());
        };
        if after_key.is_empty() {
            return Ok(());
        }
        let Some(value) = after_key.strip_prefix(':') else {
            return Err("text after a quoted string".into());
        };
        return key_value(value);
    }
    // A plain key never holds a colon, and a plain scalar never does either.
    match rest.split_once(':') {
        Some((key, value)) => {
            plain_key(key)?;
            key_value(value)
        }
        None => scalar(rest),
    }
}

/// Checks the text after the colon of a key: nothing (a nested block), or a space and a scalar.
fn key_value(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Ok(());
    }
    match value.strip_prefix(' ') {
        Some(text) => scalar(text),
        None => Err("no space after the colon".into()),
    }
}

/// Checks that no mapping in the tree repeats a key and every key is 1 to 64 characters.
fn check_keys(tree: &YamlTree) -> Result<(), String> {
    match tree {
        YamlTree::Map(entries) => {
            for (index, (key, value)) in entries.iter().enumerate() {
                let length = key.chars().count();
                if !(1..=64).contains(&length) {
                    return Err(format!("key {key:?} has {length} characters"));
                }
                if entries[..index].iter().any(|(other, _)| other == key) {
                    return Err(format!("key {key:?} is repeated"));
                }
                check_keys(value)?;
            }
            Ok(())
        }
        YamlTree::Seq(items) => items.iter().try_for_each(check_keys),
        YamlTree::Int(n) if *n > MAX_INT => Err(format!("integer {n} is out of range")),
        _ => Ok(()),
    }
}

/// Checks the whole stream against Property 19, for `count` Elements.
fn check_stream(bytes: &[u8], count: usize) -> Result<(), String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("byte order mark".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|e| format!("not UTF-8: {e}"))?;
    if !text.is_empty() && !text.ends_with('\n') {
        return Err("last line has no line feed".into());
    }
    let mut documents = 0;
    let mut expect_root = false;
    for (number, line) in text.lines().enumerate() {
        let at = |message: String| format!("line {}: {message}", number + 1);
        if line == "---" {
            documents += 1;
            expect_root = true;
            continue;
        }
        if documents == 0 {
            return Err(at("content before the first `---`".into()));
        }
        if expect_root {
            // The root is a block mapping: its first line is a key at column 0.
            if line.starts_with([' ', '-']) {
                return Err(at("the document root is not a mapping".into()));
            }
            expect_root = false;
        }
        if line.starts_with(['%', '.', '#']) || line.contains('\r') {
            return Err(at("directive, end marker, comment, or CR".into()));
        }
        check_line(line).map_err(at)?;
    }
    if documents != count {
        return Err(format!("{documents} documents for {count} Records"));
    }
    let strict = yaml12_strict::parse_stream(bytes).map_err(|e| format!("strict: {e}"))?;
    let saphyr = yaml12_saphyr::parse_stream(text).map_err(|e| format!("saphyr: {e}"))?;
    if strict != saphyr {
        return Err("the two readers disagree".into());
    }
    for tree in &strict {
        if !matches!(tree, YamlTree::Map(entries) if !entries.is_empty()) {
            return Err("a document root is not a non-empty mapping".into());
        }
        check_keys(tree)?;
    }
    Ok(())
}

/// Writes the Elements of `records` as one stream.
fn write_stream(records: &[support::records::Synthetic]) -> Vec<u8> {
    let mut out = Vec::new();
    for synthetic in records {
        let host_dir = host_dir_name(synthetic.record.host()).unwrap_or_else(|_| "host".into());
        let node = to_node(
            &synthetic.record,
            &PayloadContext {
                host_dir: &host_dir,
            },
        )
        .expect("generated Records are in range");
        write_document(&node, &mut out);
    }
    out
}

/// Characters of every class that the escape table names, and arbitrary ones.
fn any_char() -> BoxedStrategy<char> {
    prop_oneof![
        3 => any::<char>(),
        3 => (0u32..0xA0).prop_map(|n| char::from_u32(n).unwrap_or('\0')),
        2 => select(vec![
            '"', '\\', '\u{2028}', '\u{2029}', '\u{FEFF}', '\u{FFFE}', '\u{FFFF}', '\u{85}',
            '\u{A0}', '\u{10000}', '\u{10FFFF}', ':', '#', ' ',
        ]),
    ]
    .boxed()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Any Records written as Elements are only the allowed YAML.
    #[test]
    fn emitted_stream_is_only_the_allowed_yaml(records in any_records(LIMIT, 1..6)) {
        let bytes = write_stream(&records);
        check_stream(&bytes, records.len()).map_err(TestCaseError::fail)?;
    }

    /// For any string, `escape` followed by a double-quoted parse returns the string.
    #[test]
    fn escape_then_parse_returns_the_string(chars in vec(any_char(), 0..40)) {
        let value: String = chars.into_iter().collect();
        let mut escaped = Vec::new();
        escape(&value, &mut escaped);
        let escaped = String::from_utf8(escaped).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let quoted_text = format!("\"{escaped}\"");
        prop_assert_eq!(quoted(&quoted_text), Ok(quoted_text.len()));
        let stream = format!("---\nvalue: {quoted_text}\n");
        let expected = YamlTree::Str(value);
        let strict = yaml12_strict::parse_stream(stream.as_bytes())
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let saphyr = yaml12_saphyr::parse_stream(&stream).map_err(TestCaseError::fail)?;
        prop_assert_eq!(strict[0].get("value"), Some(&expected));
        prop_assert_eq!(saphyr[0].get("value"), Some(&expected));
    }
}

#[test]
fn the_checker_rejects_what_the_emitter_never_writes() {
    let good = "---\nkind: \"a\"\ncount: 1\nflag: true\nl: []\n";
    assert_eq!(check_stream(good.as_bytes(), 1), Ok(()));
    for bad in [
        "\u{FEFF}---\nkind: \"a\"\n",
        "---\nkind: a\n",
        "---\nkind: null\n",
        "---\nkind: \"a\\q\"\n",
        "---\nkind: \"a\tb\"\n",
        "---\nkind: 01\n",
        "---\nkind: 9007199254740992\n",
        "---\nkind: {}\n",
        "---\nkind: !!str \"a\"\n",
        "---\nyes: 1\n",
        "---\nkind: \"a\"\nkind: \"b\"\n",
        "---\nkind: \"a\"\n...\n",
        "%YAML 1.2\n---\nkind: \"a\"\n",
        "---\nkind: \"a\" # c\n",
    ] {
        assert!(check_stream(bad.as_bytes(), 1).is_err(), "{bad:?}");
    }
}

// ---------------------------------------------------------------------------------------
// Property 20
// ---------------------------------------------------------------------------------------

/// Every payload of a Record, mutably, in the order of `Record::payloads`.
fn payloads_mut(record: &mut Record) -> Vec<&mut Payload> {
    match record {
        Record::HttpExchange(r) => {
            let mut out = vec![&mut r.request_body.payload];
            if let Some(response) = &mut r.response {
                out.push(&mut response.body.payload);
            }
            out
        }
        Record::WsMessage(r) => {
            let mut out = vec![&mut r.payload];
            if let Some((decoded, _)) = &mut r.decoded {
                out.push(decoded);
            }
            out
        }
        Record::SseOpen(r) => vec![&mut r.request_body],
        Record::SseEvent(r) => vec![&mut r.payload],
        Record::SseClose(r) => {
            let mut out = vec![&mut r.trailing, &mut r.late_request_body];
            if let Some(undecoded) = &mut r.undecoded {
                out.push(undecoded);
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Gives every spilled payload the one placeholder id that the decoder uses, since the id of a
/// Spill_File is not part of the Element.
fn normalize(record: &mut Record) {
    let placeholder = SpillFile::anonymous(Vec::new()).id;
    for payload in payloads_mut(record) {
        if let Payload::Spilled { len, .. } = *payload {
            *payload = Payload::Spilled {
                spill: placeholder,
                len,
            };
        }
    }
}

/// Appends `records` through a `SpoolWriter` on a `MemFs`, with the spilled payloads written
/// through `create_spill` in two writes, then shuts the writer down. Returns the file system
/// and each Record as the writer received it, with the bytes of its spilled payloads.
async fn write_through_writer(
    records: &[Synthetic],
    compression: bool,
) -> Result<(MemFs, Vec<(Record, Vec<Vec<u8>>)>), String> {
    let fs = MemFs::new();
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(1)));
    let mut settings = config(compression);
    // Three Records per Batch, so a Batch_File holds more than one document.
    settings.batch_record_limit = 3;
    let handle = SpoolWriter::start(
        Arc::new(fs.clone()),
        Arc::new(new_clock()),
        Some(settings),
        ids,
        FIRST_PID,
    )
    .await
    .map_err(|error| error.to_string())?
    .ok_or("the writer is disabled")?;
    let mut sent = Vec::new();
    for synthetic in records {
        let mut record = synthetic.record.clone();
        let mut spilled = Vec::new();
        let wanted: Vec<(usize, mitm_record::payload::SpillId)> = record
            .payloads()
            .iter()
            .enumerate()
            .filter_map(|(index, (_, payload))| match payload {
                Payload::Spilled { spill, .. } => Some((index, *spill)),
                _ => None,
            })
            .collect();
        for (index, old) in wanted {
            let bytes = synthetic
                .spill_bytes(old)
                .ok_or("a spilled payload has no bytes")?
                .to_vec();
            let mut file = handle
                .create_spill()
                .await
                .map_err(|error| error.to_string())?;
            let (head, tail) = bytes.split_at(bytes.len() / 2);
            file.write_all(head).await.map_err(|e| e.to_string())?;
            file.write_all(tail).await.map_err(|e| e.to_string())?;
            let new = file.finish().await.map_err(|e| e.to_string())?;
            if let Some(slot) = payloads_mut(&mut record).into_iter().nth(index) {
                *slot = new;
            }
            spilled.push(bytes);
        }
        handle.append(record.clone());
        sent.push((record, spilled));
    }
    handle.shutdown().await;
    Ok((fs, sent))
}

/// The decompressed bytes of the Batch_File at the Spool-relative path `relative`.
fn batch_bytes(fs: &MemFs, relative: &str) -> Result<Vec<u8>, String> {
    let bytes = fs
        .contents(&spool().join(relative))
        .ok_or_else(|| format!("{relative}: unreadable"))?;
    if relative.ends_with(".zst") {
        zstd::stream::decode_all(bytes.as_slice()).map_err(|error| error.to_string())
    } else {
        Ok(bytes)
    }
}

/// The keys of a mapping tree, in order.
fn keys(tree: &YamlTree) -> Vec<&str> {
    match tree {
        YamlTree::Map(entries) => entries.iter().map(|(key, _)| key.as_str()).collect(),
        _ => Vec::new(),
    }
}

/// Checks the envelope keys of one Element (Requirement 5 criteria 2 and 9).
fn check_envelope(tree: &YamlTree) -> Result<(), String> {
    let all = keys(tree);
    let head: Vec<&str> = all.iter().copied().take(6).collect();
    if head
        != [
            "kind",
            "schema_version",
            "record_id",
            "capture_time",
            "session_id",
            "host",
        ]
    {
        return Err(format!("envelope keys are {head:?}"));
    }
    let Some(YamlTree::Str(kind)) = tree.get("kind") else {
        return Err("kind is not a string".into());
    };
    let has = |key: &str| all.contains(&key);
    let connection = kind.starts_with("ws_") || kind.starts_with("sse_");
    let sequence = connection || kind.starts_with("session_");
    let exchange = matches!(kind.as_str(), "http_exchange" | "ws_open" | "sse_open");
    for (key, wanted) in [
        ("connection_id", connection),
        ("sequence", sequence),
        ("exchange", exchange),
    ] {
        // A `session_switch` carries a `connection_id` only for a WebSocket upgrade.
        let optional = key == "connection_id" && kind == "session_switch";
        if has(key) != wanted && !optional {
            return Err(format!("{kind}: key {key} present is {}", has(key)));
        }
    }
    if tree.get("schema_version") != Some(&YamlTree::Int(1)) {
        return Err("schema_version is not 1".into());
    }
    Ok(())
}

/// Writes `records` through the writer and checks Property 20 on the Ready_Area.
fn check_round_trip(records: &[Synthetic], compression: bool) -> Result<(), String> {
    let (written, log) = run_captured(write_through_writer(records, compression));
    let (fs, sent) = written.map_err(|error| format!("{error}\n{log}"))?;
    // Reads every Batch_File with both readers, and decodes each Element with its Payload_Files.
    let report = check_ready_area(&fs, spool())?;
    let expected_spills: usize = sent.iter().map(|(_, spilled)| spilled.len()).sum();
    if report.payload_files.len() != expected_spills {
        return Err(format!(
            "{} Payload_Files for {expected_spills} spilled payloads",
            report.payload_files.len()
        ));
    }
    // Each Payload_File holds exactly the bytes of one spilled payload.
    let mut want: Vec<Vec<u8>> = sent.iter().flat_map(|(_, s)| s.iter().cloned()).collect();
    let mut have: Vec<Vec<u8>> = report
        .payload_files
        .iter()
        .filter_map(|path| fs.contents(&spool().join(path)))
        .collect();
    want.sort();
    have.sort();
    if want != have {
        return Err("a Payload_File does not hold exactly the captured bytes".into());
    }
    // Every Record comes back equal.
    let mut expected: BTreeMap<String, Record> = BTreeMap::new();
    for (record, _) in &sent {
        let mut record = record.clone();
        normalize(&mut record);
        if expected
            .insert(record_identifier(&record), record)
            .is_some()
        {
            return Err("two Records share a Record_Identifier".into());
        }
    }
    if report.records.len() != expected.len() {
        return Err(format!(
            "{} Records read back for {} written",
            report.records.len(),
            expected.len()
        ));
    }
    for mut decoded in report.records {
        normalize(&mut decoded);
        let id = record_identifier(&decoded);
        match expected.get(&id) {
            Some(record) if *record == decoded => {}
            Some(record) => return Err(format!("{id}: {record:?} != {decoded:?}")),
            None => return Err(format!("{id}: not a Record that was written")),
        }
    }
    // The file names, the envelope, and the equal trees of the two readers.
    let suffix = if compression { ".yaml.zst" } else { ".yaml" };
    for relative in &report.batch_files {
        if !relative.ends_with(suffix) {
            return Err(format!("{relative}: expected the extension {suffix}"));
        }
        if parse_ready_path(relative).is_none() {
            return Err(format!("{relative}: not a Ready_Area path"));
        }
        let plain = batch_bytes(&fs, relative)?;
        let text = std::str::from_utf8(&plain).map_err(|error| error.to_string())?;
        let strict = yaml12_strict::parse_stream(&plain).map_err(|error| format!("{error:?}"))?;
        let saphyr = yaml12_saphyr::parse_stream(text)?;
        if strict != saphyr {
            return Err(format!("{relative}: the two readers disagree"));
        }
        strict.iter().try_for_each(check_envelope)?;
    }
    if files_under(&fs, spool(), "ready").len() != report.batch_files.len() + expected_spills {
        return Err("the Ready_Area holds a file that is not counted".into());
    }
    Ok(())
}

/// An `http_exchange` Record whose header lists are all `yaml_special_headers`.
fn special_header_exchange() -> BoxedStrategy<Synthetic> {
    (
        http_exchange(LIMIT),
        yaml_special_headers(),
        yaml_special_headers(),
        yaml_special_headers(),
        proptest::collection::vec((100u16..200, yaml_special_headers()), 1..3),
        proptest::bool::ANY,
    )
        .prop_map(
            |(mut synthetic, request, trailers, response, interim, with_response)| {
                if let Record::HttpExchange(exchange) = &mut synthetic.record {
                    exchange.request_headers = request;
                    exchange.request_trailers = Some(trailers.clone());
                    exchange.interim_responses = Some(
                        interim
                            .into_iter()
                            .map(|(status, headers)| InterimResponse { status, headers })
                            .collect(),
                    );
                    if with_response && let Some(answer) = &mut exchange.response {
                        answer.headers = response;
                        answer.trailers = Some(trailers);
                    }
                }
                synthetic
            },
        )
        .boxed()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Records of every kind written by the writer read back equal with both readers.
    #[test]
    fn records_round_trip_through_their_elements(
        records in any_records(LIMIT, 1..8),
        compression in any::<bool>(),
    ) {
        check_round_trip(&records, compression).map_err(TestCaseError::fail)?;
    }

    /// YAML-special header names and values come back verbatim in every header list.
    #[test]
    fn special_headers_round_trip_in_every_header_list(
        records in vec(special_header_exchange(), 1..4),
        compression in any::<bool>(),
    ) {
        check_round_trip(&records, compression).map_err(TestCaseError::fail)?;
    }
}

/// Every kind is checked at least once, with a payload on each side of the limit.
#[test]
fn every_kind_round_trips_at_least_once() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    use support::records::record_of_kind;
    let mut runner = TestRunner::deterministic();
    let mut records = Vec::new();
    for kind in RecordKind::ALL {
        records.push(
            record_of_kind(kind, LIMIT)
                .new_tree(&mut runner)
                .expect("a value")
                .current(),
        );
    }
    for compression in [false, true] {
        assert_eq!(check_round_trip(&records, compression), Ok(()));
    }
    assert_eq!(INLINE_LIMIT, LIMIT as u64);
}
