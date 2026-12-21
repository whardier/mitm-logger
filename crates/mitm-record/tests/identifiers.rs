//! Unit tests for the identifier types, `record_identifier`, `batch_key`, and
//! `ends_batch_key`, over all twelve Record kinds and both Session batching modes.
//!
//! Feature: mitm-logger-spool, Property 3 (examples): Identifiers render to their defined
//! components.
//!
//! **Validates: Requirements 1.13, 1.14, 1.16, 1.17**

use std::collections::HashSet;
use std::time::Duration;

use mitm_record::NormalizedHost;
use mitm_record::http::{BodyState, HttpExchange, HttpProtocol, HttpResponse};
use mitm_record::ids::{GeneratedId, IdGenerator, RunId, SpoolTimestamp, render_sequence};
use mitm_record::payload::{Payload, PayloadTag, SpillId};
use mitm_record::record::{
    BatchKey, Record, RecordKind, SessionBatching, batch_key, record_identifier,
};
use mitm_record::session::{
    Direction, ListenerKind, Scheme, SessionClose, SessionEndReason, SessionGoaway, SessionOpen,
    SessionProtocol, SessionSettings, SessionSwitch, SwitchTarget,
};
use mitm_record::sse::{SseClose, SseEndReason, SseEvent, SseOpen};
use mitm_record::text::{Field, Text};
use mitm_record::ws::{CloseFrame, Peer, WsClose, WsEndReason, WsMessage, WsOpcode, WsOpen};

const SEQUENCE: u64 = 42;
const SEQUENCE_TEXT: &str = "00000000000000000042";

fn time() -> SpoolTimestamp {
    SpoolTimestamp::from_duration(Duration::new(1_700_000_000, 123)).unwrap()
}

fn host() -> NormalizedHost {
    NormalizedHost::from_normalized(b"example.com".to_vec())
}

fn text(value: &str) -> Text {
    Text::from_bytes(value.as_bytes())
}

/// One generator-made set of identifiers shared by the Records of a sample.
struct Ids {
    session: GeneratedId,
    connection: GeneratedId,
    exchange: GeneratedId,
}

fn ids() -> Ids {
    let generator = IdGenerator::new(RunId::from_u128(0xabc));
    Ids {
        session: generator.next(),
        connection: generator.next(),
        exchange: generator.next(),
    }
}

fn http_exchange(ids: &Ids) -> Record {
    Record::HttpExchange(HttpExchange {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        exchange: 0,
        exchange_id: ids.exchange,
        protocol: HttpProtocol::Http11,
        method: text("GET"),
        url: text("http://example.com/"),
        request_headers: vec![Field::from_bytes(b"Host", b"example.com")],
        request_body: BodyState {
            payload: Payload::inline(b"req"),
            incomplete: false,
            decoded: None,
        },
        request_trailers: None,
        interim_responses: None,
        response: Some(HttpResponse {
            status: 200,
            reason: Some(text("OK")),
            headers: Vec::new(),
            body: BodyState {
                payload: Payload::inline(b"res"),
                incomplete: false,
                decoded: None,
            },
            trailers: None,
        }),
        elapsed_ms: 5,
        error: None,
        stream_id: None,
        pushed_by_stream_id: None,
    })
}

fn ws_open(ids: &Ids) -> Record {
    Record::WsOpen(WsOpen {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        connection_id: ids.connection,
        sequence: SEQUENCE,
        exchange: 1,
        url: text("ws://example.com/"),
        request_headers: Vec::new(),
        status: 101,
        response_headers: Vec::new(),
    })
}

fn ws_message(ids: &Ids, direction: Direction) -> Record {
    Record::WsMessage(WsMessage {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        connection_id: ids.connection,
        sequence: SEQUENCE,
        direction,
        opcode: WsOpcode::Text,
        payload: Payload::inline(b"hi"),
        inflated: false,
        inflate_failed: false,
        error: None,
        decoded: None,
    })
}

fn ws_close(ids: &Ids) -> Record {
    Record::WsClose(WsClose {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        connection_id: ids.connection,
        sequence: SEQUENCE,
        message_count: 3,
        close_frames: Some(vec![CloseFrame {
            peer: Peer::Client,
            code: Some(1000),
            reason: None,
        }]),
        end_reason: WsEndReason::CloseFrame,
        error: None,
    })
}

fn sse_open(ids: &Ids) -> Record {
    Record::SseOpen(SseOpen {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        connection_id: ids.connection,
        sequence: SEQUENCE,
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
    })
}

fn sse_event(ids: &Ids) -> Record {
    Record::SseEvent(SseEvent {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        connection_id: ids.connection,
        sequence: SEQUENCE,
        payload: Payload::inline(b"data: x\n\n"),
    })
}

fn sse_close(ids: &Ids, undecoded: Option<Payload>) -> Record {
    Record::SseClose(SseClose {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        connection_id: ids.connection,
        sequence: SEQUENCE,
        event_count: 1,
        trailing: Payload::inline(b""),
        response_trailers: None,
        late_request_body: Payload::inline(b""),
        late_request_body_incomplete: false,
        end_reason: SseEndReason::NormalEnd,
        error: None,
        undecoded,
    })
}

fn session_open(ids: &Ids) -> Record {
    Record::SessionOpen(SessionOpen {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        sequence: SEQUENCE,
        scheme: Scheme::Https,
        authority: text("example.com:443"),
        server_name: Some(text("example.com")),
        client_alpn: None,
        server_alpn: None,
        listener_kind: ListenerKind::Proxy,
        listener_address: "127.0.0.1:8080".to_owned(),
        protocol: SessionProtocol::Http1x,
    })
}

fn session_settings(ids: &Ids) -> Record {
    Record::SessionSettings(SessionSettings {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        sequence: SEQUENCE,
        direction: Direction::ClientToServer,
        settings: Vec::new(),
    })
}

fn session_goaway(ids: &Ids) -> Record {
    Record::SessionGoaway(SessionGoaway {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        sequence: SEQUENCE,
        direction: Direction::ServerToClient,
        last_stream_id: 3,
        error_code: 0,
        debug_data: text(""),
    })
}

fn session_switch(ids: &Ids) -> Record {
    Record::SessionSwitch(SessionSwitch {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        sequence: SEQUENCE,
        from_protocol: SessionProtocol::Http1x,
        to_protocol: SwitchTarget::WebSocket,
        connection_id: Some(ids.connection),
    })
}

fn session_close(ids: &Ids) -> Record {
    Record::SessionClose(SessionClose {
        capture_time: time(),
        session_id: ids.session,
        host: host(),
        sequence: SEQUENCE,
        exchange_count: 1,
        end_reason: SessionEndReason::ClientClosed,
        error: None,
    })
}

/// One Record per kind, each with its kind, the identifier components after the Capture_Time,
/// and the Batch_Key for both Session batching modes.
struct Sample {
    record: Record,
    kind: RecordKind,
    /// The components after the Capture_Time, split at `_`.
    tail: Vec<String>,
    per_host: BatchKey,
    per_session: BatchKey,
    /// Whether the Record ends its Batch_Key, in per-host and per-session mode.
    ends: (bool, bool),
}

fn samples() -> Vec<Sample> {
    let ids = ids();
    let session = ids.session.to_string();
    let connection = ids.connection.to_string();
    let seq = SEQUENCE_TEXT.to_owned();
    let http_key = BatchKey::Http(host());
    let ws_key = BatchKey::Ws(ids.connection);
    let sse_key = BatchKey::Sse(ids.connection);
    let host_key = BatchKey::SessionHost(host());
    let session_key = BatchKey::Session(ids.session);

    let fixed = |record: Record, kind, tail: &[&str], key: &BatchKey, ends| Sample {
        record,
        kind,
        tail: tail.iter().map(|part| (*part).to_owned()).collect(),
        per_host: key.clone(),
        per_session: key.clone(),
        ends: (ends, ends),
    };
    let session_sample = |record: Record, kind, tag: &str, closes: bool| Sample {
        record,
        kind,
        tail: vec![session.clone(), seq.clone(), tag.to_owned()],
        per_host: host_key.clone(),
        per_session: session_key.clone(),
        ends: (false, closes),
    };
    let conn = |tag: &str| vec![connection.clone(), seq.clone(), tag.to_owned()];
    let with_tail = |record: Record, kind, tail: Vec<String>, key: &BatchKey, ends| Sample {
        record,
        kind,
        tail,
        per_host: key.clone(),
        per_session: key.clone(),
        ends: (ends, ends),
    };

    vec![
        fixed(
            http_exchange(&ids),
            RecordKind::HttpExchange,
            &[ids.exchange.to_string().as_str()],
            &http_key,
            false,
        ),
        with_tail(
            ws_open(&ids),
            RecordKind::WsOpen,
            conn("open"),
            &ws_key,
            false,
        ),
        with_tail(
            ws_message(&ids, Direction::ClientToServer),
            RecordKind::WsMessage,
            conn("c2s"),
            &ws_key,
            false,
        ),
        with_tail(
            ws_message(&ids, Direction::ServerToClient),
            RecordKind::WsMessage,
            conn("s2c"),
            &ws_key,
            false,
        ),
        with_tail(
            ws_close(&ids),
            RecordKind::WsClose,
            conn("close"),
            &ws_key,
            true,
        ),
        with_tail(
            sse_open(&ids),
            RecordKind::SseOpen,
            conn("open"),
            &sse_key,
            false,
        ),
        with_tail(
            sse_event(&ids),
            RecordKind::SseEvent,
            conn("event"),
            &sse_key,
            false,
        ),
        with_tail(
            sse_close(&ids, None),
            RecordKind::SseClose,
            conn("close"),
            &sse_key,
            true,
        ),
        session_sample(session_open(&ids), RecordKind::SessionOpen, "open", false),
        session_sample(
            session_settings(&ids),
            RecordKind::SessionSettings,
            "settings",
            false,
        ),
        session_sample(
            session_goaway(&ids),
            RecordKind::SessionGoaway,
            "goaway",
            false,
        ),
        session_sample(
            session_switch(&ids),
            RecordKind::SessionSwitch,
            "switch",
            false,
        ),
        session_sample(session_close(&ids), RecordKind::SessionClose, "close", true),
    ]
}

#[test]
fn run_id_and_generated_id_forms() {
    let run = RunId::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
    assert_eq!(run.to_string(), "0123456789abcdef0123456789abcdef");
    assert_eq!(RunId::from_bytes([0xAB; 16]).to_string(), "ab".repeat(16));

    let generator = IdGenerator::new(run);
    let first = generator.next().to_string();
    let second = generator.next().to_string();
    assert_eq!(first, "0123456789abcdef0123456789abcdef-0000000000000000");
    assert_eq!(second, "0123456789abcdef0123456789abcdef-0000000000000001");
    for id in [&first, &second] {
        assert_eq!(id.len(), 32 + 1 + 16);
        assert!(
            id.bytes()
                .all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
}

#[test]
fn id_generator_never_repeats_across_calls_and_threads() {
    let generator = std::sync::Arc::new(IdGenerator::new(RunId::from_u128(9)));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let generator = std::sync::Arc::clone(&generator);
            std::thread::spawn(move || (0..500).map(|_| generator.next()).collect::<Vec<_>>())
        })
        .collect();
    let mut seen = HashSet::new();
    for handle in handles {
        for id in handle.join().unwrap() {
            assert!(seen.insert(id), "repeated identifier {id}");
        }
    }
    assert_eq!(seen.len(), 2000);
}

#[test]
fn sequence_is_rendered_in_20_digits() {
    assert_eq!(render_sequence(SEQUENCE), SEQUENCE_TEXT);
    assert_eq!(render_sequence(0).len(), 20);
    assert_eq!(render_sequence(u64::MAX), "18446744073709551615");
}

#[test]
fn there_is_one_sample_per_kind() {
    let kinds: HashSet<RecordKind> = samples().iter().map(|sample| sample.kind).collect();
    assert_eq!(kinds.len(), 12);
    assert_eq!(kinds, RecordKind::ALL.into_iter().collect::<HashSet<_>>());
}

#[test]
fn record_identifier_splits_at_underscore_into_its_row_components() {
    let timestamp = time().render();
    for sample in samples() {
        let id = record_identifier(&sample.record);
        let parts: Vec<&str> = id.split('_').collect();
        let mut expected = vec![timestamp.clone()];
        expected.extend(sample.tail.clone());
        assert_eq!(parts, expected, "{:?}", sample.kind);
        assert_eq!(parts.first().map(|p| p.len()), Some(26));
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
            "{id}"
        );
        assert_eq!(sample.record.kind(), sample.kind);
        assert_eq!(
            SpoolTimestamp::parse(parts[0]).ok(),
            Some(sample.record.capture_time())
        );
    }
}

#[test]
fn batch_key_for_each_kind_and_both_session_modes() {
    for sample in samples() {
        assert_eq!(
            batch_key(&sample.record, SessionBatching::PerHost),
            sample.per_host,
            "{:?} per host",
            sample.kind
        );
        assert_eq!(
            batch_key(&sample.record, SessionBatching::PerSession),
            sample.per_session,
            "{:?} per session",
            sample.kind
        );
    }
}

#[test]
fn ends_batch_key_for_each_kind_and_both_session_modes() {
    for sample in samples() {
        assert_eq!(
            sample.record.ends_batch_key(SessionBatching::PerHost),
            sample.ends.0,
            "{:?} per host",
            sample.kind
        );
        assert_eq!(
            sample.record.ends_batch_key(SessionBatching::PerSession),
            sample.ends.1,
            "{:?} per session",
            sample.kind
        );
    }
}

#[test]
fn default_session_batching_is_per_host() {
    assert_eq!(SessionBatching::default(), SessionBatching::PerHost);
}

#[test]
fn sequence_numbers_and_connection_ids_follow_the_kind() {
    for sample in samples() {
        let http = sample.kind == RecordKind::HttpExchange;
        assert_eq!(
            sample.record.sequence(),
            if http { None } else { Some(SEQUENCE) },
            "{:?}",
            sample.kind
        );
        let connection = matches!(sample.kind.directory(), "ws" | "sse");
        assert_eq!(
            sample.record.connection_id().is_some(),
            connection,
            "{:?}",
            sample.kind
        );
    }
}

#[test]
fn payload_tags_match_the_file_name_strings() {
    let names: Vec<&str> = PayloadTag::ALL.iter().map(PayloadTag::as_str).collect();
    assert_eq!(
        names,
        [
            "req",
            "res",
            "payload",
            "decoded",
            "trailing",
            "undecoded",
            "late"
        ]
    );
}

#[test]
fn record_payloads_carry_the_tags_of_their_kind() {
    let ids = ids();
    let tags = |record: &Record| -> Vec<PayloadTag> {
        record.payloads().into_iter().map(|(tag, _)| tag).collect()
    };
    assert_eq!(
        tags(&http_exchange(&ids)),
        [PayloadTag::Req, PayloadTag::Res]
    );
    assert_eq!(
        tags(&ws_message(&ids, Direction::ClientToServer)),
        [PayloadTag::Payload]
    );
    assert_eq!(tags(&sse_open(&ids)), [PayloadTag::Req]);
    assert_eq!(tags(&sse_event(&ids)), [PayloadTag::Payload]);
    assert_eq!(
        tags(&sse_close(&ids, None)),
        [PayloadTag::Trailing, PayloadTag::Late]
    );
    let spilled = Payload::Spilled {
        spill: SpillId::new(ids.exchange),
        len: 9,
    };
    let close = sse_close(&ids, Some(spilled.clone()));
    assert_eq!(
        tags(&close),
        [
            PayloadTag::Trailing,
            PayloadTag::Late,
            PayloadTag::Undecoded
        ]
    );
    assert_eq!(
        close.payloads().last().map(|(_, payload)| payload.len()),
        Some(9)
    );
    for record in [
        ws_open(&ids),
        ws_close(&ids),
        session_open(&ids),
        session_settings(&ids),
        session_goaway(&ids),
        session_switch(&ids),
        session_close(&ids),
    ] {
        assert!(record.payloads().is_empty(), "{:?}", record.kind());
    }
}
