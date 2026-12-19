//! Shared test support for the `mitm-http1` property, example, and conformance tests.
//!
//! Include it from a test file with `mod support;`. It provides:
//!
//! - a structured [`Message`] model (start line, fields, body or chunk list, trailers);
//! - a wire writer ([`write_message`]) with options for line endings, folding, and
//!   each injectable tolerated deviation. The writer records where it put every
//!   deviation, so no second parser is needed to know what to expect;
//! - expected-event computation straight from the model ([`expected_events`],
//!   [`render`]);
//! - `proptest` strategies that build only valid shapes;
//! - a runner that feeds one [`Parser`] from a split plan and an interleaving plan,
//!   and [`canonical`], which merges consecutive `BodyData` events of one message.
//!
//! Conventions:
//!
//! - Compare events with `canonical` applied to both sides, and per direction
//!   ([`canonical_by_direction`]). The parser emits body bytes as they arrive, so
//!   only the merged form is independent of how the input was split.
//! - A model is expected to be consistent: a response to HEAD, and a 1xx, 204, or
//!   304 response, carries `Body::Empty`. The strategies guarantee this.
//! - The model uses `Vec<u8>` for names and values and never filters generated
//!   strings: every strategy produces a valid shape directly.
//! - When a start line has both a missing reason phrase and a bare LF, two
//!   anomalies share one offset. The writer lists them in the order the parser
//!   emits them (see `write_message`).

#![allow(dead_code)]

use bytes::Bytes;
use mitm_http1::{
    Anomaly, AnomalyKind, BodyData, BodyEnd, BodyFraming, BodyStart, Direction, Event, Field,
    MessageRef, Parser, RequestHead, ResponseHead, Tunnel, Upgrade, Version,
};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;

pub const C2S: Direction = Direction::ClientToServer;
pub const S2C: Direction = Direction::ServerToClient;

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

/// One field of the model: the name and the value as the sender means them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MField {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
}

impl MField {
    pub fn new(name: &str, value: &str) -> Self {
        MField {
            name: name.as_bytes().to_vec(),
            value: value.as_bytes().to_vec(),
        }
    }

    pub fn to_field(&self) -> Field {
        Field {
            name: Bytes::copy_from_slice(&self.name),
            value: Bytes::copy_from_slice(&self.value),
        }
    }
}

/// The class of a request method, as the framing decision needs it. `HEAD` and
/// `CONNECT` are compared case-sensitively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReqMethod {
    Head,
    Connect,
    Other,
}

impl ReqMethod {
    pub fn of(method: &[u8]) -> Self {
        match method {
            b"HEAD" => ReqMethod::Head,
            b"CONNECT" => ReqMethod::Connect,
            _ => ReqMethod::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    Request { method: Vec<u8>, target: Vec<u8> },
    Response { status: u16, reason: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// No body bytes. A request carries no framing header, and a response with a
    /// body-bearing status carries `Content-Length: 0` (with `auto_framing`).
    Empty,
    /// `Content-Length: n` and n bytes.
    Fixed(Vec<u8>),
    /// `Transfer-Encoding: chunked`, non-empty chunks, then the Trailer fields.
    Chunked {
        chunks: Vec<Vec<u8>>,
        trailers: Vec<MField>,
    },
    /// A response body that ends when the connection ends. No framing header.
    UntilClose(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub version: Version,
    pub start: Start,
    /// Head fields other than the framing fields that `auto_framing` adds.
    pub fields: Vec<MField>,
    pub body: Body,
    /// When set, the writer appends the framing header that `body` calls for. When
    /// clear, the writer adds none and `fields` carries every header, so a test
    /// can build any combination of Content-Length and Transfer-Encoding.
    pub auto_framing: bool,
}

/// A status that never has a body: 1xx, 204, 304.
pub fn bodyless_status(status: u16) -> bool {
    (100..200).contains(&status) || status == 204 || status == 304
}

/// A 1xx status other than 101.
pub fn interim_status(status: u16) -> bool {
    (100..200).contains(&status) && status != 101
}

impl Message {
    pub fn request(method: &str, target: &str, version: Version) -> Self {
        Message {
            version,
            start: Start::Request {
                method: method.as_bytes().to_vec(),
                target: target.as_bytes().to_vec(),
            },
            fields: Vec::new(),
            body: Body::Empty,
            auto_framing: true,
        }
    }

    pub fn response(status: u16, reason: &str, version: Version) -> Self {
        Message {
            version,
            start: Start::Response {
                status,
                reason: reason.as_bytes().to_vec(),
            },
            fields: Vec::new(),
            body: Body::Empty,
            auto_framing: true,
        }
    }

    pub fn with_fields(mut self, fields: Vec<MField>) -> Self {
        self.fields = fields;
        self
    }

    pub fn with_body(mut self, body: Body) -> Self {
        self.body = body;
        self
    }

    pub fn is_request(&self) -> bool {
        matches!(self.start, Start::Request { .. })
    }

    pub fn method(&self) -> Option<&[u8]> {
        match &self.start {
            Start::Request { method, .. } => Some(method),
            Start::Response { .. } => None,
        }
    }

    pub fn status(&self) -> Option<u16> {
        match &self.start {
            Start::Request { .. } => None,
            Start::Response { status, .. } => Some(*status),
        }
    }
}

fn version_bytes(version: Version) -> &'static [u8] {
    match version {
        Version::Http10 => b"HTTP/1.0",
        Version::Http11 => b"HTTP/1.1",
    }
}

/// The framing header fields that `auto_framing` appends after `msg.fields`.
fn framing_fields(msg: &Message, opts: &WireOptions) -> Vec<MField> {
    if !msg.auto_framing {
        return Vec::new();
    }
    let content_length = |n: usize| {
        let field = MField::new("Content-Length", &n.to_string());
        if opts.repeat_content_length {
            vec![field.clone(), field]
        } else {
            vec![field]
        }
    };
    match &msg.body {
        Body::Fixed(bytes) => content_length(bytes.len()),
        Body::Chunked { .. } => vec![MField::new("Transfer-Encoding", "chunked")],
        Body::UntilClose(_) => Vec::new(),
        Body::Empty => match msg.status() {
            Some(status) if !bodyless_status(status) => content_length(0),
            _ => Vec::new(),
        },
    }
}

/// The body framing the parser should report for `msg`, or `None` when the fields
/// of a message without `auto_framing` conflict or cannot be framed.
pub fn expected_framing(msg: &Message, req_method: ReqMethod) -> Option<BodyFraming> {
    if let Some(status) = msg.status() {
        let connect_ok = req_method == ReqMethod::Connect && (200..300).contains(&status);
        if bodyless_status(status) || req_method == ReqMethod::Head || connect_ok {
            return Some(BodyFraming::None);
        }
    }
    if msg.auto_framing {
        return Some(match &msg.body {
            Body::Fixed(bytes) => BodyFraming::ContentLength(bytes.len() as u64),
            Body::Chunked { .. } => BodyFraming::Chunked,
            Body::UntilClose(_) => BodyFraming::UntilClose,
            Body::Empty if msg.is_request() => BodyFraming::None,
            Body::Empty => BodyFraming::ContentLength(0),
        });
    }
    let mut lengths = Vec::new();
    let mut chunked = false;
    let mut has_te = false;
    for field in &msg.fields {
        if field.name.eq_ignore_ascii_case(b"content-length") {
            let text = std::str::from_utf8(&field.value).ok()?;
            lengths.push(text.parse::<u64>().ok()?);
        } else if field.name.eq_ignore_ascii_case(b"transfer-encoding") {
            has_te = true;
            let last = field.value.rsplit(|b| *b == b',').next().unwrap_or(&[]);
            chunked = last.trim_ascii().eq_ignore_ascii_case(b"chunked");
        }
    }
    let same = lengths.windows(2).all(|pair| pair[0] == pair[1]);
    match (has_te, lengths.first()) {
        (true, Some(_)) => None,
        (true, None) if chunked => Some(BodyFraming::Chunked),
        (true, None) if msg.is_request() => None,
        (true, None) => Some(BodyFraming::UntilClose),
        (false, Some(n)) if same => Some(BodyFraming::ContentLength(*n)),
        (false, Some(_)) => None,
        (false, None) if msg.is_request() => Some(BodyFraming::None),
        (false, None) => Some(BodyFraming::UntilClose),
    }
}

// ---------------------------------------------------------------------------
// Wire writer
// ---------------------------------------------------------------------------

/// How one head field (by index in `Message::fields`) is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FieldWire {
    /// End the field's lines with a bare LF (`BareLineFeed` per line).
    pub bare_lf: bool,
    /// Fold the value at its first interior SP (`ObsoleteLineFolding`).
    pub fold: bool,
    /// Write one SP between the name and the colon (`WhitespaceBeforeColon`).
    pub space_before_colon: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WireOptions {
    /// Per head field, by index. Missing entries and framing fields use the default.
    pub fields: Vec<FieldWire>,
    pub start_bare_lf: bool,
    /// The empty line that ends the head.
    pub end_bare_lf: bool,
    /// Chunk-size lines, the line after chunk data, the last chunk, and Trailer lines.
    pub chunk_bare_lf: bool,
    /// Write `;x=1` after each chunk size.
    pub chunk_extension: bool,
    /// Requests only: empty lines before the request line (`LeadingEmptyLine`).
    pub leading_empty_lines: usize,
    /// Responses only: omit SP and the reason phrase (`MissingReasonPhrase`).
    pub missing_reason: bool,
    /// With `auto_framing`, write the Content-Length field twice
    /// (`RepeatedContentLength`).
    pub repeat_content_length: bool,
    /// With `auto_framing`, write one SP before the colon of each framing field
    /// (`WhitespaceBeforeColon` per field). Only on a message that has a body.
    pub space_before_framing_colon: bool,
}

/// One anomaly the writer injected. `offset` is relative to the start of the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub kind: AnomalyKind,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wire {
    pub bytes: Vec<u8>,
    /// Every injected deviation, in the order of the bytes.
    pub marks: Vec<Mark>,
    /// Offset of the first byte of the start line.
    pub start_offset: usize,
    /// Offset just past the empty line that ends the head.
    pub head_end: usize,
    /// `(offset, length)` of each run of body data, in order.
    pub body_segments: Vec<(usize, usize)>,
}

#[derive(Default)]
struct W {
    out: Vec<u8>,
    marks: Vec<Mark>,
}

impl W {
    fn pos(&self) -> usize {
        self.out.len()
    }

    fn put(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn mark_here(&mut self, kind: AnomalyKind) {
        let offset = self.out.len() as u64;
        self.marks.push(Mark { kind, offset });
    }

    /// Writes a line ending. A bare LF is marked at the LF.
    fn eol(&mut self, bare: bool) {
        if bare {
            self.mark_here(AnomalyKind::BareLineFeed);
            self.put(b"\n");
        } else {
            self.put(b"\r\n");
        }
    }
}

/// A byte the scanner accepts in a field value without an anomaly.
fn allowed_value_byte(byte: u8) -> bool {
    byte == b'\t' || (0x20..=0x7e).contains(&byte) || byte >= 0x80
}

fn write_field(w: &mut W, field: &MField, style: FieldWire, value_mark: Option<AnomalyKind>) {
    w.put(&field.name);
    if style.space_before_colon {
        w.mark_here(AnomalyKind::WhitespaceBeforeColon);
        w.put(b" ");
    }
    w.put(b":");
    if !field.value.is_empty() {
        w.put(b" ");
    }
    if let Some(kind) = value_mark {
        w.mark_here(kind);
    }
    let value = &field.value;
    let bad = value.iter().position(|b| !allowed_value_byte(*b));
    let is_ows = |b: u8| b == b' ' || b == b'\t';
    let fold_at = if style.fold {
        (1..value.len().saturating_sub(1))
            .find(|&i| value[i] == b' ' && !is_ows(value[i - 1]) && !is_ows(value[i + 1]))
    } else {
        None
    };
    for (index, byte) in value.iter().enumerate() {
        if Some(index) == bad {
            w.mark_here(AnomalyKind::InvalidFieldValueOctet);
        }
        if Some(index) == fold_at {
            w.eol(style.bare_lf);
            w.mark_here(AnomalyKind::ObsoleteLineFolding);
            w.put(b" ");
        } else {
            w.out.push(*byte);
        }
    }
    w.eol(style.bare_lf);
}

/// Renders `msg` to wire bytes. Marks are written in byte order. When a status line
/// has a missing reason phrase and a bare LF, `MissingReasonPhrase` comes first.
pub fn write_message(msg: &Message, opts: &WireOptions) -> Wire {
    let mut w = W::default();
    if msg.is_request() {
        for _ in 0..opts.leading_empty_lines {
            w.mark_here(AnomalyKind::LeadingEmptyLine);
            w.put(b"\r\n");
        }
    }
    let start_offset = w.pos();
    match &msg.start {
        Start::Request { method, target } => {
            w.put(method);
            w.put(b" ");
            w.put(target);
            w.put(b" ");
            w.put(version_bytes(msg.version));
        }
        Start::Response { status, reason } => {
            w.put(version_bytes(msg.version));
            w.put(b" ");
            w.put(format!("{status:03}").as_bytes());
            if opts.missing_reason {
                w.mark_here(AnomalyKind::MissingReasonPhrase);
            } else {
                w.put(b" ");
                w.put(reason);
            }
        }
    }
    w.eol(opts.start_bare_lf);

    for (index, field) in msg.fields.iter().enumerate() {
        let style = opts.fields.get(index).copied().unwrap_or_default();
        write_field(&mut w, field, style, None);
    }
    for (index, field) in framing_fields(msg, opts).iter().enumerate() {
        let repeated = index > 0 && field.name == b"Content-Length";
        let mark = repeated.then_some(AnomalyKind::RepeatedContentLength);
        write_field(&mut w, field, framing_style(opts), mark);
    }
    w.eol(opts.end_bare_lf);
    let head_end = w.pos();

    let mut body_segments = Vec::new();
    match &msg.body {
        Body::Empty => {}
        Body::Fixed(bytes) | Body::UntilClose(bytes) => {
            if !bytes.is_empty() {
                body_segments.push((w.pos(), bytes.len()));
            }
            w.put(bytes);
        }
        Body::Chunked { chunks, trailers } => {
            let bare = opts.chunk_bare_lf;
            for chunk in chunks {
                assert!(!chunk.is_empty(), "a chunk of the model must not be empty");
                w.put(format!("{:x}", chunk.len()).as_bytes());
                if opts.chunk_extension {
                    w.put(b";x=1");
                }
                w.eol(bare);
                body_segments.push((w.pos(), chunk.len()));
                w.put(chunk);
                w.eol(bare);
            }
            w.put(b"0");
            w.eol(bare);
            let style = FieldWire {
                bare_lf: bare,
                ..FieldWire::default()
            };
            for trailer in trailers {
                write_field(&mut w, trailer, style, None);
            }
            w.eol(bare);
        }
    }
    Wire {
        bytes: w.out,
        marks: w.marks,
        start_offset,
        head_end,
        body_segments,
    }
}

// ---------------------------------------------------------------------------
// Expected events
// ---------------------------------------------------------------------------

fn event_field(field: &MField, style: FieldWire) -> Field {
    let mut name = field.name.clone();
    if style.space_before_colon {
        name.push(b' ');
    }
    Field {
        name: Bytes::from(name),
        value: Bytes::copy_from_slice(&field.value),
    }
}

/// The fields of the head event: `msg.fields` as received (a space before the colon
/// stays in the name), then the framing fields.
pub fn expected_fields(msg: &Message, opts: &WireOptions) -> Vec<Field> {
    let mut out: Vec<Field> = msg
        .fields
        .iter()
        .enumerate()
        .map(|(index, f)| event_field(f, opts.fields.get(index).copied().unwrap_or_default()))
        .collect();
    out.extend(
        framing_fields(msg, opts)
            .iter()
            .map(|f| event_field(f, framing_style(opts))),
    );
    out
}

/// How `auto_framing` fields are written: as `opts` says, never folded or bare LF.
fn framing_style(opts: &WireOptions) -> FieldWire {
    FieldWire {
        space_before_colon: opts.space_before_framing_colon,
        ..FieldWire::default()
    }
}

fn anomaly_event(direction: Direction, ordinal: u64, base: u64, mark: Mark) -> Event {
    Event::Anomaly(Anomaly {
        direction,
        ordinal,
        offset: base + mark.offset,
        kind: mark.kind,
    })
}

fn head_marks(wire: &Wire) -> impl Iterator<Item = Mark> + '_ {
    let head_end = wire.head_end as u64;
    wire.marks
        .iter()
        .copied()
        .filter(move |m| m.kind != AnomalyKind::RepeatedContentLength && m.offset < head_end)
}

fn head_event(
    direction: Direction,
    ordinal: u64,
    base: u64,
    msg: &Message,
    opts: &WireOptions,
    wire: &Wire,
) -> (Event, bool) {
    let raw = Bytes::copy_from_slice(&wire.bytes[wire.start_offset..wire.head_end]);
    let offset = base + wire.start_offset as u64;
    let fields = expected_fields(msg, opts);
    let _ = direction;
    match &msg.start {
        Start::Request { method, target } => (
            Event::RequestHead(RequestHead {
                ordinal,
                offset,
                raw,
                method: Bytes::copy_from_slice(method),
                target: Bytes::copy_from_slice(target),
                version: msg.version,
                fields,
            }),
            false,
        ),
        Start::Response { status, reason } => {
            let reason = if opts.missing_reason {
                Bytes::new()
            } else {
                Bytes::copy_from_slice(reason)
            };
            let head = ResponseHead {
                ordinal,
                offset,
                raw,
                version: msg.version,
                status: *status,
                reason,
                fields,
            };
            if interim_status(*status) {
                (Event::Interim(head), true)
            } else {
                (Event::ResponseHead(head), false)
            }
        }
    }
}

/// The events the parser should emit for one message, computed from the model and
/// the writer's marks. `base` is the stream offset at which the message's wire
/// bytes start. `req_method` is the method of the paired request (for a response).
///
/// For a message with framing `UntilClose` the final `BodyEnd` is included, so the
/// caller must have called `end` for the direction. 101 and CONNECT 2xx responses
/// are handled by [`expected_switch_events`].
pub fn expected_events(
    direction: Direction,
    ordinal: u64,
    base: u64,
    msg: &Message,
    opts: &WireOptions,
    wire: &Wire,
    req_method: ReqMethod,
) -> Vec<Event> {
    let mut out: Vec<Event> = head_marks(wire)
        .map(|m| anomaly_event(direction, ordinal, base, m))
        .collect();
    let (head, interim) = head_event(direction, ordinal, base, msg, opts, wire);
    out.push(head);
    if interim {
        return out;
    }
    let framing = expected_framing(msg, req_method)
        .expect("the message of a model-built conversation has a determinable framing");
    out.extend(
        wire.marks
            .iter()
            .filter(|m| m.kind == AnomalyKind::RepeatedContentLength)
            .map(|m| anomaly_event(direction, ordinal, base, *m)),
    );
    let message = MessageRef { direction, ordinal };
    out.push(Event::BodyStart(BodyStart { message, framing }));

    let head_end = wire.head_end as u64;
    let mut body: Vec<(u64, Event)> = wire
        .marks
        .iter()
        .filter(|m| m.offset >= head_end)
        .map(|m| (m.offset, anomaly_event(direction, ordinal, base, *m)))
        .collect();
    if framing != BodyFraming::None {
        for (offset, len) in &wire.body_segments {
            let data = Bytes::copy_from_slice(&wire.bytes[*offset..*offset + *len]);
            body.push((*offset as u64, Event::BodyData(BodyData { message, data })));
        }
    }
    body.sort_by_key(|(offset, _)| *offset);
    out.extend(body.into_iter().map(|(_, event)| event));

    let trailers = match (&msg.body, framing) {
        (Body::Chunked { trailers, .. }, BodyFraming::Chunked) => trailers
            .iter()
            .map(|f| event_field(f, FieldWire::default()))
            .collect(),
        _ => Vec::new(),
    };
    out.push(Event::BodyEnd(BodyEnd { message, trailers }));
    out
}

/// The protocols of a message's Upgrade fields: comma separated and trimmed.
pub fn upgrade_protocols(msg: &Message) -> Vec<Bytes> {
    msg.fields
        .iter()
        .filter(|f| f.name.eq_ignore_ascii_case(b"upgrade"))
        .flat_map(|f| f.value.split(|b| *b == b','))
        .map(|p| Bytes::copy_from_slice(p.trim_ascii()))
        .filter(|p| !p.is_empty())
        .collect()
}

/// The events of a 101 response (`upgrade`) or a CONNECT 2xx response: the head's
/// anomalies, the `ResponseHead`, then `Upgrade` or `Tunnel`. `request_end` is the
/// stream offset just past the request. The response must carry no framing header
/// that could raise an anomaly.
pub fn expected_switch_events(
    ordinal: u64,
    base: u64,
    msg: &Message,
    opts: &WireOptions,
    wire: &Wire,
    upgrade: bool,
    request_end: u64,
) -> Vec<Event> {
    let mut out: Vec<Event> = head_marks(wire)
        .map(|m| anomaly_event(S2C, ordinal, base, m))
        .collect();
    let (head, _) = head_event(S2C, ordinal, base, msg, opts, wire);
    out.push(head);
    let response_offset = base + wire.head_end as u64;
    out.push(if upgrade {
        Event::Upgrade(Upgrade {
            ordinal,
            protocols: upgrade_protocols(msg),
            request_offset: request_end,
            response_offset,
        })
    } else {
        Event::Tunnel(Tunnel {
            ordinal,
            request_offset: request_end,
            response_offset,
        })
    });
    out
}

// ---------------------------------------------------------------------------
// Conversations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub request: Message,
    pub request_opts: WireOptions,
    /// Interim responses (1xx other than 101) sent before the final response.
    pub interims: Vec<(Message, WireOptions)>,
    pub response: Message,
    pub response_opts: WireOptions,
}

impl Exchange {
    /// A request and its response, both written in canonical form.
    pub fn new(request: Message, response: Message) -> Self {
        Exchange {
            request,
            request_opts: WireOptions::default(),
            interims: Vec::new(),
            response,
            response_opts: WireOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// The last response, if it is framed `UntilClose`, ends when `end` is called.
    Close,
    /// The last exchange is a request with Upgrade and a 101 response.
    Upgrade,
    /// The last exchange is a CONNECT request and a 2xx response.
    Tunnel,
}

/// Pipelined exchanges: every request is sent before any response is read, and
/// request `n` pairs with response `n`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    pub exchanges: Vec<Exchange>,
    pub ending: Ending,
}

impl Conversation {
    pub fn single(exchange: Exchange) -> Self {
        Conversation {
            exchanges: vec![exchange],
            ending: Ending::Close,
        }
    }
}

/// A conversation written to the two directions, with the events the parser should
/// emit for each. Compare `canonical(expected_*)` with the canonical actual events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub client: Vec<u8>,
    pub server: Vec<u8>,
    pub expected_client: Vec<Event>,
    pub expected_server: Vec<Event>,
}

pub fn render(conversation: &Conversation) -> Rendered {
    let mut rendered = Rendered {
        client: Vec::new(),
        server: Vec::new(),
        expected_client: Vec::new(),
        expected_server: Vec::new(),
    };
    let last = conversation.exchanges.len().saturating_sub(1);
    for (index, exchange) in conversation.exchanges.iter().enumerate() {
        let ordinal = index as u64;
        let request = write_message(&exchange.request, &exchange.request_opts);
        rendered.expected_client.extend(expected_events(
            C2S,
            ordinal,
            rendered.client.len() as u64,
            &exchange.request,
            &exchange.request_opts,
            &request,
            ReqMethod::Other,
        ));
        rendered.client.extend_from_slice(&request.bytes);
        let request_end = rendered.client.len() as u64;
        let method = ReqMethod::of(exchange.request.method().unwrap_or(&[]));

        for (msg, opts) in &exchange.interims {
            let wire = write_message(msg, opts);
            rendered.expected_server.extend(expected_events(
                S2C,
                ordinal,
                rendered.server.len() as u64,
                msg,
                opts,
                &wire,
                ReqMethod::Other,
            ));
            rendered.server.extend_from_slice(&wire.bytes);
        }
        let response = write_message(&exchange.response, &exchange.response_opts);
        let base = rendered.server.len() as u64;
        if index == last && conversation.ending != Ending::Close {
            rendered.expected_server.extend(expected_switch_events(
                ordinal,
                base,
                &exchange.response,
                &exchange.response_opts,
                &response,
                conversation.ending == Ending::Upgrade,
                request_end,
            ));
        } else {
            rendered.expected_server.extend(expected_events(
                S2C,
                ordinal,
                base,
                &exchange.response,
                &exchange.response_opts,
                &response,
                method,
            ));
        }
        rendered.server.extend_from_slice(&response.bytes);
    }
    rendered
}

// ---------------------------------------------------------------------------
// Deviations
// ---------------------------------------------------------------------------

/// One tolerated deviation that `inject` can add to a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deviation {
    BareLineFeed,
    ObsoleteLineFolding,
    WhitespaceBeforeColon,
    InvalidFieldValueOctet,
    /// Responses only.
    MissingReasonPhrase,
    /// Requests only.
    LeadingEmptyLine,
    RepeatedContentLength,
    /// One SP before the colon of the Content-Length or Transfer-Encoding field
    /// that frames the message (`WhitespaceBeforeColon`), on a message with a body.
    WhitespaceBeforeFramingColon,
}

impl Deviation {
    pub fn kind(self) -> AnomalyKind {
        match self {
            Deviation::BareLineFeed => AnomalyKind::BareLineFeed,
            Deviation::ObsoleteLineFolding => AnomalyKind::ObsoleteLineFolding,
            Deviation::WhitespaceBeforeColon | Deviation::WhitespaceBeforeFramingColon => {
                AnomalyKind::WhitespaceBeforeColon
            }
            Deviation::InvalidFieldValueOctet => AnomalyKind::InvalidFieldValueOctet,
            Deviation::MissingReasonPhrase => AnomalyKind::MissingReasonPhrase,
            Deviation::LeadingEmptyLine => AnomalyKind::LeadingEmptyLine,
            Deviation::RepeatedContentLength => AnomalyKind::RepeatedContentLength,
        }
    }

    pub fn applies_to(self, is_request: bool) -> bool {
        match self {
            Deviation::MissingReasonPhrase => !is_request,
            Deviation::LeadingEmptyLine => is_request,
            _ => true,
        }
    }
}

/// Adds exactly one occurrence of `deviation` to `msg` and returns the options that
/// write it. Fields-based deviations append a dedicated field `X-Dev` as the last
/// entry of `msg.fields`. `RepeatedContentLength` and
/// `WhitespaceBeforeFramingColon` make the body `Fixed` (or keep a chunked one) and
/// a bodyless response status 200, so pair a response with a request that is not
/// HEAD. `deviation` must satisfy `applies_to(msg.is_request())`.
pub fn inject(msg: &mut Message, deviation: Deviation) -> WireOptions {
    assert!(deviation.applies_to(msg.is_request()));
    let mut opts = WireOptions::default();
    let mut dedicated = |msg: &mut Message, value: &[u8], style: FieldWire| {
        msg.fields.push(MField {
            name: b"X-Dev".to_vec(),
            value: value.to_vec(),
        });
        opts.fields = vec![FieldWire::default(); msg.fields.len()];
        if let Some(slot) = opts.fields.last_mut() {
            *slot = style;
        }
    };
    match deviation {
        Deviation::BareLineFeed => opts.start_bare_lf = true,
        Deviation::ObsoleteLineFolding => dedicated(
            msg,
            b"one two",
            FieldWire {
                fold: true,
                ..FieldWire::default()
            },
        ),
        Deviation::WhitespaceBeforeColon => dedicated(
            msg,
            b"one",
            FieldWire {
                space_before_colon: true,
                ..FieldWire::default()
            },
        ),
        Deviation::InvalidFieldValueOctet => dedicated(msg, b"one\x01two", FieldWire::default()),
        Deviation::MissingReasonPhrase => opts.missing_reason = true,
        Deviation::LeadingEmptyLine => opts.leading_empty_lines = 1,
        Deviation::RepeatedContentLength => {
            if let Start::Response { status, reason } = &mut msg.start {
                if bodyless_status(*status) {
                    *status = 200;
                    *reason = b"OK".to_vec();
                }
            }
            if !matches!(msg.body, Body::Fixed(_)) {
                msg.body = Body::Fixed(b"abc".to_vec());
            }
            msg.auto_framing = true;
            opts.repeat_content_length = true;
        }
        Deviation::WhitespaceBeforeFramingColon => {
            if let Start::Response { status, reason } = &mut msg.start {
                if bodyless_status(*status) {
                    *status = 200;
                    *reason = b"OK".to_vec();
                }
            }
            // A chunked body keeps Transfer-Encoding; any other body gets
            // Content-Length, so both framing fields are covered.
            if !matches!(msg.body, Body::Fixed(_) | Body::Chunked { .. }) {
                msg.body = Body::Fixed(b"abc".to_vec());
            }
            msg.auto_framing = true;
            opts.space_before_framing_colon = true;
        }
    }
    opts
}

// ---------------------------------------------------------------------------
// Runner and canonical form
// ---------------------------------------------------------------------------

/// One call of `Parser::push`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub direction: Direction,
    pub data: Vec<u8>,
}

pub struct Run {
    pub events: Vec<Event>,
    pub parser: Parser,
}

/// Both directions, client first.
pub const BOTH: [Direction; 2] = [C2S, S2C];

/// Pushes each step in order, then calls `end` for each direction of `ends`.
pub fn run_steps(steps: &[Step], ends: &[Direction]) -> Run {
    let mut parser = Parser::new();
    let mut events = Vec::new();
    for step in steps {
        parser.push(step.direction, &step.data, &mut events);
    }
    for direction in ends {
        parser.end(*direction, &mut events);
    }
    Run { events, parser }
}

/// One `push` per direction, with all of its bytes (a direction with no bytes gets
/// no call). The server direction goes first when `server_first` is set.
pub fn whole_steps(client: &[u8], server: &[u8], server_first: bool) -> Vec<Step> {
    let c = Step {
        direction: C2S,
        data: client.to_vec(),
    };
    let s = Step {
        direction: S2C,
        data: server.to_vec(),
    };
    let pair = if server_first { [s, c] } else { [c, s] };
    pair.into_iter()
        .filter(|step| !step.data.is_empty())
        .collect()
}

/// Splits `bytes` into non-empty pieces at the cut points. Each cut is taken
/// modulo `len + 1`, so any `usize` list is a valid plan and shrinks well.
pub fn split_bytes(bytes: &[u8], cuts: &[usize]) -> Vec<Vec<u8>> {
    let len = bytes.len();
    let mut points: Vec<usize> = cuts.iter().map(|c| c % (len + 1)).collect();
    points.push(0);
    points.push(len);
    points.sort_unstable();
    points.dedup();
    points
        .windows(2)
        .map(|pair| bytes[pair[0]..pair[1]].to_vec())
        .collect()
}

/// Merges two lists of pieces into steps. `order[i]` true takes the next piece of
/// the client, false of the server. When the chosen direction is exhausted the
/// other is taken, and once `order` is used up the rest of both follows, client
/// first. Each direction's pieces keep their order.
pub fn interleave(client: Vec<Vec<u8>>, server: Vec<Vec<u8>>, order: &[bool]) -> Vec<Step> {
    let mut client = client.into_iter();
    let mut server = server.into_iter();
    let mut steps = Vec::new();
    let step = |direction, data| Step { direction, data };
    for take_client in order {
        let next = if *take_client {
            client
                .next()
                .map(|d| step(C2S, d))
                .or_else(|| server.next().map(|d| step(S2C, d)))
        } else {
            server
                .next()
                .map(|d| step(S2C, d))
                .or_else(|| client.next().map(|d| step(C2S, d)))
        };
        match next {
            Some(s) => steps.push(s),
            None => break,
        }
    }
    steps.extend(client.map(|d| step(C2S, d)));
    steps.extend(server.map(|d| step(S2C, d)));
    steps
}

/// Splits both directions at the given cuts, interleaves the pieces by `order`,
/// feeds one parser, and calls `end` for both directions.
pub fn run_split(
    client: &[u8],
    server: &[u8],
    client_cuts: &[usize],
    server_cuts: &[usize],
    order: &[bool],
) -> Run {
    let steps = interleave(
        split_bytes(client, client_cuts),
        split_bytes(server, server_cuts),
        order,
    );
    run_steps(&steps, &BOTH)
}

/// Merges each run of consecutive `BodyData` events of one message into one event.
/// Merge per direction (see [`canonical_by_direction`]) when the list holds both.
pub fn canonical(events: &[Event]) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    for event in events {
        if let (Event::BodyData(next), Some(Event::BodyData(last))) = (event, out.last_mut()) {
            if last.message == next.message {
                let mut merged = Vec::with_capacity(last.data.len() + next.data.len());
                merged.extend_from_slice(&last.data);
                merged.extend_from_slice(&next.data);
                last.data = Bytes::from(merged);
                continue;
            }
        }
        out.push(event.clone());
    }
    out
}

/// The canonical events of each direction taken separately, as `(client, server)`.
/// `Upgrade` and `Tunnel` belong to the server direction.
pub fn canonical_by_direction(events: &[Event]) -> (Vec<Event>, Vec<Event>) {
    let pick = |direction: Direction| -> Vec<Event> {
        let own: Vec<Event> = events
            .iter()
            .filter(|e| e.direction() == direction)
            .cloned()
            .collect();
        canonical(&own)
    };
    (pick(C2S), pick(S2C))
}

/// Replaces `raw` and every offset, and drops anomalies, so structure can be
/// compared across a print and reparse (Property 4).
pub fn strip_positions(events: &[Event]) -> Vec<Event> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Anomaly(_) => None,
            Event::RequestHead(h) => Some(Event::RequestHead(RequestHead {
                offset: 0,
                raw: Bytes::new(),
                ..h.clone()
            })),
            Event::ResponseHead(h) => Some(Event::ResponseHead(ResponseHead {
                offset: 0,
                raw: Bytes::new(),
                ..h.clone()
            })),
            Event::Interim(h) => Some(Event::Interim(ResponseHead {
                offset: 0,
                raw: Bytes::new(),
                ..h.clone()
            })),
            other => Some(other.clone()),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Strategies (valid shapes only)
// ---------------------------------------------------------------------------

/// A field name: `X-` and 1 to 10 token characters, in any case. The prefix keeps
/// generated names clear of Content-Length, Transfer-Encoding, Upgrade, and the
/// other names the parser acts on.
pub fn field_name() -> BoxedStrategy<Vec<u8>> {
    "X-[A-Za-z0-9!#$%&'*+.^_|~-]{1,10}"
        .prop_map(String::into_bytes)
        .boxed()
}

/// A field value: empty, or 1 to 4 words of visible ASCII joined by single SP, so
/// it has no leading, trailing, or doubled whitespace and can be folded at any SP.
pub fn field_value() -> BoxedStrategy<Vec<u8>> {
    "([!-~]{1,8}( [!-~]{1,8}){0,3})?"
        .prop_map(String::into_bytes)
        .boxed()
}

pub fn mfield() -> BoxedStrategy<MField> {
    (field_name(), field_value())
        .prop_map(|(name, value)| MField { name, value })
        .boxed()
}

pub fn fields(max: usize) -> BoxedStrategy<Vec<MField>> {
    vec(mfield(), 0..=max).boxed()
}

pub fn version() -> BoxedStrategy<Version> {
    prop_oneof![Just(Version::Http10), Just(Version::Http11)].boxed()
}

pub fn method() -> BoxedStrategy<String> {
    select(vec![
        "GET", "POST", "PUT", "DELETE", "OPTIONS", "PATCH", "HEAD",
    ])
    .prop_map(String::from)
    .boxed()
}

pub fn target() -> BoxedStrategy<String> {
    "/[a-z0-9._~/-]{0,16}(\\?[a-z0-9=&]{1,8})?".boxed()
}

pub fn reason() -> BoxedStrategy<String> {
    "[A-Za-z]{1,8}( [A-Za-z]{1,8}){0,2}".boxed()
}

pub fn fixed_body() -> BoxedStrategy<Body> {
    vec(any::<u8>(), 0..48).prop_map(Body::Fixed).boxed()
}

pub fn chunked_body() -> BoxedStrategy<Body> {
    (vec(vec(any::<u8>(), 1..24), 0..4), fields(2))
        .prop_map(|(chunks, trailers)| Body::Chunked { chunks, trailers })
        .boxed()
}

/// HTTP/1.0 has no chunked coding: such a body becomes `Fixed`.
fn for_version(body: Body, version: Version) -> Body {
    match (body, version) {
        (Body::Chunked { chunks, .. }, Version::Http10) => Body::Fixed(chunks.concat()),
        (body, _) => body,
    }
}

/// Canonical wire options, or any mix of tolerated deviations.
pub fn options(tolerant: bool) -> BoxedStrategy<WireOptions> {
    if !tolerant {
        return Just(WireOptions::default()).boxed();
    }
    let field_wire = (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(
        |(bare_lf, fold, space_before_colon)| FieldWire {
            bare_lf,
            fold,
            space_before_colon,
        },
    );
    (
        vec(field_wire, 0..8),
        (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>()),
        0usize..3,
        (any::<bool>(), any::<bool>()),
    )
        .prop_map(
            |(fields, (start, end, chunk, ext), leading, (missing, repeat))| WireOptions {
                fields,
                start_bare_lf: start,
                end_bare_lf: end,
                chunk_bare_lf: chunk,
                chunk_extension: ext,
                leading_empty_lines: leading,
                missing_reason: missing,
                repeat_content_length: repeat,
                space_before_framing_colon: false,
            },
        )
        .boxed()
}

/// A request that never has method CONNECT: any body shape its version allows.
pub fn request() -> BoxedStrategy<Message> {
    let body = prop_oneof![Just(Body::Empty), fixed_body(), chunked_body()];
    (method(), target(), version(), fields(4), body)
        .prop_map(|(method, target, version, fields, body)| {
            Message::request(&method, &target, version)
                .with_fields(fields)
                .with_body(for_version(body, version))
        })
        .boxed()
}

/// A final response to a request of class `req` (`Head` or `Other`). It is
/// consistent with that request: a response to HEAD, 204, and 304 carry no body.
pub fn response(req: ReqMethod, allow_until_close: bool) -> BoxedStrategy<Message> {
    let status = select(vec![
        200u16, 201, 202, 203, 206, 301, 302, 400, 404, 500, 503, 204, 304,
    ]);
    let until_close = vec(any::<u8>(), 0..32).prop_map(Body::UntilClose);
    let body = if allow_until_close {
        prop_oneof![
            3 => Just(Body::Empty),
            3 => fixed_body(),
            3 => chunked_body(),
            1 => until_close,
        ]
        .boxed()
    } else {
        prop_oneof![Just(Body::Empty), fixed_body(), chunked_body()].boxed()
    };
    (status, reason(), version(), fields(4), body)
        .prop_map(move |(status, reason, version, fields, body)| {
            let body = if bodyless_status(status) || req == ReqMethod::Head {
                Body::Empty
            } else {
                for_version(body, version)
            };
            Message::response(status, &reason, version)
                .with_fields(fields)
                .with_body(body)
        })
        .boxed()
}

/// An Interim_Response other than 101.
pub fn interim() -> BoxedStrategy<Message> {
    (select(vec![100u16, 102, 103]), reason(), fields(2))
        .prop_map(|(status, reason, fields)| {
            Message::response(status, &reason, Version::Http11).with_fields(fields)
        })
        .boxed()
}

/// A request, up to two interim responses, and a final response.
pub fn exchange(allow_until_close: bool, tolerant: bool) -> BoxedStrategy<Exchange> {
    (
        request(),
        options(tolerant),
        vec((interim(), options(tolerant)), 0..3),
        options(tolerant),
    )
        .prop_flat_map(move |(request, request_opts, interims, response_opts)| {
            let class = ReqMethod::of(request.method().unwrap_or(&[]));
            response(class, allow_until_close).prop_map(move |response| Exchange {
                request: request.clone(),
                request_opts: request_opts.clone(),
                interims: interims.clone(),
                response,
                response_opts: response_opts.clone(),
            })
        })
        .boxed()
}

/// A GET with `Connection: Upgrade` and `Upgrade: websocket`, answered by a 101.
pub fn upgrade_exchange(tolerant: bool) -> BoxedStrategy<Exchange> {
    (fields(2), options(tolerant), options(tolerant))
        .prop_map(|(extra, request_opts, response_opts)| {
            let mut request_fields = vec![
                MField::new("Host", "example.test"),
                MField::new("Connection", "Upgrade"),
                MField::new("Upgrade", "websocket"),
            ];
            request_fields.extend(extra);
            let request =
                Message::request("GET", "/chat", Version::Http11).with_fields(request_fields);
            let response = Message::response(101, "Switching Protocols", Version::Http11)
                .with_fields(vec![
                    MField::new("Upgrade", "websocket"),
                    MField::new("Connection", "Upgrade"),
                ]);
            Exchange {
                request,
                request_opts,
                interims: Vec::new(),
                response,
                response_opts,
            }
        })
        .boxed()
}

/// A CONNECT request answered by a 200, which carries no framing header.
pub fn tunnel_exchange(tolerant: bool) -> BoxedStrategy<Exchange> {
    (options(tolerant), options(tolerant))
        .prop_map(|(request_opts, response_opts)| {
            let request = Message::request("CONNECT", "example.test:443", Version::Http11)
                .with_fields(vec![MField::new("Host", "example.test:443")]);
            let mut response = Message::response(200, "Connection established", Version::Http11);
            response.auto_framing = false;
            Exchange {
                request,
                request_opts,
                interims: Vec::new(),
                response,
                response_opts,
            }
        })
        .boxed()
}

/// Zero to two ordinary exchanges, then a last exchange that either closes (and may
/// frame its response `UntilClose`), upgrades, or tunnels.
pub fn conversation(tolerant: bool) -> BoxedStrategy<Conversation> {
    let last = prop_oneof![
        4 => exchange(true, tolerant).prop_map(|e| (e, Ending::Close)),
        1 => upgrade_exchange(tolerant).prop_map(|e| (e, Ending::Upgrade)),
        1 => tunnel_exchange(tolerant).prop_map(|e| (e, Ending::Tunnel)),
    ];
    (vec(exchange(false, tolerant), 0..3), last)
        .prop_map(|(mut exchanges, (last, ending))| {
            exchanges.push(last);
            Conversation { exchanges, ending }
        })
        .boxed()
}

/// Cut points for [`split_bytes`].
pub fn cuts() -> BoxedStrategy<Vec<usize>> {
    vec(any::<usize>(), 0..24).boxed()
}

/// The pick order for [`interleave`].
pub fn order() -> BoxedStrategy<Vec<bool>> {
    vec(any::<bool>(), 0..96).boxed()
}

/// Any deviation that applies to a request (`is_request`) or a response.
pub fn deviation(is_request: bool) -> BoxedStrategy<Deviation> {
    let all = vec![
        Deviation::BareLineFeed,
        Deviation::ObsoleteLineFolding,
        Deviation::WhitespaceBeforeColon,
        Deviation::InvalidFieldValueOctet,
        Deviation::MissingReasonPhrase,
        Deviation::LeadingEmptyLine,
        Deviation::RepeatedContentLength,
        Deviation::WhitespaceBeforeFramingColon,
    ];
    let applicable: Vec<Deviation> = all
        .into_iter()
        .filter(|d| d.applies_to(is_request))
        .collect();
    select(applicable).boxed()
}

// ---------------------------------------------------------------------------
// Unit tests of the support code itself
// ---------------------------------------------------------------------------

/// Fixed examples for `canonical`, the wire writer, and the split helpers. They run
/// before any property uses these functions. They run in every test crate that
/// includes this module, and by themselves in `tests/support_unit.rs`.
#[cfg(test)]
mod tests {
    use super::*;

    fn find(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap_or(usize::MAX)
    }

    fn rfind(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .rposition(|w| w == needle)
            .unwrap_or(usize::MAX)
    }

    fn msg_ref(direction: Direction, ordinal: u64) -> MessageRef {
        MessageRef { direction, ordinal }
    }

    fn data(direction: Direction, ordinal: u64, bytes: &[u8]) -> Event {
        Event::BodyData(BodyData {
            message: msg_ref(direction, ordinal),
            data: Bytes::copy_from_slice(bytes),
        })
    }

    fn body_end(direction: Direction, ordinal: u64) -> Event {
        Event::BodyEnd(BodyEnd {
            message: msg_ref(direction, ordinal),
            trailers: Vec::new(),
        })
    }

    fn anomaly(direction: Direction, ordinal: u64) -> Event {
        Event::Anomaly(Anomaly {
            direction,
            ordinal,
            offset: 0,
            kind: AnomalyKind::BareLineFeed,
        })
    }

    // ---- canonical ----

    #[test]
    fn canonical_of_nothing_is_nothing() {
        assert!(canonical(&[]).is_empty());
    }

    #[test]
    fn canonical_merges_consecutive_body_data_of_one_message() {
        let events = vec![
            data(C2S, 0, b"he"),
            data(C2S, 0, b"l"),
            data(C2S, 0, b"lo"),
            body_end(C2S, 0),
        ];
        assert_eq!(
            canonical(&events),
            vec![data(C2S, 0, b"hello"), body_end(C2S, 0)]
        );
    }

    #[test]
    fn canonical_keeps_a_single_body_data_unchanged() {
        let events = vec![data(S2C, 3, b"x")];
        assert_eq!(canonical(&events), events);
    }

    #[test]
    fn canonical_does_not_merge_across_ordinals_or_directions() {
        let events = vec![data(C2S, 0, b"a"), data(C2S, 1, b"b"), data(S2C, 1, b"c")];
        assert_eq!(canonical(&events), events);
    }

    #[test]
    fn canonical_does_not_merge_across_another_event() {
        let events = vec![data(C2S, 0, b"a"), anomaly(C2S, 0), data(C2S, 0, b"b")];
        assert_eq!(canonical(&events), events);
    }

    #[test]
    fn canonical_keeps_empty_data_runs_as_one_event() {
        let events = vec![data(C2S, 0, b""), data(C2S, 0, b"")];
        assert_eq!(canonical(&events), vec![data(C2S, 0, b"")]);
    }

    #[test]
    fn canonical_is_idempotent() {
        let events = vec![
            data(C2S, 0, b"a"),
            data(C2S, 0, b"b"),
            body_end(C2S, 0),
            data(C2S, 1, b"c"),
        ];
        let once = canonical(&events);
        assert_eq!(canonical(&once), once);
    }

    #[test]
    fn canonical_by_direction_merges_each_direction_across_interleaving() {
        let events = vec![
            data(C2S, 0, b"a"),
            data(S2C, 0, b"x"),
            data(C2S, 0, b"b"),
            data(S2C, 0, b"y"),
        ];
        let (client, server) = canonical_by_direction(&events);
        assert_eq!(client, vec![data(C2S, 0, b"ab")]);
        assert_eq!(server, vec![data(S2C, 0, b"xy")]);
    }

    // ---- split and interleave helpers ----

    #[test]
    fn split_bytes_cuts_into_non_empty_pieces_that_concatenate() {
        let bytes = b"abcdef";
        let pieces = split_bytes(bytes, &[2, 4, 2, 6, 0, 13]);
        assert!(pieces.iter().all(|p| !p.is_empty()));
        assert_eq!(pieces.concat(), bytes.to_vec());
        // 13 % 7 == 6 is the end, 6 % 7 == 6, 0 is the start: cuts at 2 and 4 remain.
        assert_eq!(pieces, vec![b"ab".to_vec(), b"cd".to_vec(), b"ef".to_vec()]);
    }

    #[test]
    fn split_bytes_without_cuts_or_input() {
        assert_eq!(split_bytes(b"abc", &[]), vec![b"abc".to_vec()]);
        assert!(split_bytes(b"", &[5]).is_empty());
    }

    #[test]
    fn interleave_keeps_each_direction_in_order_and_appends_the_rest() {
        let client = vec![b"c1".to_vec(), b"c2".to_vec()];
        let server = vec![b"s1".to_vec(), b"s2".to_vec()];
        let steps = interleave(client, server, &[false, true]);
        let seen: Vec<(Direction, &[u8])> = steps
            .iter()
            .map(|s| (s.direction, s.data.as_slice()))
            .collect();
        assert_eq!(
            seen,
            vec![
                (S2C, &b"s1"[..]),
                (C2S, &b"c1"[..]),
                (C2S, &b"c2"[..]),
                (S2C, &b"s2"[..]),
            ]
        );
    }

    #[test]
    fn interleave_falls_back_to_the_other_direction_when_one_is_exhausted() {
        let steps = interleave(vec![], vec![b"s1".to_vec(), b"s2".to_vec()], &[true, true]);
        assert_eq!(steps.len(), 2);
        assert!(steps.iter().all(|s| s.direction == S2C));
    }

    #[test]
    fn whole_steps_skips_empty_directions_and_honors_order() {
        let both = whole_steps(b"c", b"s", true);
        assert_eq!(both[0].direction, S2C);
        assert_eq!(both[1].direction, C2S);
        let only_client = whole_steps(b"c", b"", false);
        assert_eq!(only_client.len(), 1);
        assert_eq!(only_client[0].direction, C2S);
    }

    // ---- wire writer ----

    #[test]
    fn writes_a_canonical_request_head() {
        let msg = Message::request("GET", "/a", Version::Http11)
            .with_fields(vec![MField::new("Host", "h"), MField::new("X-A", "")]);
        let wire = write_message(&msg, &WireOptions::default());
        assert_eq!(
            wire.bytes,
            b"GET /a HTTP/1.1\r\nHost: h\r\nX-A:\r\n\r\n".to_vec()
        );
        assert!(wire.marks.is_empty());
        assert_eq!(wire.start_offset, 0);
        assert_eq!(wire.head_end, wire.bytes.len());
        assert!(wire.body_segments.is_empty());
    }

    #[test]
    fn writes_an_http10_request_version() {
        let msg = Message::request("GET", "/", Version::Http10);
        let wire = write_message(&msg, &WireOptions::default());
        assert_eq!(wire.bytes, b"GET / HTTP/1.0\r\n\r\n".to_vec());
    }

    #[test]
    fn auto_framing_adds_content_length_for_a_fixed_body() {
        let msg = Message::request("POST", "/", Version::Http11)
            .with_body(Body::Fixed(b"hello".to_vec()));
        let wire = write_message(&msg, &WireOptions::default());
        let expected = b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello".to_vec();
        assert_eq!(wire.bytes, expected);
        assert_eq!(wire.body_segments, vec![(wire.head_end, 5)]);
        assert_eq!(wire.head_end, expected.len() - 5);
    }

    #[test]
    fn a_response_without_body_gets_content_length_zero_unless_bodyless_status() {
        let ok = write_message(
            &Message::response(200, "OK", Version::Http11),
            &WireOptions::default(),
        );
        assert_eq!(
            ok.bytes,
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec()
        );
        let no_content = write_message(
            &Message::response(204, "No Content", Version::Http11),
            &WireOptions::default(),
        );
        assert_eq!(
            no_content.bytes,
            b"HTTP/1.1 204 No Content\r\n\r\n".to_vec()
        );
    }

    #[test]
    fn until_close_body_has_no_framing_header() {
        let msg = Message::response(200, "OK", Version::Http10)
            .with_body(Body::UntilClose(b"xyz".to_vec()));
        let wire = write_message(&msg, &WireOptions::default());
        assert_eq!(wire.bytes, b"HTTP/1.0 200 OK\r\n\r\nxyz".to_vec());
        assert_eq!(wire.body_segments, vec![(wire.head_end, 3)]);
    }

    #[test]
    fn disabled_auto_framing_writes_only_the_given_fields() {
        let mut msg = Message::response(200, "OK", Version::Http11)
            .with_fields(vec![MField::new("Content-Length", "7")]);
        msg.auto_framing = false;
        let wire = write_message(&msg, &WireOptions::default());
        assert_eq!(
            wire.bytes,
            b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n".to_vec()
        );
    }

    #[test]
    fn writes_a_chunked_body_with_trailers_and_records_segments() {
        let msg = Message::request("POST", "/", Version::Http11).with_body(Body::Chunked {
            chunks: vec![b"hello".to_vec(), vec![b'z'; 17]],
            trailers: vec![MField::new("X-T", "v")],
        });
        let wire = write_message(&msg, &WireOptions::default());
        let mut expected = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        let head_end = expected.len();
        expected.extend_from_slice(b"5\r\nhello\r\n11\r\n");
        expected.extend_from_slice(&[b'z'; 17]);
        expected.extend_from_slice(b"\r\n0\r\nX-T: v\r\n\r\n");
        assert_eq!(wire.bytes, expected);
        assert_eq!(wire.head_end, head_end);
        assert_eq!(
            wire.body_segments,
            vec![(head_end + 3, 5), (head_end + 3 + 5 + 2 + 4, 17)]
        );
        for (offset, len) in &wire.body_segments {
            let segment = &wire.bytes[*offset..*offset + *len];
            assert!(segment == b"hello" || segment == [b'z'; 17]);
        }
    }

    #[test]
    fn an_empty_chunked_body_writes_only_the_last_chunk() {
        let msg = Message::request("POST", "/", Version::Http11).with_body(Body::Chunked {
            chunks: Vec::new(),
            trailers: Vec::new(),
        });
        let wire = write_message(&msg, &WireOptions::default());
        assert!(wire.bytes.ends_with(b"\r\n\r\n0\r\n\r\n"));
        assert!(wire.body_segments.is_empty());
    }

    #[test]
    fn chunk_extension_is_written_after_each_size() {
        let msg = Message::request("POST", "/", Version::Http11).with_body(Body::Chunked {
            chunks: vec![b"ab".to_vec()],
            trailers: Vec::new(),
        });
        let opts = WireOptions {
            chunk_extension: true,
            ..WireOptions::default()
        };
        let wire = write_message(&msg, &opts);
        assert!(wire.bytes.ends_with(b"2;x=1\r\nab\r\n0\r\n\r\n"));
        assert!(wire.marks.is_empty());
    }

    #[test]
    fn bare_lf_everywhere_marks_each_line_feed() {
        let msg = Message::request("GET", "/", Version::Http11)
            .with_fields(vec![MField::new("Host", "h")]);
        let opts = WireOptions {
            fields: vec![FieldWire {
                bare_lf: true,
                ..FieldWire::default()
            }],
            start_bare_lf: true,
            end_bare_lf: true,
            ..WireOptions::default()
        };
        let wire = write_message(&msg, &opts);
        assert_eq!(wire.bytes, b"GET / HTTP/1.1\nHost: h\n\n".to_vec());
        let offsets: Vec<u64> = wire.marks.iter().map(|m| m.offset).collect();
        assert_eq!(offsets, vec![14, 22, 23]);
        for mark in &wire.marks {
            assert_eq!(mark.kind, AnomalyKind::BareLineFeed);
            assert_eq!(wire.bytes[mark.offset as usize], b'\n');
        }
    }

    #[test]
    fn chunk_bare_lf_marks_size_data_last_chunk_and_end_lines() {
        let msg = Message::request("POST", "/", Version::Http11).with_body(Body::Chunked {
            chunks: vec![b"ab".to_vec()],
            trailers: Vec::new(),
        });
        let opts = WireOptions {
            chunk_bare_lf: true,
            ..WireOptions::default()
        };
        let wire = write_message(&msg, &opts);
        assert!(wire.bytes.ends_with(b"\r\n\r\n2\nab\n0\n\n"));
        let kinds: Vec<AnomalyKind> = wire.marks.iter().map(|m| m.kind).collect();
        assert_eq!(kinds, vec![AnomalyKind::BareLineFeed; 4]);
        assert!(
            wire.marks
                .iter()
                .all(|m| wire.bytes[m.offset as usize] == b'\n')
        );
    }

    #[test]
    fn folding_splits_the_value_at_its_first_interior_space() {
        let mut msg = Message::request("GET", "/", Version::Http11);
        let opts = inject(&mut msg, Deviation::ObsoleteLineFolding);
        let wire = write_message(&msg, &opts);
        assert_eq!(
            wire.bytes,
            b"GET / HTTP/1.1\r\nX-Dev: one\r\n two\r\n\r\n".to_vec()
        );
        assert_eq!(
            wire.marks,
            vec![Mark {
                kind: AnomalyKind::ObsoleteLineFolding,
                offset: find(&wire.bytes, b" two") as u64,
            }]
        );
    }

    #[test]
    fn space_before_colon_is_marked_at_the_space() {
        let mut msg = Message::request("GET", "/", Version::Http11);
        let opts = inject(&mut msg, Deviation::WhitespaceBeforeColon);
        let wire = write_message(&msg, &opts);
        assert_eq!(
            wire.bytes,
            b"GET / HTTP/1.1\r\nX-Dev : one\r\n\r\n".to_vec()
        );
        let mark = wire.marks.first().copied();
        assert_eq!(
            mark,
            Some(Mark {
                kind: AnomalyKind::WhitespaceBeforeColon,
                offset: find(&wire.bytes, b" :") as u64,
            })
        );
    }

    #[test]
    fn space_before_a_framing_colon_is_marked_at_the_space_and_kept_in_the_fields() {
        let mut msg = Message::request("POST", "/", Version::Http11);
        let opts = inject(&mut msg, Deviation::WhitespaceBeforeFramingColon);
        let wire = write_message(&msg, &opts);
        assert_eq!(
            wire.bytes,
            b"POST / HTTP/1.1\r\nContent-Length : 3\r\n\r\nabc".to_vec()
        );
        assert_eq!(
            wire.marks,
            vec![Mark {
                kind: AnomalyKind::WhitespaceBeforeColon,
                offset: find(&wire.bytes, b" :") as u64,
            }]
        );
        let fields = expected_fields(&msg, &opts);
        assert_eq!(fields[0].name.as_ref(), b"Content-Length ");

        let mut chunked = Message::response(200, "OK", Version::Http11).with_body(Body::Chunked {
            chunks: vec![b"ab".to_vec()],
            trailers: Vec::new(),
        });
        let opts = inject(&mut chunked, Deviation::WhitespaceBeforeFramingColon);
        let wire = write_message(&chunked, &opts);
        assert!(
            wire.bytes
                .starts_with(b"HTTP/1.1 200 OK\r\nTransfer-Encoding : chunked\r\n")
        );
        assert_eq!(wire.marks.len(), 1);

        // A bodyless status becomes 200 so that the field frames a body.
        let mut bodyless = Message::response(204, "No Content", Version::Http11);
        inject(&mut bodyless, Deviation::WhitespaceBeforeFramingColon);
        assert_eq!(bodyless.status(), Some(200));
    }

    #[test]
    fn invalid_octet_is_marked_at_the_octet() {
        let mut msg = Message::request("GET", "/", Version::Http11);
        let opts = inject(&mut msg, Deviation::InvalidFieldValueOctet);
        let wire = write_message(&msg, &opts);
        assert_eq!(wire.marks.len(), 1);
        assert_eq!(wire.marks[0].kind, AnomalyKind::InvalidFieldValueOctet);
        assert_eq!(wire.marks[0].offset, find(&wire.bytes, b"\x01") as u64);
    }

    #[test]
    fn missing_reason_omits_the_space_and_phrase() {
        let mut msg = Message::response(404, "Not Found", Version::Http11);
        let opts = inject(&mut msg, Deviation::MissingReasonPhrase);
        let wire = write_message(&msg, &opts);
        assert!(wire.bytes.starts_with(b"HTTP/1.1 404\r\n"));
        assert_eq!(
            wire.marks,
            vec![Mark {
                kind: AnomalyKind::MissingReasonPhrase,
                offset: 12,
            }]
        );
    }

    #[test]
    fn missing_reason_and_bare_lf_share_one_offset_in_parser_order() {
        let msg = Message::response(204, "No Content", Version::Http11);
        let opts = WireOptions {
            missing_reason: true,
            start_bare_lf: true,
            ..WireOptions::default()
        };
        let wire = write_message(&msg, &opts);
        assert!(wire.bytes.starts_with(b"HTTP/1.1 204\n"));
        let kinds: Vec<(AnomalyKind, u64)> =
            wire.marks.iter().map(|m| (m.kind, m.offset)).collect();
        assert_eq!(
            kinds,
            vec![
                (AnomalyKind::MissingReasonPhrase, 12),
                (AnomalyKind::BareLineFeed, 12),
            ]
        );
    }

    #[test]
    fn leading_empty_line_precedes_the_request_line() {
        let mut msg = Message::request("GET", "/", Version::Http11);
        let opts = inject(&mut msg, Deviation::LeadingEmptyLine);
        let wire = write_message(&msg, &opts);
        assert_eq!(wire.bytes, b"\r\nGET / HTTP/1.1\r\n\r\n".to_vec());
        assert_eq!(wire.start_offset, 2);
        assert_eq!(
            wire.marks,
            vec![Mark {
                kind: AnomalyKind::LeadingEmptyLine,
                offset: 0,
            }]
        );
    }

    #[test]
    fn repeated_content_length_is_written_twice_and_marked_at_the_second_value() {
        let mut msg = Message::response(204, "No Content", Version::Http11);
        let opts = inject(&mut msg, Deviation::RepeatedContentLength);
        // A bodyless status becomes 200 so that a body can follow.
        assert_eq!(msg.status(), Some(200));
        let wire = write_message(&msg, &opts);
        let expected = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Length: 3\r\n\r\nabc";
        assert_eq!(wire.bytes, expected.to_vec());
        assert_eq!(
            wire.marks,
            vec![Mark {
                kind: AnomalyKind::RepeatedContentLength,
                offset: (rfind(&wire.bytes, b"Content-Length: ") + 16) as u64,
            }]
        );
    }

    #[test]
    fn inject_adds_one_dedicated_field_with_matching_options() {
        let mut msg = Message::request("GET", "/", Version::Http11)
            .with_fields(vec![MField::new("Host", "h")]);
        let opts = inject(&mut msg, Deviation::WhitespaceBeforeColon);
        assert_eq!(msg.fields.len(), 2);
        assert_eq!(opts.fields.len(), 2);
        assert_eq!(opts.fields[0], FieldWire::default());
        assert!(opts.fields[1].space_before_colon);
    }

    #[test]
    fn applies_to_matches_the_request_or_response_only_deviations() {
        assert!(Deviation::MissingReasonPhrase.applies_to(false));
        assert!(!Deviation::MissingReasonPhrase.applies_to(true));
        assert!(Deviation::LeadingEmptyLine.applies_to(true));
        assert!(!Deviation::LeadingEmptyLine.applies_to(false));
        assert!(Deviation::BareLineFeed.applies_to(true));
        assert!(Deviation::BareLineFeed.applies_to(false));
    }

    // ---- model and expected events ----

    #[test]
    fn expected_framing_of_the_model() {
        let get = Message::request("GET", "/", Version::Http11);
        assert_eq!(
            expected_framing(&get, ReqMethod::Other),
            Some(BodyFraming::None)
        );
        let ok = Message::response(200, "OK", Version::Http11);
        assert_eq!(
            expected_framing(&ok, ReqMethod::Other),
            Some(BodyFraming::ContentLength(0))
        );
        assert_eq!(
            expected_framing(&ok, ReqMethod::Head),
            Some(BodyFraming::None)
        );
        let tunnel = Message::response(200, "OK", Version::Http11);
        assert_eq!(
            expected_framing(&tunnel, ReqMethod::Connect),
            Some(BodyFraming::None)
        );
        let chunked = Message::response(200, "OK", Version::Http11).with_body(Body::Chunked {
            chunks: Vec::new(),
            trailers: Vec::new(),
        });
        assert_eq!(
            expected_framing(&chunked, ReqMethod::Other),
            Some(BodyFraming::Chunked)
        );
    }

    #[test]
    fn expected_framing_without_auto_framing_detects_conflicts() {
        let mut both = Message::response(200, "OK", Version::Http11).with_fields(vec![
            MField::new("Content-Length", "1"),
            MField::new("Transfer-Encoding", "chunked"),
        ]);
        both.auto_framing = false;
        assert_eq!(expected_framing(&both, ReqMethod::Other), None);
        let mut differing = Message::response(200, "OK", Version::Http11).with_fields(vec![
            MField::new("Content-Length", "1"),
            MField::new("Content-Length", "2"),
        ]);
        differing.auto_framing = false;
        assert_eq!(expected_framing(&differing, ReqMethod::Other), None);
    }

    #[test]
    fn reqmethod_is_case_sensitive() {
        assert_eq!(ReqMethod::of(b"HEAD"), ReqMethod::Head);
        assert_eq!(ReqMethod::of(b"head"), ReqMethod::Other);
        assert_eq!(ReqMethod::of(b"CONNECT"), ReqMethod::Connect);
    }

    #[test]
    fn expected_events_of_a_simple_request_have_the_right_shape() {
        let msg =
            Message::request("POST", "/", Version::Http11).with_body(Body::Fixed(b"hi".to_vec()));
        let opts = WireOptions::default();
        let wire = write_message(&msg, &opts);
        let events = expected_events(C2S, 0, 0, &msg, &opts, &wire, ReqMethod::Other);
        assert_eq!(events.len(), 4);
        match &events[0] {
            Event::RequestHead(head) => {
                assert_eq!(head.offset, 0);
                assert_eq!(&head.raw[..], &wire.bytes[..wire.head_end]);
                assert_eq!(&head.method[..], b"POST");
                assert_eq!(head.fields.len(), 1);
                assert_eq!(&head.fields[0].name[..], b"Content-Length");
            }
            other => panic!("expected RequestHead, got {other:?}"),
        }
        assert!(
            matches!(&events[1], Event::BodyStart(s) if s.framing == BodyFraming::ContentLength(2))
        );
        assert_eq!(events[2], data(C2S, 0, b"hi"));
        assert_eq!(events[3], body_end(C2S, 0));
    }

    #[test]
    fn expected_events_shift_offsets_by_the_base() {
        let mut msg = Message::request("GET", "/", Version::Http11);
        let opts = inject(&mut msg, Deviation::BareLineFeed);
        let wire = write_message(&msg, &opts);
        let events = expected_events(C2S, 2, 100, &msg, &opts, &wire, ReqMethod::Other);
        assert!(matches!(
            &events[0],
            Event::Anomaly(a) if a.offset == 114 && a.ordinal == 2 && a.kind == AnomalyKind::BareLineFeed
        ));
        assert!(matches!(&events[1], Event::RequestHead(h) if h.offset == 100 && h.ordinal == 2));
    }

    #[test]
    fn an_interim_response_has_a_head_and_no_body_events() {
        let msg = Message::response(100, "Continue", Version::Http11);
        let opts = WireOptions::default();
        let wire = write_message(&msg, &opts);
        let events = expected_events(S2C, 0, 0, &msg, &opts, &wire, ReqMethod::Other);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Event::Interim(_)));
    }

    #[test]
    fn upgrade_protocols_are_split_and_trimmed() {
        let msg = Message::response(101, "Switching Protocols", Version::Http11).with_fields(vec![
            MField::new("Upgrade", "websocket , h2c"),
            MField::new("upgrade", "foo"),
        ]);
        let protocols: Vec<Vec<u8>> = upgrade_protocols(&msg).iter().map(|p| p.to_vec()).collect();
        assert_eq!(
            protocols,
            vec![b"websocket".to_vec(), b"h2c".to_vec(), b"foo".to_vec()]
        );
    }

    // ---- runner and a first end-to-end check of the oracle ----

    #[test]
    fn render_of_one_exchange_matches_the_parser_for_any_split() {
        let request = Message::request("POST", "/p", Version::Http11)
            .with_fields(vec![MField::new("Host", "h")])
            .with_body(Body::Fixed(b"hello".to_vec()));
        let response = Message::response(200, "OK", Version::Http11).with_body(Body::Chunked {
            chunks: vec![b"ab".to_vec(), b"cd".to_vec()],
            trailers: vec![MField::new("X-T", "v")],
        });
        let rendered = render(&Conversation::single(Exchange::new(request, response)));
        let whole = run_steps(
            &whole_steps(&rendered.client, &rendered.server, false),
            &BOTH,
        );
        let (client, server) = canonical_by_direction(&whole.events);
        assert_eq!(client, canonical(&rendered.expected_client));
        assert_eq!(server, canonical(&rendered.expected_server));

        let split = run_split(
            &rendered.client,
            &rendered.server,
            &[1, 5, 9, 20],
            &[2, 3, 30],
            &[true, false, false, true],
        );
        let (client, server) = canonical_by_direction(&split.events);
        assert_eq!(client, canonical(&rendered.expected_client));
        assert_eq!(server, canonical(&rendered.expected_server));
    }
}
