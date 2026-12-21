//! The `http_exchange` Record and the types it shares with the SSE records (Element schema,
//! version 1, in the spool design). An absent optional value is `None`, and the Element
//! omits its key.

use mitm_ports::NormalizedHost;

use crate::ids::{GeneratedId, SpoolTimestamp};
use crate::payload::Payload;
use crate::text::{Field, Text};

/// The request protocol version of an exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpProtocol {
    /// `HTTP/1.0`
    Http10,
    /// `HTTP/1.1`
    Http11,
    /// `HTTP/2`
    Http2,
}

impl HttpProtocol {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            HttpProtocol::Http10 => "HTTP/1.0",
            HttpProtocol::Http11 => "HTTP/1.1",
            HttpProtocol::Http2 => "HTTP/2",
        }
    }
}

/// A content coding that Content_Decoding removed (a Decodable_Coding).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Coding {
    /// `gzip`
    Gzip,
    /// `deflate`
    Deflate,
    /// `br`
    Br,
    /// `zstd`
    Zstd,
}

impl Coding {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            Coding::Gzip => "gzip",
            Coding::Deflate => "deflate",
            Coding::Br => "br",
            Coding::Zstd => "zstd",
        }
    }
}

/// One Interim_Response: a status code and its header fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterimResponse {
    /// The 1xx status code.
    pub status: u16,
    /// The header fields in received order.
    pub headers: Vec<Field>,
}

/// A stored body with its completeness and decoding state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyState {
    /// The stored bytes, empty when there is no body.
    pub payload: Payload,
    /// True when the body ended early. The Element omits the key when false.
    pub incomplete: bool,
    /// `Some` with the codings removed, in the order listed, when Content_Decoding changed
    /// the stored body. `None` means the stored body is as received.
    pub decoded: Option<Vec<Coding>>,
}

/// The response half of an exchange. It exists exactly when a response head arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// The status code.
    pub status: u16,
    /// The reason phrase (HTTP/1.x only).
    pub reason: Option<Text>,
    /// The response header fields.
    pub headers: Vec<Field>,
    /// The response body.
    pub body: BodyState,
    /// The response Trailers.
    pub trailers: Option<Vec<Field>>,
}

/// One HTTP request/response exchange (`http_exchange`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpExchange {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host of the Session.
    pub host: NormalizedHost,
    /// The Exchange_Number.
    pub exchange: u64,
    /// The identifier unique to the exchange, the second part of its Record_Identifier.
    pub exchange_id: GeneratedId,
    /// The request protocol version.
    pub protocol: HttpProtocol,
    /// The request method.
    pub method: Text,
    /// The absolute request URL.
    pub url: Text,
    /// The request header fields, pseudo-header fields included on HTTP/2.
    pub request_headers: Vec<Field>,
    /// The request body.
    pub request_body: BodyState,
    /// The request Trailers.
    pub request_trailers: Option<Vec<Field>>,
    /// The Interim_Responses in received order.
    pub interim_responses: Option<Vec<InterimResponse>>,
    /// The response, absent when no response head arrived.
    pub response: Option<HttpResponse>,
    /// Milliseconds from the Capture_Time to the last response byte or to the failure.
    pub elapsed_ms: u64,
    /// A non-empty description of a failed exchange.
    pub error: Option<String>,
    /// The HTTP/2 stream identifier (the promised stream for a Pushed_Exchange).
    pub stream_id: Option<u32>,
    /// For a Pushed_Exchange, the stream that carried the PUSH_PROMISE. `Some` also means
    /// `pushed: true` in the Element.
    pub pushed_by_stream_id: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_strings() {
        assert_eq!(HttpProtocol::Http10.as_str(), "HTTP/1.0");
        assert_eq!(HttpProtocol::Http11.as_str(), "HTTP/1.1");
        assert_eq!(HttpProtocol::Http2.as_str(), "HTTP/2");
        let codings = [Coding::Gzip, Coding::Deflate, Coding::Br, Coding::Zstd];
        let names: Vec<&str> = codings.iter().map(Coding::as_str).collect();
        assert_eq!(names, ["gzip", "deflate", "br", "zstd"]);
    }
}
