//! The two-direction Parser: per-direction state, gates, and the request/response pairing queue.
//!
//! `push` is the only way to feed bytes and the only output is the `Event` list
//! appended to `out`. Nothing here returns bytes for a peer or a `Result` for a
//! caller to act on before it keeps relaying.
//!
//! Each direction owns one `Side`. A `Side` is in one `Phase`: scanning a head,
//! decoding a body, waiting at a gate, or `Terminal` after an error event.
//! Terminal state is per direction, so an error in one direction never silences
//! the other.
//!
//! Offsets: `Side::offset` is the stream offset of the next byte to process, and
//! every offset in an event counts the bytes of one direction from 0. Bytes that
//! sit in `Side::deferred` have not been processed, so they follow `offset`.
//!
//! Cross-direction dependence is by deferral. A response's body framing depends
//! on its request, so when response `n` has been read but request `n` is not
//! known yet, the server direction sets `Gate::RequestHead(n)` and holds every
//! later byte in `deferred`. `settle` runs after every `push` and releases a gate
//! as soon as its condition holds or the direction it waits for is closed. The
//! events of each direction therefore do not depend on how the two directions'
//! `push` calls interleave.
//!
//! Protocol switching adds two more gates. A 101 or a CONNECT 2xx needs its
//! request complete, because `Upgrade` and `Tunnel` report the offset just past
//! the request, so the server direction sets `Gate::RequestEnd`. A request that
//! carries CONNECT or Upgrade makes the client direction set `Gate::Outcome` once
//! the request is complete: what follows it is HTTP only if the response does not
//! switch, so those bytes are held until the final response is known. A switch
//! sets both directions to `Phase::Switched` and drops every held byte.
//!
//! `end` marks a direction as ended. Its input is final, but a direction that is
//! still at a gate cannot be finished yet: the held bytes may hold more messages.
//! `settle` finishes an ended direction once its gate is released, and only then
//! emits `IncompleteHead`, `IncompleteBody`, or the `BodyEnd` of an `UntilClose`
//! body. A finished direction counts as closed for the gates of the other one. The
//! events of each direction therefore do not depend on when `end` is called
//! relative to the other direction's calls.

use std::collections::VecDeque;
use std::mem;

use bytes::{Bytes, BytesMut};

use crate::body::{BodyDecoder, Feed as BodyFeed};
use crate::event::{
    Anomaly, AnomalyKind, BodyFraming, BodyStart, Direction, DirectionState, ErrorKind, Event,
    Field, IncompleteHead, MessageRef, ParseError, RequestHead, ResponseHead, Tunnel, Upgrade,
    Version,
};
use crate::framing::{FramingField, FramingInput, MethodClass, choose_framing};
use crate::head::{HeadKind, HeadScanner, ScanStatus, ScannedField, ScannedHead, StartLine};
use crate::slice::{get_from, slice_bytes};
use crate::token::is_ows;

const COMMA: u8 = b',';
/// The status code of a response that switches protocols. It is not an
/// Interim_Response.
const STATUS_SWITCHING_PROTOCOLS: u16 = 101;

/// What one direction is doing.
#[derive(Debug)]
enum Phase {
    /// Scanning the next head.
    Head(HeadScanner),
    /// Decoding the body of one message.
    Body {
        message: MessageRef,
        decoder: BodyDecoder,
    },
    /// Waiting at a gate. The side's `gate` holds what the head needs.
    Awaiting,
    /// An error event was emitted. Further input is dropped.
    Terminal,
    /// An `Upgrade` or `Tunnel` event was emitted. Further input is dropped.
    Switched,
}

/// A response head whose framing waits for its request.
#[derive(Debug)]
struct PendingResponse {
    message: MessageRef,
    /// Stream offset of the first byte of the status line.
    offset: u64,
    version: Version,
    status: u16,
    fields: Vec<ScannedField>,
}

/// What a direction waits for before it may process more input.
#[derive(Debug)]
enum Gate {
    /// ServerToClient: the head of response `n` is out, and its framing needs request `n`.
    RequestHead(Box<PendingResponse>),
    /// ServerToClient: the head of a 101 or CONNECT 2xx response is out, and the
    /// switch event needs request `n` complete.
    RequestEnd(Box<PendingResponse>),
    /// ClientToServer: request `n` carried CONNECT or Upgrade and is complete, and
    /// what follows it is HTTP only if the final response to it does not switch.
    Outcome(u64),
}

/// Which switch event a response produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchKind {
    Upgrade,
    Tunnel,
}

/// The state of one direction.
#[derive(Debug)]
struct Side {
    /// Stream offset of the next byte to process.
    offset: u64,
    phase: Phase,
    /// Ordinal of the next message of this direction.
    ordinal: u64,
    /// Unprocessed input kept while `gate` is set, starting at offset `offset`.
    deferred: BytesMut,
    gate: Option<Gate>,
    /// `end` was called. Later input is ignored.
    ended: bool,
    /// The end of input has been handled: nothing more is emitted for this side.
    finished: bool,
}

impl Side {
    fn new(kind: HeadKind) -> Self {
        Side {
            offset: 0,
            phase: Phase::Head(HeadScanner::new(kind, 0, 0)),
            ordinal: 0,
            deferred: BytesMut::new(),
            gate: None,
            ended: false,
            finished: false,
        }
    }
}

/// What the response direction needs to know about one request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestInfo {
    ordinal: u64,
    method: MethodClass,
    /// The protocols of the request's Upgrade header, comma separated and trimmed.
    upgrade: Vec<Bytes>,
    /// Stream offset just past the request, once the request message is complete.
    end_offset: Option<u64>,
}

/// A Passive_Parser for both directions of one HTTP/1.x connection.
#[derive(Debug)]
pub struct Parser {
    client: Side,
    server: Side,
    /// Requests whose responses have not been paired yet, in order.
    requests: VecDeque<RequestInfo>,
}

impl Default for Parser {
    fn default() -> Self {
        Parser::new()
    }
}

/// `offset` plus `len`, or `None` on overflow.
fn advance(offset: u64, len: usize) -> Option<u64> {
    offset.checked_add(u64::try_from(len).ok()?)
}

/// The protocols of an Upgrade header value, comma separated, trimmed, and
/// without empty items. Each is a slice of `value`.
fn split_protocols(value: &Bytes) -> Vec<Bytes> {
    let mut protocols = Vec::new();
    let mut start = 0usize;
    let bytes = value.as_ref();
    let mut index = 0usize;
    loop {
        let at_end = index >= bytes.len();
        let is_comma = bytes.get(index).copied() == Some(COMMA);
        if at_end || is_comma {
            let mut lo = start;
            let mut hi = index;
            while lo < hi && bytes.get(lo).copied().is_some_and(is_ows) {
                lo = lo.saturating_add(1);
            }
            while hi > lo && bytes.get(hi.saturating_sub(1)).copied().is_some_and(is_ows) {
                hi = hi.saturating_sub(1);
            }
            if lo < hi {
                if let Some(item) = slice_bytes(value, lo, hi) {
                    protocols.push(item);
                }
            }
            if at_end {
                break;
            }
            start = index.saturating_add(1);
        }
        index = index.saturating_add(1);
    }
    protocols
}

/// Whether a field's name, without whitespace before the colon, is `Upgrade`.
fn is_upgrade_field(field: &Field) -> bool {
    let mut name = field.name.as_ref();
    while let Some((last, rest)) = name.split_last() {
        if is_ows(*last) {
            name = rest;
        } else {
            break;
        }
    }
    name.eq_ignore_ascii_case(b"upgrade")
}

/// The fields as `choose_framing` takes them.
fn framing_fields(fields: &[ScannedField]) -> Vec<FramingField<'_>> {
    fields
        .iter()
        .map(|f| FramingField {
            field: &f.field,
            name_offset: f.name_offset,
            value_offset: f.value_offset,
        })
        .collect()
}

/// The decoder for a body of `framing` that starts at stream offset `offset`.
fn body_decoder(framing: BodyFraming, offset: u64) -> BodyDecoder {
    match framing {
        BodyFraming::None => BodyDecoder::None,
        BodyFraming::ContentLength(length) => BodyDecoder::fixed(length),
        BodyFraming::Chunked => BodyDecoder::chunked(offset),
        BodyFraming::UntilClose => BodyDecoder::until_close(),
    }
}

/// The kind of head a direction reads.
fn head_kind(direction: Direction) -> HeadKind {
    match direction {
        Direction::ClientToServer => HeadKind::Request,
        Direction::ServerToClient => HeadKind::Response,
    }
}

/// The switch event that `status` produces for the request `info`, if any: a
/// 101 is an `Upgrade`, and a 2xx to CONNECT is a `Tunnel`. Any other response to
/// a CONNECT or Upgrade request is an ordinary response.
fn switch_kind(info: &RequestInfo, status: u16) -> Option<SwitchKind> {
    if status == STATUS_SWITCHING_PROTOCOLS {
        Some(SwitchKind::Upgrade)
    } else if info.method == MethodClass::Connect && (200..300).contains(&status) {
        Some(SwitchKind::Tunnel)
    } else {
        None
    }
}

/// Whether a status is an Interim_Response: 1xx other than 101.
fn is_interim(status: u16) -> bool {
    (100..200).contains(&status) && status != STATUS_SWITCHING_PROTOCOLS
}

impl Parser {
    /// A parser at the start of a connection, with both directions at offset 0.
    pub fn new() -> Self {
        Parser {
            client: Side::new(HeadKind::Request),
            server: Side::new(HeadKind::Response),
            requests: VecDeque::new(),
        }
    }

    /// Feeds bytes of one direction and appends the events they complete to `out`.
    /// Never clears `out`, never panics, and accepts any slice length.
    pub fn push(&mut self, direction: Direction, input: &[u8], out: &mut Vec<Event>) {
        let side = self.side(direction);
        if side.ended || matches!(side.phase, Phase::Terminal | Phase::Switched) {
            return;
        }
        if side.gate.is_some() {
            self.defer(direction, input, out);
        } else {
            self.process(direction, input, out);
        }
        self.settle(out);
    }

    /// The input of `direction` is over: the peer closed it or the connection
    /// ended. Appends the events that this completes or reveals. A direction that
    /// still waits at a gate finishes when the gate is released, which may be in
    /// a later call. A second call for the same direction does nothing, and a
    /// terminal or switched direction stays silent.
    pub fn end(&mut self, direction: Direction, out: &mut Vec<Event>) {
        let side = self.side_mut(direction);
        if side.ended {
            return;
        }
        side.ended = true;
        self.settle(out);
    }

    /// The state of one direction.
    pub fn state(&self, direction: Direction) -> DirectionState {
        let side = self.side(direction);
        match side.phase {
            Phase::Terminal => DirectionState::Terminal,
            Phase::Switched => DirectionState::Switched,
            Phase::Head(_) | Phase::Body { .. } | Phase::Awaiting => {
                if side.finished {
                    DirectionState::Ended
                } else {
                    DirectionState::Active
                }
            }
        }
    }

    /// Bytes held in head buffers, chunked-body trailer buffers, and deferred
    /// input. Never exceeds the bytes pushed.
    pub fn buffered_bytes(&self) -> usize {
        [&self.client, &self.server]
            .iter()
            .map(|side| {
                let phase_bytes = match &side.phase {
                    Phase::Head(scanner) => scanner.buffered_bytes(),
                    Phase::Body { decoder, .. } => decoder.buffered_bytes(),
                    Phase::Awaiting | Phase::Terminal | Phase::Switched => 0,
                };
                phase_bytes.saturating_add(side.deferred.len())
            })
            .fold(0usize, usize::saturating_add)
    }

    fn side(&self, direction: Direction) -> &Side {
        match direction {
            Direction::ClientToServer => &self.client,
            Direction::ServerToClient => &self.server,
        }
    }

    fn side_mut(&mut self, direction: Direction) -> &mut Side {
        match direction {
            Direction::ClientToServer => &mut self.client,
            Direction::ServerToClient => &mut self.server,
        }
    }

    /// Ends `side` with an `Internal` error event at `offset`. Drops anything the
    /// side was holding, because a terminal side ignores input.
    fn fail_internal(side: &mut Side, direction: Direction, offset: u64, out: &mut Vec<Event>) {
        side.phase = Phase::Terminal;
        side.gate = None;
        side.deferred.clear();
        out.push(Event::Error(ParseError {
            direction,
            offset,
            kind: ErrorKind::Internal,
        }));
    }

    /// Ends `direction` with an `Internal` error event at its current offset.
    fn fail(&mut self, direction: Direction, out: &mut Vec<Event>) {
        let side = self.side_mut(direction);
        let offset = side.offset;
        Self::fail_internal(side, direction, offset, out);
    }

    /// Whether `direction` will produce no more events or facts for the other one:
    /// it is terminal or switched, or its end of input has been handled.
    fn is_closed(&self, direction: Direction) -> bool {
        let side = self.side(direction);
        side.finished || matches!(side.phase, Phase::Terminal | Phase::Switched)
    }

    /// Handles the end of input of `direction`, which has no gate. Emits the
    /// event for the unfinished head or body, if any.
    fn finish_end(&mut self, direction: Direction, out: &mut Vec<Event>) {
        let side = self.side_mut(direction);
        side.finished = true;
        match &side.phase {
            Phase::Head(scanner) => {
                if scanner.in_progress() {
                    let offset = scanner.head_offset();
                    out.push(Event::IncompleteHead(IncompleteHead {
                        direction,
                        offset,
                        received: scanner.position().saturating_sub(offset),
                    }));
                }
            }
            Phase::Body { message, decoder } => decoder.end(*message, out),
            // `Awaiting` always has a gate, and `finish_end` runs only without one.
            Phase::Awaiting | Phase::Terminal | Phase::Switched => {}
        }
        // Release what the unfinished head or body held: nothing more arrives.
        if matches!(side.phase, Phase::Head(_) | Phase::Body { .. }) {
            side.phase = Phase::Head(HeadScanner::new(
                head_kind(direction),
                side.ordinal,
                side.offset,
            ));
        }
    }

    /// Holds `input` behind a gate, after the bytes already held.
    fn defer(&mut self, direction: Direction, input: &[u8], out: &mut Vec<Event>) {
        if input.is_empty() {
            return;
        }
        let side = self.side_mut(direction);
        let fits = side
            .deferred
            .len()
            .checked_add(input.len())
            .and_then(|total| advance(side.offset, total))
            .is_some();
        if !fits {
            self.fail(direction, out);
            return;
        }
        side.deferred.extend_from_slice(input);
    }

    /// Releases every gate whose condition holds, until nothing changes. A
    /// release processes the held input, which may set a new gate.
    fn settle(&mut self, out: &mut Vec<Event>) {
        loop {
            let mut progressed = false;
            for direction in [Direction::ClientToServer, Direction::ServerToClient] {
                if self.gate_met(direction) {
                    self.release(direction, out);
                    progressed = true;
                } else if self.ready_to_finish(direction) {
                    self.finish_end(direction, out);
                    progressed = true;
                }
            }
            if !progressed {
                return;
            }
        }
    }

    /// Whether `direction` has ended, has no gate, and is not finished yet.
    fn ready_to_finish(&self, direction: Direction) -> bool {
        let side = self.side(direction);
        side.ended && !side.finished && side.gate.is_none()
    }

    /// Whether the gate of `direction`, if any, can be released.
    fn gate_met(&self, direction: Direction) -> bool {
        match &self.side(direction).gate {
            None => false,
            Some(Gate::RequestHead(pending)) => {
                self.has_request(pending.message.ordinal)
                    || self.is_closed(Direction::ClientToServer)
            }
            Some(Gate::RequestEnd(pending)) => {
                let complete = self
                    .requests
                    .iter()
                    .find(|info| info.ordinal == pending.message.ordinal)
                    .is_none_or(|info| info.end_offset.is_some());
                complete || self.is_closed(Direction::ClientToServer)
            }
            // The final response to request `n` advances the server's ordinal. A
            // switching response never does, but it clears this gate itself.
            Some(Gate::Outcome(ordinal)) => {
                self.server.ordinal > *ordinal || self.is_closed(Direction::ServerToClient)
            }
        }
    }

    /// Whether request `ordinal` is known and not yet paired.
    fn has_request(&self, ordinal: u64) -> bool {
        self.requests.iter().any(|info| info.ordinal == ordinal)
    }

    /// Clears the gate of `direction`, finishes the head it held, and processes
    /// the input held behind it.
    fn release(&mut self, direction: Direction, out: &mut Vec<Event>) {
        let side = self.side_mut(direction);
        let Some(gate) = side.gate.take() else {
            return;
        };
        let deferred = mem::take(&mut side.deferred);
        let phase = match gate {
            Gate::RequestHead(pending) | Gate::RequestEnd(pending) => {
                Some(self.finish_response(*pending, out))
            }
            // The request direction was already in `Phase::Head`.
            Gate::Outcome(_) => None,
        };
        if let Some(phase) = phase {
            self.side_mut(direction).phase = phase;
        }
        self.process(direction, deferred.as_ref(), out);
    }

    /// Runs one direction over `input`: scan heads, choose framing, decode
    /// bodies, and start the next head in the same call when bytes remain after a
    /// message. Stops at a gate and holds the rest of `input` behind it.
    fn process(&mut self, direction: Direction, input: &[u8], out: &mut Vec<Event>) {
        let mut rest = input;
        loop {
            if self.side(direction).gate.is_some() {
                self.defer(direction, rest, out);
                return;
            }
            let phase = mem::replace(&mut self.side_mut(direction).phase, Phase::Terminal);
            match phase {
                Phase::Terminal => return,
                Phase::Switched => {
                    self.side_mut(direction).phase = Phase::Switched;
                    return;
                }
                // `Awaiting` always comes with a gate, which the check above handles.
                Phase::Awaiting => {
                    self.fail(direction, out);
                    return;
                }
                Phase::Head(mut scanner) => {
                    if rest.is_empty() {
                        self.side_mut(direction).phase = Phase::Head(scanner);
                        return;
                    }
                    let fed = scanner.feed(rest, out);
                    let Some(next) = advance(self.side(direction).offset, fed.consumed) else {
                        self.fail(direction, out);
                        return;
                    };
                    self.side_mut(direction).offset = next;
                    match fed.status {
                        ScanStatus::NeedMore => {
                            self.side_mut(direction).phase = Phase::Head(scanner);
                            return;
                        }
                        // The scanner already appended its `Error` event.
                        ScanStatus::Failed => return,
                        ScanStatus::Done(head) => {
                            let phase = match direction {
                                Direction::ClientToServer => self.accept_request_head(head, out),
                                Direction::ServerToClient => self.accept_response_head(head, out),
                            };
                            self.side_mut(direction).phase = phase;
                            let Some(remaining) = get_from(rest, fed.consumed) else {
                                self.fail(direction, out);
                                return;
                            };
                            rest = remaining;
                        }
                    }
                }
                Phase::Body {
                    message,
                    mut decoder,
                } => match decoder.feed(message, rest, out) {
                    Ok(BodyFeed::Continue) => {
                        let Some(next) = advance(self.side(direction).offset, rest.len()) else {
                            self.fail(direction, out);
                            return;
                        };
                        let side = self.side_mut(direction);
                        side.offset = next;
                        side.phase = Phase::Body { message, decoder };
                        return;
                    }
                    Ok(BodyFeed::Done { consumed }) => {
                        let (Some(next), Some(remaining)) = (
                            advance(self.side(direction).offset, consumed),
                            get_from(rest, consumed),
                        ) else {
                            self.fail(direction, out);
                            return;
                        };
                        rest = remaining;
                        if direction == Direction::ClientToServer {
                            self.finish_request(message.ordinal, next);
                        }
                        let side = self.side_mut(direction);
                        side.offset = next;
                        side.phase =
                            Phase::Head(HeadScanner::new(head_kind(direction), side.ordinal, next));
                        if direction == Direction::ClientToServer
                            && self.awaits_outcome(message.ordinal)
                        {
                            self.client.gate = Some(Gate::Outcome(message.ordinal));
                        }
                    }
                    // The decoder already appended its `Error` event.
                    Ok(BodyFeed::Failed) => return,
                    Err(_) => {
                        self.fail(direction, out);
                        return;
                    }
                },
            }
        }
    }

    /// Records that request `ordinal` is complete, ending at `end_offset`. Does
    /// nothing when the request was already paired with a response.
    fn finish_request(&mut self, ordinal: u64, end_offset: u64) {
        if let Some(info) = self
            .requests
            .iter_mut()
            .rev()
            .find(|info| info.ordinal == ordinal)
        {
            info.end_offset = Some(end_offset);
        }
    }

    /// Whether request `ordinal` carries CONNECT or Upgrade and has no final
    /// response yet, so the bytes after it depend on that response.
    fn awaits_outcome(&self, ordinal: u64) -> bool {
        self.requests
            .iter()
            .find(|info| info.ordinal == ordinal)
            .is_some_and(|info| info.method == MethodClass::Connect || !info.upgrade.is_empty())
    }

    /// Removes and returns the unpaired request `ordinal`.
    fn take_request(&mut self, ordinal: u64) -> Option<RequestInfo> {
        let index = self
            .requests
            .iter()
            .position(|info| info.ordinal == ordinal)?;
        self.requests.remove(index)
    }

    /// Emits the switch event of response `pending`, and puts both directions in
    /// `Phase::Switched`. Every deferred byte is dropped and every gate cleared,
    /// since what follows is no longer HTTP.
    fn switch(
        &mut self,
        kind: SwitchKind,
        pending: PendingResponse,
        request_offset: u64,
        out: &mut Vec<Event>,
    ) -> Phase {
        let ordinal = pending.message.ordinal;
        let info = self.take_request(ordinal);
        let response_offset = self.server.offset;
        let request_method = info.as_ref().map_or(MethodClass::Other, |i| i.method);
        let request_protocols = match (&kind, &info) {
            (SwitchKind::Upgrade, Some(info)) => info.upgrade.clone(),
            _ => Vec::new(),
        };
        // A 101 or a 2xx to CONNECT never has a body, so the framing is certain
        // and `choose_framing` can only report anomalies. They come before the
        // switch event, after `UnsolicitedUpgrade`.
        let unsolicited = matches!(kind, SwitchKind::Upgrade) && request_protocols.is_empty();
        if unsolicited {
            out.push(Event::Anomaly(Anomaly {
                direction: Direction::ServerToClient,
                ordinal,
                offset: pending.offset,
                kind: AnomalyKind::UnsolicitedUpgrade,
            }));
        }
        match choose_framing(&FramingInput {
            message: pending.message,
            version: pending.version,
            status: Some(pending.status),
            request_method,
            fields: &framing_fields(&pending.fields),
        }) {
            Ok(outcome) => out.extend(outcome.anomalies.into_iter().map(Event::Anomaly)),
            Err(error) => {
                out.push(Event::Error(error));
                return Phase::Terminal;
            }
        }
        match kind {
            SwitchKind::Upgrade => {
                let mut protocols: Vec<Bytes> = pending
                    .fields
                    .iter()
                    .filter(|f| is_upgrade_field(&f.field))
                    .flat_map(|f| split_protocols(&f.field.value))
                    .collect();
                if protocols.is_empty() {
                    protocols = request_protocols;
                }
                out.push(Event::Upgrade(Upgrade {
                    ordinal,
                    protocols,
                    request_offset,
                    response_offset,
                }));
            }
            SwitchKind::Tunnel => out.push(Event::Tunnel(Tunnel {
                ordinal,
                request_offset,
                response_offset,
            })),
        }
        for side in [&mut self.client, &mut self.server] {
            // A direction that already reported an `Error` stays `Terminal`. The
            // direction running this call holds a placeholder `Terminal` and is
            // given `Switched` by its caller from the returned phase.
            if !matches!(side.phase, Phase::Terminal) {
                side.phase = Phase::Switched;
            }
            side.gate = None;
            side.deferred.clear();
        }
        self.requests.clear();
        Phase::Switched
    }

    /// Turns a scanned request head into events and returns the next phase. A
    /// framing error emits one `Error` event, and no head event, as the design's
    /// "Deciding what follows a head" orders the steps.
    fn accept_request_head(&mut self, head: ScannedHead, out: &mut Vec<Event>) -> Phase {
        let ScannedHead {
            offset,
            raw,
            start,
            fields,
        } = head;
        let StartLine::Request {
            method,
            target,
            version,
        } = start
        else {
            Self::fail_internal(&mut self.client, Direction::ClientToServer, offset, out);
            return Phase::Terminal;
        };
        let ordinal = self.client.ordinal;
        let message = MessageRef {
            direction: Direction::ClientToServer,
            ordinal,
        };

        let outcome = choose_framing(&FramingInput {
            message,
            version,
            status: None,
            request_method: MethodClass::Other,
            fields: &framing_fields(&fields),
        });
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                out.push(Event::Error(error));
                return Phase::Terminal;
            }
        };

        let Some(next_ordinal) = ordinal.checked_add(1) else {
            Self::fail_internal(&mut self.client, Direction::ClientToServer, offset, out);
            return Phase::Terminal;
        };
        self.client.ordinal = next_ordinal;

        let fields: Vec<Field> = fields.into_iter().map(|f| f.field).collect();
        let upgrade = fields
            .iter()
            .filter(|f| is_upgrade_field(f))
            .flat_map(|f| split_protocols(&f.value))
            .collect();
        self.requests.push_back(RequestInfo {
            ordinal,
            method: MethodClass::from_method(&method),
            upgrade,
            end_offset: None,
        });

        out.push(Event::RequestHead(RequestHead {
            ordinal,
            offset,
            raw,
            method,
            target,
            version,
            fields,
        }));
        out.extend(outcome.anomalies.into_iter().map(Event::Anomaly));
        out.push(Event::BodyStart(BodyStart {
            message,
            framing: outcome.framing,
        }));

        // Bytes of the body, if any, start at the current offset.
        Phase::Body {
            message,
            decoder: body_decoder(outcome.framing, self.client.offset),
        }
    }

    /// Turns a scanned response head into events and returns the next phase.
    ///
    /// An Interim_Response emits `Interim` and needs no request. A final response
    /// emits `ResponseHead` first, as the design orders it, and then needs its
    /// request for the framing: when request `n` is not known and the request
    /// direction is still open, the direction sets `Gate::RequestHead` and waits.
    fn accept_response_head(&mut self, head: ScannedHead, out: &mut Vec<Event>) -> Phase {
        let ScannedHead {
            offset,
            raw,
            start,
            fields,
        } = head;
        let StartLine::Response {
            version,
            status,
            reason,
        } = start
        else {
            Self::fail_internal(&mut self.server, Direction::ServerToClient, offset, out);
            return Phase::Terminal;
        };
        let ordinal = self.server.ordinal;
        let message = MessageRef {
            direction: Direction::ServerToClient,
            ordinal,
        };
        let event = ResponseHead {
            ordinal,
            offset,
            raw,
            version,
            status,
            reason,
            fields: fields.iter().map(|f| f.field.clone()).collect(),
        };
        let pending = PendingResponse {
            message,
            offset,
            version,
            status,
            fields,
        };

        if is_interim(status) {
            out.push(Event::Interim(event));
            return self.finish_interim(&pending, out);
        }
        out.push(Event::ResponseHead(event));
        if self.has_request(ordinal) || self.is_closed(Direction::ClientToServer) {
            self.finish_response(pending, out)
        } else {
            self.server.gate = Some(Gate::RequestHead(Box::new(pending)));
            Phase::Awaiting
        }
    }

    /// After an `Interim` event: reports framing anomalies of its fields, never
    /// advances the ordinal, and starts the next head.
    fn finish_interim(&mut self, pending: &PendingResponse, out: &mut Vec<Event>) -> Phase {
        let outcome = choose_framing(&FramingInput {
            message: pending.message,
            version: pending.version,
            status: Some(pending.status),
            request_method: MethodClass::Other,
            fields: &framing_fields(&pending.fields),
        });
        match outcome {
            Ok(outcome) => out.extend(outcome.anomalies.into_iter().map(Event::Anomaly)),
            Err(error) => {
                out.push(Event::Error(error));
                return Phase::Terminal;
            }
        }
        Phase::Head(HeadScanner::new(
            HeadKind::Response,
            self.server.ordinal,
            self.server.offset,
        ))
    }

    /// Pairs a final response head with its request, chooses its framing, and
    /// returns the phase for its body. With no request, emits
    /// `ResponseWithoutRequest` and frames the body as for an unknown method.
    /// The server's offset is the offset of the first byte after the head.
    ///
    /// A 101, or a 2xx to CONNECT, switches protocols once its request is
    /// complete: until then the server direction sets `Gate::RequestEnd`. With no
    /// request, a 101 is an ordinary response, because there is no request offset
    /// to report.
    fn finish_response(&mut self, pending: PendingResponse, out: &mut Vec<Event>) -> Phase {
        let ordinal = pending.message.ordinal;
        let switching = self
            .requests
            .iter()
            .find(|info| info.ordinal == ordinal)
            .and_then(|info| switch_kind(info, pending.status).map(|kind| (kind, info.end_offset)));
        if let Some((kind, end_offset)) = switching {
            match end_offset {
                Some(request_offset) => {
                    return self.switch(kind, pending, request_offset, out);
                }
                None if self.is_closed(Direction::ClientToServer) => {
                    let request_offset = self.client.offset;
                    return self.switch(kind, pending, request_offset, out);
                }
                None => {
                    self.server.gate = Some(Gate::RequestEnd(Box::new(pending)));
                    return Phase::Awaiting;
                }
            }
        }
        let request_method = match self.take_request(ordinal) {
            Some(info) => info.method,
            None => {
                out.push(Event::Anomaly(Anomaly {
                    direction: Direction::ServerToClient,
                    ordinal,
                    offset: pending.offset,
                    kind: AnomalyKind::ResponseWithoutRequest,
                }));
                MethodClass::Other
            }
        };

        let outcome = choose_framing(&FramingInput {
            message: pending.message,
            version: pending.version,
            status: Some(pending.status),
            request_method,
            fields: &framing_fields(&pending.fields),
        });
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                out.push(Event::Error(error));
                return Phase::Terminal;
            }
        };

        let Some(next_ordinal) = ordinal.checked_add(1) else {
            Self::fail_internal(
                &mut self.server,
                Direction::ServerToClient,
                pending.offset,
                out,
            );
            return Phase::Terminal;
        };
        self.server.ordinal = next_ordinal;

        out.extend(outcome.anomalies.into_iter().map(Event::Anomaly));
        out.push(Event::BodyStart(BodyStart {
            message: pending.message,
            framing: outcome.framing,
        }));
        Phase::Body {
            message: pending.message,
            decoder: body_decoder(outcome.framing, self.server.offset),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&[u8]]) -> (Parser, Vec<Event>) {
        let mut parser = Parser::new();
        let mut out = Vec::new();
        for chunk in chunks {
            parser.push(Direction::ClientToServer, chunk, &mut out);
        }
        (parser, out)
    }

    fn body_bytes(events: &[Event]) -> Vec<u8> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::BodyData(d) => Some(d.data.to_vec()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn content_length_request_split_across_pushes() {
        let (parser, out) = run(&[
            b"POST /x HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\n\r\na",
            b"b",
            b"c",
        ]);
        assert!(
            matches!(out.first(), Some(Event::RequestHead(h)) if h.offset == 0 && h.ordinal == 0 && h.version == Version::Http11)
        );
        assert!(matches!(
            out.get(1),
            Some(Event::BodyStart(s)) if s.framing == BodyFraming::ContentLength(3)
        ));
        assert_eq!(body_bytes(&out), b"abc");
        assert!(matches!(out.last(), Some(Event::BodyEnd(e)) if e.trailers.is_empty()));
        assert_eq!(
            parser.state(Direction::ClientToServer),
            DirectionState::Active
        );
        assert_eq!(parser.buffered_bytes(), 0);
    }

    #[test]
    fn bodyless_requests_pipeline_in_one_push() {
        let (_, out) = run(&[b"GET /a HTTP/1.1\r\n\r\nGET /b HTTP/1.1\r\n\r\n"]);
        let heads: Vec<(u64, u64)> = out
            .iter()
            .filter_map(|e| match e {
                Event::RequestHead(h) => Some((h.ordinal, h.offset)),
                _ => None,
            })
            .collect();
        assert_eq!(heads, vec![(0, 0), (1, 19)]);
        let ends = out
            .iter()
            .filter(|e| matches!(e, Event::BodyEnd(_)))
            .count();
        assert_eq!(ends, 2);
    }

    #[test]
    fn chunked_request_with_trailer() {
        let (_, out) = run(&[
            b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"3\r\nabc\r\n0\r\nX: y\r\n\r\n",
        ]);
        assert_eq!(body_bytes(&out), b"abc");
        assert!(matches!(
            out.last(),
            Some(Event::BodyEnd(e)) if e.trailers.len() == 1
        ));
    }

    #[test]
    fn framing_error_is_terminal_and_silences_later_input() {
        let (mut parser, mut out) =
            run(&[b"POST / HTTP/1.1\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n"]);
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out.first(),
            Some(Event::Error(e)) if e.kind == ErrorKind::ContentLengthWithChunked
        ));
        assert_eq!(
            parser.state(Direction::ClientToServer),
            DirectionState::Terminal
        );
        parser.push(
            Direction::ClientToServer,
            b"GET / HTTP/1.1\r\n\r\n",
            &mut out,
        );
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn head_error_in_one_direction_leaves_the_other_active() {
        let (mut parser, mut out) = run(&[b"\x16\x03\x01\x00 bad\r\n"]);
        assert_eq!(
            parser.state(Direction::ClientToServer),
            DirectionState::Terminal
        );
        parser.push(
            Direction::ServerToClient,
            b"HTTP/1.1 200 OK\r\n\r\n",
            &mut out,
        );
        assert_eq!(
            parser.state(Direction::ServerToClient),
            DirectionState::Active
        );
        // One error, from the request direction. The response is parsed as usual.
        let errors = out.iter().filter(|e| matches!(e, Event::Error(_))).count();
        assert_eq!(errors, 1);
        assert!(out.iter().any(|e| matches!(e, Event::ResponseHead(_))));
    }

    #[test]
    fn framing_anomaly_follows_head_and_precedes_body_start() {
        let (_, out) =
            run(&[b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx"]);
        assert!(matches!(out.first(), Some(Event::RequestHead(_))));
        assert!(matches!(
            out.get(1),
            Some(Event::Anomaly(Anomaly {
                kind: AnomalyKind::RepeatedContentLength,
                ..
            }))
        ));
        assert!(matches!(out.get(2), Some(Event::BodyStart(_))));
    }

    #[test]
    fn request_info_records_method_upgrade_and_end_offset() {
        let (parser, _) = run(&[b"CONNECT h:1 HTTP/1.1\r\nUpgrade: websocket, h2c\r\n\r\n"]);
        let info = parser.requests.front();
        assert!(matches!(
            info,
            Some(RequestInfo {
                method: MethodClass::Connect,
                end_offset: Some(_),
                ..
            })
        ));
        let protocols: Vec<&[u8]> = info
            .map(|i| i.upgrade.iter().map(|b| b.as_ref()).collect())
            .unwrap_or_default();
        assert_eq!(protocols, vec![b"websocket".as_ref(), b"h2c".as_ref()]);
    }

    #[test]
    fn empty_push_is_harmless() {
        let (parser, out) = run(&[b"", b"GET / HTTP/1.1\r\n", b"", b"\r\n"]);
        assert_eq!(
            out.iter()
                .filter(|e| matches!(e, Event::RequestHead(_)))
                .count(),
            1
        );
        assert_eq!(parser.buffered_bytes(), 0);
    }

    // --- Response direction, pairing, and gates (task 5.2) ---

    const C: Direction = Direction::ClientToServer;
    const S: Direction = Direction::ServerToClient;

    fn push_all(steps: &[(Direction, &[u8])]) -> (Parser, Vec<Event>) {
        let mut parser = Parser::new();
        let mut out = Vec::new();
        for (direction, bytes) in steps {
            parser.push(*direction, bytes, &mut out);
        }
        (parser, out)
    }

    /// The events of one direction with each run of consecutive `BodyData` of
    /// one message merged.
    fn canonical(events: &[Event], direction: Direction) -> Vec<Event> {
        let mut merged: Vec<Event> = Vec::new();
        for event in events.iter().filter(|e| e.direction() == direction) {
            if let Event::BodyData(next) = event {
                if let Some(Event::BodyData(last)) = merged.last_mut() {
                    if last.message == next.message {
                        let mut joined = last.data.to_vec();
                        joined.extend_from_slice(&next.data);
                        last.data = Bytes::from(joined);
                        continue;
                    }
                }
            }
            merged.push(event.clone());
        }
        merged
    }

    fn response_heads(events: &[Event]) -> Vec<(u64, u16)> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::ResponseHead(h) => Some((h.ordinal, h.status)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn response_pairs_with_its_request_and_streams_its_body() {
        let (parser, out) = push_all(&[
            (C, b"GET / HTTP/1.1\r\n\r\n"),
            (S, b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nh"),
            (S, b"i"),
        ]);
        let server = canonical(&out, S);
        assert!(matches!(server.first(), Some(Event::ResponseHead(h)) if h.offset == 0));
        assert!(matches!(
            server.get(1),
            Some(Event::BodyStart(s)) if s.framing == BodyFraming::ContentLength(2)
        ));
        assert_eq!(body_bytes(&server), b"hi");
        assert!(matches!(server.last(), Some(Event::BodyEnd(_))));
        assert!(parser.requests.is_empty());
        assert_eq!(parser.buffered_bytes(), 0);
    }

    #[test]
    fn response_before_request_waits_and_gives_the_same_events() {
        let request: &[u8] = b"HEAD / HTTP/1.1\r\n\r\n";
        let response: &[u8] =
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nHTTP/1.1 204 No\r\n\r\n";
        let (_, request_first) = push_all(&[(C, request), (S, response)]);
        let (parser, response_first) = push_all(&[(S, response), (C, request)]);
        assert_eq!(canonical(&request_first, S), canonical(&response_first, S));
        assert_eq!(canonical(&request_first, C), canonical(&response_first, C));
        // HEAD: the Content-Length does not make a body, and the next bytes are a new head.
        let server = canonical(&response_first, S);
        assert!(matches!(
            server.get(1),
            Some(Event::BodyStart(s)) if s.framing == BodyFraming::None
        ));
        assert_eq!(parser.state(S), DirectionState::Active);
    }

    #[test]
    fn gated_response_holds_later_input_and_counts_it_as_buffered() {
        let (mut parser, mut out) =
            push_all(&[(S, b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n")]);
        assert_eq!(out.len(), 1);
        assert!(matches!(out.first(), Some(Event::ResponseHead(_))));
        parser.push(S, b"abcd", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(parser.buffered_bytes(), 4);
        parser.push(C, b"GET / HTTP/1.1\r\n\r\n", &mut out);
        assert_eq!(body_bytes(&out), b"abcd");
        assert_eq!(parser.buffered_bytes(), 0);
    }

    #[test]
    fn pipelined_pairing_uses_each_requests_method() {
        let (parser, out) = push_all(&[
            (C, b"GET /a HTTP/1.1\r\n\r\nHEAD /b HTTP/1.1\r\n\r\n"),
            (
                S,
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nAHTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n",
            ),
        ]);
        assert_eq!(response_heads(&out), vec![(0, 200), (1, 200)]);
        let ends = out
            .iter()
            .filter(|e| matches!(e, Event::BodyEnd(b) if b.message.direction == S))
            .count();
        assert_eq!(ends, 2);
        assert!(parser.requests.is_empty());
    }

    #[test]
    fn interim_response_does_not_advance_the_ordinal_or_need_a_request() {
        let (_, out) = push_all(&[(
            S,
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early\r\n\r\n",
        )]);
        let interims: Vec<u64> = out
            .iter()
            .filter_map(|e| match e {
                Event::Interim(h) => Some(h.ordinal),
                _ => None,
            })
            .collect();
        assert_eq!(interims, vec![0, 0]);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn final_response_follows_interim_with_the_same_ordinal() {
        let (_, out) = push_all(&[
            (C, b"POST / HTTP/1.1\r\nContent-Length: 0\r\n\r\n"),
            (S, b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 204 No\r\n\r\n"),
        ]);
        assert_eq!(response_heads(&out), vec![(0, 204)]);
        assert!(
            matches!(out.iter().find(|e| matches!(e, Event::Interim(_))),
            Some(Event::Interim(h)) if h.ordinal == 0)
        );
    }

    #[test]
    fn response_without_request_after_request_direction_closed() {
        let (_, request_first) = push_all(&[
            (C, b"\x16\x03\x01 bad\r\n"),
            (S, b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx"),
        ]);
        let (_, response_first) = push_all(&[
            (S, b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx"),
            (C, b"\x16\x03\x01 bad\r\n"),
        ]);
        assert_eq!(canonical(&request_first, S), canonical(&response_first, S));
        let server = canonical(&response_first, S);
        assert!(matches!(
            server.get(1),
            Some(Event::Anomaly(Anomaly {
                kind: AnomalyKind::ResponseWithoutRequest,
                ordinal: 0,
                offset: 0,
                ..
            }))
        ));
        assert_eq!(body_bytes(&server), b"x");
    }

    #[test]
    fn response_framing_error_emits_the_head_then_the_error() {
        let (parser, out) = push_all(&[
            (C, b"GET / HTTP/1.1\r\n\r\n"),
            (
                S,
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n",
            ),
        ]);
        let server = canonical(&out, S);
        assert!(matches!(server.first(), Some(Event::ResponseHead(_))));
        assert!(matches!(
            server.get(1),
            Some(Event::Error(e)) if e.kind == ErrorKind::ContentLengthWithChunked
        ));
        assert_eq!(server.len(), 2);
        assert_eq!(parser.state(S), DirectionState::Terminal);
        assert_eq!(parser.state(C), DirectionState::Active);
    }

    #[test]
    fn response_errors_after_a_gate_do_not_depend_on_order() {
        let response: &[u8] =
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nzz";
        let request: &[u8] = b"GET / HTTP/1.1\r\n\r\n";
        let (_, a) = push_all(&[(S, response), (C, request)]);
        let (_, b) = push_all(&[(C, request), (S, response)]);
        assert_eq!(canonical(&a, S), canonical(&b, S));
        assert!(matches!(
            canonical(&a, S).last(),
            Some(Event::Error(e)) if e.kind == ErrorKind::ConflictingContentLength
        ));
    }

    #[test]
    fn events_do_not_depend_on_byte_by_byte_interleaving() {
        let request: &[u8] = b"POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\nGET /y HTTP/1.1\r\n\r\n";
        let response: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\nHTTP/1.1 204 No\r\n\r\n";
        let run_with = |order: &[Direction]| {
            let mut parser = Parser::new();
            let mut out = Vec::new();
            let (mut ci, mut si) = (0usize, 0usize);
            for direction in order {
                match direction {
                    Direction::ClientToServer => {
                        if let Some(b) = request.get(ci..ci + 1) {
                            parser.push(C, b, &mut out);
                        }
                        ci += 1;
                    }
                    Direction::ServerToClient => {
                        if let Some(b) = response.get(si..si + 1) {
                            parser.push(S, b, &mut out);
                        }
                        si += 1;
                    }
                }
            }
            out
        };
        let total = request.len() + response.len();
        let mut client_first = vec![C; request.len()];
        client_first.extend(vec![S; response.len()]);
        let mut server_first = vec![S; response.len()];
        server_first.extend(vec![C; request.len()]);
        let alternating: Vec<Direction> =
            (0..total).map(|i| if i % 2 == 0 { S } else { C }).collect();
        // Alternating order may run out of one side's bytes early; pad with the rest.
        let mut alternating = alternating;
        alternating.extend(vec![C; request.len()]);
        alternating.extend(vec![S; response.len()]);
        let baseline = run_with(&client_first);
        for order in [&server_first, &alternating] {
            let got = run_with(order);
            assert_eq!(canonical(&got, C), canonical(&baseline, C));
            assert_eq!(canonical(&got, S), canonical(&baseline, S));
        }
        assert_eq!(response_heads(&baseline), vec![(0, 200), (1, 204)]);
    }

    // --- Protocol switching (task 5.3) ---

    const UPGRADE_REQUEST: &[u8] =
        b"GET /ws HTTP/1.1\r\nHost: a\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
    const SWITCH_RESPONSE: &[u8] =
        b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";

    fn upgrades(events: &[Event]) -> Vec<Upgrade> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Upgrade(u) => Some(u.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn switch_keeps_a_direction_that_already_failed_terminal() {
        // Found by the fuzz target: the request direction errors on the bytes after
        // its head, then the 101 switches the connection. The error was reported, so
        // the request direction stays Terminal.
        let (parser, out) = push_all(&[
            (
                C,
                b"GET /chat HTTP/1.1\r\nHost: h\r\nConnection: Upgrade\r\n\r\n\x81\x80",
            ),
            (S, SWITCH_RESPONSE),
        ]);
        assert!(
            out.iter()
                .any(|e| matches!(e, Event::Error(x) if x.direction == C))
        );
        assert_eq!(parser.state(C), DirectionState::Terminal);
        assert_eq!(parser.state(S), DirectionState::Switched);
    }

    #[test]
    fn upgrade_switches_both_directions_and_drops_later_bytes() {
        let (mut parser, mut out) = push_all(&[
            (C, UPGRADE_REQUEST),
            (C, b"\x81\x00frame bytes"),
            (S, SWITCH_RESPONSE),
            (S, b"\x81\x00"),
        ]);
        let request_len = UPGRADE_REQUEST.len() as u64;
        let response_len = SWITCH_RESPONSE.len() as u64;
        let found = upgrades(&out);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].ordinal, 0);
        assert_eq!(found[0].protocols, vec![Bytes::from_static(b"websocket")]);
        assert_eq!(found[0].request_offset, request_len);
        assert_eq!(found[0].response_offset, response_len);
        assert!(!out.iter().any(|e| matches!(e, Event::Anomaly(_))));
        assert_eq!(parser.state(C), DirectionState::Switched);
        assert_eq!(parser.state(S), DirectionState::Switched);
        assert_eq!(parser.buffered_bytes(), 0);
        let before = out.len();
        parser.push(C, b"GET / HTTP/1.1\r\n\r\n", &mut out);
        parser.push(S, b"HTTP/1.1 200 OK\r\n\r\n", &mut out);
        assert_eq!(out.len(), before);
    }

    #[test]
    fn upgrade_events_do_not_depend_on_interleaving() {
        let orders: [&[(Direction, &[u8])]; 3] = [
            &[
                (C, UPGRADE_REQUEST),
                (C, b"zz"),
                (S, SWITCH_RESPONSE),
                (S, b"yy"),
            ],
            &[
                (S, SWITCH_RESPONSE),
                (S, b"yy"),
                (C, UPGRADE_REQUEST),
                (C, b"zz"),
            ],
            &[
                (C, UPGRADE_REQUEST),
                (S, SWITCH_RESPONSE),
                (S, b"yy"),
                (C, b"zz"),
            ],
        ];
        let (_, base) = push_all(orders[0]);
        for order in &orders[1..] {
            let (parser, got) = push_all(order);
            assert_eq!(canonical(&got, C), canonical(&base, C));
            assert_eq!(canonical(&got, S), canonical(&base, S));
            assert_eq!(parser.state(C), DirectionState::Switched);
            assert_eq!(parser.buffered_bytes(), 0);
        }
    }

    #[test]
    fn response_101_waits_for_the_request_body_to_complete() {
        let head: &[u8] = b"POST /u HTTP/1.1\r\nUpgrade: foo\r\nContent-Length: 2\r\n\r\n";
        let (mut parser, mut out) = push_all(&[(C, head), (S, SWITCH_RESPONSE)]);
        assert!(upgrades(&out).is_empty());
        assert_eq!(parser.state(S), DirectionState::Active);
        parser.push(C, b"ab", &mut out);
        let found = upgrades(&out);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].request_offset, head.len() as u64 + 2);
        assert_eq!(parser.state(C), DirectionState::Switched);
    }

    #[test]
    fn unsolicited_101_reports_an_anomaly_then_upgrade_with_request_protocols() {
        let (_, out) = push_all(&[
            (C, b"GET / HTTP/1.1\r\n\r\n"),
            (S, b"HTTP/1.1 101 Switching\r\n\r\nraw"),
        ]);
        let server = canonical(&out, S);
        assert!(matches!(server.first(), Some(Event::ResponseHead(_))));
        assert!(matches!(
            server.get(1),
            Some(Event::Anomaly(Anomaly {
                kind: AnomalyKind::UnsolicitedUpgrade,
                ordinal: 0,
                offset: 0,
                ..
            }))
        ));
        assert!(matches!(server.get(2), Some(Event::Upgrade(u)) if u.protocols.is_empty()));
        assert_eq!(server.len(), 3);
    }

    #[test]
    fn response_without_upgrade_header_names_the_request_protocols() {
        let (_, out) = push_all(&[(C, UPGRADE_REQUEST), (S, b"HTTP/1.1 101 Switching\r\n\r\n")]);
        let found = upgrades(&out);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].protocols, vec![Bytes::from_static(b"websocket")]);
    }

    #[test]
    fn connect_2xx_is_a_tunnel() {
        let request: &[u8] = b"CONNECT h:443 HTTP/1.1\r\nHost: h:443\r\n\r\n";
        let response: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";
        for order in [[(C, request), (S, response)], [(S, response), (C, request)]] {
            let (parser, out) = push_all(&order);
            let tunnels: Vec<&Tunnel> = out
                .iter()
                .filter_map(|e| match e {
                    Event::Tunnel(t) => Some(t),
                    _ => None,
                })
                .collect();
            assert_eq!(tunnels.len(), 1);
            assert_eq!(tunnels[0].request_offset, request.len() as u64);
            assert_eq!(tunnels[0].response_offset, response.len() as u64);
            assert!(!out.iter().any(|e| matches!(e, Event::Anomaly(_))));
            assert!(
                !out.iter()
                    .any(|e| matches!(e, Event::BodyStart(b) if b.message.direction == S))
            );
            assert_eq!(parser.state(C), DirectionState::Switched);
            assert_eq!(parser.state(S), DirectionState::Switched);
        }
    }

    #[test]
    fn bodyless_response_reports_whitespace_before_a_framing_colon_once() {
        let head_request: &[u8] = b"HEAD /a HTTP/1.1\r\nHost: h\r\n\r\n";
        // Each case: request, response, and the offset of the first whitespace
        // byte in the response stream (a 17-byte status line, then the name).
        let cases: [(&[u8], &[u8], u64); 2] = [
            (
                b"GET /a HTTP/1.1\r\nHost: h\r\n\r\n",
                b"HTTP/1.1 204 No\r\nContent-Length : 5\r\n\r\n",
                17 + 14,
            ),
            (
                head_request,
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding\t: chunked\r\n\r\n",
                17 + 17,
            ),
        ];
        for (request, response, expected_offset) in cases {
            for order in [[(C, request), (S, response)], [(S, response), (C, request)]] {
                let (_, out) = push_all(&order);
                let server = canonical(&out, S);
                let found: Vec<(AnomalyKind, u64)> = server
                    .iter()
                    .filter_map(|e| match e {
                        Event::Anomaly(a) => Some((a.kind, a.offset)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    found,
                    vec![(AnomalyKind::WhitespaceBeforeColon, expected_offset)]
                );
                assert!(!out.iter().any(|e| matches!(e, Event::Error(_))));
            }
        }
    }

    #[test]
    fn body_bearing_response_whitespace_before_a_framing_colon_is_framed_once() {
        let request: &[u8] = b"GET /a HTTP/1.1\r\nHost: h\r\n\r\n";
        let response: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length : 2\r\n\r\nhi";
        for order in [[(C, request), (S, response)], [(S, response), (C, request)]] {
            let (_, out) = push_all(&order);
            let server = canonical(&out, S);
            assert!(!out.iter().any(|e| matches!(e, Event::Error(_))));
            assert_eq!(whitespace_anomaly_offsets(&server), vec![17 + 14]);
            assert!(server.iter().any(
                |e| matches!(e, Event::BodyStart(b) if b.framing == BodyFraming::ContentLength(2))
            ));
        }
    }

    fn whitespace_anomaly_offsets(events: &[Event]) -> Vec<u64> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Anomaly(a) if a.kind == AnomalyKind::WhitespaceBeforeColon => Some(a.offset),
                _ => None,
            })
            .collect()
    }

    fn push_bytewise(
        parser: &mut Parser,
        direction: Direction,
        bytes: &[u8],
        out: &mut Vec<Event>,
    ) {
        for b in bytes {
            parser.push(direction, std::slice::from_ref(b), out);
        }
    }

    #[test]
    fn request_with_whitespace_before_content_length_colon_is_framed_bytewise() {
        let request: &[u8] = b"POST /a HTTP/1.1\r\nContent-Length : 5\r\n\r\nhello";
        let mut parser = Parser::new();
        let mut out = Vec::new();
        push_bytewise(&mut parser, C, request, &mut out);
        let client = canonical(&out, C);
        assert!(!client.iter().any(|e| matches!(e, Event::Error(_))));
        // The request line is 18 bytes and the name 14, so the space is at 32.
        assert_eq!(whitespace_anomaly_offsets(&client), vec![32]);
        let head = client.iter().find_map(|e| match e {
            Event::RequestHead(h) => Some(h),
            _ => None,
        });
        assert!(head.is_some_and(|h| {
            h.fields[0].name.as_ref() == b"Content-Length "
                && h.raw.as_ref() == &request[..request.len() - 5]
        }));
        assert!(client.iter().any(
            |e| matches!(e, Event::BodyStart(b) if b.framing == BodyFraming::ContentLength(5))
        ));
        let body: Vec<u8> = client
            .iter()
            .filter_map(|e| match e {
                Event::BodyData(d) => Some(d.data.to_vec()),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(body, b"hello");
        assert!(matches!(client.last(), Some(Event::BodyEnd(_))));
    }

    #[test]
    fn request_with_whitespace_before_transfer_encoding_colon_is_chunked_bytewise() {
        let request: &[u8] =
            b"POST /a HTTP/1.1\r\nTransfer-Encoding : chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n";
        let mut parser = Parser::new();
        let mut out = Vec::new();
        push_bytewise(&mut parser, C, request, &mut out);
        let client = canonical(&out, C);
        assert!(!client.iter().any(|e| matches!(e, Event::Error(_))));
        assert_eq!(whitespace_anomaly_offsets(&client), vec![35]);
        assert!(
            client
                .iter()
                .any(|e| matches!(e, Event::BodyStart(b) if b.framing == BodyFraming::Chunked))
        );
        assert!(matches!(client.last(), Some(Event::BodyEnd(_))));
    }

    #[test]
    fn http10_transfer_encoding_with_whitespace_still_ends_the_direction() {
        let (_, out) = push_all(&[(
            C,
            b"POST /a HTTP/1.0\r\nTransfer-Encoding : chunked\r\n\r\n",
        )]);
        let client = canonical(&out, C);
        assert!(matches!(
            client.last(),
            Some(Event::Error(e)) if e.kind == ErrorKind::AmbiguousFramingField
        ));
    }

    fn framing_anomaly_before_switch(out: &[Event]) {
        let server = canonical(out, S);
        assert!(matches!(server.first(), Some(Event::ResponseHead(_))));
        let anomalies: Vec<&Anomaly> = server
            .iter()
            .filter_map(|e| match e {
                Event::Anomaly(a) => Some(a),
                _ => None,
            })
            .collect();
        assert_eq!(anomalies.len(), 1);
        assert_eq!(anomalies[0].kind, AnomalyKind::ConflictingFramingHeaders);
        assert!(!out.iter().any(|e| matches!(e, Event::Error(_))));
        let anomaly_at = server.iter().position(|e| matches!(e, Event::Anomaly(_)));
        let switch_at = server
            .iter()
            .position(|e| matches!(e, Event::Tunnel(_) | Event::Upgrade(_)));
        assert!(anomaly_at < switch_at && switch_at.is_some());
    }

    #[test]
    fn connect_2xx_with_conflicting_framing_headers_reports_an_anomaly_first() {
        let request: &[u8] = b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n";
        let response: &[u8] =
            b"HTTP/1.1 200 R\r\nX-Extra: 1\r\nContent-Length: 0\r\nContent-Length: 1\r\n\r\n";
        for order in [[(C, request), (S, response)], [(S, response), (C, request)]] {
            let (_, out) = push_all(&order);
            framing_anomaly_before_switch(&out);
            assert!(out.iter().any(|e| matches!(e, Event::Tunnel(_))));
        }
    }

    #[test]
    fn switching_101_with_conflicting_framing_headers_reports_an_anomaly_first() {
        let response: &[u8] = b"HTTP/1.1 101 S\r\nUpgrade: websocket\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n";
        let (_, out) = push_all(&[(C, UPGRADE_REQUEST), (S, response)]);
        framing_anomaly_before_switch(&out);
        assert!(out.iter().any(|e| matches!(e, Event::Upgrade(_))));
    }

    #[test]
    fn non_switching_responses_release_the_held_request_bytes() {
        let next: &[u8] = b"GET /next HTTP/1.1\r\n\r\n";
        let (mut parser, mut out) = push_all(&[(C, b"CONNECT h:1 HTTP/1.1\r\n\r\n"), (C, next)]);
        assert_eq!(parser.buffered_bytes(), next.len());
        parser.push(S, b"HTTP/1.1 403 No\r\nContent-Length: 0\r\n\r\n", &mut out);
        assert_eq!(parser.buffered_bytes(), 0);
        assert_eq!(parser.state(C), DirectionState::Active);
        let heads = out
            .iter()
            .filter(|e| matches!(e, Event::RequestHead(_)))
            .count();
        assert_eq!(heads, 2);

        // An Upgrade request answered by a 200 is an ordinary exchange as well.
        let (parser, out) = push_all(&[
            (C, UPGRADE_REQUEST),
            (C, next),
            (S, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"),
        ]);
        assert!(upgrades(&out).is_empty());
        assert_eq!(parser.state(C), DirectionState::Active);
        assert_eq!(parser.state(S), DirectionState::Active);
        assert_eq!(
            out.iter()
                .filter(|e| matches!(e, Event::RequestHead(_)))
                .count(),
            2
        );
    }

    #[test]
    fn interim_response_does_not_resolve_the_outcome() {
        let (parser, out) = push_all(&[
            (C, UPGRADE_REQUEST),
            (C, b"more"),
            (S, b"HTTP/1.1 103 Early\r\n\r\n"),
        ]);
        assert_eq!(parser.buffered_bytes(), 4);
        assert_eq!(parser.state(C), DirectionState::Active);
        assert!(upgrades(&out).is_empty());
    }

    #[test]
    fn outcome_gate_is_released_when_the_response_direction_closes() {
        let (parser, out) = push_all(&[
            (C, UPGRADE_REQUEST),
            (C, b"GET /n HTTP/1.1\r\n\r\n"),
            (S, b"\x16\x03\x01 bad\r\n"),
        ]);
        assert_eq!(parser.state(S), DirectionState::Terminal);
        assert_eq!(parser.state(C), DirectionState::Active);
        assert_eq!(parser.buffered_bytes(), 0);
        assert_eq!(
            out.iter()
                .filter(|e| matches!(e, Event::RequestHead(_)))
                .count(),
            2
        );
    }

    fn ended(steps: &[(Direction, Option<&[u8]>)]) -> (Parser, Vec<Event>) {
        let mut parser = Parser::new();
        let mut out = Vec::new();
        for (direction, input) in steps {
            match input {
                Some(bytes) => parser.push(*direction, bytes, &mut out),
                None => parser.end(*direction, &mut out),
            }
        }
        (parser, out)
    }

    #[test]
    fn end_inside_a_head_reports_incomplete_head() {
        let (parser, out) = ended(&[(C, Some(b"GET / HT")), (C, None), (C, None)]);
        assert_eq!(
            out,
            vec![Event::IncompleteHead(IncompleteHead {
                direction: C,
                offset: 0,
                received: 8,
            })]
        );
        assert_eq!(parser.state(C), DirectionState::Ended);
        assert_eq!(parser.state(S), DirectionState::Active);
    }

    #[test]
    fn end_between_messages_emits_nothing() {
        let (parser, out) = ended(&[(C, Some(b"GET / HTTP/1.1\r\n\r\n")), (C, None)]);
        assert!(!out.iter().any(|e| matches!(e, Event::IncompleteHead(_))));
        assert_eq!(parser.state(C), DirectionState::Ended);
    }

    #[test]
    fn end_inside_a_body_reports_received() {
        let (_, out) = ended(&[
            (C, Some(b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab")),
            (C, None),
        ]);
        assert!(matches!(
            out.last(),
            Some(Event::IncompleteBody(b)) if b.received == 2 && b.message.ordinal == 0
        ));
        assert!(!out.iter().any(|e| matches!(e, Event::BodyEnd(_))));
    }

    #[test]
    fn end_completes_an_until_close_body() {
        let (parser, out) = ended(&[
            (C, Some(b"GET / HTTP/1.0\r\n\r\n")),
            (S, Some(b"HTTP/1.0 200 OK\r\n\r\nabc")),
            (S, None),
        ]);
        assert!(matches!(
            out.last(),
            Some(Event::BodyEnd(e)) if e.trailers.is_empty() && e.message.direction == S
        ));
        assert_eq!(parser.state(S), DirectionState::Ended);
    }

    #[test]
    fn no_input_is_processed_after_end() {
        let (parser, mut out) = ended(&[(C, None)]);
        let before = out.len();
        let mut parser = parser;
        parser.push(C, b"GET / HTTP/1.1\r\n\r\n", &mut out);
        parser.end(C, &mut out);
        assert_eq!(out.len(), before);
    }

    #[test]
    fn end_of_a_terminal_or_switched_direction_stays_silent() {
        let (parser, out) = ended(&[(C, Some(b"\x16\x03 bad\r\n")), (C, None)]);
        assert_eq!(out.len(), 1);
        assert_eq!(parser.state(C), DirectionState::Terminal);
        let (parser, out) = ended(&[
            (C, Some(UPGRADE_REQUEST)),
            (
                S,
                Some(b"HTTP/1.1 101 Switching\r\nUpgrade: websocket\r\n\r\n"),
            ),
            (C, None),
            (S, None),
        ]);
        assert_eq!(upgrades(&out).len(), 1);
        assert_eq!(parser.state(C), DirectionState::Switched);
        assert_eq!(parser.state(S), DirectionState::Switched);
    }

    #[test]
    fn end_releases_a_response_gate_waiting_for_its_request() {
        let (parser, out) = ended(&[
            (S, Some(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx")),
            (C, None),
        ]);
        assert!(out.iter().any(|e| matches!(
            e,
            Event::Anomaly(Anomaly {
                kind: AnomalyKind::ResponseWithoutRequest,
                ..
            })
        )));
        assert!(matches!(out.last(), Some(Event::BodyEnd(_))));
        assert_eq!(parser.state(C), DirectionState::Ended);
    }

    #[test]
    fn end_of_a_gated_direction_waits_for_the_gate_and_is_order_independent() {
        let steps_a: [(Direction, Option<&[u8]>); 5] = [
            (C, Some(UPGRADE_REQUEST)),
            (C, Some(b"GET /n HT")),
            (C, None),
            (S, Some(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")),
            (S, None),
        ];
        let steps_b: [(Direction, Option<&[u8]>); 5] = [
            (S, Some(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")),
            (S, None),
            (C, Some(UPGRADE_REQUEST)),
            (C, Some(b"GET /n HT")),
            (C, None),
        ];
        let per = |out: &[Event], d: Direction| -> Vec<Event> {
            out.iter().filter(|e| e.direction() == d).cloned().collect()
        };
        let (pa, a) = ended(&steps_a);
        let (pb, b) = ended(&steps_b);
        assert_eq!(per(&a, C), per(&b, C));
        assert_eq!(per(&a, S), per(&b, S));
        assert!(a.iter().any(|e| matches!(e, Event::IncompleteHead(h) if h.offset == UPGRADE_REQUEST.len() as u64 && h.received == 9)));
        assert_eq!(pa.state(C), DirectionState::Ended);
        assert_eq!(pb.state(S), DirectionState::Ended);
        assert_eq!(pa.buffered_bytes(), 0);
    }

    #[test]
    fn corrupted_offset_counter_ends_the_direction_with_one_internal_error() {
        let mut parser = Parser::new();
        // Corrupt the counter: the next consumed byte overflows the stream offset.
        parser.client.offset = u64::MAX;
        let mut out = Vec::new();
        parser.push(C, b"GET / HTTP/1.1\r\n", &mut out);

        assert_eq!(
            out,
            vec![Event::Error(ParseError {
                direction: C,
                offset: u64::MAX,
                kind: ErrorKind::Internal,
            })]
        );
        assert_eq!(parser.state(C), DirectionState::Terminal);
        assert_eq!(parser.buffered_bytes(), 0);

        // The terminal direction ignores later input, including `end`.
        parser.push(C, b"\r\n", &mut out);
        parser.end(C, &mut out);
        assert_eq!(out.len(), 1);

        // The other direction is unaffected.
        parser.push(S, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", &mut out);
        assert_eq!(parser.state(S), DirectionState::Active);
        assert!(out.iter().skip(1).all(|e| e.direction() == S));
        assert!(matches!(out.get(1), Some(Event::ResponseHead(_))));
    }

    #[test]
    fn awaiting_phase_without_a_gate_is_an_internal_error() {
        let mut parser = Parser::new();
        parser.client.phase = Phase::Awaiting;
        parser.client.offset = 7;
        let mut out = Vec::new();
        parser.push(C, b"x", &mut out);
        assert_eq!(
            out,
            vec![Event::Error(ParseError {
                direction: C,
                offset: 7,
                kind: ErrorKind::Internal,
            })]
        );
        assert_eq!(parser.state(C), DirectionState::Terminal);
    }
}
