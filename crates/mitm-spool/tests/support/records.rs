//! `proptest` strategies for synthetic Records of all twelve kinds.
//!
//! Every strategy builds a valid Record directly, with no filtering and no `prop_assume!`:
//!
//! - Every optional key is present in some cases and absent in others.
//! - Text and payloads cover UTF-8 and non-UTF-8 bytes, the empty string, control characters,
//!   U+2028, U+FEFF, and astral characters.
//! - Header lists repeat names and mix their case, and [`yaml_special_headers`] draws names and
//!   values that a YAML 1.1 reader would turn into booleans, nulls, or numbers.
//! - Payload sizes sit on both sides of the Inline_Payload_Limit that the caller passes in
//!   (`limit`): empty, a few bytes, `limit - 1`, `limit`, `limit + 1`, and a little more. A
//!   payload longer than `limit` is a [`Payload::Spilled`] whose bytes are returned in
//!   [`Synthetic::spills`], so a test can write them through `SpoolHandle::create_spill`.
//! - Hosts are arbitrary bytes, plain DNS names, and IP literals.
//! - Numeric fields stay within the integer range of Requirement 5 criterion 5
//!   ([`MAX_INT`]).
//!
//! A test picks a small `limit` (for example 64) so that the large cases stay cheap.

use mitm_record::NormalizedHost;
use mitm_record::http::{
    BodyState, Coding, HttpExchange, HttpProtocol, HttpResponse, InterimResponse,
};
use mitm_record::ids::{GeneratedId, IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::{Payload, SpillId};
use mitm_record::record::{Record, RecordKind};
use mitm_record::session::{
    Direction, ListenerKind, Scheme, SessionClose, SessionEndReason, SessionGoaway, SessionOpen,
    SessionProtocol, SessionSettings, SessionSwitch, Setting, SwitchTarget,
};
use mitm_record::sse::{SseClose, SseEndReason, SseEvent, SseOpen};
use mitm_record::text::{Field, Text};
use mitm_record::ws::{
    CloseFrame, DecodedFormat, Peer, WsClose, WsEndReason, WsMessage, WsOpcode, WsOpen,
};
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;

/// The largest integer that an Element may hold (Requirement 5 criterion 5).
pub const MAX_INT: u64 = 9_007_199_254_740_991;

/// The last second that a `SpoolTimestamp` accepts, 9999-12-31T23:59:59Z.
const MAX_TIMESTAMP_SECS: u64 = 253_402_300_799;

/// The bytes of one Spill_File that a test has to create for a [`Payload::Spilled`] value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillBytes {
    /// The identifier that the Record's payload names.
    pub id: SpillId,
    /// The exact bytes of the payload.
    pub bytes: Vec<u8>,
}

/// A generated Record and the bytes behind each of its spilled payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synthetic {
    /// The Record.
    pub record: Record,
    /// One entry per `Payload::Spilled` in the Record, in the order of `Record::payloads`
    /// plus the nested ones that it lists.
    pub spills: Vec<SpillBytes>,
}

impl Synthetic {
    /// Returns the bytes of the Spill_File named by `id`.
    pub fn spill_bytes(&self, id: SpillId) -> Option<&[u8]> {
        self.spills
            .iter()
            .find(|spill| spill.id == id)
            .map(|spill| spill.bytes.as_slice())
    }
}

/// Builds the identifiers and payloads of one Record.
struct Builder {
    generator: IdGenerator,
    spills: Vec<SpillBytes>,
    limit: usize,
}

impl Builder {
    fn new(run: u128, limit: usize) -> Self {
        Builder {
            generator: IdGenerator::new(RunId::from_u128(run)),
            spills: Vec::new(),
            limit,
        }
    }

    fn id(&self) -> GeneratedId {
        self.generator.next()
    }

    /// Returns the inline form of `bytes`, or a spilled payload when they exceed the limit.
    fn payload(&mut self, bytes: &[u8]) -> Payload {
        if bytes.len() <= self.limit {
            return Payload::inline(bytes);
        }
        let id = SpillId::new(self.id());
        self.spills.push(SpillBytes {
            id,
            bytes: bytes.to_vec(),
        });
        Payload::Spilled {
            spill: id,
            len: bytes.len() as u64,
        }
    }

    fn body(&mut self, spec: &BodySpec) -> BodyState {
        BodyState {
            payload: self.payload(&spec.bytes),
            incomplete: spec.incomplete,
            decoded: spec.decoded.clone(),
        }
    }

    fn finish(self, record: Record) -> Synthetic {
        Synthetic {
            record,
            spills: self.spills,
        }
    }
}

/// Run identifier, Capture_Time, and host shared by the fields of one Record.
#[derive(Debug, Clone)]
struct Env {
    run: u128,
    time: SpoolTimestamp,
    host: NormalizedHost,
}

#[derive(Debug, Clone)]
struct BodySpec {
    bytes: Vec<u8>,
    incomplete: bool,
    decoded: Option<Vec<Coding>>,
}

#[derive(Debug, Clone)]
struct ResponseSpec {
    status: u16,
    reason: Option<Text>,
    headers: Vec<Field>,
    body: BodySpec,
    trailers: Option<Vec<Field>>,
}

// ---------------------------------------------------------------------------------------
// Scalars, text, and headers
// ---------------------------------------------------------------------------------------

/// An integer in the range an Element may hold, weighted toward small values and the bounds.
pub fn int() -> BoxedStrategy<u64> {
    prop_oneof![
        4 => 0u64..8,
        2 => 0..=MAX_INT,
        1 => Just(MAX_INT),
    ]
    .boxed()
}

fn sequence() -> BoxedStrategy<u64> {
    int()
}

fn timestamp() -> BoxedStrategy<SpoolTimestamp> {
    (0u64..=MAX_TIMESTAMP_SECS, 0u32..1_000_000_000)
        .prop_map(|(secs, nanos)| {
            // `secs` is at most the last second that `SpoolTimestamp` accepts.
            SpoolTimestamp::from_duration(std::time::Duration::new(secs, nanos))
                .expect("generated time is in range")
        })
        .boxed()
}

/// A Normalized_Host: a plain DNS name, an IPv4 or bracketed IPv6 literal, the empty host, a
/// host of arbitrary bytes, or non-ASCII text.
pub fn host() -> BoxedStrategy<NormalizedHost> {
    let bytes: BoxedStrategy<Vec<u8>> = prop_oneof![
        4 => "[a-z0-9]{1,8}(\\.[a-z0-9]{1,8}){0,3}".prop_map(String::into_bytes),
        1 => "[0-9]{1,3}(\\.[0-9]{1,3}){3}".prop_map(String::into_bytes),
        1 => "[0-9a-f]{1,4}(:[0-9a-f]{1,4}){1,7}"
            .prop_map(|literal| format!("[{literal}]").into_bytes()),
        1 => Just(Vec::new()),
        2 => vec(any::<u8>(), 0..24),
        1 => "\\PC{1,6}".prop_map(String::into_bytes),
    ]
    .boxed();
    bytes.prop_map(NormalizedHost::from_normalized).boxed()
}

fn env() -> BoxedStrategy<Env> {
    (any::<u128>(), timestamp(), host())
        .prop_map(|(run, time, host)| Env { run, time, host })
        .boxed()
}

const ODD_STRINGS: &[&str] = &[
    "",
    " ",
    "\t",
    "\r\n",
    "a\nb",
    "a\u{0}b",
    "\u{7f}",
    "\u{85}",
    "\u{2028}",
    "\u{2029}",
    "\u{feff}",
    "\u{feff}a",
    "\u{1f600}",
    "caf\u{e9}",
    "\u{10ffff}",
    "\"quoted\"",
    "back\\slash",
];

/// Bytes of a general text value: printable ASCII, arbitrary Unicode, the odd strings above,
/// and arbitrary bytes that are mostly not UTF-8.
fn text_bytes() -> BoxedStrategy<Vec<u8>> {
    prop_oneof![
        4 => "[ -~]{0,16}".prop_map(String::into_bytes),
        2 => "\\PC{0,8}".prop_map(String::into_bytes),
        2 => select(ODD_STRINGS.to_vec()).prop_map(|text| text.as_bytes().to_vec()),
        2 => vec(any::<u8>(), 0..12),
    ]
    .boxed()
}

/// A captured byte string in its single valid form (`Utf8` or `Bytes`).
pub fn text() -> BoxedStrategy<Text> {
    text_bytes()
        .prop_map(|bytes| Text::from_bytes(&bytes))
        .boxed()
}

/// A non-empty error or reason description.
fn error_string() -> BoxedStrategy<String> {
    prop_oneof![
        3 => "[ -~]{1,20}",
        1 => "\\PC{1,6}",
        1 => select(vec!["\u{2028}", "a\nb", "\u{feff}", "\u{1f600}", " "]).prop_map(str::to_owned),
    ]
    .boxed()
}

fn ordinary_name() -> BoxedStrategy<Text> {
    prop_oneof![
        4 => select(vec![
            "Host",
            "host",
            "HOST",
            "Content-Type",
            "content-type",
            "X-Repeat",
            "x-repeat",
            "X-REPEAT",
            "Set-Cookie",
            "set-cookie",
            ":authority",
        ])
        .prop_map(|name| Text::from_bytes(name.as_bytes())),
        2 => "[A-Za-z0-9-]{1,12}".prop_map(|name| Text::from_bytes(name.as_bytes())),
        1 => text(),
    ]
    .boxed()
}

fn ordinary_field() -> BoxedStrategy<Field> {
    (ordinary_name(), text())
        .prop_map(|(name, value)| Field { name, value })
        .boxed()
}

const YAML_WORDS: &[&str] = &[
    "yes", "no", "y", "n", "on", "off", "true", "false", "null", "Null", "~", "0o17", "0x1F", "12",
    "-3", "1e3", ".inf", ".nan", "", " ", "  ", "\t", " \t ", "\n",
];

const YAML_INDICATORS: &[&str] = &["-", "?", ":", "#", "&", "*", "!", "|", ">", "%", "@", "`"];

const YAML_INFIXES: &[&str] = &[": ", " #", " # ", ": #", "a: b"];

const CONTROL_BYTES: &[u8] = &[
    0x00, 0x01, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x1b, 0x1f, 0x7f,
];

/// A header name or value that a YAML reader might misread: the words and numbers of YAML 1.1
/// and 1.2, strings that begin with an indicator, strings with `: ` and ` #`, whitespace-only
/// strings, control characters, U+2028, U+FEFF, non-ASCII text, and non-UTF-8 bytes.
pub fn yaml_special_text() -> BoxedStrategy<Text> {
    let bytes: BoxedStrategy<Vec<u8>> = prop_oneof![
        4 => select(YAML_WORDS.to_vec()).prop_map(|word| word.as_bytes().to_vec()),
        3 => (select(YAML_INDICATORS.to_vec()), "[ -~]{0,6}")
            .prop_map(|(indicator, rest)| format!("{indicator}{rest}").into_bytes()),
        2 => ("[a-z]{1,4}", select(YAML_INFIXES.to_vec()), "[a-z]{0,4}")
            .prop_map(|(head, infix, tail)| format!("{head}{infix}{tail}").into_bytes()),
        2 => vec(select(CONTROL_BYTES.to_vec()), 1..4),
        1 => select(vec!["\u{2028}", "\u{feff}", "a\u{2028}b", "\u{feff}yes"])
            .prop_map(|text| text.as_bytes().to_vec()),
        1 => "\\PC{1,6}".prop_map(String::into_bytes),
        2 => vec(0x80u8..=0xff, 1..5),
    ]
    .boxed();
    bytes.prop_map(|bytes| Text::from_bytes(&bytes)).boxed()
}

fn special_field() -> BoxedStrategy<Field> {
    (yaml_special_text(), yaml_special_text())
        .prop_map(|(name, value)| Field { name, value })
        .boxed()
}

/// A non-empty header list whose names and values are YAML-special: pure special fields, or
/// special fields mixed with ordinary ones, in order and with repeats.
pub fn yaml_special_headers() -> BoxedStrategy<Vec<Field>> {
    prop_oneof![
        vec(special_field(), 1..6),
        vec(prop_oneof![special_field(), ordinary_field()], 1..8),
    ]
    .boxed()
}

/// A header list (also used for Trailers): empty, ordinary with repeated and mixed-case
/// names, or YAML-special.
pub fn headers() -> BoxedStrategy<Vec<Field>> {
    prop_oneof![
        1 => Just(Vec::new()),
        4 => vec(ordinary_field(), 1..6),
        3 => yaml_special_headers(),
    ]
    .boxed()
}

// ---------------------------------------------------------------------------------------
// Payload bytes
// ---------------------------------------------------------------------------------------

/// The bytes of one payload: sizes on both sides of `limit`, valid UTF-8 (including control
/// characters), arbitrary bytes, and short Unicode strings.
pub fn payload_bytes(limit: usize) -> BoxedStrategy<Vec<u8>> {
    let length = prop_oneof![
        2 => Just(0usize),
        3 => 1usize..=8,
        2 => 0usize..=limit,
        1 => Just(limit.saturating_sub(1)),
        1 => Just(limit),
        2 => Just(limit.saturating_add(1)),
        2 => limit.saturating_add(2)..=limit.saturating_add(40),
    ];
    let sized = length.prop_flat_map(|len| {
        prop_oneof![
            vec(0u8..0x80, len),
            vec(any::<u8>(), len),
            vec(0x80u8..=0xff, len),
        ]
    });
    prop_oneof![
        5 => sized,
        1 => "\\PC{0,6}".prop_map(String::into_bytes),
        1 => select(ODD_STRINGS.to_vec()).prop_map(|text| text.as_bytes().to_vec()),
    ]
    .boxed()
}

fn coding() -> BoxedStrategy<Coding> {
    select(vec![
        Coding::Gzip,
        Coding::Deflate,
        Coding::Br,
        Coding::Zstd,
    ])
    .boxed()
}

fn body(limit: usize) -> BoxedStrategy<BodySpec> {
    (
        payload_bytes(limit),
        any::<bool>(),
        option::of(vec(coding(), 1..3)),
    )
        .prop_map(|(bytes, incomplete, decoded)| BodySpec {
            bytes,
            incomplete,
            decoded,
        })
        .boxed()
}

// ---------------------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------------------

fn protocol() -> BoxedStrategy<HttpProtocol> {
    select(vec![
        HttpProtocol::Http10,
        HttpProtocol::Http11,
        HttpProtocol::Http2,
    ])
    .boxed()
}

fn interim_responses() -> BoxedStrategy<Option<Vec<InterimResponse>>> {
    option::of(vec(
        (100u16..200, headers()).prop_map(|(status, headers)| InterimResponse { status, headers }),
        1..3,
    ))
    .boxed()
}

fn response(limit: usize) -> BoxedStrategy<ResponseSpec> {
    (
        any::<u16>(),
        option::of(text()),
        headers(),
        body(limit),
        option::of(headers()),
    )
        .prop_map(|(status, reason, headers, body, trailers)| ResponseSpec {
            status,
            reason,
            headers,
            body,
            trailers,
        })
        .boxed()
}

/// Strategy for one `http_exchange` Record.
pub fn http_exchange(limit: usize) -> BoxedStrategy<Synthetic> {
    let head = (
        env(),
        int(),
        protocol(),
        text(),
        text(),
        headers(),
        body(limit),
        option::of(headers()),
    );
    let tail = (
        interim_responses(),
        option::of(response(limit)),
        int(),
        option::of(error_string()),
        option::of(any::<u32>()),
        option::of(any::<u32>()),
    );
    (head, tail)
        .prop_map(
            move |(
                (env, exchange, protocol, method, url, request_headers, request_body, req_trailers),
                (interim_responses, response, elapsed_ms, error, stream_id, pushed_by_stream_id),
            )| {
                let mut builder = Builder::new(env.run, limit);
                let session_id = builder.id();
                let exchange_id = builder.id();
                let request_body = builder.body(&request_body);
                let response = response.map(|spec| HttpResponse {
                    status: spec.status,
                    reason: spec.reason,
                    headers: spec.headers,
                    body: builder.body(&spec.body),
                    trailers: spec.trailers,
                });
                let record = Record::HttpExchange(HttpExchange {
                    capture_time: env.time,
                    session_id,
                    host: env.host,
                    exchange,
                    exchange_id,
                    protocol,
                    method,
                    url,
                    request_headers,
                    request_body,
                    request_trailers: req_trailers,
                    interim_responses,
                    response,
                    elapsed_ms,
                    error,
                    stream_id,
                    pushed_by_stream_id,
                });
                builder.finish(record)
            },
        )
        .boxed()
}

// ---------------------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------------------

fn direction() -> BoxedStrategy<Direction> {
    select(vec![Direction::ClientToServer, Direction::ServerToClient]).boxed()
}

fn peer() -> BoxedStrategy<Peer> {
    select(vec![Peer::Client, Peer::Server]).boxed()
}

/// Strategy for one `ws_open` Record.
pub fn ws_open(limit: usize) -> BoxedStrategy<Synthetic> {
    (
        env(),
        sequence(),
        int(),
        text(),
        headers(),
        any::<u16>(),
        headers(),
    )
        .prop_map(
            move |(env, sequence, exchange, url, request_headers, status, response_headers)| {
                let builder = Builder::new(env.run, limit);
                let record = Record::WsOpen(WsOpen {
                    capture_time: env.time,
                    session_id: builder.id(),
                    host: env.host,
                    connection_id: builder.id(),
                    sequence,
                    exchange,
                    url,
                    request_headers,
                    status,
                    response_headers,
                });
                builder.finish(record)
            },
        )
        .boxed()
}

/// Strategy for one `ws_message` Record.
pub fn ws_message(limit: usize) -> BoxedStrategy<Synthetic> {
    (
        (env(), sequence(), direction()),
        select(vec![WsOpcode::Text, WsOpcode::Binary]),
        payload_bytes(limit),
        (any::<bool>(), any::<bool>(), error_string()),
        option::of((
            payload_bytes(limit),
            select(vec![DecodedFormat::Gzip, DecodedFormat::Zlib]),
        )),
    )
        .prop_map(
            move |(
                (env, sequence, direction),
                opcode,
                bytes,
                (inflated, inflate_failed, error),
                decoded,
            )| {
                let mut builder = Builder::new(env.run, limit);
                let session_id = builder.id();
                let connection_id = builder.id();
                let payload = builder.payload(&bytes);
                let decoded = decoded.map(|(bytes, format)| (builder.payload(&bytes), format));
                let record = Record::WsMessage(WsMessage {
                    capture_time: env.time,
                    session_id,
                    host: env.host,
                    connection_id,
                    sequence,
                    direction,
                    opcode,
                    payload,
                    inflated,
                    inflate_failed,
                    error: inflate_failed.then_some(error),
                    decoded,
                });
                builder.finish(record)
            },
        )
        .boxed()
}

/// Strategy for one `ws_close` Record.
pub fn ws_close(limit: usize) -> BoxedStrategy<Synthetic> {
    let frame = (peer(), option::of(any::<u16>()), option::of(text()))
        .prop_map(|(peer, code, reason)| CloseFrame { peer, code, reason });
    (
        (env(), sequence(), int()),
        option::of(vec(frame, 0..3)),
        select(vec![
            WsEndReason::CloseFrame,
            WsEndReason::ClientClosed,
            WsEndReason::UpstreamClosed,
            WsEndReason::StreamReset,
            WsEndReason::HalfClosedTimeout,
            WsEndReason::Error,
            WsEndReason::CaptureStopped,
            WsEndReason::Shutdown,
        ]),
        error_string(),
    )
        .prop_map(
            move |((env, sequence, message_count), close_frames, end_reason, error)| {
                let builder = Builder::new(env.run, limit);
                let record = Record::WsClose(WsClose {
                    capture_time: env.time,
                    session_id: builder.id(),
                    host: env.host,
                    connection_id: builder.id(),
                    sequence,
                    message_count,
                    close_frames,
                    end_reason,
                    error: (end_reason == WsEndReason::Error).then_some(error),
                });
                builder.finish(record)
            },
        )
        .boxed()
}

// ---------------------------------------------------------------------------------------
// SSE
// ---------------------------------------------------------------------------------------

/// Strategy for one `sse_open` Record.
pub fn sse_open(limit: usize) -> BoxedStrategy<Synthetic> {
    let request = (
        env(),
        sequence(),
        int(),
        protocol(),
        text(),
        text(),
        headers(),
        payload_bytes(limit),
        any::<bool>(),
    );
    let response = (
        interim_responses(),
        any::<u16>(),
        option::of(text()),
        headers(),
        vec(coding(), 0..3),
        option::of(any::<u32>()),
        option::of(any::<u32>()),
    );
    (request, response)
        .prop_map(
            move |(
                (
                    env,
                    sequence,
                    exchange,
                    protocol,
                    method,
                    url,
                    request_headers,
                    request_body,
                    request_body_incomplete,
                ),
                (
                    interim_responses,
                    status,
                    reason,
                    response_headers,
                    body_codings,
                    stream_id,
                    pushed_by_stream_id,
                ),
            )| {
                let mut builder = Builder::new(env.run, limit);
                let session_id = builder.id();
                let connection_id = builder.id();
                let request_body = builder.payload(&request_body);
                let record = Record::SseOpen(SseOpen {
                    capture_time: env.time,
                    session_id,
                    host: env.host,
                    connection_id,
                    sequence,
                    exchange,
                    protocol,
                    method,
                    url,
                    request_headers,
                    request_body,
                    request_body_incomplete,
                    interim_responses,
                    status,
                    reason,
                    response_headers,
                    body_codings,
                    stream_id,
                    pushed_by_stream_id,
                });
                builder.finish(record)
            },
        )
        .boxed()
}

/// Strategy for one `sse_event` Record.
pub fn sse_event(limit: usize) -> BoxedStrategy<Synthetic> {
    (env(), sequence(), payload_bytes(limit))
        .prop_map(move |(env, sequence, bytes)| {
            let mut builder = Builder::new(env.run, limit);
            let session_id = builder.id();
            let connection_id = builder.id();
            let payload = builder.payload(&bytes);
            let record = Record::SseEvent(SseEvent {
                capture_time: env.time,
                session_id,
                host: env.host,
                connection_id,
                sequence,
                payload,
            });
            builder.finish(record)
        })
        .boxed()
}

/// Strategy for one `sse_close` Record.
pub fn sse_close(limit: usize) -> BoxedStrategy<Synthetic> {
    (
        (env(), sequence(), int()),
        (payload_bytes(limit), option::of(headers())),
        (payload_bytes(limit), any::<bool>()),
        (
            select(vec![
                SseEndReason::NormalEnd,
                SseEndReason::ClientDisconnect,
                SseEndReason::UpstreamError,
                SseEndReason::DecodeError,
                SseEndReason::CaptureError,
            ]),
            error_string(),
            option::of(payload_bytes(limit)),
        ),
    )
        .prop_map(
            move |(
                (env, sequence, event_count),
                (trailing, response_trailers),
                (late, late_request_body_incomplete),
                (end_reason, error, undecoded),
            )| {
                let mut builder = Builder::new(env.run, limit);
                let session_id = builder.id();
                let connection_id = builder.id();
                let trailing = builder.payload(&trailing);
                let late_request_body = builder.payload(&late);
                let has_error = !matches!(
                    end_reason,
                    SseEndReason::NormalEnd | SseEndReason::ClientDisconnect
                );
                let undecoded = if end_reason == SseEndReason::DecodeError {
                    undecoded.map(|bytes| builder.payload(&bytes))
                } else {
                    None
                };
                let record = Record::SseClose(SseClose {
                    capture_time: env.time,
                    session_id,
                    host: env.host,
                    connection_id,
                    sequence,
                    event_count,
                    trailing,
                    response_trailers,
                    late_request_body,
                    late_request_body_incomplete,
                    end_reason,
                    error: has_error.then_some(error),
                    undecoded,
                });
                builder.finish(record)
            },
        )
        .boxed()
}

// ---------------------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------------------

fn session_protocol() -> BoxedStrategy<SessionProtocol> {
    select(vec![SessionProtocol::Http1x, SessionProtocol::Http2]).boxed()
}

/// Strategy for one `session_open` Record.
pub fn session_open(limit: usize) -> BoxedStrategy<Synthetic> {
    (
        (env(), sequence()),
        select(vec![Scheme::Http, Scheme::Https]),
        text(),
        option::of(text()),
        option::of(vec(text(), 0..4)),
        option::of(text()),
        (
            select(vec![ListenerKind::Proxy, ListenerKind::Transparent]),
            "[ -~]{0,24}",
            session_protocol(),
        ),
    )
        .prop_map(
            move |(
                (env, sequence),
                scheme,
                authority,
                server_name,
                client_alpn,
                server_alpn,
                (listener_kind, listener_address, protocol),
            )| {
                let builder = Builder::new(env.run, limit);
                let record = Record::SessionOpen(SessionOpen {
                    capture_time: env.time,
                    session_id: builder.id(),
                    host: env.host,
                    sequence,
                    scheme,
                    authority,
                    server_name,
                    client_alpn,
                    server_alpn,
                    listener_kind,
                    listener_address,
                    protocol,
                });
                builder.finish(record)
            },
        )
        .boxed()
}

/// Strategy for one `session_settings` Record.
pub fn session_settings(limit: usize) -> BoxedStrategy<Synthetic> {
    let setting = (any::<u32>(), any::<u32>()).prop_map(|(id, value)| Setting { id, value });
    (env(), sequence(), direction(), vec(setting, 0..6))
        .prop_map(move |(env, sequence, direction, settings)| {
            let builder = Builder::new(env.run, limit);
            let record = Record::SessionSettings(SessionSettings {
                capture_time: env.time,
                session_id: builder.id(),
                host: env.host,
                sequence,
                direction,
                settings,
            });
            builder.finish(record)
        })
        .boxed()
}

/// Strategy for one `session_goaway` Record.
pub fn session_goaway(limit: usize) -> BoxedStrategy<Synthetic> {
    (
        env(),
        sequence(),
        direction(),
        any::<u32>(),
        any::<u32>(),
        text(),
    )
        .prop_map(
            move |(env, sequence, direction, last_stream_id, error_code, debug_data)| {
                let builder = Builder::new(env.run, limit);
                let record = Record::SessionGoaway(SessionGoaway {
                    capture_time: env.time,
                    session_id: builder.id(),
                    host: env.host,
                    sequence,
                    direction,
                    last_stream_id,
                    error_code,
                    debug_data,
                });
                builder.finish(record)
            },
        )
        .boxed()
}

/// Strategy for one `session_switch` Record.
pub fn session_switch(limit: usize) -> BoxedStrategy<Synthetic> {
    (
        env(),
        sequence(),
        session_protocol(),
        select(vec![SwitchTarget::Http2, SwitchTarget::WebSocket]),
        any::<bool>(),
    )
        .prop_map(
            move |(env, sequence, from_protocol, to_protocol, with_connection)| {
                let builder = Builder::new(env.run, limit);
                let session_id = builder.id();
                let connection_id = with_connection.then(|| builder.id());
                let record = Record::SessionSwitch(SessionSwitch {
                    capture_time: env.time,
                    session_id,
                    host: env.host,
                    sequence,
                    from_protocol,
                    to_protocol,
                    connection_id,
                });
                builder.finish(record)
            },
        )
        .boxed()
}

/// Strategy for one `session_close` Record.
pub fn session_close(limit: usize) -> BoxedStrategy<Synthetic> {
    (
        env(),
        sequence(),
        int(),
        select(vec![
            SessionEndReason::ClientClosed,
            SessionEndReason::UpstreamClosed,
            SessionEndReason::TargetChanged,
            SessionEndReason::Error,
            SessionEndReason::CaptureStopped,
            SessionEndReason::Shutdown,
        ]),
        error_string(),
    )
        .prop_map(move |(env, sequence, exchange_count, end_reason, error)| {
            let builder = Builder::new(env.run, limit);
            let record = Record::SessionClose(SessionClose {
                capture_time: env.time,
                session_id: builder.id(),
                host: env.host,
                sequence,
                exchange_count,
                end_reason,
                error: (end_reason == SessionEndReason::Error).then_some(error),
            });
            builder.finish(record)
        })
        .boxed()
}

// ---------------------------------------------------------------------------------------
// All kinds
// ---------------------------------------------------------------------------------------

/// Strategy for one Record of `kind`.
pub fn record_of_kind(kind: RecordKind, limit: usize) -> BoxedStrategy<Synthetic> {
    match kind {
        RecordKind::HttpExchange => http_exchange(limit),
        RecordKind::WsOpen => ws_open(limit),
        RecordKind::WsMessage => ws_message(limit),
        RecordKind::WsClose => ws_close(limit),
        RecordKind::SseOpen => sse_open(limit),
        RecordKind::SseEvent => sse_event(limit),
        RecordKind::SseClose => sse_close(limit),
        RecordKind::SessionOpen => session_open(limit),
        RecordKind::SessionSettings => session_settings(limit),
        RecordKind::SessionGoaway => session_goaway(limit),
        RecordKind::SessionSwitch => session_switch(limit),
        RecordKind::SessionClose => session_close(limit),
    }
}

/// Strategy for one Record of any of the twelve kinds, each equally likely.
pub fn any_record(limit: usize) -> BoxedStrategy<Synthetic> {
    select(RecordKind::ALL.to_vec())
        .prop_flat_map(move |kind| record_of_kind(kind, limit))
        .boxed()
}

/// Strategy for a list of Records of any kind, with `count` entries.
pub fn any_records(
    limit: usize,
    count: impl Into<proptest::collection::SizeRange>,
) -> BoxedStrategy<Vec<Synthetic>> {
    vec(any_record(limit), count).boxed()
}
