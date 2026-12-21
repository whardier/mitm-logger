//! The `sse_*` Records (Element schema, version 1, in the spool design).

use mitm_ports::NormalizedHost;

use crate::http::{Coding, HttpProtocol, InterimResponse};
use crate::ids::{GeneratedId, SpoolTimestamp};
use crate::payload::Payload;
use crate::text::{Field, Text};

/// Why an SSE_Stream ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SseEndReason {
    /// The response ended normally.
    NormalEnd,
    /// The client disconnected.
    ClientDisconnect,
    /// The upstream server failed.
    UpstreamError,
    /// A coding could not be decoded.
    DecodeError,
    /// Capture failed.
    CaptureError,
}

impl SseEndReason {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            SseEndReason::NormalEnd => "normal_end",
            SseEndReason::ClientDisconnect => "client_disconnect",
            SseEndReason::UpstreamError => "upstream_error",
            SseEndReason::DecodeError => "decode_error",
            SseEndReason::CaptureError => "capture_error",
        }
    }
}

/// An SSE_Stream opened (`sse_open`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseOpen {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The Connection_Identifier.
    pub connection_id: GeneratedId,
    /// The sequence number within the stream.
    pub sequence: u64,
    /// The Exchange_Number.
    pub exchange: u64,
    /// The request protocol version.
    pub protocol: HttpProtocol,
    /// The request method.
    pub method: Text,
    /// The absolute request URL.
    pub url: Text,
    /// The request header fields.
    pub request_headers: Vec<Field>,
    /// The request body bytes received before the response headers.
    pub request_body: Payload,
    /// True when the request body ended early. The Element omits the key when false.
    pub request_body_incomplete: bool,
    /// The Interim_Responses in received order.
    pub interim_responses: Option<Vec<InterimResponse>>,
    /// The response status.
    pub status: u16,
    /// The reason phrase (HTTP/1.x only).
    pub reason: Option<Text>,
    /// The response header fields.
    pub response_headers: Vec<Field>,
    /// The codings removed from the SSE_Body, empty when none.
    pub body_codings: Vec<Coding>,
    /// The HTTP/2 stream identifier.
    pub stream_id: Option<u32>,
    /// For a Pushed_Exchange, the stream that carried the PUSH_PROMISE. `Some` also means
    /// `pushed: true` in the Element.
    pub pushed_by_stream_id: Option<u32>,
}

/// One SSE_Event (`sse_event`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The Connection_Identifier.
    pub connection_id: GeneratedId,
    /// The sequence number within the stream.
    pub sequence: u64,
    /// The SSE_Event bytes, including the terminating blank line.
    pub payload: Payload,
}

/// An SSE_Stream closed (`sse_close`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseClose {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The Connection_Identifier.
    pub connection_id: GeneratedId,
    /// The sequence number within the stream.
    pub sequence: u64,
    /// The event SSE_Records produced for the stream.
    pub event_count: u64,
    /// The SSE_Body bytes after the last complete SSE_Event.
    pub trailing: Payload,
    /// The response Trailers.
    pub response_trailers: Option<Vec<Field>>,
    /// The request body bytes received after the response headers.
    pub late_request_body: Payload,
    /// True when the request body ended early. The Element omits the key when false.
    pub late_request_body_incomplete: bool,
    /// Why the stream ended.
    pub end_reason: SseEndReason,
    /// The error description, present exactly when `end_reason` is neither `NormalEnd` nor
    /// `ClientDisconnect`.
    pub error: Option<String>,
    /// For `DecodeError`, the bytes from the first byte that could not be decoded to the
    /// last byte received.
    pub undecoded: Option<Payload>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_strings() {
        let reasons = [
            SseEndReason::NormalEnd,
            SseEndReason::ClientDisconnect,
            SseEndReason::UpstreamError,
            SseEndReason::DecodeError,
            SseEndReason::CaptureError,
        ];
        let names: Vec<&str> = reasons.iter().map(SseEndReason::as_str).collect();
        assert_eq!(
            names,
            [
                "normal_end",
                "client_disconnect",
                "upstream_error",
                "decode_error",
                "capture_error"
            ]
        );
    }
}
