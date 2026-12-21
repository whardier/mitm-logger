//! The `session_*` Records (Element schema, version 1, in the spool design).

use mitm_ports::NormalizedHost;

use crate::ids::{GeneratedId, SpoolTimestamp};
use crate::text::Text;

/// The sender of a frame or message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Client to server, `c2s`.
    ClientToServer,
    /// Server to client, `s2c`.
    ServerToClient,
}

impl Direction {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            Direction::ClientToServer => "c2s",
            Direction::ServerToClient => "s2c",
        }
    }
}

/// The scheme of a Session's Target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    /// `http`
    Http,
    /// `https`
    Https,
}

impl Scheme {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }
}

/// The kind of listener that accepted the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListenerKind {
    /// A Proxy_Listener.
    Proxy,
    /// A Transparent_Listener.
    Transparent,
}

impl ListenerKind {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            ListenerKind::Proxy => "proxy",
            ListenerKind::Transparent => "transparent",
        }
    }
}

/// The protocol a Session parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionProtocol {
    /// `HTTP/1.x`
    Http1x,
    /// `HTTP/2`
    Http2,
}

impl SessionProtocol {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionProtocol::Http1x => "HTTP/1.x",
            SessionProtocol::Http2 => "HTTP/2",
        }
    }
}

/// The protocol a Session switches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwitchTarget {
    /// `HTTP/2`
    Http2,
    /// `WebSocket`
    WebSocket,
}

impl SwitchTarget {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            SwitchTarget::Http2 => "HTTP/2",
            SwitchTarget::WebSocket => "WebSocket",
        }
    }
}

/// Why a Session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionEndReason {
    /// The client closed.
    ClientClosed,
    /// The upstream server closed.
    UpstreamClosed,
    /// The client connection changed Target.
    TargetChanged,
    /// An error ended the Session. The Record carries an error description.
    Error,
    /// Capture stopped.
    CaptureStopped,
    /// MITM_Logger shut down.
    Shutdown,
}

impl SessionEndReason {
    /// The string that the Element holds.
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionEndReason::ClientClosed => "client_closed",
            SessionEndReason::UpstreamClosed => "upstream_closed",
            SessionEndReason::TargetChanged => "target_changed",
            SessionEndReason::Error => "error",
            SessionEndReason::CaptureStopped => "capture_stopped",
            SessionEndReason::Shutdown => "shutdown",
        }
    }
}

/// A Session opened (`session_open`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOpen {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The sequence number within the Session.
    pub sequence: u64,
    /// The scheme.
    pub scheme: Scheme,
    /// The Target authority as received.
    pub authority: Text,
    /// The server name from the ClientHello.
    pub server_name: Option<Text>,
    /// The client ALPN_Protocol list in received order.
    pub client_alpn: Option<Vec<Text>>,
    /// The ALPN_Protocol the upstream server selected.
    pub server_alpn: Option<Text>,
    /// The kind of the accepting listener.
    pub listener_kind: ListenerKind,
    /// The listener address as `ip:port`.
    pub listener_address: String,
    /// The protocol parsed.
    pub protocol: SessionProtocol,
}

/// One HTTP/2 setting, with unrecognized identifiers kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    /// The setting identifier.
    pub id: u32,
    /// The setting value.
    pub value: u32,
}

/// An HTTP/2 SETTINGS frame (`session_settings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSettings {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The sequence number within the Session.
    pub sequence: u64,
    /// The sender.
    pub direction: Direction,
    /// The settings in received order.
    pub settings: Vec<Setting>,
}

/// An HTTP/2 GOAWAY frame (`session_goaway`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionGoaway {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The sequence number within the Session.
    pub sequence: u64,
    /// The sender.
    pub direction: Direction,
    /// The last stream identifier.
    pub last_stream_id: u32,
    /// The error code.
    pub error_code: u32,
    /// The debug data, empty when none.
    pub debug_data: Text,
}

/// A protocol switch (`session_switch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSwitch {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The sequence number within the Session.
    pub sequence: u64,
    /// The protocol before the switch.
    pub from_protocol: SessionProtocol,
    /// The protocol after the switch.
    pub to_protocol: SwitchTarget,
    /// The Connection_Identifier, present for a WebSocket upgrade.
    pub connection_id: Option<GeneratedId>,
}

/// A Session closed (`session_close`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionClose {
    /// The Capture_Time.
    pub capture_time: SpoolTimestamp,
    /// The Session_Identifier.
    pub session_id: GeneratedId,
    /// The Normalized_Host.
    pub host: NormalizedHost,
    /// The sequence number within the Session.
    pub sequence: u64,
    /// The number of exchanges in the Session.
    pub exchange_count: u64,
    /// Why the Session ended.
    pub end_reason: SessionEndReason,
    /// The error description, present exactly when `end_reason` is `Error`.
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_strings() {
        assert_eq!(Direction::ClientToServer.as_str(), "c2s");
        assert_eq!(Direction::ServerToClient.as_str(), "s2c");
        assert_eq!(Scheme::Https.as_str(), "https");
        assert_eq!(Scheme::Http.as_str(), "http");
        assert_eq!(ListenerKind::Proxy.as_str(), "proxy");
        assert_eq!(ListenerKind::Transparent.as_str(), "transparent");
        assert_eq!(SessionProtocol::Http1x.as_str(), "HTTP/1.x");
        assert_eq!(SessionProtocol::Http2.as_str(), "HTTP/2");
        assert_eq!(SwitchTarget::Http2.as_str(), "HTTP/2");
        assert_eq!(SwitchTarget::WebSocket.as_str(), "WebSocket");
        let reasons = [
            SessionEndReason::ClientClosed,
            SessionEndReason::UpstreamClosed,
            SessionEndReason::TargetChanged,
            SessionEndReason::Error,
            SessionEndReason::CaptureStopped,
            SessionEndReason::Shutdown,
        ];
        let names: Vec<&str> = reasons.iter().map(SessionEndReason::as_str).collect();
        assert_eq!(
            names,
            [
                "client_closed",
                "upstream_closed",
                "target_changed",
                "error",
                "capture_stopped",
                "shutdown"
            ]
        );
    }
}
