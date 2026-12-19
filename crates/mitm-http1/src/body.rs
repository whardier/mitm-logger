//! BodyDecoder: Content-Length, chunked, and until-close bodies.
//!
//! The `None`, `Fixed`, and `UntilClose` decoders copy body bytes straight into
//! `BodyData` events. The `Chunked` decoder runs the chunk grammar of RFC 9112
//! section 7.1 and reads the Trailer block with the `HeadScanner` in trailer
//! mode. No decoder holds body bytes between calls: each call turns the body
//! bytes of its input into one `BodyData` event at once. The chunked decoder
//! holds only the digits of a chunk-size line (as a number) and, in the Trailer
//! block, the scanner's own buffer.
//!
//! Offsets: the chunked decoder is created with the stream offset of the first
//! body byte and counts the bytes it is given, so its anomalies and errors
//! carry stream offsets. Callers must feed it the direction's bytes in order.

// The decoders are driven by `parser.rs`, which a later task writes.
#![allow(dead_code)]

use bytes::Bytes;

use crate::event::{
    Anomaly, AnomalyKind, BodyData, BodyEnd, ErrorKind, Event, IncompleteBody, MessageRef,
    ParseError,
};
use crate::head::{HeadKind, HeadScanner, ScanStatus};
use crate::slice::{byte_at, get_from, get_range, get_to};
use crate::token::{HTAB, SP, hex_value, is_field_vchar};

const CR: u8 = b'\r';
const LF: u8 = b'\n';
const SEMICOLON: u8 = b';';
/// A chunk size above this value overflows when one more hex digit is added.
const MAX_BEFORE_DIGIT: u64 = u64::MAX >> 4;

/// What one `feed` call did with its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Feed {
    /// The body is not complete. The whole input was consumed.
    Continue,
    /// The body is complete and `BodyEnd` was emitted. `consumed` bytes of the
    /// input belong to the body, so the next head starts at `input[consumed..]`.
    Done { consumed: usize },
    /// An `Error` event was appended to `out` (a chunked body only). The
    /// decoder ignores further input.
    Failed,
}

/// Decodes the body of one message, after Message_Framing is known.
#[derive(Debug)]
pub(crate) enum BodyDecoder {
    /// No body. The first `feed` completes it and consumes nothing.
    None,
    /// A body of known length. `received` counts the bytes emitted so far.
    Fixed { remaining: u64, received: u64 },
    /// A response body that ends only at `end`.
    UntilClose { received: u64 },
    /// A body in the chunked transfer coding, with its Trailer block.
    Chunked(ChunkDecoder),
}

/// Where the chunk grammar is. Every state but `Trailer` is a few bytes.
#[derive(Debug)]
enum ChunkState {
    /// Chunk-size digits. `any` is whether a digit was read; `cr` is the offset
    /// of a CR that waits for its LF.
    Size {
        size: u64,
        any: bool,
        cr: Option<u64>,
    },
    /// After the digits: an extension, which is checked and ignored, up to the line ending.
    Extension { size: u64, cr: Option<u64> },
    /// Chunk data, with `remaining` bytes to come.
    Data { remaining: u64 },
    /// The line ending after chunk data.
    DataCrlf { cr: Option<u64> },
    /// The Trailer block after the last chunk.
    Trailer(Box<HeadScanner>),
    /// An error event was emitted.
    Failed,
}

/// The state of a chunked body.
#[derive(Debug)]
pub(crate) struct ChunkDecoder {
    state: ChunkState,
    /// Stream offset of the next byte.
    pos: u64,
    /// Body bytes emitted so far.
    received: u64,
}

/// Whether the byte-level machine goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stepped {
    Go,
    Fail,
}

impl ChunkDecoder {
    fn new(start_offset: u64) -> Self {
        ChunkDecoder {
            state: ChunkState::Size {
                size: 0,
                any: false,
                cr: None,
            },
            pos: start_offset,
            received: 0,
        }
    }

    fn fail(
        &mut self,
        message: MessageRef,
        kind: ErrorKind,
        offset: u64,
        out: &mut Vec<Event>,
    ) -> Stepped {
        self.state = ChunkState::Failed;
        out.push(Event::Error(ParseError {
            direction: message.direction,
            offset,
            kind,
        }));
        Stepped::Fail
    }

    fn bare_lf(message: MessageRef, offset: u64, out: &mut Vec<Event>) {
        out.push(Event::Anomaly(Anomaly {
            direction: message.direction,
            ordinal: message.ordinal,
            offset,
            kind: AnomalyKind::BareLineFeed,
        }));
    }

    /// The chunk-size line ended at the LF at `lf_offset`.
    fn size_line_end(
        &mut self,
        message: MessageRef,
        size: u64,
        crlf: bool,
        lf_offset: u64,
        out: &mut Vec<Event>,
    ) -> Result<Stepped, ErrorKind> {
        if !crlf {
            Self::bare_lf(message, lf_offset, out);
        }
        if size == 0 {
            let next = self.pos.checked_add(1).ok_or(ErrorKind::Internal)?;
            let scanner =
                HeadScanner::new(HeadKind::Trailer(message.direction), message.ordinal, next);
            self.state = ChunkState::Trailer(Box::new(scanner));
        } else {
            self.state = ChunkState::Data { remaining: size };
        }
        Ok(Stepped::Go)
    }

    /// Process one byte at `self.pos`, in a state that reads single bytes.
    fn step(
        &mut self,
        message: MessageRef,
        b: u8,
        out: &mut Vec<Event>,
    ) -> Result<Stepped, ErrorKind> {
        let off = self.pos;
        let state = std::mem::replace(&mut self.state, ChunkState::Failed);
        match state {
            ChunkState::Size { size, any, cr } => {
                if let Some(cr_offset) = cr {
                    return if b == LF {
                        self.size_line_end(message, size, true, off, out)
                    } else {
                        Ok(self.fail(message, ErrorKind::InvalidLineEnding, cr_offset, out))
                    };
                }
                if let Some(digit) = hex_value(b) {
                    // Checked before the digit is added, so no overflowing value is computed.
                    if size > MAX_BEFORE_DIGIT {
                        return Ok(self.fail(message, ErrorKind::ChunkSizeOverflow, off, out));
                    }
                    let next = (size << 4) | u64::from(digit);
                    self.state = ChunkState::Size {
                        size: next,
                        any: true,
                        cr: None,
                    };
                    return Ok(Stepped::Go);
                }
                if !any {
                    return Ok(self.fail(message, ErrorKind::InvalidChunkSize, off, out));
                }
                match b {
                    SP | HTAB | SEMICOLON => {
                        self.state = ChunkState::Extension { size, cr: None };
                        Ok(Stepped::Go)
                    }
                    CR => {
                        self.state = ChunkState::Size {
                            size,
                            any,
                            cr: Some(off),
                        };
                        Ok(Stepped::Go)
                    }
                    LF => self.size_line_end(message, size, false, off, out),
                    _ => Ok(self.fail(message, ErrorKind::InvalidChunkSize, off, out)),
                }
            }
            ChunkState::Extension { size, cr } => {
                if let Some(cr_offset) = cr {
                    return if b == LF {
                        self.size_line_end(message, size, true, off, out)
                    } else {
                        Ok(self.fail(message, ErrorKind::InvalidLineEnding, cr_offset, out))
                    };
                }
                match b {
                    CR => {
                        self.state = ChunkState::Extension {
                            size,
                            cr: Some(off),
                        };
                        Ok(Stepped::Go)
                    }
                    LF => self.size_line_end(message, size, false, off, out),
                    _ if b == SP || b == HTAB || is_field_vchar(b) => {
                        self.state = ChunkState::Extension { size, cr: None };
                        Ok(Stepped::Go)
                    }
                    _ => Ok(self.fail(message, ErrorKind::InvalidChunkSize, off, out)),
                }
            }
            ChunkState::DataCrlf { cr } => {
                let after_data = ChunkState::Size {
                    size: 0,
                    any: false,
                    cr: None,
                };
                match (cr, b) {
                    (Some(_), LF) => {
                        self.state = after_data;
                        Ok(Stepped::Go)
                    }
                    (None, LF) => {
                        Self::bare_lf(message, off, out);
                        self.state = after_data;
                        Ok(Stepped::Go)
                    }
                    (None, CR) => {
                        self.state = ChunkState::DataCrlf { cr: Some(off) };
                        Ok(Stepped::Go)
                    }
                    _ => Ok(self.fail(message, ErrorKind::InvalidChunkFraming, off, out)),
                }
            }
            ChunkState::Data { .. } | ChunkState::Trailer(_) | ChunkState::Failed => {
                Err(ErrorKind::Internal)
            }
        }
    }

    fn feed(
        &mut self,
        message: MessageRef,
        input: &[u8],
        out: &mut Vec<Event>,
    ) -> Result<Feed, ErrorKind> {
        let mut idx = 0usize;
        while idx < input.len() {
            match &mut self.state {
                ChunkState::Failed => return Ok(Feed::Failed),
                ChunkState::Data { remaining } => {
                    let available = u64::try_from(input.len().saturating_sub(idx))
                        .map_err(|_| ErrorKind::Internal)?;
                    let take_u64 = available.min(*remaining);
                    let take = usize::try_from(take_u64).map_err(|_| ErrorKind::Internal)?;
                    let end = idx.checked_add(take).ok_or(ErrorKind::Internal)?;
                    let data = get_range(input, idx, end).ok_or(ErrorKind::Internal)?;
                    let new_remaining =
                        remaining.checked_sub(take_u64).ok_or(ErrorKind::Internal)?;
                    let new_received = self
                        .received
                        .checked_add(take_u64)
                        .ok_or(ErrorKind::Internal)?;
                    let new_pos = self.pos.checked_add(take_u64).ok_or(ErrorKind::Internal)?;
                    if take > 0 {
                        out.push(body_data(message, data));
                    }
                    *remaining = new_remaining;
                    self.received = new_received;
                    self.pos = new_pos;
                    idx = end;
                    if new_remaining == 0 {
                        self.state = ChunkState::DataCrlf { cr: None };
                    }
                }
                ChunkState::Trailer(scanner) => {
                    let rest = get_from(input, idx).ok_or(ErrorKind::Internal)?;
                    let fed = scanner.feed(rest, out);
                    let consumed = idx.checked_add(fed.consumed).ok_or(ErrorKind::Internal)?;
                    return match fed.status {
                        ScanStatus::NeedMore => Ok(Feed::Continue),
                        ScanStatus::Done(head) => {
                            self.state = ChunkState::Failed;
                            out.push(Event::BodyEnd(BodyEnd {
                                message,
                                trailers: head.into_fields(),
                            }));
                            Ok(Feed::Done { consumed })
                        }
                        ScanStatus::Failed => {
                            self.state = ChunkState::Failed;
                            Ok(Feed::Failed)
                        }
                    };
                }
                _ => {
                    let b = byte_at(input, idx).ok_or(ErrorKind::Internal)?;
                    let stepped = self.step(message, b, out)?;
                    if stepped == Stepped::Fail {
                        return Ok(Feed::Failed);
                    }
                    self.pos = self.pos.checked_add(1).ok_or(ErrorKind::Internal)?;
                    idx = idx.checked_add(1).ok_or(ErrorKind::Internal)?;
                }
            }
        }
        Ok(Feed::Continue)
    }

    fn buffered_bytes(&self) -> usize {
        match &self.state {
            ChunkState::Trailer(scanner) => scanner.buffered_bytes(),
            _ => 0,
        }
    }
}

impl BodyDecoder {
    /// A decoder for a chunked body whose first byte is at stream offset `start_offset`.
    pub(crate) fn chunked(start_offset: u64) -> Self {
        BodyDecoder::Chunked(ChunkDecoder::new(start_offset))
    }

    /// Bytes held between calls: only a Trailer block in progress holds any.
    pub(crate) fn buffered_bytes(&self) -> usize {
        match self {
            BodyDecoder::Chunked(c) => c.buffered_bytes(),
            _ => 0,
        }
    }

    /// A decoder for a body of `length` bytes.
    pub(crate) fn fixed(length: u64) -> Self {
        BodyDecoder::Fixed {
            remaining: length,
            received: 0,
        }
    }

    /// A decoder for a body that ends when the connection closes.
    pub(crate) fn until_close() -> Self {
        BodyDecoder::UntilClose { received: 0 }
    }

    /// Consumes body bytes from `input` and appends events to `out`.
    ///
    /// Fails with `ErrorKind::Internal` only if a counter would overflow or a
    /// slice bound is wrong, which the decoder's own arithmetic rules out.
    pub(crate) fn feed(
        &mut self,
        message: MessageRef,
        input: &[u8],
        out: &mut Vec<Event>,
    ) -> Result<Feed, ErrorKind> {
        match self {
            BodyDecoder::None => {
                out.push(body_end(message));
                Ok(Feed::Done { consumed: 0 })
            }
            BodyDecoder::Fixed {
                remaining,
                received,
            } => {
                let available = u64::try_from(input.len()).map_err(|_| ErrorKind::Internal)?;
                let take_u64 = available.min(*remaining);
                let take = usize::try_from(take_u64).map_err(|_| ErrorKind::Internal)?;
                let new_remaining = remaining.checked_sub(take_u64).ok_or(ErrorKind::Internal)?;
                let new_received = received.checked_add(take_u64).ok_or(ErrorKind::Internal)?;
                if take > 0 {
                    let data = get_to(input, take).ok_or(ErrorKind::Internal)?;
                    out.push(body_data(message, data));
                }
                *remaining = new_remaining;
                *received = new_received;
                if new_remaining == 0 {
                    out.push(body_end(message));
                    Ok(Feed::Done { consumed: take })
                } else {
                    Ok(Feed::Continue)
                }
            }
            BodyDecoder::UntilClose { received } => {
                let added = u64::try_from(input.len()).map_err(|_| ErrorKind::Internal)?;
                let new_received = received.checked_add(added).ok_or(ErrorKind::Internal)?;
                if !input.is_empty() {
                    out.push(body_data(message, input));
                }
                *received = new_received;
                Ok(Feed::Continue)
            }
            BodyDecoder::Chunked(chunks) => chunks.feed(message, input, out),
        }
    }

    /// Handles the end of the direction while this decoder is active.
    ///
    /// `UntilClose` completes with `BodyEnd` and no trailers. `Fixed` and
    /// `Chunked` emit `IncompleteBody` with the body bytes received. `None` never waits for input,
    /// so it emits nothing.
    pub(crate) fn end(&self, message: MessageRef, out: &mut Vec<Event>) {
        match self {
            BodyDecoder::None => {}
            BodyDecoder::Fixed { received, .. } => {
                out.push(Event::IncompleteBody(IncompleteBody {
                    message,
                    received: *received,
                }));
            }
            BodyDecoder::UntilClose { .. } => out.push(body_end(message)),
            BodyDecoder::Chunked(chunks) => {
                out.push(Event::IncompleteBody(IncompleteBody {
                    message,
                    received: chunks.received,
                }));
            }
        }
    }
}

fn body_data(message: MessageRef, data: &[u8]) -> Event {
    Event::BodyData(BodyData {
        message,
        data: Bytes::copy_from_slice(data),
    })
}

fn body_end(message: MessageRef) -> Event {
    Event::BodyEnd(BodyEnd {
        message,
        trailers: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Direction;
    use proptest::prelude::*;

    fn msg() -> MessageRef {
        MessageRef {
            direction: Direction::ServerToClient,
            ordinal: 3,
        }
    }

    fn data_of(events: &[Event]) -> Vec<u8> {
        let mut all = Vec::new();
        for event in events {
            if let Event::BodyData(d) = event {
                all.extend_from_slice(&d.data);
            }
        }
        all
    }

    #[test]
    fn none_completes_at_once_without_consuming() {
        let mut out = Vec::new();
        let r = BodyDecoder::None.feed(msg(), b"next head", &mut out);
        assert_eq!(r, Ok(Feed::Done { consumed: 0 }));
        assert_eq!(out, vec![body_end(msg())]);
    }

    #[test]
    fn fixed_stops_at_remaining_and_reports_next_head_offset() {
        let mut d = BodyDecoder::fixed(3);
        let mut out = Vec::new();
        let r = d.feed(msg(), b"abcGET /", &mut out);
        assert_eq!(r, Ok(Feed::Done { consumed: 3 }));
        assert_eq!(out, vec![body_data(msg(), b"abc"), body_end(msg())]);
    }

    #[test]
    fn fixed_across_pushes_and_zero_length() {
        let mut d = BodyDecoder::fixed(3);
        let mut out = Vec::new();
        assert_eq!(d.feed(msg(), b"ab", &mut out), Ok(Feed::Continue));
        assert_eq!(d.feed(msg(), b"", &mut out), Ok(Feed::Continue));
        assert_eq!(
            d.feed(msg(), b"c", &mut out),
            Ok(Feed::Done { consumed: 1 })
        );
        assert_eq!(data_of(&out), b"abc");

        let mut zero = BodyDecoder::fixed(0);
        let mut out = Vec::new();
        assert_eq!(
            zero.feed(msg(), b"x", &mut out),
            Ok(Feed::Done { consumed: 0 })
        );
        assert_eq!(out, vec![body_end(msg())]);
    }

    #[test]
    fn fixed_handles_u64_max_length_without_overflow() {
        let mut d = BodyDecoder::fixed(u64::MAX);
        let mut out = Vec::new();
        assert_eq!(d.feed(msg(), b"abc", &mut out), Ok(Feed::Continue));
        assert!(matches!(
            d,
            BodyDecoder::Fixed {
                remaining,
                received: 3
            } if remaining == u64::MAX - 3
        ));
    }

    #[test]
    fn fixed_end_reports_incomplete_body_with_received() {
        let mut d = BodyDecoder::fixed(10);
        let mut out = Vec::new();
        assert_eq!(d.feed(msg(), b"abcd", &mut out), Ok(Feed::Continue));
        out.clear();
        d.end(msg(), &mut out);
        assert_eq!(
            out,
            vec![Event::IncompleteBody(IncompleteBody {
                message: msg(),
                received: 4
            })]
        );
    }

    #[test]
    fn until_close_emits_all_input_and_ends_only_at_end() {
        let mut d = BodyDecoder::until_close();
        let mut out = Vec::new();
        assert_eq!(d.feed(msg(), b"hello", &mut out), Ok(Feed::Continue));
        assert_eq!(d.feed(msg(), b"", &mut out), Ok(Feed::Continue));
        assert_eq!(d.feed(msg(), b" world", &mut out), Ok(Feed::Continue));
        assert_eq!(data_of(&out), b"hello world");
        assert!(!out.iter().any(|e| matches!(e, Event::BodyEnd(_))));
        out.clear();
        d.end(msg(), &mut out);
        assert_eq!(out, vec![body_end(msg())]);
    }

    // ---- chunked ----

    use crate::event::{Anomaly, Field, ParseError};

    const REQ_MSG: MessageRef = MessageRef {
        direction: Direction::ClientToServer,
        ordinal: 1,
    };

    /// Feeds `chunks` in order from stream offset `start`; returns the events and the
    /// last result, with the offset of the first byte after the body when done.
    fn run_chunked(start: u64, chunks: &[&[u8]]) -> (Vec<Event>, Feed, Option<usize>) {
        let mut d = BodyDecoder::chunked(start);
        let mut out = Vec::new();
        let mut last = Feed::Continue;
        let mut total = 0usize;
        let mut done_at = None;
        for chunk in chunks {
            last = d.feed(REQ_MSG, chunk, &mut out).unwrap();
            match last {
                Feed::Done { consumed } => {
                    done_at = Some(total + consumed);
                    last = Feed::Done { consumed: 0 };
                    break;
                }
                Feed::Failed => break,
                Feed::Continue => total += chunk.len(),
            }
        }
        (out, last, done_at)
    }

    /// Canonical form: consecutive `BodyData` merged.
    fn canon(events: Vec<Event>) -> Vec<Event> {
        let mut result: Vec<Event> = Vec::new();
        for event in events {
            if let (Event::BodyData(new), Some(Event::BodyData(prev))) = (&event, result.last_mut())
            {
                let mut joined = prev.data.to_vec();
                joined.extend_from_slice(&new.data);
                prev.data = Bytes::from(joined);
                continue;
            }
            result.push(event);
        }
        result
    }

    /// Runs `input` whole and split at every position into two and into single
    /// bytes; all must agree. Returns the whole-input result.
    fn chunked_all_splits(start: u64, input: &[u8]) -> (Vec<Event>, Feed, Option<usize>) {
        let (events, last, done) = run_chunked(start, &[input]);
        let events = canon(events);
        for cut in 0..=input.len() {
            let (a, b) = input.split_at(cut);
            let (e, l, d) = run_chunked(start, &[a, b]);
            assert_eq!((canon(e), l, d), (events.clone(), last, done), "cut {cut}");
        }
        let singles: Vec<&[u8]> = input.chunks(1).collect();
        let (e, l, d) = run_chunked(start, &singles);
        assert_eq!((canon(e), l, d), (events.clone(), last, done), "singles");
        (events, last, done)
    }

    fn chunk_error(offset: u64, kind: ErrorKind) -> Event {
        Event::Error(ParseError {
            direction: REQ_MSG.direction,
            offset,
            kind,
        })
    }

    fn chunk_bare_lf(offset: u64) -> Event {
        Event::Anomaly(Anomaly {
            direction: REQ_MSG.direction,
            ordinal: REQ_MSG.ordinal,
            offset,
            kind: AnomalyKind::BareLineFeed,
        })
    }

    fn field(name: &'static str, value: &'static str) -> Field {
        Field {
            name: Bytes::from_static(name.as_bytes()),
            value: Bytes::from_static(value.as_bytes()),
        }
    }

    #[test]
    fn chunked_body_is_deframed_with_trailers_and_next_head_offset() {
        let input = b"3\r\nabc\r\n4;x=y\r\ndefg\r\n0\r\nT: 1\r\nU: 2\r\n\r\nNEXT";
        let (events, last, done) = chunked_all_splits(0, input);
        assert_eq!(done, Some(input.len() - 4));
        assert_eq!(last, Feed::Done { consumed: 0 });
        let req = REQ_MSG;
        assert_eq!(
            events,
            vec![
                Event::BodyData(BodyData {
                    message: req,
                    data: Bytes::from_static(b"abcdefg")
                }),
                Event::BodyEnd(BodyEnd {
                    message: req,
                    trailers: vec![field("T", "1"), field("U", "2")],
                }),
            ]
        );
    }

    #[test]
    fn chunked_without_trailers_ends_at_blank_line() {
        let (events, _, done) = chunked_all_splits(0, b"1\r\nx\r\n0\r\n\r\n");
        assert_eq!(done, Some(11));
        assert!(matches!(events.last(), Some(Event::BodyEnd(e)) if e.trailers.is_empty()));
    }

    #[test]
    fn chunk_sizes_zero_one_max_and_overflow() {
        // Uppercase hex and leading zeros.
        let (events, _, done) = chunked_all_splits(0, b"00A\r\n0123456789\r\n0\r\n\r\n");
        assert_eq!(done, Some(22));
        assert_eq!(data_of(&events), b"0123456789");
        // u64::MAX is accepted and leaves a Data state that waits for bytes.
        let (events, last, _) = chunked_all_splits(0, b"FFFFFFFFFFFFFFFF\r\nab");
        assert_eq!(last, Feed::Continue);
        assert_eq!(data_of(&events), b"ab");
        // One more than u64::MAX: the overflow is at the 17th digit.
        let (events, last, _) = chunked_all_splits(5, b"10000000000000000\r\n");
        assert_eq!(last, Feed::Failed);
        assert_eq!(
            events,
            vec![chunk_error(5 + 16, ErrorKind::ChunkSizeOverflow)]
        );
        // Leading zeros do not count toward the overflow.
        let (_, last, _) = chunked_all_splits(0, b"0000000000000000000001\r\nx");
        assert_eq!(last, Feed::Continue);
    }

    #[test]
    fn invalid_chunk_size_lines_fail_at_the_offending_byte() {
        for (input, offset) in [
            (&b"\r\n"[..], 0u64),
            (b"g\r\n", 0),
            (b";x\r\n", 0),
            (b" 1\r\n", 0),
            (b"1g\r\n", 1),
            (b"1;\x01\r\n", 2),
            (b"1\x00", 1),
        ] {
            let (events, last, _) = chunked_all_splits(0, input);
            assert_eq!(last, Feed::Failed, "{input:?}");
            assert_eq!(
                events,
                vec![chunk_error(offset, ErrorKind::InvalidChunkSize)],
                "{input:?}"
            );
        }
        let (events, _, _) = chunked_all_splits(0, b"1\rX");
        assert_eq!(events, vec![chunk_error(1, ErrorKind::InvalidLineEnding)]);
    }

    #[test]
    fn extensions_and_bare_lf_in_chunk_lines() {
        let input = b"2 ; a=\"b c\"\nab\n1\nc\r\n0\n\n";
        let (events, _, done) = chunked_all_splits(0, input);
        assert_eq!(done, Some(input.len()));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Anomaly(_)))
                .count(),
            5
        );
        assert_eq!(data_of(&events), b"abc");
        // Anomalies carry the offset of their LF and precede BodyEnd.
        assert_eq!(events.first(), Some(&chunk_bare_lf(11)));
        assert!(matches!(events.last(), Some(Event::BodyEnd(_))));
    }

    #[test]
    fn missing_line_ending_after_data_is_invalid_chunk_framing() {
        let (events, last, _) = chunked_all_splits(10, b"2\r\nabXX");
        assert_eq!(last, Feed::Failed);
        assert_eq!(
            events,
            vec![
                Event::BodyData(BodyData {
                    message: REQ_MSG,
                    data: Bytes::from_static(b"ab")
                }),
                chunk_error(10 + 5, ErrorKind::InvalidChunkFraming),
            ]
        );
        let (events, _, _) = chunked_all_splits(0, b"1\r\na\rX");
        assert_eq!(
            events.last(),
            Some(&chunk_error(5, ErrorKind::InvalidChunkFraming))
        );
    }

    #[test]
    fn trailer_anomalies_precede_body_end_and_bad_trailer_is_chunk_framing() {
        let (events, _, done) = chunked_all_splits(0, b"0\r\nT: 1\nU: 2\r\n\n");
        assert_eq!(done, Some(15));
        assert_eq!(events.len(), 3);
        assert!(matches!(events.first(), Some(Event::Anomaly(a)) if a.offset == 7));
        assert!(matches!(events.last(), Some(Event::BodyEnd(e)) if e.trailers.len() == 2));
        let (events, last, _) = chunked_all_splits(0, b"0\r\n bad: x\r\n\r\n");
        assert_eq!(last, Feed::Failed);
        assert_eq!(events, vec![chunk_error(3, ErrorKind::InvalidChunkFraming)]);
    }

    #[test]
    fn chunked_end_reports_incomplete_body_and_holds_no_body_bytes() {
        let mut d = BodyDecoder::chunked(0);
        let mut out = Vec::new();
        assert_eq!(d.feed(REQ_MSG, b"5\r\nabc", &mut out), Ok(Feed::Continue));
        assert_eq!(d.buffered_bytes(), 0);
        out.clear();
        d.end(REQ_MSG, &mut out);
        assert_eq!(
            out,
            vec![Event::IncompleteBody(IncompleteBody {
                message: REQ_MSG,
                received: 3
            })]
        );
        let mut d = BodyDecoder::chunked(0);
        assert_eq!(
            d.feed(REQ_MSG, b"0\r\nT: va", &mut Vec::new()),
            Ok(Feed::Continue)
        );
        assert!(d.buffered_bytes() > 0);
    }

    #[test]
    fn last_chunk_with_extension_and_trailers_split_everywhere() {
        // The zero-size line carries an extension, then trailers end on a bare LF line.
        let input = b"0;done=1\r\nA: b\r\nC: d\r\n\nNEXT";
        let (events, last, done) = chunked_all_splits(7, input);
        assert_eq!(last, Feed::Done { consumed: 0 });
        assert_eq!(done, Some(input.len() - 4));
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            Event::Anomaly(a) if a.kind == AnomalyKind::BareLineFeed
        ));
        assert!(matches!(
            &events[1],
            Event::BodyEnd(e) if e.trailers == vec![field("A", "b"), field("C", "d")]
        ));
    }

    #[test]
    fn size_one_chunk_lowercase_hex_and_trailing_blanks() {
        let (events, _, done) =
            chunked_all_splits(0, b"1 \t\r\nx\r\nf\r\n0123456789abcde\r\n0\r\n\r\n");
        assert_eq!(done, Some(33));
        assert_eq!(data_of(&events), b"x0123456789abcde");
    }

    #[test]
    fn max_size_in_lowercase_and_overflow_after_max_digits() {
        let (events, last, _) = chunked_all_splits(0, b"ffffffffffffffff;e\r\nz");
        assert_eq!(last, Feed::Continue);
        assert_eq!(data_of(&events), b"z");
        // A 17th significant digit overflows whatever its value.
        let (events, last, _) = chunked_all_splits(0, b"ffffffffffffffff0\r\n");
        assert_eq!(last, Feed::Failed);
        assert_eq!(events, vec![chunk_error(16, ErrorKind::ChunkSizeOverflow)]);
    }

    #[test]
    fn lone_cr_inside_extension_is_invalid_line_ending() {
        let (events, last, _) = chunked_all_splits(0, b"1;a\rXb\r\n");
        assert_eq!(last, Feed::Failed);
        // The error carries the offset of the CR, not of the byte after it.
        assert_eq!(events, vec![chunk_error(3, ErrorKind::InvalidLineEnding)]);
    }

    #[test]
    fn failed_chunked_decoder_ignores_later_input() {
        let mut d = BodyDecoder::chunked(0);
        let mut out = Vec::new();
        assert_eq!(d.feed(REQ_MSG, b"z", &mut out), Ok(Feed::Failed));
        assert_eq!(d.feed(REQ_MSG, b"1\r\na", &mut out), Ok(Feed::Failed));
        assert_eq!(out.len(), 1);
    }

    proptest! {
        /// Splitting the input of a Fixed body anywhere yields the same body bytes
        /// and the same next-head offset.
        #[test]
        fn fixed_split_invariance(
            body in proptest::collection::vec(any::<u8>(), 0..64),
            rest in proptest::collection::vec(any::<u8>(), 0..16),
            cuts in proptest::collection::vec(0usize..80, 0..6),
        ) {
            let mut stream = body.clone();
            stream.extend_from_slice(&rest);
            let mut cuts = cuts;
            cuts.sort_unstable();
            let mut d = BodyDecoder::fixed(body.len() as u64);
            let mut out = Vec::new();
            let mut pos = 0usize;
            let mut done_at = None;
            let mut points: Vec<usize> = cuts.into_iter().map(|c| c.min(stream.len())).collect();
            points.push(stream.len());
            for p in points {
                if done_at.is_some() || p < pos {
                    continue;
                }
                let r = d.feed(msg(), &stream[pos..p], &mut out).unwrap();
                if let Feed::Done { consumed } = r {
                    done_at = Some(pos + consumed);
                }
                pos = p;
            }
            prop_assert_eq!(done_at, Some(body.len()));
            prop_assert_eq!(data_of(&out), body);
        }
    }
}
