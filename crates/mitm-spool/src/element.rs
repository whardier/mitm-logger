//! element: turns one Record into the YAML node tree of its Element (the "Element schema,
//! version 1" of the spool design; Requirement 5 criteria 2, 9, and 11 to 14), and holds the
//! RFC 4648 base64 encoder and decoder that the labelled byte strings use.
//!
//! Keys are written in the order of the schema. An absent optional value omits its key, and
//! no null is ever written.

use std::fmt;

use mitm_record::http::{BodyState, HttpExchange, InterimResponse};
use mitm_record::ids::GeneratedId;
use mitm_record::payload::{Payload, PayloadTag};
use mitm_record::record::{Record, SCHEMA_VERSION, record_identifier};
use mitm_record::session::{
    SessionClose, SessionGoaway, SessionOpen, SessionSettings, SessionSwitch,
};
use mitm_record::sse::{SseClose, SseEvent, SseOpen};
use mitm_record::text::{Field, Text};
use mitm_record::ws::{WsClose, WsMessage, WsOpen};

use crate::layout::{PAYLOAD_DIR, READY_DIR, payload_file_name};
use crate::yaml::Node;
use crate::yaml::scalar::IntOutOfRange;

/// Why a Record could not become an Element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementError {
    /// An integer of the Record is above the largest integer a Batch_File holds.
    IntOutOfRange(IntOutOfRange),
}

impl fmt::Display for ElementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ElementError::IntOutOfRange(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ElementError {}

impl From<IntOutOfRange> for ElementError {
    fn from(error: IntOutOfRange) -> Self {
        ElementError::IntOutOfRange(error)
    }
}

/// What the Element needs to know about the Spool to write a spilled payload's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadContext<'a> {
    /// The Host_Directory name of the Record's Normalized_Host (`layout::host_dir_name`).
    pub host_dir: &'a str,
}

/// The values every key of one Element is written from.
struct Ctx<'a> {
    record_id: &'a str,
    payloads: PayloadContext<'a>,
}

/// An ordered list of mapping entries under construction.
#[derive(Default)]
struct Entries(Vec<(&'static str, Node)>);

impl Entries {
    fn add(&mut self, key: &'static str, node: Node) {
        self.0.push((key, node));
    }

    fn int(&mut self, key: &'static str, value: u64) -> Result<(), ElementError> {
        self.add(key, Node::int(value)?);
        Ok(())
    }

    fn string(&mut self, key: &'static str, value: &str) {
        self.add(key, Node::Str(value.to_owned()));
    }

    fn flag(&mut self, key: &'static str, value: bool) {
        self.add(key, Node::Bool(value));
    }

    /// Writes `key: true` and nothing when the value is false.
    fn flag_if_true(&mut self, key: &'static str, value: bool) {
        if value {
            self.flag(key, true);
        }
    }

    fn text(&mut self, key: &'static str, value: &Text) {
        self.add(key, text_node(value));
    }

    fn opt_text(&mut self, key: &'static str, value: Option<&Text>) {
        if let Some(value) = value {
            self.text(key, value);
        }
    }

    fn opt_string(&mut self, key: &'static str, value: Option<&str>) {
        if let Some(value) = value {
            self.string(key, value);
        }
    }

    fn opt_int(&mut self, key: &'static str, value: Option<u64>) -> Result<(), ElementError> {
        if let Some(value) = value {
            self.int(key, value)?;
        }
        Ok(())
    }

    fn fields(&mut self, key: &'static str, fields: &[Field]) {
        self.add(key, fields_node(fields));
    }

    fn opt_fields(&mut self, key: &'static str, fields: Option<&[Field]>) {
        if let Some(fields) = fields {
            self.fields(key, fields);
        }
    }

    fn payload(
        &mut self,
        key: &'static str,
        payload: &Payload,
        tag: PayloadTag,
        ctx: &Ctx<'_>,
    ) -> Result<(), ElementError> {
        self.add(key, payload_node(payload, tag, ctx)?);
        Ok(())
    }

    fn finish(self) -> Node {
        Node::Map(self.0)
    }
}

/// Builds the node tree of the Element of `record`.
pub fn to_node(record: &Record, payloads: &PayloadContext<'_>) -> Result<Node, ElementError> {
    let record_id = record_identifier(record);
    let ctx = Ctx {
        record_id: &record_id,
        payloads: *payloads,
    };
    let mut e = Entries::default();
    e.string("kind", record.kind().as_str());
    e.int("schema_version", u64::from(SCHEMA_VERSION))?;
    e.string("record_id", &record_id);
    e.string("capture_time", &record.capture_time().render());
    e.string("session_id", &record.session_id().to_string());
    e.text("host", &Text::from_bytes(record.host().as_bytes()));
    if let Some(connection) = record.connection_id() {
        e.string("connection_id", &connection.to_string());
    }
    e.opt_int("sequence", record.sequence())?;
    match record {
        Record::HttpExchange(r) => http_exchange(&mut e, r, &ctx)?,
        Record::WsOpen(r) => ws_open(&mut e, r)?,
        Record::WsMessage(r) => ws_message(&mut e, r, &ctx)?,
        Record::WsClose(r) => ws_close(&mut e, r)?,
        Record::SseOpen(r) => sse_open(&mut e, r, &ctx)?,
        Record::SseEvent(r) => sse_event(&mut e, r, &ctx)?,
        Record::SseClose(r) => sse_close(&mut e, r, &ctx)?,
        Record::SessionOpen(r) => session_open(&mut e, r),
        Record::SessionSettings(r) => session_settings(&mut e, r)?,
        Record::SessionGoaway(r) => session_goaway(&mut e, r)?,
        Record::SessionSwitch(r) => session_switch(&mut e, r),
        Record::SessionClose(r) => session_close(&mut e, r)?,
    }
    Ok(e.finish())
}

/// A `text` value: a string, or labelled base64 when the bytes are not valid UTF-8.
fn text_node(text: &Text) -> Node {
    match text {
        Text::Utf8(value) => Node::Str(value.clone()),
        Text::Bytes(bytes) => Node::Map(vec![
            ("encoding", Node::Str("base64".to_owned())),
            ("data", Node::Str(base64_encode(bytes))),
        ]),
    }
}

/// A `fields` value: a sequence of `{name, value}` mappings in received order.
fn fields_node(fields: &[Field]) -> Node {
    Node::Seq(
        fields
            .iter()
            .map(|field| {
                Node::Map(vec![
                    ("name", text_node(&field.name)),
                    ("value", text_node(&field.value)),
                ])
            })
            .collect(),
    )
}

/// A `payload` value: inline `utf8` or `base64` data, or a `file` reference (Requirement 8
/// criterion 4).
fn payload_node(payload: &Payload, tag: PayloadTag, ctx: &Ctx<'_>) -> Result<Node, ElementError> {
    let (encoding, last) = match payload {
        Payload::Utf8(text) => ("utf8", ("data", Node::Str(text.clone()))),
        Payload::Base64(bytes) => ("base64", ("data", Node::Str(base64_encode(bytes)))),
        Payload::Spilled { .. } => {
            let path = format!(
                "{READY_DIR}/{}/{PAYLOAD_DIR}/{}",
                ctx.payloads.host_dir,
                payload_file_name(ctx.record_id, tag)
            );
            ("file", ("path", Node::Str(path)))
        }
    };
    Ok(Node::Map(vec![
        ("encoding", Node::Str(encoding.to_owned())),
        ("length", Node::int(payload.len())?),
        last,
    ]))
}

fn codings_node(codings: &[mitm_record::http::Coding]) -> Node {
    Node::Seq(
        codings
            .iter()
            .map(|coding| Node::Str(coding.as_str().to_owned()))
            .collect(),
    )
}

fn interim_node(interim: &[InterimResponse]) -> Result<Node, ElementError> {
    let mut items = Vec::with_capacity(interim.len());
    for response in interim {
        items.push(Node::Map(vec![
            ("status", Node::int(u64::from(response.status))?),
            ("headers", fields_node(&response.headers)),
        ]));
    }
    Ok(Node::Seq(items))
}

/// The key names of one body of an exchange.
struct BodyKeys {
    body: &'static str,
    incomplete: &'static str,
    decoded: &'static str,
    codings: &'static str,
}

const REQUEST_BODY_KEYS: BodyKeys = BodyKeys {
    body: "request_body",
    incomplete: "request_body_incomplete",
    decoded: "request_body_decoded",
    codings: "request_body_codings",
};

const RESPONSE_BODY_KEYS: BodyKeys = BodyKeys {
    body: "response_body",
    incomplete: "response_body_incomplete",
    decoded: "response_body_decoded",
    codings: "response_body_codings",
};

fn body_entries(
    e: &mut Entries,
    state: &BodyState,
    keys: &BodyKeys,
    tag: PayloadTag,
    ctx: &Ctx<'_>,
) -> Result<(), ElementError> {
    e.payload(keys.body, &state.payload, tag, ctx)?;
    e.flag_if_true(keys.incomplete, state.incomplete);
    e.flag(keys.decoded, state.decoded.is_some());
    if let Some(codings) = &state.decoded {
        e.add(keys.codings, codings_node(codings));
    }
    Ok(())
}

fn http_exchange(e: &mut Entries, r: &HttpExchange, ctx: &Ctx<'_>) -> Result<(), ElementError> {
    e.int("exchange", r.exchange)?;
    e.string("protocol", r.protocol.as_str());
    e.text("method", &r.method);
    e.text("url", &r.url);
    e.fields("request_headers", &r.request_headers);
    body_entries(e, &r.request_body, &REQUEST_BODY_KEYS, PayloadTag::Req, ctx)?;
    e.opt_fields("request_trailers", r.request_trailers.as_deref());
    if let Some(interim) = &r.interim_responses {
        e.add("interim_responses", interim_node(interim)?);
    }
    if let Some(response) = &r.response {
        e.int("status", u64::from(response.status))?;
        e.opt_text("reason", response.reason.as_ref());
        e.fields("response_headers", &response.headers);
        body_entries(e, &response.body, &RESPONSE_BODY_KEYS, PayloadTag::Res, ctx)?;
        e.opt_fields("response_trailers", response.trailers.as_deref());
    }
    e.int("elapsed_ms", r.elapsed_ms)?;
    e.opt_string("error", r.error.as_deref());
    e.opt_int("stream_id", r.stream_id.map(u64::from))?;
    if let Some(pushed_by) = r.pushed_by_stream_id {
        e.flag("pushed", true);
        e.int("pushed_by_stream_id", u64::from(pushed_by))?;
    }
    Ok(())
}

fn ws_open(e: &mut Entries, r: &WsOpen) -> Result<(), ElementError> {
    e.int("exchange", r.exchange)?;
    e.text("url", &r.url);
    e.fields("request_headers", &r.request_headers);
    e.int("status", u64::from(r.status))?;
    e.fields("response_headers", &r.response_headers);
    Ok(())
}

fn ws_message(e: &mut Entries, r: &WsMessage, ctx: &Ctx<'_>) -> Result<(), ElementError> {
    e.string("direction", r.direction.as_str());
    e.string("opcode", r.opcode.as_str());
    e.payload("payload", &r.payload, PayloadTag::Payload, ctx)?;
    e.flag("inflated", r.inflated);
    e.flag("inflate_failed", r.inflate_failed);
    e.opt_string("error", r.error.as_deref());
    if let Some((decoded, format)) = &r.decoded {
        e.payload("decoded", decoded, PayloadTag::Decoded, ctx)?;
        e.string("decoded_format", format.as_str());
    }
    Ok(())
}

fn ws_close(e: &mut Entries, r: &WsClose) -> Result<(), ElementError> {
    e.int("message_count", r.message_count)?;
    if let Some(frames) = &r.close_frames {
        let mut items = Vec::with_capacity(frames.len());
        for frame in frames {
            let mut item = Entries::default();
            item.string("peer", frame.peer.as_str());
            item.opt_int("code", frame.code.map(u64::from))?;
            item.opt_text("reason", frame.reason.as_ref());
            items.push(item.finish());
        }
        e.add("close_frames", Node::Seq(items));
    }
    e.string("end_reason", r.end_reason.as_str());
    e.opt_string("error", r.error.as_deref());
    Ok(())
}

fn sse_open(e: &mut Entries, r: &SseOpen, ctx: &Ctx<'_>) -> Result<(), ElementError> {
    e.int("exchange", r.exchange)?;
    e.string("protocol", r.protocol.as_str());
    e.text("method", &r.method);
    e.text("url", &r.url);
    e.fields("request_headers", &r.request_headers);
    e.payload("request_body", &r.request_body, PayloadTag::Req, ctx)?;
    e.flag_if_true("request_body_incomplete", r.request_body_incomplete);
    if let Some(interim) = &r.interim_responses {
        e.add("interim_responses", interim_node(interim)?);
    }
    e.int("status", u64::from(r.status))?;
    e.opt_text("reason", r.reason.as_ref());
    e.fields("response_headers", &r.response_headers);
    e.add("body_codings", codings_node(&r.body_codings));
    e.opt_int("stream_id", r.stream_id.map(u64::from))?;
    if let Some(pushed_by) = r.pushed_by_stream_id {
        e.flag("pushed", true);
        e.int("pushed_by_stream_id", u64::from(pushed_by))?;
    }
    Ok(())
}

fn sse_event(e: &mut Entries, r: &SseEvent, ctx: &Ctx<'_>) -> Result<(), ElementError> {
    e.payload("payload", &r.payload, PayloadTag::Payload, ctx)
}

fn sse_close(e: &mut Entries, r: &SseClose, ctx: &Ctx<'_>) -> Result<(), ElementError> {
    e.int("event_count", r.event_count)?;
    e.payload("trailing", &r.trailing, PayloadTag::Trailing, ctx)?;
    e.opt_fields("response_trailers", r.response_trailers.as_deref());
    e.payload(
        "late_request_body",
        &r.late_request_body,
        PayloadTag::Late,
        ctx,
    )?;
    e.flag_if_true(
        "late_request_body_incomplete",
        r.late_request_body_incomplete,
    );
    e.string("end_reason", r.end_reason.as_str());
    e.opt_string("error", r.error.as_deref());
    if let Some(undecoded) = &r.undecoded {
        e.payload("undecoded", undecoded, PayloadTag::Undecoded, ctx)?;
    }
    Ok(())
}

fn session_open(e: &mut Entries, r: &SessionOpen) {
    e.string("scheme", r.scheme.as_str());
    e.text("authority", &r.authority);
    e.opt_text("server_name", r.server_name.as_ref());
    if let Some(alpn) = &r.client_alpn {
        e.add(
            "client_alpn",
            Node::Seq(alpn.iter().map(text_node).collect()),
        );
    }
    e.opt_text("server_alpn", r.server_alpn.as_ref());
    e.string("listener_kind", r.listener_kind.as_str());
    e.string("listener_address", &r.listener_address);
    e.string("protocol", r.protocol.as_str());
}

fn session_settings(e: &mut Entries, r: &SessionSettings) -> Result<(), ElementError> {
    e.string("direction", r.direction.as_str());
    let mut items = Vec::with_capacity(r.settings.len());
    for setting in &r.settings {
        items.push(Node::Map(vec![
            ("id", Node::int(u64::from(setting.id))?),
            ("value", Node::int(u64::from(setting.value))?),
        ]));
    }
    e.add("settings", Node::Seq(items));
    Ok(())
}

fn session_goaway(e: &mut Entries, r: &SessionGoaway) -> Result<(), ElementError> {
    e.string("direction", r.direction.as_str());
    e.int("last_stream_id", u64::from(r.last_stream_id))?;
    e.int("error_code", u64::from(r.error_code))?;
    e.text("debug_data", &r.debug_data);
    Ok(())
}

fn session_switch(e: &mut Entries, r: &SessionSwitch) {
    e.string("from_protocol", r.from_protocol.as_str());
    e.string("to_protocol", r.to_protocol.as_str());
    let connection: Option<GeneratedId> = r.connection_id;
    e.opt_string(
        "connection_id",
        connection.map(|id| id.to_string()).as_deref(),
    );
}

fn session_close(e: &mut Entries, r: &SessionClose) -> Result<(), ElementError> {
    e.int("exchange_count", r.exchange_count)?;
    e.string("end_reason", r.end_reason.as_str());
    e.opt_string("error", r.error.as_deref());
    Ok(())
}

/// The base64 symbol of a 6-bit value (RFC 4648 section 4).
fn base64_symbol(value: u32) -> char {
    let n = (value & 0x3f) as u8;
    let byte = match n {
        0..=25 => b'A' + n,
        26..=51 => b'a' + (n - 26),
        52..=61 => b'0' + (n - 52),
        62 => b'+',
        _ => b'/',
    };
    char::from(byte)
}

/// The 6-bit value of a base64 symbol, or `None` for a byte outside the alphabet.
fn base64_value(byte: u8) -> Option<u32> {
    let value = match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(value))
}

/// Encodes `input` as RFC 4648 section 4 base64, with `=` padding and no line breaks.
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().saturating_add(2) / 3 * 4);
    for chunk in input.chunks(3) {
        let byte = |index: usize| u32::from(chunk.get(index).copied().unwrap_or(0));
        let n = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        out.push(base64_symbol(n >> 18));
        out.push(base64_symbol(n >> 12));
        out.push(if chunk.len() > 1 {
            base64_symbol(n >> 6)
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            base64_symbol(n)
        } else {
            '='
        });
    }
    out
}

/// Why a string is not canonical RFC 4648 base64.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base64Error {
    /// A byte outside the alphabet, or a `=` that is not final padding.
    InvalidSymbol,
    /// The length is not a multiple of 4, or the padding does not match the length.
    InvalidLength,
    /// The unused trailing bits of the last symbol are not zero.
    NonZeroTrailingBits,
}

impl fmt::Display for Base64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Base64Error::InvalidSymbol => write!(f, "invalid base64 symbol"),
            Base64Error::InvalidLength => write!(f, "invalid base64 length or padding"),
            Base64Error::NonZeroTrailingBits => write!(f, "non-zero trailing bits in base64"),
        }
    }
}

impl std::error::Error for Base64Error {}

/// Decodes canonical RFC 4648 section 4 base64: padded to a multiple of 4, no whitespace,
/// and zero trailing bits, so that `base64_encode(base64_decode(s)?) == s`.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, Base64Error> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(Base64Error::InvalidLength);
    }
    let padding = bytes.iter().rev().take_while(|&&b| b == b'=').count();
    if padding > 2 {
        return Err(Base64Error::InvalidLength);
    }
    let symbols = bytes.len().saturating_sub(padding);
    let mut out = Vec::with_capacity(symbols / 4 * 3 + 3);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in bytes.iter().take(symbols) {
        let value = base64_value(byte).ok_or(Base64Error::InvalidSymbol)?;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if acc != 0 {
        return Err(Base64Error::NonZeroTrailingBits);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use mitm_ports::NormalizedHost;
    use mitm_record::http::{Coding, HttpProtocol, HttpResponse};
    use mitm_record::ids::{IdGenerator, RunId, SpoolTimestamp};
    use mitm_record::payload::SpillId;
    use mitm_record::session::{
        Direction, ListenerKind, Scheme, SessionEndReason, SessionProtocol, Setting, SwitchTarget,
    };
    use mitm_record::sse::SseEndReason;
    use mitm_record::ws::{CloseFrame, DecodedFormat, Peer, WsEndReason, WsOpcode};

    use super::*;
    use crate::yaml::scalar::is_plain_key;
    use crate::yaml::write_document;

    const CONTEXT: PayloadContext<'static> = PayloadContext {
        host_dir: "api.example.com",
    };

    fn time() -> SpoolTimestamp {
        SpoolTimestamp::from_duration(Duration::new(1_774_102_507, 123_456_789)).unwrap()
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

    /// One Record of every kind with every optional key present.
    fn all_records() -> Vec<Record> {
        let ids = IdGenerator::new(RunId::from_u128(1));
        let session = ids.next();
        let exchange_id = ids.next();
        let connection = ids.next();
        let body = |payload: Payload| BodyState {
            payload,
            incomplete: true,
            decoded: Some(vec![Coding::Gzip]),
        };
        let spilled = Payload::Spilled {
            spill: SpillId::new(ids.next()),
            len: 5_242_880,
        };
        vec![
            Record::HttpExchange(HttpExchange {
                capture_time: time(),
                session_id: session,
                host: host(),
                exchange: 2,
                exchange_id,
                protocol: HttpProtocol::Http2,
                method: text("POST"),
                url: text("https://api.example.com/v1"),
                request_headers: vec![field("Host", "api.example.com")],
                request_body: body(utf8("{}")),
                request_trailers: Some(vec![field("X-Digest", "abc")]),
                interim_responses: Some(vec![InterimResponse {
                    status: 100,
                    headers: vec![],
                }]),
                response: Some(HttpResponse {
                    status: 201,
                    reason: Some(text("Created")),
                    headers: vec![field("Content-Type", "x")],
                    body: body(spilled.clone()),
                    trailers: Some(vec![field("X-T", "1")]),
                }),
                elapsed_ms: 48,
                error: Some("boom".to_owned()),
                stream_id: Some(3),
                pushed_by_stream_id: Some(1),
            }),
            Record::WsOpen(WsOpen {
                capture_time: time(),
                session_id: session,
                host: host(),
                connection_id: connection,
                sequence: 0,
                exchange: 4,
                url: text("https://api.example.com/socket"),
                request_headers: vec![field("Upgrade", "websocket")],
                status: 101,
                response_headers: vec![field("Upgrade", "websocket")],
            }),
            Record::WsMessage(WsMessage {
                capture_time: time(),
                session_id: session,
                host: host(),
                connection_id: connection,
                sequence: 1,
                direction: Direction::ClientToServer,
                opcode: WsOpcode::Binary,
                payload: Payload::inline(&[0xff, 0x00]),
                inflated: true,
                inflate_failed: true,
                error: Some("bad".to_owned()),
                decoded: Some((utf8("hello"), DecodedFormat::Gzip)),
            }),
            Record::WsClose(WsClose {
                capture_time: time(),
                session_id: session,
                host: host(),
                connection_id: connection,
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
                        code: None,
                        reason: None,
                    },
                ]),
                end_reason: WsEndReason::Error,
                error: Some("e".to_owned()),
            }),
            Record::SseOpen(SseOpen {
                capture_time: time(),
                session_id: session,
                host: host(),
                connection_id: connection,
                sequence: 0,
                exchange: 5,
                protocol: HttpProtocol::Http11,
                method: text("GET"),
                url: text("https://api.example.com/events"),
                request_headers: vec![field("Accept", "text/event-stream")],
                request_body: utf8(""),
                request_body_incomplete: true,
                interim_responses: Some(vec![]),
                status: 200,
                reason: Some(text("OK")),
                response_headers: vec![field("Content-Type", "text/event-stream")],
                body_codings: vec![Coding::Gzip],
                stream_id: Some(5),
                pushed_by_stream_id: Some(1),
            }),
            Record::SseEvent(SseEvent {
                capture_time: time(),
                session_id: session,
                host: host(),
                connection_id: connection,
                sequence: 1,
                payload: utf8("data: hello\n\n"),
            }),
            Record::SseClose(SseClose {
                capture_time: time(),
                session_id: session,
                host: host(),
                connection_id: connection,
                sequence: 2,
                event_count: 1,
                trailing: utf8(""),
                response_trailers: Some(vec![field("X", "y")]),
                late_request_body: utf8(""),
                late_request_body_incomplete: true,
                end_reason: SseEndReason::DecodeError,
                error: Some("e".to_owned()),
                undecoded: Some(utf8("x")),
            }),
            Record::SessionOpen(SessionOpen {
                capture_time: time(),
                session_id: session,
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
            }),
            Record::SessionSettings(SessionSettings {
                capture_time: time(),
                session_id: session,
                host: host(),
                sequence: 1,
                direction: Direction::ServerToClient,
                settings: vec![Setting { id: 1, value: 4096 }],
            }),
            Record::SessionGoaway(SessionGoaway {
                capture_time: time(),
                session_id: session,
                host: host(),
                sequence: 2,
                direction: Direction::ServerToClient,
                last_stream_id: 7,
                error_code: 0,
                debug_data: text("bye"),
            }),
            Record::SessionSwitch(SessionSwitch {
                capture_time: time(),
                session_id: session,
                host: host(),
                sequence: 3,
                from_protocol: SessionProtocol::Http1x,
                to_protocol: SwitchTarget::WebSocket,
                connection_id: Some(connection),
            }),
            Record::SessionClose(SessionClose {
                capture_time: time(),
                session_id: session,
                host: host(),
                sequence: 4,
                exchange_count: 6,
                end_reason: SessionEndReason::Error,
                error: Some("e".to_owned()),
            }),
        ]
    }

    fn map_entries(node: &Node) -> &[(&'static str, Node)] {
        match node {
            Node::Map(entries) => entries,
            _ => &[],
        }
    }

    fn session_close_record() -> SessionClose {
        all_records()
            .into_iter()
            .find_map(|r| match r {
                Record::SessionClose(close) => Some(close),
                _ => None,
            })
            .expect("a session_close record")
    }

    fn http_exchange_record() -> HttpExchange {
        all_records()
            .into_iter()
            .find_map(|r| match r {
                Record::HttpExchange(exchange) => Some(exchange),
                _ => None,
            })
            .expect("an http_exchange record")
    }

    fn collect_keys(node: &Node, keys: &mut Vec<&'static str>) {
        match node {
            Node::Map(entries) => {
                for (key, value) in entries {
                    keys.push(key);
                    collect_keys(value, keys);
                }
            }
            Node::Seq(items) => items.iter().for_each(|item| collect_keys(item, keys)),
            Node::Str(_) | Node::Int(_) | Node::Bool(_) => {}
        }
    }

    fn top_keys(node: &Node) -> Vec<&'static str> {
        match node {
            Node::Map(entries) => entries.iter().map(|(key, _)| *key).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn every_element_has_kind_and_schema_version_1() {
        for record in all_records() {
            let node = to_node(&record, &CONTEXT).unwrap();
            let entries = map_entries(&node);
            assert_eq!(entries[0].0, "kind");
            assert_eq!(entries[0].1, Node::Str(record.kind().as_str().to_owned()));
            assert_eq!(entries[1], ("schema_version", Node::Int(1)));
            assert_eq!(entries[2].0, "record_id");
            assert_eq!(entries[3].0, "capture_time");
            assert_eq!(entries[4].0, "session_id");
            assert_eq!(entries[5].0, "host");
        }
    }

    #[test]
    fn every_key_obeys_the_key_rule_and_no_key_repeats_in_a_mapping() {
        for record in all_records() {
            let node = to_node(&record, &CONTEXT).unwrap();
            let mut keys = Vec::new();
            collect_keys(&node, &mut keys);
            for key in keys {
                assert!(is_plain_key(key), "key {key:?} breaks Requirement 5.5");
            }
            let mut top = top_keys(&node);
            let count = top.len();
            top.sort_unstable();
            top.dedup();
            assert_eq!(top.len(), count);
        }
    }

    #[test]
    fn http_exchange_keys_follow_the_schema_order() {
        let node = to_node(&all_records()[0], &CONTEXT).unwrap();
        assert_eq!(
            top_keys(&node),
            [
                "kind",
                "schema_version",
                "record_id",
                "capture_time",
                "session_id",
                "host",
                "exchange",
                "protocol",
                "method",
                "url",
                "request_headers",
                "request_body",
                "request_body_incomplete",
                "request_body_decoded",
                "request_body_codings",
                "request_trailers",
                "interim_responses",
                "status",
                "reason",
                "response_headers",
                "response_body",
                "response_body_incomplete",
                "response_body_decoded",
                "response_body_codings",
                "response_trailers",
                "elapsed_ms",
                "error",
                "stream_id",
                "pushed",
                "pushed_by_stream_id",
            ]
        );
    }

    #[test]
    fn absent_optional_values_omit_their_keys() {
        let mut exchange = http_exchange_record();
        exchange.request_body.incomplete = false;
        exchange.request_body.decoded = None;
        exchange.request_trailers = None;
        exchange.interim_responses = None;
        exchange.response = None;
        exchange.error = None;
        exchange.stream_id = None;
        exchange.pushed_by_stream_id = None;
        let node = to_node(&Record::HttpExchange(exchange), &CONTEXT).unwrap();
        assert_eq!(
            top_keys(&node)[6..],
            [
                "exchange",
                "protocol",
                "method",
                "url",
                "request_headers",
                "request_body",
                "request_body_decoded",
                "elapsed_ms",
            ]
        );
    }

    #[test]
    fn spilled_payload_is_written_as_a_file_reference() {
        let node = to_node(&all_records()[0], &CONTEXT).unwrap();
        let mut out = Vec::new();
        write_document(&node, &mut out);
        let yaml = String::from_utf8(out).unwrap();
        let expected = "response_body:\n  encoding: \"file\"\n  length: 5242880\n  path: \
            \"ready/api.example.com/payload/20260321T141507.123456789Z_\
            00000000000000000000000000000001-0000000000000001_res.bin\"\n";
        assert!(yaml.contains(expected), "{yaml}");
        assert!(yaml.starts_with("---\nkind: \"http_exchange\"\nschema_version: 1\n"));
    }

    #[test]
    fn text_and_host_use_labelled_base64_for_invalid_utf8() {
        let node = text_node(&Text::from_bytes(&[0xff, 0xfe]));
        assert_eq!(
            node,
            Node::Map(vec![
                ("encoding", Node::Str("base64".to_owned())),
                ("data", Node::Str("//4=".to_owned())),
            ])
        );
        assert_eq!(text_node(&Text::from_bytes(b"")), Node::Str(String::new()));
        let mut close = session_close_record();
        close.host = NormalizedHost::from_normalized(vec![0xff]);
        let node = to_node(&Record::SessionClose(close), &CONTEXT).unwrap();
        let entries = map_entries(&node);
        assert_eq!(entries[5].1, text_node(&Text::from_bytes(&[0xff])));
    }

    #[test]
    fn inline_payloads_carry_their_length_and_label() {
        let ctx = Ctx {
            record_id: "r",
            payloads: CONTEXT,
        };
        let node = payload_node(&utf8("h\u{e9}"), PayloadTag::Payload, &ctx).unwrap();
        assert_eq!(
            node,
            Node::Map(vec![
                ("encoding", Node::Str("utf8".to_owned())),
                ("length", Node::Int(3)),
                ("data", Node::Str("h\u{e9}".to_owned())),
            ])
        );
        let node = payload_node(&Payload::inline(&[0xc0]), PayloadTag::Payload, &ctx).unwrap();
        assert_eq!(
            node,
            Node::Map(vec![
                ("encoding", Node::Str("base64".to_owned())),
                ("length", Node::Int(1)),
                ("data", Node::Str("wA==".to_owned())),
            ])
        );
    }

    #[test]
    fn an_integer_above_the_range_is_an_error() {
        let mut close = session_close_record();
        close.exchange_count = u64::MAX;
        let error = to_node(&Record::SessionClose(close), &CONTEXT).unwrap_err();
        assert_eq!(error, ElementError::IntOutOfRange(IntOutOfRange(u64::MAX)));
    }

    #[test]
    fn base64_matches_the_rfc_4648_vectors() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, encoded) in vectors {
            assert_eq!(base64_encode(plain.as_bytes()), encoded);
            assert_eq!(base64_decode(encoded).unwrap(), plain.as_bytes());
        }
        assert_eq!(base64_encode(&[0xfb, 0xff]), "+/8=");
    }

    #[test]
    fn base64_round_trips_every_length_and_byte() {
        let all: Vec<u8> = (0..=255).collect();
        for len in 0..=all.len() {
            let slice = &all[..len];
            assert_eq!(base64_decode(&base64_encode(slice)).unwrap(), slice);
        }
    }

    #[test]
    fn base64_decode_rejects_non_canonical_input() {
        assert_eq!(base64_decode("Zg="), Err(Base64Error::InvalidLength));
        assert_eq!(base64_decode("Z==="), Err(Base64Error::InvalidLength));
        assert_eq!(base64_decode("Zg=a"), Err(Base64Error::InvalidSymbol));
        assert_eq!(base64_decode("Z g="), Err(Base64Error::InvalidSymbol));
        assert_eq!(base64_decode("Zh=="), Err(Base64Error::NonZeroTrailingBits));
        assert_eq!(base64_decode("Zm9\u{e9}"), Err(Base64Error::InvalidLength));
    }
}
