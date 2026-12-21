//! The `ws_*` Records (Element schema, version 1, in the spool design).

use mitm_ports::NormalizedHost;

use crate::ids::{GeneratedId, SpoolTimestamp};
use crate::payload::Payload;
use crate::session::Direction;
use crate::text::{Field, Text};

/// The opcode of a Data_Message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WsOpcode {
    /// A text message.
    Text,
    /// A binary message.
    Binary,
}

impl WsOpcode {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            WsOpcode::Text => "text",
            WsOpcode::Binary => "binary",
        }
    }
}

/// The format of a whole-message stream that produced `decoded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecodedFormat {
    /// `gzip`
    Gzip,
    /// `zlib`
    Zlib,
}

impl DecodedFormat {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            DecodedFormat::Gzip => "gzip",
            DecodedFormat::Zlib => "zlib",
        }
    }
}

/// The peer that sent a close frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Peer {
    /// The client.
    Client,
    /// The server.
    Server,
}

impl Peer {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            Peer::Client => "client",
            Peer::Server => "server",
        }
    }
}

/// Why a WebSocket connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WsEndReason {
    /// A close frame ended it.
    CloseFrame,
    /// The client closed.
    ClientClosed,
    /// The upstream server closed.
    UpstreamClosed,
    /// The HTTP/2 stream was reset.
    StreamReset,
    /// The half-closed timeout expired.
    HalfClosedTimeout,
    /// An error ended it. The Record carries an error description.
    Error,
    /// Capture stopped.
    CaptureStopped,
    /// MITM_Logger shut down.
    Shutdown,
}

impl WsEndReason {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            WsEndReason::CloseFrame => "close_frame",
            WsEndReason::ClientClosed => "client_closed",
            WsEndReason::UpstreamClosed => "upstream_closed",
            WsEndReason::StreamReset => "stream_reset",
            WsEndReason::HalfClosedTimeout => "half_closed_timeout",
            WsEndReason::Error => "error",
            WsEndReason::CaptureStopped => "capture_stopped",
            WsEndReason::Shutdown => "shutdown",
        }
    }
}

/// A WebSocket connection opened (`ws_open`): the handshake's request and response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsOpen {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The Connection_Identifier.
    pub connection_id: GeneratedId,
    /// The sequence number within the connection.
    pub sequence: u64,
    /// The Exchange_Number of the handshake.
    pub exchange: u64,
    /// The handshake request URL.
    pub url: Text,
    /// The handshake request header fields.
    pub request_headers: Vec<Field>,
    /// The handshake response status.
    pub status: u16,
    /// The handshake response header fields.
    pub response_headers: Vec<Field>,
}

/// One Data_Message (`ws_message`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsMessage {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The Connection_Identifier.
    pub connection_id: GeneratedId,
    /// The sequence number within the connection.
    pub sequence: u64,
    /// The sender.
    pub direction: Direction,
    /// The message opcode.
    pub opcode: WsOpcode,
    /// The message bytes after reassembly, unmasking, and inflation.
    pub payload: Payload,
    /// Whether permessage-deflate inflation produced the bytes.
    pub inflated: bool,
    /// Whether inflation failed.
    pub inflate_failed: bool,
    /// The error description, present exactly when `inflate_failed` is true.
    pub error: Option<String>,
    /// The inflated bytes of a whole-message gzip or zlib stream, with its format.
    pub decoded: Option<(Payload, DecodedFormat)>,
}

/// One close frame observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseFrame {
    /// The sender.
    pub peer: Peer,
    /// The status code.
    pub code: Option<u16>,
    /// The reason.
    pub reason: Option<Text>,
}

/// A WebSocket connection closed (`ws_close`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsClose {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The Connection_Identifier.
    pub connection_id: GeneratedId,
    /// The sequence number within the connection.
    pub sequence: u64,
    /// The Data_Messages observed in both directions.
    pub message_count: u64,
    /// The close frames observed, one per frame.
    pub close_frames: Option<Vec<CloseFrame>>,
    /// Why the connection ended.
    pub end_reason: WsEndReason,
    /// The error description, present exactly when `end_reason` is `Error`.
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_strings() {
        assert_eq!(WsOpcode::Text.as_str(), "text");
        assert_eq!(WsOpcode::Binary.as_str(), "binary");
        assert_eq!(DecodedFormat::Gzip.as_str(), "gzip");
        assert_eq!(DecodedFormat::Zlib.as_str(), "zlib");
        assert_eq!(Peer::Client.as_str(), "client");
        assert_eq!(Peer::Server.as_str(), "server");
        let reasons = [
            WsEndReason::CloseFrame,
            WsEndReason::ClientClosed,
            WsEndReason::UpstreamClosed,
            WsEndReason::StreamReset,
            WsEndReason::HalfClosedTimeout,
            WsEndReason::Error,
            WsEndReason::CaptureStopped,
            WsEndReason::Shutdown,
        ];
        let names: Vec<&str> = reasons.iter().map(WsEndReason::as_str).collect();
        assert_eq!(
            names,
            [
                "close_frame",
                "client_closed",
                "upstream_closed",
                "stream_reset",
                "half_closed_timeout",
                "error",
                "capture_stopped",
                "shutdown"
            ]
        );
    }
}
