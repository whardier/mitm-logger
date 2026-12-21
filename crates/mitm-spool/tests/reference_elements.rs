//! The reference Elements: one Element per Record kind, as one YAML stream.
//!
//! The fixture `tests/fixtures/reference-elements.yaml` must equal what `element::to_node`
//! and `write_document` produce for the twelve matching Records, both YAML 1.2 readers must
//! parse it, the decoder must read each document back to the same Record, and the YAML block
//! of `.kiro/steering/project/spool-format.md` and of the design must equal it byte for byte.
//!
//! **Validates: Requirements 5.2, 5.15**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use mitm_ports::NormalizedHost;
use mitm_record::http::{
    BodyState, Coding, HttpExchange, HttpProtocol, HttpResponse, InterimResponse,
};
use mitm_record::ids::{GeneratedId, IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::{Payload, SpillId};
use mitm_record::record::Record;
use mitm_record::session::{
    Direction, ListenerKind, Scheme, SessionClose, SessionEndReason, SessionGoaway, SessionOpen,
    SessionProtocol, SessionSettings, SessionSwitch, Setting, SwitchTarget,
};
use mitm_record::sse::{SseClose, SseEndReason, SseEvent, SseOpen};
use mitm_record::text::{Field, Text};
use mitm_record::ws::{
    CloseFrame, DecodedFormat, Peer, WsClose, WsEndReason, WsMessage, WsOpcode, WsOpen,
};
use mitm_spool::element::{PayloadContext, base64_decode, to_node};
use mitm_spool::layout::host_dir_name;
use mitm_spool::yaml::write_document;
use support::decode::{SpillFile, YamlTree, decode_record};
use support::{yaml12_saphyr, yaml12_strict};

const FIXTURE: &str = include_str!("fixtures/reference-elements.yaml");
const SPOOL_FORMAT: &str = include_str!("../../../.kiro/steering/project/spool-format.md");
const DESIGN: &str = include_str!("../../../.kiro/specs/mitm-logger-spool/design.md");

/// The length of the spilled response body of the `http_exchange` reference Element.
const SPILLED_LEN: u64 = 5_242_880;

const RUN: u128 = 0x5f3a_9c1e_7b2d_4806_a1c3_e5f7_0b9d_2c48;

fn id(counter: u64) -> GeneratedId {
    let generator = IdGenerator::new(RunId::from_u128(RUN));
    let mut last = generator.next();
    for _ in 0..counter {
        last = generator.next();
    }
    last
}

fn time(text: &str) -> SpoolTimestamp {
    SpoolTimestamp::parse(text).unwrap()
}

fn host() -> NormalizedHost {
    NormalizedHost::from_normalized(b"api.example.com".to_vec())
}

fn text(value: &str) -> Text {
    Text::Utf8(value.to_owned())
}

fn field(name: &str, value: &str) -> Field {
    Field::from_bytes(name.as_bytes(), value.as_bytes())
}

fn utf8(value: &str) -> Payload {
    Payload::Utf8(value.to_owned())
}

fn body(payload: Payload, decoded: Option<Vec<Coding>>) -> BodyState {
    BodyState {
        payload,
        incomplete: false,
        decoded,
    }
}

fn http_exchange() -> Record {
    Record::HttpExchange(HttpExchange {
        capture_time: time("20260321T141507.123456789Z"),
        session_id: id(1),
        host: host(),
        exchange: 2,
        exchange_id: id(3),
        protocol: HttpProtocol::Http11,
        method: text("POST"),
        url: text("https://api.example.com/v1/items?limit=2"),
        request_headers: vec![
            field("Host", "api.example.com"),
            field("Content-Type", "application/json"),
            Field::from_bytes(b"X-Thumbnail", &[0xff, 0xd8, 0xff, 0xe0]),
            field("yes", "null"),
            field("0o17", "~"),
            field("", "12"),
        ],
        request_body: body(utf8("{\"name\":\"widget\"}"), None),
        request_trailers: Some(vec![field("X-Request-Digest", "sha-256=abc")]),
        interim_responses: Some(vec![InterimResponse {
            status: 100,
            headers: Vec::new(),
        }]),
        response: Some(HttpResponse {
            status: 201,
            reason: Some(text("Created")),
            headers: vec![
                field("Content-Type", "application/json"),
                field("Content-Encoding", "gzip"),
            ],
            body: body(
                Payload::Spilled {
                    spill: SpillId::new(id(100)),
                    len: SPILLED_LEN,
                },
                Some(vec![Coding::Gzip]),
            ),
            trailers: None,
        }),
        elapsed_ms: 48,
        error: None,
        stream_id: None,
        pushed_by_stream_id: None,
    })
}

fn ws_open() -> Record {
    Record::WsOpen(WsOpen {
        capture_time: time("20260321T141510.000100000Z"),
        session_id: id(1),
        host: host(),
        connection_id: id(5),
        sequence: 0,
        exchange: 4,
        url: text("https://api.example.com/socket"),
        request_headers: vec![
            field("Upgrade", "websocket"),
            field("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ],
        status: 101,
        response_headers: vec![
            field("Upgrade", "websocket"),
            field("Sec-WebSocket-Accept", "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        ],
    })
}

fn ws_message() -> Record {
    let gzip = base64_decode("H4sIAAAAAAAC/8tIzcnJBwCGphA2BQAAAA==").unwrap();
    Record::WsMessage(WsMessage {
        capture_time: time("20260321T141511.250000000Z"),
        session_id: id(1),
        host: host(),
        connection_id: id(5),
        sequence: 1,
        direction: Direction::ClientToServer,
        opcode: WsOpcode::Binary,
        payload: Payload::inline(&gzip),
        inflated: false,
        inflate_failed: false,
        error: None,
        decoded: Some((utf8("hello"), DecodedFormat::Gzip)),
    })
}

fn ws_close() -> Record {
    Record::WsClose(WsClose {
        capture_time: time("20260321T141530.500000000Z"),
        session_id: id(1),
        host: host(),
        connection_id: id(5),
        sequence: 2,
        message_count: 1,
        close_frames: Some(vec![
            CloseFrame {
                peer: Peer::Client,
                code: Some(1000),
                reason: Some(text("bye")),
            },
            CloseFrame {
                peer: Peer::Server,
                code: Some(1000),
                reason: None,
            },
        ]),
        end_reason: WsEndReason::CloseFrame,
        error: None,
    })
}

fn sse_open() -> Record {
    Record::SseOpen(SseOpen {
        capture_time: time("20260321T141512.000000000Z"),
        session_id: id(1),
        host: host(),
        connection_id: id(7),
        sequence: 0,
        exchange: 5,
        protocol: HttpProtocol::Http11,
        method: text("GET"),
        url: text("https://api.example.com/events"),
        request_headers: vec![field("Accept", "text/event-stream")],
        request_body: utf8(""),
        request_body_incomplete: false,
        interim_responses: None,
        status: 200,
        reason: Some(text("OK")),
        response_headers: vec![
            field("Content-Type", "text/event-stream"),
            field("Content-Encoding", "gzip"),
        ],
        body_codings: vec![Coding::Gzip],
        stream_id: None,
        pushed_by_stream_id: None,
    })
}

fn sse_event() -> Record {
    Record::SseEvent(SseEvent {
        capture_time: time("20260321T141513.750000000Z"),
        session_id: id(1),
        host: host(),
        connection_id: id(7),
        sequence: 1,
        payload: utf8("data: hello\n\n"),
    })
}

fn sse_close() -> Record {
    Record::SseClose(SseClose {
        capture_time: time("20260321T141520.000000000Z"),
        session_id: id(1),
        host: host(),
        connection_id: id(7),
        sequence: 2,
        event_count: 1,
        trailing: utf8(""),
        response_trailers: None,
        late_request_body: utf8(""),
        late_request_body_incomplete: false,
        end_reason: SseEndReason::NormalEnd,
        error: None,
        undecoded: None,
    })
}

fn session_open() -> Record {
    Record::SessionOpen(SessionOpen {
        capture_time: time("20260321T141500.000000000Z"),
        session_id: id(1),
        host: host(),
        sequence: 0,
        scheme: Scheme::Https,
        authority: text("api.example.com:443"),
        server_name: Some(text("api.example.com")),
        client_alpn: Some(vec![text("h2"), text("http/1.1")]),
        server_alpn: Some(text("http/1.1")),
        listener_kind: ListenerKind::Transparent,
        listener_address: "127.0.0.1:443".to_owned(),
        protocol: SessionProtocol::Http1x,
    })
}

fn session_settings() -> Record {
    Record::SessionSettings(SessionSettings {
        capture_time: time("20260321T150000.100000000Z"),
        session_id: id(0xb),
        host: host(),
        sequence: 1,
        direction: Direction::ServerToClient,
        settings: vec![
            Setting { id: 1, value: 4096 },
            Setting { id: 255, value: 7 },
        ],
    })
}

fn session_goaway() -> Record {
    Record::SessionGoaway(SessionGoaway {
        capture_time: time("20260321T150030.000000000Z"),
        session_id: id(0xb),
        host: host(),
        sequence: 2,
        direction: Direction::ServerToClient,
        last_stream_id: 7,
        error_code: 0,
        debug_data: text("graceful shutdown"),
    })
}

fn session_switch() -> Record {
    Record::SessionSwitch(SessionSwitch {
        capture_time: time("20260321T141510.020000000Z"),
        session_id: id(1),
        host: host(),
        sequence: 1,
        from_protocol: SessionProtocol::Http1x,
        to_protocol: SwitchTarget::WebSocket,
        connection_id: Some(id(5)),
    })
}

fn session_close() -> Record {
    Record::SessionClose(SessionClose {
        capture_time: time("20260321T141535.000000000Z"),
        session_id: id(1),
        host: host(),
        sequence: 2,
        exchange_count: 6,
        end_reason: SessionEndReason::UpstreamClosed,
        error: None,
    })
}

/// The twelve Records, in the order of the reference stream.
fn records() -> Vec<Record> {
    vec![
        http_exchange(),
        ws_open(),
        ws_message(),
        ws_close(),
        sse_open(),
        sse_event(),
        sse_close(),
        session_open(),
        session_settings(),
        session_goaway(),
        session_switch(),
        session_close(),
    ]
}

/// The YAML text that the emitter writes for `records`.
fn emit(records: &[Record]) -> String {
    let mut out = Vec::new();
    for record in records {
        let host_dir = host_dir_name(record.host()).unwrap();
        let node = to_node(
            record,
            &PayloadContext {
                host_dir: &host_dir,
            },
        )
        .unwrap();
        write_document(&node, &mut out);
    }
    String::from_utf8(out).unwrap()
}

/// The text of the first fenced yaml block that follows the heading `## Reference Elements`
/// or `### Reference Elements`.
fn reference_block(markdown: &str) -> String {
    let after = markdown
        .split_once("Reference Elements\n")
        .expect("a Reference Elements heading")
        .1;
    let after = after.split_once("```yaml\n").expect("a yaml fence").1;
    let (block, _) = after.split_once("\n```\n").expect("a closing fence");
    format!("{block}\n")
}

#[test]
fn fixture_equals_the_emitter_output_for_the_twelve_records() {
    let records = records();
    assert_eq!(records.len(), 12);
    assert_eq!(emit(&records), FIXTURE);
}

#[test]
fn fixture_has_one_document_per_kind_in_schema_order() {
    let documents = yaml12_strict::parse_stream(FIXTURE.as_bytes()).unwrap();
    let kinds: Vec<&str> = documents
        .iter()
        .map(|d| match d.get("kind") {
            Some(YamlTree::Str(kind)) => kind.as_str(),
            other => panic!("no kind: {other:?}"),
        })
        .collect();
    let expected: Vec<&str> = mitm_record::record::RecordKind::ALL
        .iter()
        .map(|kind| kind.as_str())
        .collect();
    assert_eq!(kinds, expected);
}

#[test]
fn both_readers_parse_the_fixture_to_the_same_trees() {
    let strict = yaml12_strict::parse_stream(FIXTURE.as_bytes()).unwrap();
    let saphyr = yaml12_saphyr::parse_stream(FIXTURE).unwrap();
    assert_eq!(strict.len(), 12);
    assert_eq!(strict, saphyr);
}

#[test]
fn fixture_documents_decode_to_the_records() {
    let trees = yaml12_saphyr::parse_stream(FIXTURE).unwrap();
    let records = records();
    assert_eq!(trees.len(), records.len());
    let spilled_id = SpillId::new(id(100));
    let reader = |path: &str| -> Result<SpillFile, String> {
        let expected = "ready/api.example.com/payload/20260321T141507.123456789Z_\
                        5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000003_res.bin";
        if path == expected {
            Ok(SpillFile {
                id: spilled_id,
                bytes: vec![0; usize::try_from(SPILLED_LEN).unwrap()],
            })
        } else {
            Err(format!("unexpected Payload_File {path}"))
        }
    };
    for (tree, record) in trees.iter().zip(&records) {
        let decoded = decode_record(tree, &reader).unwrap();
        assert_eq!(&decoded, record, "kind {}", record.kind().as_str());
    }
}

#[test]
fn spool_format_steering_copy_equals_the_fixture() {
    assert_eq!(reference_block(SPOOL_FORMAT), FIXTURE);
}

#[test]
fn design_copy_equals_the_fixture() {
    assert_eq!(reference_block(DESIGN), FIXTURE);
}
