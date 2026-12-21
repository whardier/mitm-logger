//! Property 3: Identifiers render to their defined components.
//!
//! Feature: mitm-logger-spool, Property 3. For any Record and Batch, splitting the
//! Record_Identifier or Batch_Identifier at `_` yields the components of its row in "Names in the
//! Spool", the Batch_File name is the Batch_Identifier plus the run's single extension, and every
//! name uses only `[0-9A-Za-z._-]` and is at most 255 bytes. The expected strings are built here
//! from the raw numbers with `format!` and a year-by-year date count, not with the renderers
//! under test.
//!
//! Property 4 (task 11.1) is at the end of this file: identifiers never repeat across runs.
//!
//! **Validates: Requirements 1.10, 1.12, 1.13, 1.14, 1.15, 1.17, 5.10, 8.3**

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use mitm_record::NormalizedHost;
use mitm_record::http::{BodyState, HttpExchange, HttpProtocol};
use mitm_record::ids::{GeneratedId, IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::{Payload, PayloadTag};
use mitm_record::record::{
    BatchKey, Record, RecordKind, SessionBatching, batch_key, record_identifier,
};
use mitm_record::session::{
    Direction, ListenerKind, Scheme, SessionClose, SessionEndReason, SessionGoaway, SessionOpen,
    SessionProtocol, SessionSettings, SessionSwitch, SwitchTarget,
};
use mitm_record::sse::{SseClose, SseEndReason, SseEvent, SseOpen};
use mitm_record::text::Text;
use mitm_record::ws::{WsClose, WsEndReason, WsMessage, WsOpcode, WsOpen};
use mitm_spool::layout::{MAX_NAME_LEN, batch_file_name, batch_identifier, payload_file_name};
use mitm_testkit::{MemFs, Op};
use proptest::prelude::*;

mod support;

use support::workload::{self, Step, Workload};

const CASES: u32 = 256;
/// 9999-12-31T23:59:59Z in seconds since the epoch.
const MAX_SECS: u64 = 253_402_300_799;
const SECS_PER_DAY: u64 = 86_400;

fn is_leap(year: u64) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn month_len(year: u64, month: u64) -> u64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(year) => 29,
        _ => 28,
    }
}

/// The 26-character timestamp, found by counting years and months from 1970.
fn expected_timestamp(secs: u64, nanos: u32) -> String {
    let mut days = secs / SECS_PER_DAY;
    let rem = secs % SECS_PER_DAY;
    let mut year = 1970;
    loop {
        let len = if is_leap(year) { 366 } else { 365 };
        if days < len {
            break;
        }
        days -= len;
        year += 1;
    }
    let mut month = 1;
    while days >= month_len(year, month) {
        days -= month_len(year, month);
        month += 1;
    }
    format!(
        "{year:04}{month:02}{:02}T{:02}{:02}{:02}.{nanos:09}Z",
        days + 1,
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The generated-id form `<32 hex>-<16 hex>`.
fn expected_generated(run: u128, counter: u64) -> String {
    format!("{run:032x}-{counter:016x}")
}

/// The fixed tag of each kind, in the order of `RecordKind::ALL`. A WS_Record message takes its
/// tag from its direction instead.
const KIND_TAGS: [&str; 12] = [
    "", "open", "", "close", "open", "event", "close", "open", "settings", "goaway", "switch",
    "close",
];

fn is_name_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
}

fn check_name(name: &str) -> Result<(), TestCaseError> {
    prop_assert!(!name.is_empty());
    prop_assert!(name.len() <= MAX_NAME_LEN, "{} bytes: {name}", name.len());
    prop_assert!(name.bytes().all(is_name_char), "{name}");
    Ok(())
}

fn text(value: &str) -> Text {
    Text::from_bytes(value.as_bytes())
}

/// The numbers that one sample is built from.
#[derive(Debug, Clone)]
struct Params {
    run: u128,
    /// Counter of the session id; the connection id follows it and the exchange id follows that.
    skip: u16,
    secs: u64,
    nanos: u32,
    sequence: u64,
    kind: usize,
    c2s: bool,
    host: Vec<u8>,
}

fn secs_strategy() -> impl Strategy<Value = u64> {
    prop_oneof![
        4 => 0..=MAX_SECS,
        1 => 0..=100_000u64,
        1 => (MAX_SECS - 100_000)..=MAX_SECS,
        2 => (0..=MAX_SECS / SECS_PER_DAY, prop::bool::ANY).prop_map(|(day, end)| {
            day * SECS_PER_DAY + if end { SECS_PER_DAY - 1 } else { 0 }
        }),
    ]
}

fn sequence_strategy() -> impl Strategy<Value = u64> {
    prop_oneof![
        3 => any::<u64>(),
        1 => 0..=100u64,
        1 => Just(u64::MAX),
    ]
}

fn params_strategy() -> impl Strategy<Value = Params> {
    (
        any::<u128>(),
        0u16..=1000,
        secs_strategy(),
        prop_oneof![0..1_000_000_000u32, Just(0), Just(999_999_999)],
        sequence_strategy(),
        0usize..12,
        prop::bool::ANY,
        prop::collection::vec(any::<u8>(), 0..=64),
    )
        .prop_map(
            |(run, skip, secs, nanos, sequence, kind, c2s, host)| Params {
                run,
                skip,
                secs,
                nanos,
                sequence,
                kind,
                c2s,
                host,
            },
        )
}

/// Builds the Record of `params.kind` and the ids it uses: session, connection, exchange.
fn build(params: &Params) -> (Record, [GeneratedId; 3]) {
    let generator = IdGenerator::new(RunId::from_u128(params.run));
    for _ in 0..params.skip {
        generator.next();
    }
    let ids = [generator.next(), generator.next(), generator.next()];
    let [session_id, connection_id, exchange_id] = ids;
    let capture_time =
        SpoolTimestamp::from_duration(Duration::new(params.secs, params.nanos)).unwrap();
    let host = NormalizedHost::from_normalized(params.host.clone());
    let sequence = params.sequence;
    let direction = if params.c2s {
        Direction::ClientToServer
    } else {
        Direction::ServerToClient
    };
    let body = || BodyState {
        payload: Payload::inline(b""),
        incomplete: false,
        decoded: None,
    };
    let record = match params.kind {
        0 => Record::HttpExchange(HttpExchange {
            capture_time,
            session_id,
            host,
            exchange: 0,
            exchange_id,
            protocol: HttpProtocol::Http11,
            method: text("GET"),
            url: text("http://example.com/"),
            request_headers: Vec::new(),
            request_body: body(),
            request_trailers: None,
            interim_responses: None,
            response: None,
            elapsed_ms: 0,
            error: None,
            stream_id: None,
            pushed_by_stream_id: None,
        }),
        1 => Record::WsOpen(WsOpen {
            capture_time,
            session_id,
            host,
            connection_id,
            sequence,
            exchange: 1,
            url: text("ws://example.com/"),
            request_headers: Vec::new(),
            status: 101,
            response_headers: Vec::new(),
        }),
        2 => Record::WsMessage(WsMessage {
            capture_time,
            session_id,
            host,
            connection_id,
            sequence,
            direction,
            opcode: WsOpcode::Text,
            payload: Payload::inline(b""),
            inflated: false,
            inflate_failed: false,
            error: None,
            decoded: None,
        }),
        3 => Record::WsClose(WsClose {
            capture_time,
            session_id,
            host,
            connection_id,
            sequence,
            message_count: 0,
            close_frames: None,
            end_reason: WsEndReason::CloseFrame,
            error: None,
        }),
        4 => Record::SseOpen(SseOpen {
            capture_time,
            session_id,
            host,
            connection_id,
            sequence,
            exchange: 1,
            protocol: HttpProtocol::Http11,
            method: text("GET"),
            url: text("http://example.com/events"),
            request_headers: Vec::new(),
            request_body: Payload::inline(b""),
            request_body_incomplete: false,
            interim_responses: None,
            status: 200,
            reason: None,
            response_headers: Vec::new(),
            body_codings: Vec::new(),
            stream_id: None,
            pushed_by_stream_id: None,
        }),
        5 => Record::SseEvent(SseEvent {
            capture_time,
            session_id,
            host,
            connection_id,
            sequence,
            payload: Payload::inline(b"data: x\n\n"),
        }),
        6 => Record::SseClose(SseClose {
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
        7 => Record::SessionOpen(SessionOpen {
            capture_time,
            session_id,
            host,
            sequence,
            scheme: Scheme::Https,
            authority: text("example.com:443"),
            server_name: None,
            client_alpn: None,
            server_alpn: None,
            listener_kind: ListenerKind::Proxy,
            listener_address: "127.0.0.1:8080".to_owned(),
            protocol: SessionProtocol::Http1x,
        }),
        8 => Record::SessionSettings(SessionSettings {
            capture_time,
            session_id,
            host,
            sequence,
            direction,
            settings: Vec::new(),
        }),
        9 => Record::SessionGoaway(SessionGoaway {
            capture_time,
            session_id,
            host,
            sequence,
            direction,
            last_stream_id: 0,
            error_code: 0,
            debug_data: text(""),
        }),
        10 => Record::SessionSwitch(SessionSwitch {
            capture_time,
            session_id,
            host,
            sequence,
            from_protocol: SessionProtocol::Http1x,
            to_protocol: SwitchTarget::WebSocket,
            connection_id: None,
        }),
        _ => Record::SessionClose(SessionClose {
            capture_time,
            session_id,
            host,
            sequence,
            exchange_count: 0,
            end_reason: SessionEndReason::ClientClosed,
            error: None,
        }),
    };
    (record, ids)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Feature: mitm-logger-spool, Property 3: Identifiers render to their defined components.
    ///
    /// **Validates: Requirements 1.10, 1.12, 1.13, 1.14, 1.15, 1.17, 5.10, 8.3**
    #[test]
    fn identifiers_render_to_their_defined_components(
        params in params_strategy(),
        open_secs in secs_strategy(),
        open_nanos in 0..1_000_000_000u32,
        first_sequence in sequence_strategy(),
        batch_skip in 0u16..=1000,
        batch_run in any::<u128>(),
        per_session in prop::bool::ANY,
        compressed in prop::bool::ANY,
    ) {
        let (record, [session, connection, exchange]) = build(&params);
        prop_assert_eq!(record.kind(), RecordKind::ALL[params.kind]);
        let session_text = expected_generated(params.run, u64::from(params.skip));
        let connection_text = expected_generated(params.run, u64::from(params.skip) + 1);
        let exchange_text = expected_generated(params.run, u64::from(params.skip) + 2);
        prop_assert_eq!(session.to_string(), session_text.clone());
        prop_assert_eq!(connection.to_string(), connection_text.clone());
        prop_assert_eq!(exchange.to_string(), exchange_text.clone());

        // Record_Identifier: `T_G` for an HTTP_Record, `T_G_S_tag` for every other Record.
        let time = expected_timestamp(params.secs, params.nanos);
        let id = record_identifier(&record);
        check_name(&id)?;
        let parts: Vec<&str> = id.split('_').collect();
        if params.kind == 0 {
            prop_assert_eq!(parts, vec![time.as_str(), exchange_text.as_str()]);
        } else {
            let generated = match record.kind().directory() {
                "ws" | "sse" => &connection_text,
                _ => &session_text,
            };
            let tag = if params.kind == 2 {
                if params.c2s { "c2s" } else { "s2c" }
            } else {
                KIND_TAGS[params.kind]
            };
            let sequence = format!("{:020}", params.sequence);
            prop_assert_eq!(
                parts,
                vec![time.as_str(), generated.as_str(), sequence.as_str(), tag]
            );
        }

        // Payload_File name: `<Record_Identifier>_<tag>.bin`.
        for tag in PayloadTag::ALL {
            let name = payload_file_name(&id, tag);
            check_name(&name)?;
            prop_assert_eq!(&name, &format!("{id}_{}.bin", tag.as_str()));
        }

        // Batch_Identifier: `T_G` with a new generated id per Batch for a per-host Batch,
        // `T_G_S` with the key's id and the first sequence number otherwise.
        let mode = if per_session {
            SessionBatching::PerSession
        } else {
            SessionBatching::PerHost
        };
        let key = batch_key(&record, mode);
        let batch_ids = IdGenerator::new(RunId::from_u128(batch_run));
        for _ in 0..batch_skip {
            batch_ids.next();
        }
        let open = SpoolTimestamp::from_duration(Duration::new(open_secs, open_nanos)).unwrap();
        let batch = batch_identifier(open, &key, first_sequence, &batch_ids);
        check_name(&batch)?;
        let open_text = expected_timestamp(open_secs, open_nanos);
        let batch_parts: Vec<&str> = batch.split('_').collect();
        match &key {
            BatchKey::Http(_) | BatchKey::SessionHost(_) => {
                let fresh = expected_generated(batch_run, u64::from(batch_skip));
                prop_assert_eq!(batch_parts, vec![open_text.as_str(), fresh.as_str()]);
                // The generator advanced by exactly one id.
                prop_assert_eq!(
                    batch_ids.next().to_string(),
                    expected_generated(batch_run, u64::from(batch_skip) + 1)
                );
            }
            BatchKey::Session(_) | BatchKey::Ws(_) | BatchKey::Sse(_) => {
                let key_text = match &key {
                    BatchKey::Session(_) => &session_text,
                    _ => &connection_text,
                };
                let sequence = format!("{first_sequence:020}");
                prop_assert_eq!(
                    batch_parts,
                    vec![open_text.as_str(), key_text.as_str(), sequence.as_str()]
                );
                // A per-connection or per-session Batch takes no new id.
                prop_assert_eq!(
                    batch_ids.next().to_string(),
                    expected_generated(batch_run, u64::from(batch_skip))
                );
            }
        }

        // Batch_File name: the Batch_Identifier plus the run's single extension.
        let file = batch_file_name(&batch, compressed);
        check_name(&file)?;
        let extension = if compressed { ".yaml.zst" } else { ".yaml" };
        prop_assert_eq!(file, format!("{batch}{extension}"));
    }
}

/// The Spool root that the workloads use, as a path.
fn spool_root() -> &'static Path {
    Path::new(workload::SPOOL)
}

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (0usize..3, prop::collection::vec(any::<u8>(), 0..200))
            .prop_map(|(host, body)| Step::Exchange { host, body }),
        2 => (0usize..3).prop_map(|host| Step::SessionClose { host }),
        1 => (0u64..120).prop_map(|secs| Step::Advance(Duration::from_secs(secs))),
    ]
}

/// One run: its steps, whether it compresses, and its Batch_Record_Limit.
fn run_strategy() -> impl Strategy<Value = (Vec<Step>, bool, u32)> {
    (
        prop::collection::vec(step_strategy(), 0..12),
        prop::bool::ANY,
        1u32..=4,
    )
}

/// `<32 lowercase hex>-<16 lowercase hex>`.
fn is_generated_form(text: &str) -> bool {
    let lower_hex = |part: &str, len: usize| {
        part.len() == len && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    matches!(text.split_once('-'), Some((run, counter)) if lower_hex(run, 32) && lower_hex(counter, 16))
}

/// Adds `name` to `seen` and fails when an ASCII-case-insensitive equal is already there.
fn insert_unique(seen: &mut HashSet<String>, what: &str, name: &str) -> Result<(), TestCaseError> {
    let fresh = seen.insert(name.to_ascii_lowercase());
    prop_assert!(fresh, "{what} repeated: {name}");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Feature: mitm-logger-spool, Property 4: Identifiers never repeat across runs.
    ///
    /// Several runs share one `MemFs` Spool, each with its own `RunId` and workload, and a
    /// simulated Consumer deletes the Ready_Area files between runs. The Record_Identifiers,
    /// Batch_Identifiers, generated ids, and Staging_File names of all runs are then compared.
    ///
    /// **Validates: Requirements 1.11, 1.16, 2.10, 7.3**
    #[test]
    fn identifiers_never_repeat_across_runs(
        run_ids in prop::collection::hash_set(any::<u128>(), 1..=4),
        runs in prop::collection::vec(run_strategy(), 4),
        consumer_deletes in prop::collection::vec(prop::bool::ANY, 4),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let fs = MemFs::new();
        let mut records = HashSet::new();
        let mut batches = HashSet::new();
        let mut generated = HashSet::new();
        let mut staging = HashSet::new();
        let mut landed = 0usize;
        let mut sent_total = 0usize;
        let mut seen_calls = 0usize;

        for (index, run_id) in run_ids.iter().enumerate() {
            let (mut steps, compression, record_limit) = runs[index].clone();
            steps.push(Step::Shutdown);
            let mut config = workload::config(compression);
            config.batch_record_limit = record_limit;
            let pid = workload::FIRST_PID + u32::try_from(index).unwrap_or(0);
            let outcome = workload::run_on(
                fs.clone(),
                workload::new_clock(),
                &Workload { config, steps },
                *run_id,
                pid,
            );
            prop_assert_eq!(outcome.start_error.as_deref(), None);

            for sent in &outcome.sent {
                sent_total += 1;
                insert_unique(&mut records, "Record_Identifier", &record_identifier(&sent.record))?;
                if let Record::HttpExchange(exchange) = &sent.record {
                    for id in [exchange.session_id, exchange.exchange_id] {
                        let id = id.to_string();
                        prop_assert!(is_generated_form(&id), "{id}");
                        insert_unique(&mut generated, "generated id", &id)?;
                    }
                } else if let Record::SessionClose(close) = &sent.record {
                    let id = close.session_id.to_string();
                    prop_assert!(is_generated_form(&id), "{id}");
                    insert_unique(&mut generated, "generated id", &id)?;
                }
            }

            // Only this run's calls: the log is cumulative over the shared filesystem.
            let new_calls = outcome.calls.get(seen_calls..).unwrap_or_default();
            seen_calls = outcome.calls.len();
            for call in new_calls {
                if call.op == Op::CreateNew && call.path.starts_with(spool_root().join("tmp")) {
                    let name = call
                        .path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default();
                    insert_unique(&mut staging, "Staging_File name", name)?;
                    // `<prefix>_<run>_<counter>.tmp` carries one generated id, except the
                    // startup check file, which carries the run id only.
                    if let Some(stem) = name.strip_suffix(".tmp")
                        && let Some((_, id_text)) = stem.split_once('_')
                        && is_generated_form(id_text)
                    {
                        insert_unique(&mut generated, "generated id", id_text)?;
                    }
                }
                if call.op == Op::RenameNoReplace {
                    let to = call.to.as_deref().unwrap_or(Path::new(""));
                    let name = to.file_name().and_then(|name| name.to_str()).unwrap_or("");
                    let identifier = name
                        .strip_suffix(".yaml.zst")
                        .or_else(|| name.strip_suffix(".yaml"));
                    if let (true, Some(identifier)) =
                        (to.starts_with(spool_root().join("ready")), identifier)
                    {
                        landed += 1;
                        insert_unique(&mut batches, "Batch_Identifier", identifier)?;
                        // A per-host Batch_Identifier is `<timestamp>_<generated id>`.
                        if let Some((_, id_text)) = identifier.split_once('_') {
                            prop_assert!(is_generated_form(id_text), "{identifier}");
                            insert_unique(&mut generated, "generated id", id_text)?;
                        }
                    }
                }
            }

            // The simulated Consumer removes Batch_Files and Payload_Files between runs.
            if consumer_deletes[index] {
                let ready = spool_root().join("ready");
                for path in fs.entries(&ready) {
                    let removed = runtime.block_on(mitm_ports::FileSystem::remove_file(&fs, &path));
                    // A directory is not removed by `remove_file`; that is expected.
                    drop(removed);
                }
            }
        }

        // Control: the comparison saw something whenever Records were sent.
        if sent_total > 0 {
            prop_assert!(landed > 0, "no Batch_File landed for {sent_total} Records");
        }
    }
}
