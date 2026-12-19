//! HeadScanner: request line, status line, header block, and trailer block.
//!
//! The scanner is byte driven. It holds every byte of the head, from the start
//! line through the blank line, in one `BytesMut`, and checks each byte of the
//! start line as it arrives, so that garbage fails at its first bad byte and no
//! size limit is needed. At the blank line it freezes the buffer into `raw`, and
//! `method`, `target`, and `reason` are slices of it.
//!
//! Field lines are classified byte by byte, like the start line, so a bad name
//! fails at its first offending byte. A line that continues the previous field
//! (obsolete line folding) is joined to it with one SP in the parsed value, and
//! `raw` keeps the original bytes. The trailer mode (`HeadKind::Trailer`) reads
//! only a field block, for the Trailer section of a chunked body.
//!
//! Offsets: every offset is a stream offset that counts bytes of the direction
//! from 0. The scanner is created with the offset of the first byte it will see.

use bytes::{Bytes, BytesMut};

use crate::event::{Anomaly, AnomalyKind, Direction, ErrorKind, Event, Field, ParseError, Version};
use crate::slice::{get_range, slice_bytes};
use crate::token::{SP, is_digit, is_field_value_byte, is_field_vchar, is_ows, is_tchar};

const CR: u8 = b'\r';
const LF: u8 = b'\n';
const COLON: u8 = b':';
const VERSION_10: &[u8] = b"HTTP/1.0";
const VERSION_11: &[u8] = b"HTTP/1.1";
/// The bytes every valid version token starts with.
const VERSION_PREFIX: &[u8] = b"HTTP/1.";
/// Number of digits in a status code.
const STATUS_DIGITS: u8 = 3;

/// Which kind of start line the scanner expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadKind {
    Request,
    Response,
    /// The Trailer block of a chunked body in the given direction: field lines
    /// up to the blank line, with no start line.
    Trailer(Direction),
}

/// The parsed start line, with every byte string a slice of the head's `raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartLine {
    Request {
        method: Bytes,
        target: Bytes,
        version: Version,
    },
    Response {
        version: Version,
        status: u16,
        reason: Bytes,
    },
    /// A Trailer block has no start line.
    Trailer,
}

/// One header or Trailer field with the stream offsets that `choose_framing` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScannedField {
    /// The field as received: the name keeps any whitespace before the colon.
    pub field: Field,
    /// Stream offset of the first byte of the field name.
    pub name_offset: u64,
    /// Stream offset of the first byte of the value, after the colon and its
    /// optional whitespace. For an empty value, where the value would start.
    pub value_offset: u64,
    /// Whether SP or HTAB sits between the name and the colon. The scanner
    /// has already raised one `WhitespaceBeforeColon` anomaly for it, for every
    /// field name alike; the name in `field` keeps the whitespace as received.
    pub ws_before_colon: bool,
}

/// A head that reached its blank line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScannedHead {
    /// Stream offset of the first byte of the start line.
    pub offset: u64,
    /// Every byte from the start line through the blank line, as received.
    pub raw: Bytes,
    pub start: StartLine,
    /// The fields in received order, with case and repeats unchanged.
    pub fields: Vec<ScannedField>,
}

impl ScannedHead {
    /// The fields without their offsets, for a Trailer block.
    pub(crate) fn into_fields(self) -> Vec<Field> {
        self.fields.into_iter().map(|f| f.field).collect()
    }
}

/// What a call to `HeadScanner::feed` ended with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScanStatus {
    /// All input was consumed and the head is not complete.
    NeedMore,
    /// The blank line was consumed. Input after `Feed::consumed` is not part of the head.
    Done(ScannedHead),
    /// An `Error` event was appended to `out`. The scanner ignores further input.
    Failed,
}

/// The result of one `feed` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Feed {
    /// Bytes of the input that the scanner used. Less than the input length
    /// only for `Done`, where the rest belongs to what follows the head.
    pub consumed: usize,
    pub status: ScanStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Request only: before the first byte of the request line.
    Leading,
    Method,
    Target,
    RequestVersion,
    ResponseVersion,
    /// Reading status code digits.
    Status,
    /// After the three digits: SP, or a line ending for a missing reason phrase.
    StatusEnd,
    Reason,
    /// Lines after the start line, up to the blank line. `FieldLine` says where
    /// in a line the scanner is.
    Fields,
    Done,
    Failed,
}

/// Where the scanner is inside a line after the start line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldLine {
    /// Before the first byte of a line.
    Start,
    /// In a field name.
    Name,
    /// In whitespace after a field name, before the colon.
    NameWs,
    /// After the colon of a field line.
    Value,
    /// In an obsolete-folding continuation line.
    Cont,
}

/// A field whose bytes are indexes into the head buffer.
#[derive(Debug)]
struct PendingField {
    name_start: usize,
    /// Index of the colon, so the name includes whitespace before it.
    name_end: usize,
    ws_before_colon: bool,
    /// An `InvalidFieldValueOctet` anomaly was raised for this field.
    octet_flagged: bool,
    /// Trimmed value of the first line, and its stream offset.
    first: (usize, usize),
    value_offset: u64,
    /// Trimmed values of the continuation lines.
    extra: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Continue,
    Done,
    Fail,
}

/// How a version token relates to the two valid ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VersionCheck {
    /// A strict prefix of a valid token (the empty token included).
    Prefix,
    Valid(Version),
    Invalid,
}

fn check_version(token: &[u8]) -> VersionCheck {
    if token == VERSION_10 {
        VersionCheck::Valid(Version::Http10)
    } else if token == VERSION_11 {
        VersionCheck::Valid(Version::Http11)
    } else if token.len() <= VERSION_PREFIX.len() {
        if VERSION_PREFIX.starts_with(token) {
            VersionCheck::Prefix
        } else {
            VersionCheck::Invalid
        }
    } else {
        VersionCheck::Invalid
    }
}

/// Reads one head, tolerant of input split at any byte.
#[derive(Debug)]
pub(crate) struct HeadScanner {
    kind: HeadKind,
    direction: Direction,
    ordinal: u64,
    /// Stream offset of the next byte to process.
    pos: u64,
    state: State,
    /// Every byte of the head so far, from the first byte of the start line.
    buf: BytesMut,
    /// Stream offset of the first byte of the start line.
    head_offset: u64,
    /// Offset of a CR that waits for its LF.
    pending_cr: Option<u64>,
    /// Offset of the most recent CR that waited for an LF.
    cr_offset: u64,
    /// Index in `buf` where the current line after the start line begins.
    line_start: usize,
    /// Index in `buf` just past the content of the start line (before its line ending).
    content_end: usize,
    method_end: usize,
    target_start: usize,
    target_end: usize,
    version_start: usize,
    version: Option<Version>,
    status: u16,
    status_digits: u8,
    reason_start: usize,
    fl: FieldLine,
    fields: Vec<PendingField>,
    /// Index in `buf` where the value of the current field line starts.
    value_content_start: usize,
    /// Index in `buf` of the first whitespace byte after a field name.
    name_ws_start: usize,
}

impl HeadScanner {
    /// A scanner for one head. `start_offset` is the stream offset of the first
    /// byte that will be fed, and `ordinal` names the message in anomalies.
    pub(crate) fn new(kind: HeadKind, ordinal: u64, start_offset: u64) -> Self {
        let (direction, state) = match kind {
            HeadKind::Request => (Direction::ClientToServer, State::Leading),
            HeadKind::Response => (Direction::ServerToClient, State::ResponseVersion),
            HeadKind::Trailer(direction) => (direction, State::Fields),
        };
        HeadScanner {
            kind,
            direction,
            ordinal,
            pos: start_offset,
            state,
            buf: BytesMut::new(),
            head_offset: start_offset,
            pending_cr: None,
            cr_offset: start_offset,
            line_start: 0,
            content_end: 0,
            method_end: 0,
            target_start: 0,
            target_end: 0,
            version_start: 0,
            version: None,
            status: 0,
            status_digits: 0,
            reason_start: 0,
            fl: FieldLine::Start,
            fields: Vec::new(),
            value_content_start: 0,
            name_ws_start: 0,
        }
    }

    /// Stream offset of the byte at `index` of the head buffer.
    fn offset_of(&self, index: usize) -> u64 {
        self.head_offset.saturating_add(index as u64)
    }

    /// Bytes held for the head in progress.
    pub(crate) fn buffered_bytes(&self) -> usize {
        self.buf.len()
    }

    /// Stream offset of the next byte the scanner expects.
    pub(crate) fn position(&self) -> u64 {
        self.pos
    }

    /// Stream offset of the first byte of the start line, once it has arrived.
    /// Before that, the offset the next byte would have.
    pub(crate) fn head_offset(&self) -> u64 {
        self.head_offset
    }

    /// Whether any byte of a head, including a pending CR, is held. An end of
    /// input at such a point is an `IncompleteHead`.
    pub(crate) fn in_progress(&self) -> bool {
        !self.buf.is_empty() || self.pending_cr.is_some()
    }

    /// Feed bytes of the direction. Anomalies and errors are appended to `out`
    /// as they are found, in stream order.
    pub(crate) fn feed(&mut self, input: &[u8], out: &mut Vec<Event>) -> Feed {
        match self.state {
            State::Failed => {
                return Feed {
                    consumed: input.len(),
                    status: ScanStatus::Failed,
                };
            }
            State::Done => {
                return Feed {
                    consumed: 0,
                    status: ScanStatus::Failed,
                };
            }
            _ => {}
        }
        let mut consumed = 0usize;
        for &b in input {
            let step = self.step(b, out);
            consumed = consumed.saturating_add(1);
            match self.pos.checked_add(1) {
                Some(next) => self.pos = next,
                None => {
                    let at = self.pos;
                    self.fail(ErrorKind::Internal, at, out);
                    return Feed {
                        consumed,
                        status: ScanStatus::Failed,
                    };
                }
            }
            match step {
                Step::Continue => {}
                Step::Fail => {
                    return Feed {
                        consumed,
                        status: ScanStatus::Failed,
                    };
                }
                Step::Done => {
                    let status = match self.finish() {
                        Some(head) => ScanStatus::Done(head),
                        None => {
                            let at = self.pos;
                            self.fail(ErrorKind::Internal, at, out);
                            ScanStatus::Failed
                        }
                    };
                    return Feed { consumed, status };
                }
            }
        }
        Feed {
            consumed,
            status: ScanStatus::NeedMore,
        }
    }

    fn fail(&mut self, kind: ErrorKind, offset: u64, out: &mut Vec<Event>) -> Step {
        self.state = State::Failed;
        out.push(Event::Error(ParseError {
            direction: self.direction,
            offset,
            kind,
        }));
        Step::Fail
    }

    fn anomaly(&self, kind: AnomalyKind, offset: u64, out: &mut Vec<Event>) {
        out.push(Event::Anomaly(Anomaly {
            direction: self.direction,
            ordinal: self.ordinal,
            offset,
            kind,
        }));
    }

    /// The start-line error kind of this scanner's kind.
    fn line_error(&self) -> ErrorKind {
        match self.kind {
            HeadKind::Request => ErrorKind::InvalidRequestLine,
            HeadKind::Response => ErrorKind::InvalidStatusLine,
            HeadKind::Trailer(_) => ErrorKind::Internal,
        }
    }

    /// The error kind of an invalid field line: a Trailer line is chunk framing.
    fn field_error(&self) -> ErrorKind {
        match self.kind {
            HeadKind::Trailer(_) => ErrorKind::InvalidChunkFraming,
            HeadKind::Request | HeadKind::Response => ErrorKind::InvalidFieldLine,
        }
    }

    /// Raise the one `InvalidFieldValueOctet` anomaly of the current field.
    fn flag_octet(&mut self, offset: u64, out: &mut Vec<Event>) {
        let newly = match self.fields.last_mut() {
            Some(f) if !f.octet_flagged => {
                f.octet_flagged = true;
                true
            }
            _ => false,
        };
        if newly {
            self.anomaly(AnomalyKind::InvalidFieldValueOctet, offset, out);
        }
    }

    fn in_value(&self) -> bool {
        self.state == State::Fields && matches!(self.fl, FieldLine::Value | FieldLine::Cont)
    }

    /// Append a byte to the head. Bytes before the request line are not part of it.
    fn push(&mut self, b: u8) {
        if self.state != State::Leading {
            self.buf.extend_from_slice(&[b]);
        }
    }

    fn step(&mut self, b: u8, out: &mut Vec<Event>) -> Step {
        let off = self.pos;
        if let Some(cr) = self.pending_cr.take() {
            if b == LF {
                self.push(b);
                return self.line_end(true, off, out);
            }
            if self.in_value() {
                // A CR inside a value is a disallowed octet, not a line ending.
                self.flag_octet(cr, out);
            } else {
                return self.fail(ErrorKind::InvalidLineEnding, cr, out);
            }
        }
        match self.state {
            State::Leading => self.step_leading(b, off, out),
            State::Method => self.step_method(b, off, out),
            State::Target => self.step_target(b, off, out),
            State::RequestVersion | State::ResponseVersion => self.step_version(b, off, out),
            State::Status => self.step_status(b, off, out),
            State::StatusEnd => self.step_status_end(b, off, out),
            State::Reason => self.step_reason(b, off, out),
            State::Fields => self.step_field_byte(b, off, out),
            State::Done | State::Failed => self.fail(ErrorKind::Internal, off, out),
        }
    }

    /// Hold a CR until the next byte shows whether it ends the line.
    fn hold_cr(&mut self, b: u8, off: u64) -> Step {
        self.pending_cr = Some(off);
        self.cr_offset = off;
        self.push(b);
        Step::Continue
    }

    fn step_leading(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        match b {
            CR => self.hold_cr(b, off),
            LF => self.line_end(false, off, out),
            _ => {
                self.head_offset = off;
                self.state = State::Method;
                self.step_method(b, off, out)
            }
        }
    }

    fn step_method(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        if is_tchar(b) {
            self.push(b);
            Step::Continue
        } else if b == SP && !self.buf.is_empty() {
            self.method_end = self.buf.len();
            self.push(b);
            self.target_start = self.buf.len();
            self.state = State::Target;
            Step::Continue
        } else {
            self.fail(ErrorKind::InvalidRequestLine, off, out)
        }
    }

    fn step_target(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        if is_field_vchar(b) {
            self.push(b);
            Step::Continue
        } else if b == SP && self.buf.len() > self.target_start {
            self.target_end = self.buf.len();
            self.push(b);
            self.version_start = self.buf.len();
            self.state = State::RequestVersion;
            Step::Continue
        } else {
            self.fail(ErrorKind::InvalidRequestLine, off, out)
        }
    }

    fn step_version(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        let version_offset = off
            .checked_sub(self.buf.len().saturating_sub(self.version_start) as u64)
            .unwrap_or(off);
        let token = self.buf.get(self.version_start..).unwrap_or(&[]);
        let check = check_version(token);
        let token_empty = token.is_empty();
        let is_request = self.state == State::RequestVersion;
        if is_field_vchar(b) {
            self.push(b);
            let token = self.buf.get(self.version_start..).unwrap_or(&[]);
            if check_version(token) == VersionCheck::Invalid {
                return self.fail(ErrorKind::InvalidVersion, version_offset, out);
            }
            return Step::Continue;
        }
        // A terminator: SP, CR, LF, or a control byte.
        let VersionCheck::Valid(version) = check else {
            // A partial token cut short is a bad version. An empty token is a
            // missing version, which is a start line error.
            return if token_empty {
                let kind = self.line_error();
                self.fail(kind, off, out)
            } else {
                self.fail(ErrorKind::InvalidVersion, version_offset, out)
            };
        };
        if is_request {
            match b {
                CR => {
                    self.content_end = self.buf.len();
                    self.version = Some(version);
                    self.hold_cr(b, off)
                }
                LF => {
                    self.content_end = self.buf.len();
                    self.version = Some(version);
                    self.push(b);
                    self.line_end(false, off, out)
                }
                _ => self.fail(ErrorKind::InvalidRequestLine, off, out),
            }
        } else if b == SP {
            self.version = Some(version);
            self.push(b);
            self.state = State::Status;
            Step::Continue
        } else {
            self.fail(ErrorKind::InvalidStatusLine, off, out)
        }
    }

    fn step_status(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        if !is_digit(b) {
            return self.fail(ErrorKind::InvalidStatusLine, off, out);
        }
        let digit = u16::from(b.wrapping_sub(b'0'));
        self.status = self.status.saturating_mul(10).saturating_add(digit);
        self.status_digits = self.status_digits.saturating_add(1);
        self.push(b);
        if self.status_digits == STATUS_DIGITS {
            self.state = State::StatusEnd;
        }
        Step::Continue
    }

    fn step_status_end(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        match b {
            SP => {
                self.push(b);
                self.reason_start = self.buf.len();
                self.state = State::Reason;
                Step::Continue
            }
            CR => {
                self.content_end = self.buf.len();
                self.hold_cr(b, off)
            }
            LF => {
                self.content_end = self.buf.len();
                self.push(b);
                self.line_end(false, off, out)
            }
            _ => self.fail(ErrorKind::InvalidStatusLine, off, out),
        }
    }

    fn step_reason(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        match b {
            CR => {
                self.content_end = self.buf.len();
                self.hold_cr(b, off)
            }
            LF => {
                self.content_end = self.buf.len();
                self.push(b);
                self.line_end(false, off, out)
            }
            _ if is_field_vchar(b) || is_ows(b) => {
                self.push(b);
                Step::Continue
            }
            _ => self.fail(ErrorKind::InvalidStatusLine, off, out),
        }
    }

    /// Lines after the start line.
    fn step_field_byte(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        match self.fl {
            FieldLine::Start => self.step_field_start(b, off, out),
            FieldLine::Name => self.step_field_name(b, off, out),
            FieldLine::NameWs => self.step_field_name_ws(b, off, out),
            FieldLine::Value | FieldLine::Cont => self.step_field_value(b, off, out),
        }
    }

    fn step_field_start(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        match b {
            CR => self.hold_cr(b, off),
            LF => {
                self.push(b);
                self.line_end(false, off, out)
            }
            _ if is_tchar(b) => {
                self.push(b);
                self.fl = FieldLine::Name;
                Step::Continue
            }
            _ if is_ows(b) => {
                if self.fields.is_empty() {
                    // A continuation with no field before it.
                    let kind = self.field_error();
                    return self.fail(kind, off, out);
                }
                self.anomaly(AnomalyKind::ObsoleteLineFolding, off, out);
                self.push(b);
                self.fl = FieldLine::Cont;
                Step::Continue
            }
            _ => {
                let kind = self.field_error();
                self.fail(kind, off, out)
            }
        }
    }

    fn step_field_name(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        match b {
            COLON => self.begin_value(None, b, out),
            CR => self.hold_cr(b, off),
            LF => {
                self.push(b);
                self.line_end(false, off, out)
            }
            _ if is_tchar(b) => {
                self.push(b);
                Step::Continue
            }
            _ if is_ows(b) => {
                self.name_ws_start = self.buf.len();
                self.push(b);
                self.fl = FieldLine::NameWs;
                Step::Continue
            }
            _ => {
                let kind = self.field_error();
                self.fail(kind, off, out)
            }
        }
    }

    fn step_field_name_ws(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        match b {
            COLON => self.begin_value(Some(self.name_ws_start), b, out),
            CR => self.hold_cr(b, off),
            LF => {
                self.push(b);
                self.line_end(false, off, out)
            }
            _ if is_ows(b) => {
                self.push(b);
                Step::Continue
            }
            _ => {
                let kind = self.field_error();
                self.fail(kind, off, out)
            }
        }
    }

    /// The colon of a field line. `ws_start` is the index of the first
    /// whitespace byte between the name and the colon, if any.
    fn begin_value(&mut self, ws_start: Option<usize>, colon: u8, out: &mut Vec<Event>) -> Step {
        let name_start = self.line_start;
        let name_end = self.buf.len();
        if let Some(ws) = ws_start {
            // Every field name, framing fields included, gets exactly one
            // anomaly here, at its first whitespace byte. `choose_framing`
            // treats a framing name after trimming and adds none of its own.
            let at = self.offset_of(ws);
            self.anomaly(AnomalyKind::WhitespaceBeforeColon, at, out);
        }
        self.push(colon);
        self.value_content_start = self.buf.len();
        self.fl = FieldLine::Value;
        self.fields.push(PendingField {
            name_start,
            name_end,
            ws_before_colon: ws_start.is_some(),
            octet_flagged: false,
            first: (0, 0),
            value_offset: 0,
            extra: Vec::new(),
        });
        Step::Continue
    }

    fn step_field_value(&mut self, b: u8, off: u64, out: &mut Vec<Event>) -> Step {
        match b {
            CR => self.hold_cr(b, off),
            LF => {
                self.push(b);
                self.line_end(false, off, out)
            }
            _ => {
                if !is_field_value_byte(b) {
                    self.flag_octet(off, out);
                }
                self.push(b);
                Step::Continue
            }
        }
    }

    /// End of a value line: store its trimmed range in the current field.
    fn close_segment(&mut self, content_end: usize) {
        let content_start = match self.fl {
            FieldLine::Value => self.value_content_start,
            _ => self.line_start,
        };
        let content = self.buf.get(content_start..content_end).unwrap_or(&[]);
        let lead = content.iter().take_while(|b| is_ows(**b)).count();
        let range = if lead == content.len() {
            (content_end, content_end)
        } else {
            let trail = content.iter().rev().take_while(|b| is_ows(**b)).count();
            (
                content_start.saturating_add(lead),
                content_end.saturating_sub(trail),
            )
        };
        let first_line = self.fl == FieldLine::Value;
        let value_offset = self.offset_of(range.0);
        if let Some(field) = self.fields.last_mut() {
            if first_line {
                field.first = range;
                field.value_offset = value_offset;
            } else {
                field.extra.push(range);
            }
        }
    }

    /// A line ending was consumed. `crlf` is whether a CR preceded the LF at
    /// `lf_offset`; the LF is already in `buf` when the state keeps bytes.
    fn line_end(&mut self, crlf: bool, lf_offset: u64, out: &mut Vec<Event>) -> Step {
        let first_ending_byte = if crlf { self.cr_offset } else { lf_offset };
        match self.state {
            State::Leading => {
                let line_first = first_ending_byte;
                self.anomaly(AnomalyKind::LeadingEmptyLine, line_first, out);
                if !crlf {
                    self.anomaly(AnomalyKind::BareLineFeed, lf_offset, out);
                }
                Step::Continue
            }
            State::RequestVersion | State::StatusEnd | State::Reason => {
                if self.state == State::StatusEnd {
                    self.anomaly(AnomalyKind::MissingReasonPhrase, first_ending_byte, out);
                }
                if !crlf {
                    self.anomaly(AnomalyKind::BareLineFeed, lf_offset, out);
                }
                self.line_start = self.buf.len();
                self.state_after_start_line();
                Step::Continue
            }
            State::Fields => match self.fl {
                FieldLine::Start => {
                    if !crlf {
                        self.anomaly(AnomalyKind::BareLineFeed, lf_offset, out);
                    }
                    self.state = State::Done;
                    Step::Done
                }
                FieldLine::Name | FieldLine::NameWs => {
                    // A line with no colon: the error is at its line ending.
                    let kind = self.field_error();
                    self.fail(kind, first_ending_byte, out)
                }
                FieldLine::Value | FieldLine::Cont => {
                    let ending_len = if crlf { 2 } else { 1 };
                    self.close_segment(self.buf.len().saturating_sub(ending_len));
                    if !crlf {
                        self.anomaly(AnomalyKind::BareLineFeed, lf_offset, out);
                    }
                    self.line_start = self.buf.len();
                    self.fl = FieldLine::Start;
                    Step::Continue
                }
            },
            _ => self.fail(ErrorKind::Internal, lf_offset, out),
        }
    }

    fn state_after_start_line(&mut self) {
        self.state = State::Fields;
        self.fl = FieldLine::Start;
    }

    /// Build the fields from the frozen head.
    fn build_fields(&mut self, raw: &Bytes) -> Option<Vec<ScannedField>> {
        let pending = std::mem::take(&mut self.fields);
        let mut fields = Vec::with_capacity(pending.len());
        for p in pending {
            let name = slice_bytes(raw, p.name_start, p.name_end)?;
            let segments: Vec<(usize, usize)> = std::iter::once(p.first)
                .chain(p.extra.iter().copied())
                .filter(|(s, e)| s < e)
                .collect();
            let value = match segments.as_slice() {
                [] => Bytes::new(),
                [(s, e)] => slice_bytes(raw, *s, *e)?,
                many => {
                    // A folded value: the lines are joined with one SP.
                    let mut joined = BytesMut::new();
                    for (i, (s, e)) in many.iter().enumerate() {
                        if i > 0 {
                            joined.extend_from_slice(&[SP]);
                        }
                        joined.extend_from_slice(get_range(raw, *s, *e)?);
                    }
                    joined.freeze()
                }
            };
            fields.push(ScannedField {
                field: Field { name, value },
                name_offset: self.offset_of(p.name_start),
                value_offset: p.value_offset,
                ws_before_colon: p.ws_before_colon,
            });
        }
        Some(fields)
    }

    /// Freeze the buffer and slice the start line out of it.
    fn finish(&mut self) -> Option<ScannedHead> {
        let raw = std::mem::take(&mut self.buf).freeze();
        let fields = self.build_fields(&raw)?;
        let start = match self.kind {
            HeadKind::Trailer(_) => StartLine::Trailer,
            HeadKind::Request | HeadKind::Response => {
                let version = self.version?;
                self.start_line(&raw, version)?
            }
        };
        Some(ScannedHead {
            offset: self.head_offset,
            raw,
            start,
            fields,
        })
    }

    fn start_line(&self, raw: &Bytes, version: Version) -> Option<StartLine> {
        let start = match self.kind {
            HeadKind::Trailer(_) => StartLine::Trailer,
            HeadKind::Request => StartLine::Request {
                method: slice_bytes(raw, 0, self.method_end)?,
                target: slice_bytes(raw, self.target_start, self.target_end)?,
                version,
            },
            HeadKind::Response => {
                let reason = if self.reason_start == 0 {
                    Bytes::new()
                } else {
                    slice_bytes(raw, self.reason_start, self.content_end)?
                };
                StartLine::Response {
                    version,
                    status: self.status,
                    reason,
                }
            }
        };
        Some(start)
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    /// Feed `chunks` in order and return the events and the final status.
    fn run(kind: HeadKind, start: u64, chunks: &[&[u8]]) -> (Vec<Event>, ScanStatus) {
        let mut scanner = HeadScanner::new(kind, 0, start);
        let mut out = Vec::new();
        let mut status = ScanStatus::NeedMore;
        for chunk in chunks {
            let feed = scanner.feed(chunk, &mut out);
            status = feed.status;
            if status != ScanStatus::NeedMore {
                break;
            }
        }
        (out, status)
    }

    /// The same input whole and one byte at a time must agree.
    fn both(kind: HeadKind, start: u64, input: &[u8]) -> (Vec<Event>, ScanStatus) {
        let whole = run(kind, start, &[input]);
        let singles: Vec<&[u8]> = input.chunks(1).collect();
        let split = run(kind, start, &singles);
        assert_eq!(whole, split, "split invariance for {input:?}");
        whole
    }

    fn anomaly(direction: Direction, offset: u64, kind: AnomalyKind) -> Event {
        Event::Anomaly(Anomaly {
            direction,
            ordinal: 0,
            offset,
            kind,
        })
    }

    fn error(direction: Direction, offset: u64, kind: ErrorKind) -> Event {
        Event::Error(ParseError {
            direction,
            offset,
            kind,
        })
    }

    const REQ: Direction = Direction::ClientToServer;
    const RESP: Direction = Direction::ServerToClient;

    fn req_error(input: &[u8], offset: u64, kind: ErrorKind) {
        let (events, status) = both(HeadKind::Request, 0, input);
        assert_eq!(events, vec![error(REQ, offset, kind)], "{input:?}");
        assert_eq!(status, ScanStatus::Failed);
    }

    fn resp_error(input: &[u8], offset: u64, kind: ErrorKind) {
        let (events, status) = both(HeadKind::Response, 0, input);
        assert_eq!(events, vec![error(RESP, offset, kind)], "{input:?}");
        assert_eq!(status, ScanStatus::Failed);
    }

    #[test]
    fn request_line_with_blank_line_completes() {
        let input = b"GET /a?b HTTP/1.1\r\n\r\n";
        let (events, status) = both(HeadKind::Request, 5, input);
        assert!(events.is_empty());
        let ScanStatus::Done(head) = status else {
            panic!("not done: {status:?}");
        };
        assert_eq!(head.offset, 5);
        assert_eq!(&head.raw[..], &input[..]);
        assert_eq!(
            head.start,
            StartLine::Request {
                method: Bytes::from_static(b"GET"),
                target: Bytes::from_static(b"/a?b"),
                version: Version::Http11,
            }
        );
    }

    #[test]
    fn done_stops_at_the_blank_line() {
        let mut scanner = HeadScanner::new(HeadKind::Request, 0, 0);
        let mut out = Vec::new();
        let feed = scanner.feed(b"GET / HTTP/1.0\r\n\r\nNEXT", &mut out);
        assert_eq!(feed.consumed, 18);
        assert!(matches!(feed.status, ScanStatus::Done(_)));
    }

    #[test]
    fn request_slices_share_the_raw_buffer() {
        let (_, status) = both(HeadKind::Request, 0, b"POST /x HTTP/1.0\n\n");
        let ScanStatus::Done(head) = status else {
            panic!("not done");
        };
        let StartLine::Request { method, target, .. } = head.start else {
            panic!("not a request");
        };
        let raw_start = head.raw.as_ptr() as usize;
        let raw_end = raw_start + head.raw.len();
        for part in [&method, &target] {
            let p = part.as_ptr() as usize;
            assert!(p >= raw_start && p + part.len() <= raw_end);
        }
    }

    #[test]
    fn bare_lf_on_start_line_and_blank_line() {
        let (events, status) = both(HeadKind::Request, 0, b"GET / HTTP/1.1\n\n");
        assert_eq!(
            events,
            vec![
                anomaly(REQ, 14, AnomalyKind::BareLineFeed),
                anomaly(REQ, 15, AnomalyKind::BareLineFeed),
            ]
        );
        assert!(matches!(status, ScanStatus::Done(_)));
    }

    #[test]
    fn leading_empty_lines_are_anomalies_and_not_in_raw() {
        let (events, status) = both(HeadKind::Request, 0, b"\r\n\nGET / HTTP/1.1\r\n\r\n");
        assert_eq!(
            events,
            vec![
                anomaly(REQ, 0, AnomalyKind::LeadingEmptyLine),
                anomaly(REQ, 2, AnomalyKind::LeadingEmptyLine),
                anomaly(REQ, 2, AnomalyKind::BareLineFeed),
            ]
        );
        let ScanStatus::Done(head) = status else {
            panic!("not done");
        };
        assert_eq!(head.offset, 3);
        assert_eq!(&head.raw[..], b"GET / HTTP/1.1\r\n\r\n");
    }

    #[test]
    fn cr_without_lf_is_an_invalid_line_ending() {
        // After a complete version, in leading empty lines, and at the blank line.
        req_error(b"GET / HTTP/1.1\rX", 14, ErrorKind::InvalidLineEnding);
        req_error(b"\rX", 0, ErrorKind::InvalidLineEnding);
        req_error(b"GET / HTTP/1.1\r\n\rX", 16, ErrorKind::InvalidLineEnding);
        resp_error(b"HTTP/1.1 200 OK\rX", 15, ErrorKind::InvalidLineEnding);
        resp_error(b"HTTP/1.1 200\rX", 12, ErrorKind::InvalidLineEnding);
    }

    #[test]
    fn invalid_request_lines_fail_at_the_first_offending_byte() {
        req_error(b" GET / HTTP/1.1", 0, ErrorKind::InvalidRequestLine);
        req_error(b"G(T / HTTP/1.1", 1, ErrorKind::InvalidRequestLine);
        req_error(b"GET\r\n", 3, ErrorKind::InvalidRequestLine);
        req_error(b"GET\n", 3, ErrorKind::InvalidRequestLine);
        req_error(b"GET  / HTTP/1.1", 4, ErrorKind::InvalidRequestLine);
        req_error(b"GET /\x01 HTTP/1.1", 5, ErrorKind::InvalidRequestLine);
        req_error(b"GET /\n", 5, ErrorKind::InvalidRequestLine);
        req_error(b"GET / \r\n", 6, ErrorKind::InvalidRequestLine);
        req_error(b"GET / HTTP/1.1 x", 14, ErrorKind::InvalidRequestLine);
        req_error(b"GET / HTTP/1.1\x00", 14, ErrorKind::InvalidRequestLine);
        req_error(b"\x16\x03\x01", 0, ErrorKind::InvalidRequestLine);
    }

    #[test]
    fn invalid_versions_fail_at_the_versions_first_byte() {
        req_error(b"GET / HTTP/2.0\r\n", 6, ErrorKind::InvalidVersion);
        req_error(b"GET / HTTP/1.2\r\n", 6, ErrorKind::InvalidVersion);
        req_error(b"GET / HTTP/1.1x", 6, ErrorKind::InvalidVersion);
        req_error(b"GET / http/1.1\r\n", 6, ErrorKind::InvalidVersion);
        req_error(b"GET / HTTP/1\r\n", 6, ErrorKind::InvalidVersion);
        req_error(b"GET / HTTP/1.1 x", 14, ErrorKind::InvalidRequestLine);
        resp_error(b"HTTP/2 200 OK\r\n", 0, ErrorKind::InvalidVersion);
        resp_error(b"HTTP/1.1x 200\r\n", 0, ErrorKind::InvalidVersion);
        resp_error(b"HTTP/1 200\r\n", 0, ErrorKind::InvalidVersion);
        resp_error(b"GET / HTTP/1.1\r\n", 0, ErrorKind::InvalidVersion);
    }

    #[test]
    fn response_version_error_offset_counts_from_the_stream_start() {
        let (events, _) = both(HeadKind::Response, 100, b"HTTP/3 200\r\n");
        assert_eq!(events, vec![error(RESP, 100, ErrorKind::InvalidVersion)]);
    }

    #[test]
    fn status_line_parses_code_and_reason() {
        let input = b"HTTP/1.0 404 Not Found\r\n\r\n";
        let (events, status) = both(HeadKind::Response, 0, input);
        assert!(events.is_empty());
        let ScanStatus::Done(head) = status else {
            panic!("not done");
        };
        assert_eq!(
            head.start,
            StartLine::Response {
                version: Version::Http10,
                status: 404,
                reason: Bytes::from_static(b"Not Found"),
            }
        );
        assert_eq!(&head.raw[..], &input[..]);
    }

    #[test]
    fn empty_reason_after_sp_is_not_an_anomaly() {
        let (events, status) = both(HeadKind::Response, 0, b"HTTP/1.1 200 \r\n\r\n");
        assert!(events.is_empty());
        let ScanStatus::Done(head) = status else {
            panic!("not done");
        };
        assert_eq!(
            head.start,
            StartLine::Response {
                version: Version::Http11,
                status: 200,
                reason: Bytes::new(),
            }
        );
    }

    #[test]
    fn missing_reason_phrase_is_an_anomaly_at_the_byte_after_the_code() {
        let (events, status) = both(HeadKind::Response, 0, b"HTTP/1.1 204\r\n\r\n");
        assert_eq!(
            events,
            vec![anomaly(RESP, 12, AnomalyKind::MissingReasonPhrase)]
        );
        let ScanStatus::Done(head) = status else {
            panic!("not done");
        };
        assert_eq!(
            head.start,
            StartLine::Response {
                version: Version::Http11,
                status: 204,
                reason: Bytes::new(),
            }
        );
        let (events, _) = both(HeadKind::Response, 0, b"HTTP/1.1 204\n\n");
        assert_eq!(
            events,
            vec![
                anomaly(RESP, 12, AnomalyKind::MissingReasonPhrase),
                anomaly(RESP, 12, AnomalyKind::BareLineFeed),
                anomaly(RESP, 13, AnomalyKind::BareLineFeed),
            ]
        );
    }

    #[test]
    fn invalid_status_lines_fail_at_the_first_offending_byte() {
        resp_error(b"HTTP/1.1\r\n", 8, ErrorKind::InvalidStatusLine);
        resp_error(b"HTTP/1.1 \r\n", 9, ErrorKind::InvalidStatusLine);
        resp_error(b"HTTP/1.1 2x0 OK", 10, ErrorKind::InvalidStatusLine);
        resp_error(b"HTTP/1.1 20\r\n", 11, ErrorKind::InvalidStatusLine);
        resp_error(b"HTTP/1.1 2000 OK", 12, ErrorKind::InvalidStatusLine);
        resp_error(b"HTTP/1.1 200OK", 12, ErrorKind::InvalidStatusLine);
        resp_error(b"HTTP/1.1 200 O\x01K", 14, ErrorKind::InvalidStatusLine);
        resp_error(b"HTTP/1.1  200 OK", 9, ErrorKind::InvalidStatusLine);
        resp_error(b"\r\nHTTP/1.1 200 OK", 0, ErrorKind::InvalidStatusLine);
        resp_error(b" 200 OK", 0, ErrorKind::InvalidStatusLine);
    }

    #[test]
    fn reason_may_hold_tab_and_obs_text() {
        let (events, status) = both(HeadKind::Response, 0, b"HTTP/1.1 200 O\tK\xff\r\n\r\n");
        assert!(events.is_empty());
        let ScanStatus::Done(head) = status else {
            panic!("not done");
        };
        assert_eq!(
            head.start,
            StartLine::Response {
                version: Version::Http11,
                status: 200,
                reason: Bytes::from_static(b"O\tK\xff"),
            }
        );
    }

    #[test]
    fn crlf_split_between_cr_and_lf_is_one_line_ending() {
        let mut scanner = HeadScanner::new(HeadKind::Request, 0, 0);
        let mut out = Vec::new();
        assert_eq!(
            scanner.feed(b"GET / HTTP/1.1\r", &mut out).status,
            ScanStatus::NeedMore
        );
        assert_eq!(scanner.feed(b"\n\r", &mut out).status, ScanStatus::NeedMore);
        let feed = scanner.feed(b"\n", &mut out);
        assert!(matches!(feed.status, ScanStatus::Done(_)));
        assert!(out.is_empty());
    }

    #[test]
    fn lines_after_the_start_line_are_kept_in_raw() {
        let input = b"GET / HTTP/1.1\r\nHost: a\r\nX: b\n\r\n";
        let (events, status) = both(HeadKind::Request, 0, input);
        assert_eq!(events, vec![anomaly(REQ, 29, AnomalyKind::BareLineFeed)]);
        let ScanStatus::Done(head) = status else {
            panic!("not done");
        };
        assert_eq!(&head.raw[..], &input[..]);
    }

    #[test]
    fn unfinished_head_reports_progress() {
        let mut scanner = HeadScanner::new(HeadKind::Request, 0, 0);
        let mut out = Vec::new();
        assert!(!scanner.in_progress());
        scanner.feed(b"\r\n", &mut out);
        assert!(!scanner.in_progress());
        scanner.feed(b"GE", &mut out);
        assert!(scanner.in_progress());
        assert_eq!(scanner.buffered_bytes(), 2);
        assert_eq!(scanner.position(), 4);
    }

    #[test]
    fn failed_scanner_ignores_further_input() {
        let mut scanner = HeadScanner::new(HeadKind::Request, 0, 0);
        let mut out = Vec::new();
        scanner.feed(b"(", &mut out);
        let feed = scanner.feed(b"GET / HTTP/1.1\r\n\r\n", &mut out);
        assert_eq!(feed.status, ScanStatus::Failed);
        assert_eq!(out.len(), 1);
    }

    fn done(status: ScanStatus) -> ScannedHead {
        match status {
            ScanStatus::Done(head) => head,
            other => panic!("not done: {other:?}"),
        }
    }

    fn pairs(head: &ScannedHead) -> Vec<(&[u8], &[u8])> {
        head.fields
            .iter()
            .map(|f| (&f.field.name[..], &f.field.value[..]))
            .collect()
    }

    #[test]
    fn fields_keep_order_case_repeats_and_offsets() {
        let input = b"GET / HTTP/1.1\r\nHost:  a b \r\nX-A:\r\nhost:c\r\n\r\n";
        let (events, status) = both(HeadKind::Request, 10, input);
        assert!(events.is_empty());
        let head = done(status);
        assert_eq!(
            pairs(&head),
            vec![
                (&b"Host"[..], &b"a b"[..]),
                (&b"X-A"[..], &b""[..]),
                (&b"host"[..], &b"c"[..]),
            ]
        );
        assert_eq!(head.fields[0].name_offset, 26);
        assert_eq!(head.fields[0].value_offset, 33);
        assert_eq!(head.fields[1].value_offset, 43);
        assert_eq!(&head.raw[..], &input[..]);
    }

    #[test]
    fn field_line_errors_name_the_first_offending_byte() {
        req_error(
            b"GET / HTTP/1.1\r\nNoColon\r\n",
            23,
            ErrorKind::InvalidFieldLine,
        );
        req_error(
            b"GET / HTTP/1.1\r\nNoColon\n",
            23,
            ErrorKind::InvalidFieldLine,
        );
        req_error(
            b"GET / HTTP/1.1\r\n: v\r\n",
            16,
            ErrorKind::InvalidFieldLine,
        );
        req_error(
            b"GET / HTTP/1.1\r\nA(: v\r\n",
            17,
            ErrorKind::InvalidFieldLine,
        );
        req_error(
            b"GET / HTTP/1.1\r\nA B: v\r\n",
            18,
            ErrorKind::InvalidFieldLine,
        );
        req_error(
            b"GET / HTTP/1.1\r\n x: v\r\n",
            16,
            ErrorKind::InvalidFieldLine,
        );
        req_error(
            b"GET / HTTP/1.1\r\nA\rB: v",
            17,
            ErrorKind::InvalidLineEnding,
        );
        resp_error(
            b"HTTP/1.1 200 OK\r\n\tx\r\n",
            17,
            ErrorKind::InvalidFieldLine,
        );
    }

    #[test]
    fn whitespace_before_colon_is_an_anomaly_on_every_field_name() {
        let (events, status) = both(HeadKind::Request, 0, b"GET / HTTP/1.1\r\nX \t: v\r\n\r\n");
        assert_eq!(
            events,
            vec![anomaly(REQ, 17, AnomalyKind::WhitespaceBeforeColon)]
        );
        let head = done(status);
        assert_eq!(pairs(&head), vec![(&b"X \t"[..], &b"v"[..])]);
        assert!(head.fields[0].ws_before_colon);

        let (events, status) = both(
            HeadKind::Request,
            0,
            b"GET / HTTP/1.1\r\nContent-Length : 1\r\nTRANSFER-ENCODING\t: chunked\r\n\r\n",
        );
        assert_eq!(
            events,
            vec![
                anomaly(REQ, 30, AnomalyKind::WhitespaceBeforeColon),
                anomaly(REQ, 53, AnomalyKind::WhitespaceBeforeColon),
            ]
        );
        let head = done(status);
        assert!(head.fields.iter().all(|f| f.ws_before_colon));
        assert_eq!(head.fields[0].field.name.as_ref(), b"Content-Length ");
    }

    #[test]
    fn obsolete_folding_joins_with_one_sp_and_keeps_raw() {
        let input = b"GET / HTTP/1.1\r\nA: x \r\n \t y\r\n\tz\r\nB:\r\n  w\r\n\r\n";
        let (events, status) = both(HeadKind::Request, 0, input);
        assert_eq!(
            events,
            vec![
                anomaly(REQ, 23, AnomalyKind::ObsoleteLineFolding),
                anomaly(REQ, 29, AnomalyKind::ObsoleteLineFolding),
                anomaly(REQ, 37, AnomalyKind::ObsoleteLineFolding),
            ]
        );
        let head = done(status);
        assert_eq!(
            pairs(&head),
            vec![(&b"A"[..], &b"x y z"[..]), (&b"B"[..], &b"w"[..])]
        );
        assert_eq!(&head.raw[..], &input[..]);
    }

    #[test]
    fn invalid_value_octet_is_one_anomaly_per_field_and_kept() {
        let input = b"GET / HTTP/1.1\r\nA: b\x01c\x02\r\n \x03\r\nB: ok\r\nC: x\ry\r\n\r\n";
        let (events, status) = both(HeadKind::Request, 0, input);
        assert_eq!(
            events,
            vec![
                anomaly(REQ, 20, AnomalyKind::InvalidFieldValueOctet),
                anomaly(REQ, 25, AnomalyKind::ObsoleteLineFolding),
                anomaly(REQ, 40, AnomalyKind::InvalidFieldValueOctet),
            ]
        );
        let head = done(status);
        assert_eq!(
            pairs(&head),
            vec![
                (&b"A"[..], &b"b\x01c\x02 \x03"[..]),
                (&b"B"[..], &b"ok"[..]),
                (&b"C"[..], &b"x\ry"[..]),
            ]
        );
        assert_eq!(&head.raw[..], &input[..]);
    }

    #[test]
    fn trailer_mode_returns_fields_and_maps_errors_to_chunk_framing() {
        let trailer = HeadKind::Trailer(REQ);
        let (events, status) = both(trailer, 7, b"X-T: 1\nY:2\r\n\r\n");
        assert_eq!(events, vec![anomaly(REQ, 13, AnomalyKind::BareLineFeed)]);
        let head = done(status);
        assert_eq!(head.start, StartLine::Trailer);
        assert_eq!(head.offset, 7);
        assert_eq!(
            head.into_fields(),
            vec![
                Field {
                    name: Bytes::from_static(b"X-T"),
                    value: Bytes::from_static(b"1"),
                },
                Field {
                    name: Bytes::from_static(b"Y"),
                    value: Bytes::from_static(b"2"),
                },
            ]
        );
        let (events, status) = both(trailer, 0, b"\r\n");
        assert!(events.is_empty());
        assert!(done(status).fields.is_empty());
        let (events, _) = both(trailer, 0, b"bad line\r\n");
        assert_eq!(events, vec![error(REQ, 4, ErrorKind::InvalidChunkFraming)]);
    }

    fn kind_direction(kind: HeadKind) -> Direction {
        match kind {
            HeadKind::Request => REQ,
            HeadKind::Response => RESP,
            HeadKind::Trailer(direction) => direction,
        }
    }

    /// One example per anomaly kind the scanner raises, each in the start line
    /// and Trailer forms where the kind applies. Every case is pushed whole and
    /// one byte at a time (through `both`), with a non-zero stream offset, and
    /// checks the kind, the offset, and that `raw` holds the head as received.
    #[test]
    fn each_scanner_anomaly_reports_kind_offset_and_keeps_raw() {
        use AnomalyKind::{
            BareLineFeed, InvalidFieldValueOctet, LeadingEmptyLine, MissingReasonPhrase,
            ObsoleteLineFolding, WhitespaceBeforeColon,
        };
        // (head kind, stream start, input, expected (offset, kind) list,
        //  index in input where `raw` begins)
        type Case<'a> = (HeadKind, u64, &'a [u8], Vec<(u64, AnomalyKind)>, usize);
        let cases: Vec<Case> = vec![
            (
                HeadKind::Request,
                100,
                b"GET / HTTP/1.1\nHost: a\n\n",
                vec![
                    (114, BareLineFeed),
                    (122, BareLineFeed),
                    (123, BareLineFeed),
                ],
                0,
            ),
            (
                HeadKind::Response,
                50,
                b"HTTP/1.1 200 OK\n\n",
                vec![(65, BareLineFeed), (66, BareLineFeed)],
                0,
            ),
            (
                HeadKind::Trailer(RESP),
                3,
                b"X: 1\n\n",
                vec![(7, BareLineFeed), (8, BareLineFeed)],
                0,
            ),
            (
                HeadKind::Request,
                100,
                b"GET / HTTP/1.1\r\nA: x\r\n y\r\n\r\n",
                vec![(122, ObsoleteLineFolding)],
                0,
            ),
            (
                HeadKind::Response,
                50,
                b"HTTP/1.1 200 OK\r\nA: x\r\n\ty\r\n\r\n",
                vec![(73, ObsoleteLineFolding)],
                0,
            ),
            (
                HeadKind::Trailer(REQ),
                9,
                b"A: x\r\n y\r\n\r\n",
                vec![(15, ObsoleteLineFolding)],
                0,
            ),
            (
                HeadKind::Request,
                100,
                b"GET / HTTP/1.1\r\nX : v\r\n\r\n",
                vec![(117, WhitespaceBeforeColon)],
                0,
            ),
            (
                HeadKind::Response,
                50,
                b"HTTP/1.1 200 OK\r\nX\t: v\r\n\r\n",
                vec![(68, WhitespaceBeforeColon)],
                0,
            ),
            (
                HeadKind::Trailer(REQ),
                9,
                b"X : v\r\n\r\n",
                vec![(10, WhitespaceBeforeColon)],
                0,
            ),
            (
                HeadKind::Request,
                100,
                b"GET / HTTP/1.1\r\nA: b\x01c\r\n\r\n",
                vec![(120, InvalidFieldValueOctet)],
                0,
            ),
            (
                HeadKind::Response,
                50,
                b"HTTP/1.1 200 OK\r\nA: \x00b\r\n\r\n",
                vec![(70, InvalidFieldValueOctet)],
                0,
            ),
            (
                HeadKind::Trailer(RESP),
                9,
                b"A: \x01\r\n\r\n",
                vec![(12, InvalidFieldValueOctet)],
                0,
            ),
            (
                HeadKind::Response,
                7,
                b"HTTP/1.1 200\r\n\r\n",
                vec![(19, MissingReasonPhrase)],
                0,
            ),
            (
                HeadKind::Request,
                4,
                b"\r\nGET / HTTP/1.1\r\n\r\n",
                vec![(4, LeadingEmptyLine)],
                2,
            ),
            (
                HeadKind::Request,
                4,
                b"\nGET / HTTP/1.1\r\n\r\n",
                vec![(4, LeadingEmptyLine), (4, BareLineFeed)],
                1,
            ),
        ];
        for (kind, start, input, expected, raw_from) in cases {
            let (events, status) = both(kind, start, input);
            let direction = kind_direction(kind);
            let want: Vec<Event> = expected
                .iter()
                .map(|(offset, anomaly_kind)| anomaly(direction, *offset, *anomaly_kind))
                .collect();
            assert_eq!(events, want, "events for {input:?}");
            let head = done(status);
            assert_eq!(&head.raw[..], &input[raw_from..], "raw for {input:?}");
            assert_eq!(
                head.offset,
                start + raw_from as u64,
                "head offset for {input:?}"
            );
        }
    }

    /// One example per error kind the scanner raises, for each head kind it
    /// applies to, whole and one byte at a time, at a non-zero stream offset.
    /// Each case yields exactly one error event at the first offending byte and
    /// leaves the scanner failed.
    #[test]
    fn each_scanner_error_reports_kind_and_offset_then_fails() {
        use ErrorKind::{
            InvalidChunkFraming, InvalidFieldLine, InvalidLineEnding, InvalidRequestLine,
            InvalidStatusLine, InvalidVersion,
        };
        // (head kind, stream start, input, error offset, error kind)
        let cases: Vec<(HeadKind, u64, &[u8], u64, ErrorKind)> = vec![
            (
                HeadKind::Request,
                10,
                b"G(T / HTTP/1.1",
                11,
                InvalidRequestLine,
            ),
            (
                HeadKind::Response,
                10,
                b"HTTP/1.1 2x0 OK",
                20,
                InvalidStatusLine,
            ),
            (HeadKind::Request, 10, b"GET / HTTP/1.9", 16, InvalidVersion),
            (HeadKind::Response, 10, b"HTTP/2 200 OK", 10, InvalidVersion),
            (
                HeadKind::Request,
                10,
                b"GET / HTTP/1.1\rX",
                24,
                InvalidLineEnding,
            ),
            (
                HeadKind::Response,
                10,
                b"HTTP/1.1 200 OK\rX",
                25,
                InvalidLineEnding,
            ),
            (
                HeadKind::Request,
                10,
                b"GET / HTTP/1.1\r\nA B: v",
                28,
                InvalidFieldLine,
            ),
            (
                HeadKind::Response,
                10,
                b"HTTP/1.1 200 OK\r\nNoColon\r\n",
                34,
                InvalidFieldLine,
            ),
            (
                HeadKind::Request,
                10,
                b"GET / HTTP/1.1\r\nA\rB: v",
                27,
                InvalidLineEnding,
            ),
            (
                HeadKind::Trailer(REQ),
                10,
                b"A B: v",
                12,
                InvalidChunkFraming,
            ),
            (
                HeadKind::Trailer(RESP),
                10,
                b"X: 1\r\nbad line\r\n",
                20,
                InvalidChunkFraming,
            ),
            (HeadKind::Trailer(RESP), 10, b"A\rB", 11, InvalidLineEnding),
        ];
        for (kind, start, input, offset, error_kind) in cases {
            let (events, status) = both(kind, start, input);
            let want = vec![error(kind_direction(kind), offset, error_kind)];
            assert_eq!(events, want, "events for {input:?}");
            assert_eq!(status, ScanStatus::Failed, "status for {input:?}");
        }
    }

    #[test]
    fn check_version_classifies_tokens() {
        assert_eq!(check_version(b""), VersionCheck::Prefix);
        assert_eq!(check_version(b"HTTP/1."), VersionCheck::Prefix);
        assert_eq!(
            check_version(b"HTTP/1.1"),
            VersionCheck::Valid(Version::Http11)
        );
        assert_eq!(
            check_version(b"HTTP/1.0"),
            VersionCheck::Valid(Version::Http10)
        );
        assert_eq!(check_version(b"HTTP/1.2"), VersionCheck::Invalid);
        assert_eq!(check_version(b"HTTP/1.11"), VersionCheck::Invalid);
        assert_eq!(check_version(b"HTTX"), VersionCheck::Invalid);
    }
}
