//! The two-direction Parser: per-direction state, gates, and the request/response pairing queue.
//!
//! `push` is the only way to feed bytes and the only output is the `Event` list
//! appended to `out`. Nothing here returns bytes for a peer or a `Result` for a
//! caller to act on before it keeps relaying.
//!
//! Each direction owns one `Side`. A `Side` is in one `Phase`: scanning a head,
//! decoding a body, or `Terminal` after an error event. Terminal state is per
//! direction, so an error in one direction never silences the other.
//!
//! Offsets: `Side::offset` is the stream offset of the next byte to process, and
//! every offset in an event counts the bytes of one direction from 0.
//!
//! Scope of this file so far: the request direction in full (`ClientToServer`).
//! Response heads, pairing, gates, protocol switching, and `end` are added by the
//! later tasks of the spec, and until then `ServerToClient` input only advances
//! that direction's offset.

use std::collections::VecDeque;
use std::mem;

use bytes::Bytes;

use crate::body::{BodyDecoder, Feed as BodyFeed};
use crate::event::{
    BodyFraming, BodyStart, Direction, DirectionState, ErrorKind, Event, Field, MessageRef,
    ParseError, RequestHead,
};
use crate::framing::{FramingField, FramingInput, MethodClass, choose_framing};
use crate::head::{HeadKind, HeadScanner, ScanStatus, ScannedHead, StartLine};
use crate::slice::{get_from, slice_bytes};
use crate::token::is_ows;

const COMMA: u8 = b',';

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
    /// An error event was emitted. Further input is dropped.
    Terminal,
}

/// The state of one direction.
#[derive(Debug)]
struct Side {
    /// Stream offset of the next byte to process.
    offset: u64,
    phase: Phase,
    /// Ordinal of the next message of this direction.
    ordinal: u64,
}

/// What the response direction needs to know about one request. Response
/// pairing, which reads these fields, arrives in a later task of the spec.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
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

impl Parser {
    /// A parser at the start of a connection, with both directions at offset 0.
    pub fn new() -> Self {
        Parser {
            client: Side {
                offset: 0,
                phase: Phase::Head(HeadScanner::new(HeadKind::Request, 0, 0)),
                ordinal: 0,
            },
            server: Side {
                offset: 0,
                phase: Phase::Head(HeadScanner::new(HeadKind::Response, 0, 0)),
                ordinal: 0,
            },
            requests: VecDeque::new(),
        }
    }

    /// Feeds bytes of one direction and appends the events they complete to `out`.
    /// Never clears `out`, never panics, and accepts any slice length.
    pub fn push(&mut self, direction: Direction, input: &[u8], out: &mut Vec<Event>) {
        match direction {
            Direction::ClientToServer => self.push_client(input, out),
            Direction::ServerToClient => self.push_server(input, out),
        }
    }

    /// The state of one direction.
    pub fn state(&self, direction: Direction) -> DirectionState {
        let side = match direction {
            Direction::ClientToServer => &self.client,
            Direction::ServerToClient => &self.server,
        };
        match side.phase {
            Phase::Terminal => DirectionState::Terminal,
            Phase::Head(_) | Phase::Body { .. } => DirectionState::Active,
        }
    }

    /// Bytes held in head buffers and chunked-body trailer buffers. Never exceeds
    /// the bytes pushed.
    pub fn buffered_bytes(&self) -> usize {
        [&self.client, &self.server]
            .iter()
            .map(|side| match &side.phase {
                Phase::Head(scanner) => scanner.buffered_bytes(),
                Phase::Body { decoder, .. } => decoder.buffered_bytes(),
                Phase::Terminal => 0,
            })
            .fold(0usize, usize::saturating_add)
    }

    /// Response parsing arrives in a later task of the spec. Until then the
    /// direction's offset advances and no event is produced.
    fn push_server(&mut self, input: &[u8], out: &mut Vec<Event>) {
        if matches!(self.server.phase, Phase::Terminal) {
            return;
        }
        match advance(self.server.offset, input.len()) {
            Some(next) => self.server.offset = next,
            None => {
                let offset = self.server.offset;
                Self::fail_internal(&mut self.server, Direction::ServerToClient, offset, out);
            }
        }
    }

    /// Ends `side` with an `Internal` error event at `offset`.
    fn fail_internal(side: &mut Side, direction: Direction, offset: u64, out: &mut Vec<Event>) {
        side.phase = Phase::Terminal;
        out.push(Event::Error(ParseError {
            direction,
            offset,
            kind: ErrorKind::Internal,
        }));
    }

    fn fail_client_internal(&mut self, out: &mut Vec<Event>) {
        let offset = self.client.offset;
        Self::fail_internal(&mut self.client, Direction::ClientToServer, offset, out);
    }

    /// The request direction: scan heads, choose framing, decode bodies, and
    /// start the next head in the same call when bytes remain after a message.
    fn push_client(&mut self, input: &[u8], out: &mut Vec<Event>) {
        let mut rest = input;
        loop {
            match mem::replace(&mut self.client.phase, Phase::Terminal) {
                Phase::Terminal => return,
                Phase::Head(mut scanner) => {
                    if rest.is_empty() {
                        self.client.phase = Phase::Head(scanner);
                        return;
                    }
                    let fed = scanner.feed(rest, out);
                    let Some(next) = advance(self.client.offset, fed.consumed) else {
                        self.fail_client_internal(out);
                        return;
                    };
                    self.client.offset = next;
                    match fed.status {
                        ScanStatus::NeedMore => {
                            self.client.phase = Phase::Head(scanner);
                            return;
                        }
                        // The scanner already appended its `Error` event.
                        ScanStatus::Failed => return,
                        ScanStatus::Done(head) => {
                            self.client.phase = self.accept_request_head(head, out);
                            let Some(remaining) = get_from(rest, fed.consumed) else {
                                self.fail_client_internal(out);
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
                        match advance(self.client.offset, rest.len()) {
                            Some(next) => self.client.offset = next,
                            None => {
                                self.fail_client_internal(out);
                                return;
                            }
                        }
                        self.client.phase = Phase::Body { message, decoder };
                        return;
                    }
                    Ok(BodyFeed::Done { consumed }) => {
                        let (Some(next), Some(remaining)) = (
                            advance(self.client.offset, consumed),
                            get_from(rest, consumed),
                        ) else {
                            self.fail_client_internal(out);
                            return;
                        };
                        self.client.offset = next;
                        rest = remaining;
                        self.finish_request(message.ordinal, next);
                        self.client.phase = Phase::Head(HeadScanner::new(
                            HeadKind::Request,
                            self.client.ordinal,
                            next,
                        ));
                    }
                    // The decoder already appended its `Error` event.
                    Ok(BodyFeed::Failed) => return,
                    Err(_) => {
                        self.fail_client_internal(out);
                        return;
                    }
                },
            }
        }
    }

    /// Records that request `ordinal` is complete, ending at `end_offset`.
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

        let outcome = {
            let framing_fields: Vec<FramingField<'_>> = fields
                .iter()
                .map(|f| FramingField {
                    field: &f.field,
                    name_offset: f.name_offset,
                    value_offset: f.value_offset,
                })
                .collect();
            choose_framing(&FramingInput {
                message,
                version,
                status: None,
                request_method: MethodClass::Other,
                fields: &framing_fields,
            })
        };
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
        let decoder = match outcome.framing {
            BodyFraming::None => BodyDecoder::None,
            BodyFraming::ContentLength(length) => BodyDecoder::fixed(length),
            BodyFraming::Chunked => BodyDecoder::chunked(self.client.offset),
            BodyFraming::UntilClose => BodyDecoder::until_close(),
        };
        Phase::Body { message, decoder }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Anomaly, AnomalyKind, Version};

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
        assert_eq!(out.len(), 1);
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
}
