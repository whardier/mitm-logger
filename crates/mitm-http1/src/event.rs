//! Event types: Direction, MessageRef, heads, body events, anomalies, errors, and Event.
//!
//! Offset convention: every `offset` in this module is a stream offset, the
//! count of bytes of one direction that precede the first byte involved,
//! starting at 0 for the first byte pushed for that direction. An anomaly or
//! error offset names the first deviating or offending byte. A head offset
//! names the first byte of the start line.

use bytes::Bytes;

/// One of the two byte streams of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    ClientToServer,
    ServerToClient,
}

/// Names one message of one direction. `ordinal` counts requests in
/// `ClientToServer` and final responses in `ServerToClient`, from 0.
/// Response ordinal n answers request ordinal n. Interim_Responses and the
/// 101 response use the ordinal of the request they answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MessageRef {
    pub direction: Direction,
    pub ordinal: u64,
}

/// The HTTP version of a message head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Version {
    Http10,
    Http11,
}

/// A header or Trailer field. `name` is every byte before the colon, as received,
/// so whitespace before the colon is kept. `value` is every byte after the colon
/// with leading and trailing optional whitespace removed. A value that was folded
/// (obsolete line folding) has its lines joined with one SP; the line breaks
/// stay in the head's `raw` bytes only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: Bytes,
    pub value: Bytes,
}

/// A request line and header block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    pub ordinal: u64,
    /// Stream offset of the first byte of the request line.
    pub offset: u64,
    /// Every byte of the head, from the request line through the blank line,
    /// exactly as received. `method`, `target`, and every `Field` slice it.
    pub raw: Bytes,
    pub method: Bytes,
    pub target: Bytes,
    pub version: Version,
    pub fields: Vec<Field>,
}

/// A status line and header block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHead {
    pub ordinal: u64,
    /// Stream offset of the first byte of the status line.
    pub offset: u64,
    /// Every byte of the head, exactly as received.
    pub raw: Bytes,
    pub version: Version,
    pub status: u16,
    /// Empty when the status line has none (see `AnomalyKind::MissingReasonPhrase`).
    pub reason: Bytes,
    pub fields: Vec<Field>,
}

/// How the body of a message is delimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFraming {
    /// No body: HEAD, 1xx, 204, 304 responses, a 2xx response to CONNECT, and a
    /// request with neither Content-Length nor Transfer-Encoding.
    None,
    ContentLength(u64),
    Chunked,
    /// A response body that ends when the server closes the connection.
    UntilClose,
}

/// The body of a message begins, with the framing that delimits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyStart {
    pub message: MessageRef,
    pub framing: BodyFraming,
}

/// Body bytes with Message_Framing removed. Consecutive events of one message
/// may be merged without changing their meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyData {
    pub message: MessageRef,
    pub data: Bytes,
}

/// The message is complete. `trailers` holds every Trailer field of a chunked
/// body, in received order, and is empty otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyEnd {
    pub message: MessageRef,
    pub trailers: Vec<Field>,
}

/// The direction ended before `BodyEnd`. `received` counts body bytes emitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompleteBody {
    pub message: MessageRef,
    pub received: u64,
}

/// The direction ended inside a head. `offset` is the stream offset of the
/// first byte of the partial head, and `received` counts its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompleteHead {
    pub direction: Direction,
    pub offset: u64,
    pub received: u64,
}

/// A 101 response to a request that carried Upgrade. HTTP/1.x parsing stops in both
/// directions. `request_offset` is the stream offset just past the request, and
/// `response_offset` just past the 101 head, so that the next parser starts there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upgrade {
    pub ordinal: u64,
    /// The protocols of the response's Upgrade header, comma separated and trimmed,
    /// or those of the request's Upgrade header when the response names none.
    pub protocols: Vec<Bytes>,
    pub request_offset: u64,
    pub response_offset: u64,
}

/// A 2xx response to CONNECT. Stops HTTP/1.x parsing like `Upgrade`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tunnel {
    pub ordinal: u64,
    pub request_offset: u64,
    pub response_offset: u64,
}

/// A deviation from the protocol that leaves the framing certain. Parsing continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anomaly {
    pub direction: Direction,
    /// Ordinal of the message that the deviation belongs to.
    pub ordinal: u64,
    /// Stream offset of the first deviating byte.
    pub offset: u64,
    pub kind: AnomalyKind,
}

/// A violation that leaves the framing undeterminable. The direction becomes terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub direction: Direction,
    /// Stream offset of the first offending byte.
    pub offset: u64,
    pub kind: ErrorKind,
}

/// What an `Anomaly` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnomalyKind {
    BareLineFeed,
    ObsoleteLineFolding,
    WhitespaceBeforeColon,
    InvalidFieldValueOctet,
    MissingReasonPhrase,
    LeadingEmptyLine,
    RepeatedContentLength,
    ContentLengthIgnored,
    ConflictingFramingHeaders,
    UnsolicitedUpgrade,
    ResponseWithoutRequest,
}

/// What a `ParseError` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidRequestLine,
    InvalidStatusLine,
    InvalidVersion,
    InvalidLineEnding,
    InvalidFieldLine,
    AmbiguousFramingField,
    InvalidContentLength,
    ConflictingContentLength,
    ContentLengthWithChunked,
    UnsupportedTransferEncoding,
    InvalidChunkSize,
    ChunkSizeOverflow,
    InvalidChunkFraming,
    Internal,
}

/// One passive event. The sequence for one message is: `RequestHead` or
/// `ResponseHead`, `BodyStart`, zero or more `BodyData`, `BodyEnd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    RequestHead(RequestHead),
    ResponseHead(ResponseHead),
    /// An Interim_Response other than 101. It has no body and no BodyEnd.
    Interim(ResponseHead),
    BodyStart(BodyStart),
    BodyData(BodyData),
    BodyEnd(BodyEnd),
    IncompleteBody(IncompleteBody),
    IncompleteHead(IncompleteHead),
    Upgrade(Upgrade),
    Tunnel(Tunnel),
    Anomaly(Anomaly),
    Error(ParseError),
}

impl Event {
    /// The stream the event was parsed from. `Upgrade` and `Tunnel` report `ServerToClient`.
    pub fn direction(&self) -> Direction {
        match self {
            Event::RequestHead(_) => Direction::ClientToServer,
            Event::ResponseHead(_) | Event::Interim(_) => Direction::ServerToClient,
            Event::BodyStart(e) => e.message.direction,
            Event::BodyData(e) => e.message.direction,
            Event::BodyEnd(e) => e.message.direction,
            Event::IncompleteBody(e) => e.message.direction,
            Event::IncompleteHead(e) => e.direction,
            Event::Upgrade(_) | Event::Tunnel(_) => Direction::ServerToClient,
            Event::Anomaly(e) => e.direction,
            Event::Error(e) => e.direction,
        }
    }
}

/// The state of one direction of a `Parser`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectionState {
    /// Parsing, or waiting for the other direction.
    Active,
    /// `end` was called and everything pushed has been processed.
    Ended,
    /// An error event was emitted. Further input is ignored.
    Terminal,
    /// An `Upgrade` or `Tunnel` event was emitted. Further input is ignored.
    Switched,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(direction: Direction) -> MessageRef {
        MessageRef {
            direction,
            ordinal: 0,
        }
    }

    fn response_head() -> ResponseHead {
        ResponseHead {
            ordinal: 0,
            offset: 0,
            raw: Bytes::new(),
            version: Version::Http11,
            status: 200,
            reason: Bytes::new(),
            fields: Vec::new(),
        }
    }

    #[test]
    fn heads_report_their_fixed_direction() {
        let request = Event::RequestHead(RequestHead {
            ordinal: 0,
            offset: 0,
            raw: Bytes::new(),
            method: Bytes::new(),
            target: Bytes::new(),
            version: Version::Http10,
            fields: Vec::new(),
        });
        assert_eq!(request.direction(), Direction::ClientToServer);
        assert_eq!(
            Event::ResponseHead(response_head()).direction(),
            Direction::ServerToClient
        );
        assert_eq!(
            Event::Interim(response_head()).direction(),
            Direction::ServerToClient
        );
    }

    #[test]
    fn upgrade_and_tunnel_report_server_to_client() {
        let upgrade = Event::Upgrade(Upgrade {
            ordinal: 0,
            protocols: Vec::new(),
            request_offset: 0,
            response_offset: 0,
        });
        let tunnel = Event::Tunnel(Tunnel {
            ordinal: 0,
            request_offset: 0,
            response_offset: 0,
        });
        assert_eq!(upgrade.direction(), Direction::ServerToClient);
        assert_eq!(tunnel.direction(), Direction::ServerToClient);
    }

    #[test]
    fn carried_direction_is_reported_for_both_directions() {
        for direction in [Direction::ClientToServer, Direction::ServerToClient] {
            let message = message(direction);
            let events = [
                Event::BodyStart(BodyStart {
                    message,
                    framing: BodyFraming::None,
                }),
                Event::BodyData(BodyData {
                    message,
                    data: Bytes::new(),
                }),
                Event::BodyEnd(BodyEnd {
                    message,
                    trailers: Vec::new(),
                }),
                Event::IncompleteBody(IncompleteBody {
                    message,
                    received: 0,
                }),
                Event::IncompleteHead(IncompleteHead {
                    direction,
                    offset: 0,
                    received: 0,
                }),
                Event::Anomaly(Anomaly {
                    direction,
                    ordinal: 0,
                    offset: 0,
                    kind: AnomalyKind::BareLineFeed,
                }),
                Event::Error(ParseError {
                    direction,
                    offset: 0,
                    kind: ErrorKind::Internal,
                }),
            ];
            for event in &events {
                assert_eq!(event.direction(), direction, "{event:?}");
            }
        }
    }
}
